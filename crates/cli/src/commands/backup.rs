//! `pylon backup` and `pylon restore` — ship the database + auth/session DB +
//! uploads + manifest in and out of a single directory bundle.
//!
//! A backup bundle is a self-contained directory:
//!
//! ```text
//! <bundle>/
//!   VERSION        — pylon version used to produce this bundle
//!   pylon.db       — consistent, integrity-checked SQLite snapshot (`VACUUM INTO`)
//!   sessions.db    — consistent snapshot of PYLON_SESSION_DB (if present)
//!   manifest.json  — copy of the app manifest
//!   uploads/       — everything under PYLON_FILES_DIR
//! ```
//!
//! Usage:
//!
//! ```sh
//! pylon backup ./backups/2026-04-19
//! pylon restore ./backups/2026-04-19
//! ```

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pylon_kernel::ExitCode;
use rusqlite::{Connection, OpenFlags};

use crate::output::{print_error, print_json};

const VERSION_FILE: &str = "VERSION";
const DB_FILE: &str = "pylon.db";
const SESSION_DB_FILE: &str = "sessions.db";
const MANIFEST_FILE: &str = "manifest.json";
const UPLOADS_DIR: &str = "uploads";

#[derive(Debug, Clone)]
struct BackupPaths {
    db: PathBuf,
    session_db: PathBuf,
    manifest: PathBuf,
    uploads: PathBuf,
}

impl BackupPaths {
    fn from_env() -> Self {
        let db = resolve_db_path();
        let session_db = resolve_session_db_path(&db);
        Self {
            db: PathBuf::from(db),
            session_db: PathBuf::from(session_db),
            manifest: PathBuf::from(resolve_manifest_path()),
            uploads: PathBuf::from(resolve_uploads_dir()),
        }
    }
}

#[derive(Debug, Default)]
struct BackupSummary {
    db: bool,
    session_db: bool,
    manifest: bool,
    uploaded_files: u64,
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

pub fn run_backup(args: &[String], json_mode: bool) -> ExitCode {
    let target = match args.iter().skip(1).find(|a| !a.starts_with('-')) {
        Some(p) => p.clone(),
        None => {
            print_error("backup requires a target directory");
            eprintln!("  Usage: pylon backup <dir>");
            return ExitCode::Usage;
        }
    };

    let paths = BackupPaths::from_env();
    let summary = match backup_to_dir(&paths, Path::new(&target)) {
        Ok(s) => s,
        Err(e) => {
            print_error(&e);
            return ExitCode::Error;
        }
    };

    if json_mode {
        print_json(&serde_json::json!({
            "ok": true,
            "target": target,
            "db": summary.db,
            "session_db": summary.session_db,
            "manifest": summary.manifest,
            "uploaded_files": summary.uploaded_files,
        }));
    } else {
        eprintln!("Backup written to {target}");
        eprintln!("  db:          {}", summary.db);
        eprintln!("  session_db:  {}", summary.session_db);
        eprintln!("  manifest:    {}", summary.manifest);
        eprintln!("  files:       {}", summary.uploaded_files);
    }

    ExitCode::Ok
}

pub fn run_restore(args: &[String], json_mode: bool) -> ExitCode {
    let source = match args.iter().skip(1).find(|a| !a.starts_with('-')) {
        Some(p) => p.clone(),
        None => {
            print_error("restore requires a source directory");
            eprintln!("  Usage: pylon restore <dir>");
            return ExitCode::Usage;
        }
    };

    let confirm_flag = args.iter().any(|a| a == "--yes" || a == "-y");

    if !Path::new(&source).exists() {
        print_error(&format!("Source directory not found: {source}"));
        return ExitCode::Error;
    }

    let paths = BackupPaths::from_env();

    if !confirm_flag {
        eprintln!("Restoring from {source} will OVERWRITE:");
        eprintln!("  {}", paths.db.display());
        if Path::new(&source).join(SESSION_DB_FILE).exists() {
            eprintln!("  {}", paths.session_db.display());
        }
        eprintln!("  {}", paths.manifest.display());
        eprintln!("  {}", paths.uploads.display());
        eprintln!();
        eprint!("Continue? [y/N] ");
        use std::io::{self, BufRead, Write};
        let _ = io::stderr().flush();
        let mut line = String::new();
        let _ = io::stdin().lock().read_line(&mut line);
        let answer = line.trim().to_lowercase();
        if answer != "y" && answer != "yes" {
            eprintln!("Aborted.");
            return ExitCode::Ok;
        }
    }

    let summary = match restore_from_dir(&paths, Path::new(&source)) {
        Ok(s) => s,
        Err(e) => {
            print_error(&e);
            return ExitCode::Error;
        }
    };

    if json_mode {
        print_json(&serde_json::json!({
            "ok": true,
            "source": source,
            "db": summary.db,
            "session_db": summary.session_db,
            "manifest": summary.manifest,
            "restored_files": summary.uploaded_files,
        }));
    } else {
        eprintln!("Restore complete.");
        eprintln!("  db:          {}", summary.db);
        eprintln!("  session_db:  {}", summary.session_db);
        eprintln!("  manifest:    {}", summary.manifest);
        eprintln!("  files:       {}", summary.uploaded_files);
    }

    ExitCode::Ok
}

// ---------------------------------------------------------------------------
// Core atomic backup / restore logic
// ---------------------------------------------------------------------------

fn backup_to_dir(paths: &BackupPaths, target: &Path) -> Result<BackupSummary, String> {
    fs::create_dir_all(target).map_err(|e| format!("Cannot create {}: {e}", target.display()))?;

    write_file_atomically(&target.join(VERSION_FILE), pylon_kernel::VERSION.as_bytes())
        .map_err(|e| format!("Cannot write VERSION: {e}"))?;

    let mut summary = BackupSummary::default();

    if paths.db.exists() {
        snapshot_sqlite_db(&paths.db, &target.join(DB_FILE))
            .map_err(|e| format!("Cannot snapshot {}: {e}", paths.db.display()))?;
        summary.db = true;
    }

    if paths.session_db != paths.db && paths.session_db.exists() {
        snapshot_sqlite_db(&paths.session_db, &target.join(SESSION_DB_FILE))
            .map_err(|e| format!("Cannot snapshot {}: {e}", paths.session_db.display()))?;
        summary.session_db = true;
    }

    if paths.manifest.exists() {
        copy_file_atomically(&paths.manifest, &target.join(MANIFEST_FILE))
            .map_err(|e| format!("Cannot copy manifest: {e}"))?;
        summary.manifest = true;
    }

    if paths.uploads.exists() {
        let uploads_target = target.join(UPLOADS_DIR);
        let mut count = 0u64;
        stage_and_swap_tree(&paths.uploads, &uploads_target, &mut count)
            .map_err(|e| format!("Cannot copy uploads: {e}"))?;
        summary.uploaded_files = count;
    }

    Ok(summary)
}

fn restore_from_dir(paths: &BackupPaths, source: &Path) -> Result<BackupSummary, String> {
    if !source.exists() {
        return Err(format!("Source directory not found: {}", source.display()));
    }

    let db_src = source.join(DB_FILE);
    let session_db_src = source.join(SESSION_DB_FILE);
    let manifest_src = source.join(MANIFEST_FILE);
    let uploads_src = source.join(UPLOADS_DIR);

    // Stage and integrity-check every SQLite database BEFORE mutating any live
    // file so a corrupt or truncated backup never clobbers the live deployment.
    let staged_db = if db_src.exists() {
        Some(stage_verified_sqlite_restore(&db_src, &paths.db)?)
    } else {
        None
    };

    let staged_session_db = if paths.session_db != paths.db && session_db_src.exists() {
        match stage_verified_sqlite_restore(&session_db_src, &paths.session_db) {
            Ok(staged) => Some(staged),
            Err(e) => {
                if let Some(p) = staged_db {
                    let _ = fs::remove_file(p);
                }
                return Err(e);
            }
        }
    } else {
        None
    };

    let mut summary = BackupSummary::default();

    if let Some(staged) = staged_db {
        commit_staged_sqlite(&staged, &paths.db).map_err(|e| {
            let _ = fs::remove_file(&staged);
            if let Some(ref s) = staged_session_db {
                let _ = fs::remove_file(s);
            }
            format!("Cannot restore db: {e}")
        })?;
        summary.db = true;
    }

    if let Some(staged) = staged_session_db {
        commit_staged_sqlite(&staged, &paths.session_db).map_err(|e| {
            let _ = fs::remove_file(&staged);
            format!("Cannot restore session db: {e}")
        })?;
        summary.session_db = true;
    }

    if manifest_src.exists() {
        copy_file_atomically(&manifest_src, &paths.manifest)
            .map_err(|e| format!("Cannot restore manifest: {e}"))?;
        summary.manifest = true;
    }

    if uploads_src.exists() {
        let mut restored_files = 0u64;
        stage_and_swap_tree(&uploads_src, &paths.uploads, &mut restored_files)
            .map_err(|e| format!("Cannot restore uploads: {e}"))?;
        summary.uploaded_files = restored_files;
    }

    Ok(summary)
}

/// Produce a consistent, standalone SQLite snapshot of `src` at `dst` using
/// SQLite's transactional `VACUUM INTO` (safe against concurrent WAL writers),
/// verify `PRAGMA integrity_check`, fsync, and atomically rename into place.
fn snapshot_sqlite_db(src: &Path, dst: &Path) -> Result<(), String> {
    ensure_parent_dir(dst)?;
    let tmp = sibling_temp_path(dst, "tmp");
    let _ = fs::remove_file(&tmp);

    // Try read-write first so SQLite can attach/recover a WAL without failing
    // on missing -shm; fall back to read-only for read-only media.
    let conn = Connection::open_with_flags(
        src,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .or_else(|_| {
        Connection::open_with_flags(
            src,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    })
    .map_err(|e| format!("open source db: {e}"))?;
    let _ = conn.busy_timeout(Duration::from_secs(30));

    let tmp_str = tmp
        .to_str()
        .ok_or_else(|| "backup destination path is not valid UTF-8".to_string())?;
    if let Err(e) = conn.execute("VACUUM INTO ?1", rusqlite::params![tmp_str]) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("VACUUM INTO failed: {e}"));
    }
    drop(conn);

    if let Err(e) = verify_sqlite_integrity(&tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("snapshot failed integrity check: {e}"));
    }

    sync_file(&tmp).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("fsync snapshot: {e}")
    })?;

    commit_staged_sqlite(&tmp, dst).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename snapshot into place: {e}")
    })?;
    Ok(())
}

/// Stage a verified, self-contained SQLite file next to `target_db` without
/// mutating the backup bundle in `bundle_db`. Handles legacy backup bundles
/// that shipped alongside `-wal`/`-shm` sidecars by recovering them inside a
/// temporary staging directory first.
fn stage_verified_sqlite_restore(bundle_db: &Path, target_db: &Path) -> Result<PathBuf, String> {
    ensure_parent_dir(target_db)?;
    let staged = sibling_temp_path(target_db, "restore-tmp");
    let _ = fs::remove_file(&staged);

    let bundle_wal = sidecar_path(bundle_db, "-wal");
    if bundle_wal.exists() {
        // Legacy bundle with WAL sidecar: copy into a temporary staging dir so
        // SQLite can checkpoint/recover the WAL without writing to the bundle.
        let stage_dir = sibling_temp_path(target_db, "restore-wal-stage");
        let _ = fs::remove_dir_all(&stage_dir);
        fs::create_dir_all(&stage_dir)
            .map_err(|e| format!("Cannot create WAL staging dir: {e}"))?;
        let stage_in = stage_dir.join(DB_FILE);
        let copy_res = (|| -> Result<(), String> {
            fs::copy(bundle_db, &stage_in).map_err(|e| format!("stage db: {e}"))?;
            for ext in ["-wal", "-shm"] {
                let s = sidecar_path(bundle_db, ext);
                if s.exists() {
                    fs::copy(&s, sidecar_path(&stage_in, ext))
                        .map_err(|e| format!("stage {ext}: {e}"))?;
                }
            }
            let conn = Connection::open_with_flags(
                &stage_in,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(|e| format!("open legacy WAL backup: {e}"))?;
            let staged_str = staged
                .to_str()
                .ok_or_else(|| "restore path is not valid UTF-8".to_string())?;
            conn.execute("VACUUM INTO ?1", rusqlite::params![staged_str])
                .map_err(|e| format!("recover legacy WAL backup: {e}"))?;
            Ok(())
        })();
        let _ = fs::remove_dir_all(&stage_dir);
        if let Err(e) = copy_res {
            let _ = fs::remove_file(&staged);
            return Err(format!(
                "Backup database {} is invalid: {e}",
                bundle_db.display()
            ));
        }
    } else {
        fs::copy(bundle_db, &staged).map_err(|e| {
            let _ = fs::remove_file(&staged);
            format!("Cannot stage {}: {e}", bundle_db.display())
        })?;
    }

    if let Err(e) = verify_sqlite_integrity(&staged) {
        let _ = fs::remove_file(&staged);
        return Err(format!(
            "Refusing to restore corrupt database {}: {e}",
            bundle_db.display()
        ));
    }

    sync_file(&staged).map_err(|e| {
        let _ = fs::remove_file(&staged);
        format!("fsync staged restore: {e}")
    })?;

    Ok(staged)
}

fn commit_staged_sqlite(staged: &Path, target: &Path) -> Result<(), String> {
    fs::rename(staged, target).map_err(|e| e.to_string())?;
    // Remove stale WAL/SHM sidecars so SQLite never replays old WAL frames
    // onto the freshly replaced main database file.
    for ext in ["-wal", "-shm"] {
        let sidecar = sidecar_path(target, ext);
        if sidecar.exists() {
            let _ = fs::remove_file(&sidecar);
        }
    }
    Ok(())
}

fn verify_sqlite_integrity(path: &Path) -> Result<(), String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open for integrity_check: {e}"))?;
    let mut stmt = conn
        .prepare("PRAGMA integrity_check")
        .map_err(|e| format!("prepare integrity_check: {e}"))?;
    let rows: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| format!("run integrity_check: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("read integrity_check: {e}"))?;
    if rows.len() == 1 && rows[0].eq_ignore_ascii_case("ok") {
        Ok(())
    } else {
        Err(rows.join("; "))
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn resolve_db_path() -> String {
    std::env::var("PYLON_DB_PATH").unwrap_or_else(|_| "pylon.db".to_string())
}

fn resolve_session_db_path(db_path: &str) -> String {
    std::env::var("PYLON_SESSION_DB").unwrap_or_else(|_| format!("{db_path}.sessions.db"))
}

fn resolve_manifest_path() -> String {
    std::env::var("PYLON_MANIFEST").unwrap_or_else(|_| "pylon.manifest.json".to_string())
}

fn resolve_uploads_dir() -> String {
    std::env::var("PYLON_FILES_DIR").unwrap_or_else(|_| "uploads".to_string())
}

fn ensure_parent_dir(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Cannot create directory {}: {e}", parent.display()))?;
        }
    }
    Ok(())
}

fn sidecar_path(base: &Path, suffix: &str) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn sibling_temp_path(target: &Path, tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("pylon");
    let tmp_name = format!(".{name}.{tag}.{pid}.{nanos}");
    match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    }
}

fn sync_file(path: &Path) -> std::io::Result<()> {
    fs::File::open(path)?.sync_all()
}

fn write_file_atomically(dst: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp = sibling_temp_path(dst, "tmp");
    if let Err(e) = fs::write(&tmp, bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = sync_file(&tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, dst) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn copy_file_atomically(src: &Path, dst: &Path) -> std::io::Result<()> {
    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp = sibling_temp_path(dst, "tmp");
    if let Err(e) = fs::copy(src, &tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = sync_file(&tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, dst) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Copy `src` into a sibling staging directory first, then swap into `dst` so
/// a failed copy never deletes the existing destination tree.
fn stage_and_swap_tree(src: &Path, dst: &Path, counter: &mut u64) -> std::io::Result<()> {
    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp = sibling_temp_path(dst, "tree-tmp");
    let _ = fs::remove_dir_all(&tmp);
    if let Err(e) = copy_tree(src, &tmp, counter) {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if dst.exists() {
        let old = sibling_temp_path(dst, "tree-old");
        let _ = fs::remove_dir_all(&old);
        fs::rename(dst, &old)?;
        if let Err(e) = fs::rename(&tmp, dst) {
            let _ = fs::rename(&old, dst);
            let _ = fs::remove_dir_all(&tmp);
            return Err(e);
        }
        let _ = fs::remove_dir_all(&old);
    } else if let Err(e) = fs::rename(&tmp, dst) {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }
    Ok(())
}

fn copy_tree(src: &Path, dst: &Path, counter: &mut u64) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        if ty.is_symlink() {
            // Never follow symlinks across backup/restore boundaries.
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_tree(&src_path, &dst_path, counter)?;
        } else if ty.is_file() {
            fs::copy(&src_path, &dst_path)?;
            *counter += 1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_tmp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pylon_backup_test_{name}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn copy_tree_roundtrip() {
        let tmp = unique_tmp_dir("copy_tree");
        let src = tmp.join("src");
        let dst = tmp.join("dst");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a.txt"), "hello").unwrap();
        fs::write(src.join("sub/b.txt"), "world").unwrap();

        let mut counter = 0u64;
        copy_tree(&src, &dst, &mut counter).unwrap();
        assert_eq!(counter, 2);
        assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "hello");
        assert_eq!(fs::read_to_string(dst.join("sub/b.txt")).unwrap(), "world");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn backup_and_restore_live_wal_db_and_sessions_db_roundtrip() {
        let root = unique_tmp_dir("wal_roundtrip");
        let live_dir = root.join("live");
        let bundle_dir = root.join("bundle");
        fs::create_dir_all(live_dir.join("uploads/nested")).unwrap();

        let paths = BackupPaths {
            db: live_dir.join("pylon.db"),
            session_db: live_dir.join("pylon.db.sessions.db"),
            manifest: live_dir.join("pylon.manifest.json"),
            uploads: live_dir.join("uploads"),
        };

        // Keep an active WAL-mode writer connection open during backup so the
        // data lives in the WAL file rather than the main DB file.
        let writer = Connection::open(&paths.db).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE items (id TEXT PRIMARY KEY, name TEXT NOT NULL);
                 INSERT INTO items VALUES ('1', 'from-wal');",
            )
            .unwrap();
        assert!(
            sidecar_path(&paths.db, "-wal").exists(),
            "test setup requires an active WAL sidecar"
        );

        let session_writer = Connection::open(&paths.session_db).unwrap();
        session_writer
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE sessions (token TEXT PRIMARY KEY);
                 INSERT INTO sessions VALUES ('tok-1');",
            )
            .unwrap();

        fs::write(&paths.manifest, r#"{"name":"app"}"#).unwrap();
        fs::write(paths.uploads.join("nested/photo.txt"), "img-bytes").unwrap();

        let summary = backup_to_dir(&paths, &bundle_dir).unwrap();
        assert!(summary.db);
        assert!(summary.session_db);
        assert!(summary.manifest);
        assert_eq!(summary.uploaded_files, 1);
        // Snapshot is standalone — no WAL/SHM sidecars in bundle.
        assert!(!sidecar_path(&bundle_dir.join(DB_FILE), "-wal").exists());
        assert!(!sidecar_path(&bundle_dir.join(SESSION_DB_FILE), "-wal").exists());

        // Drop live writers, mutate live state, then restore and verify.
        drop(writer);
        drop(session_writer);
        {
            let mutator = Connection::open(&paths.db).unwrap();
            mutator
                .execute("INSERT INTO items VALUES ('2', 'after-backup')", [])
                .unwrap();
        }
        fs::write(paths.uploads.join("nested/photo.txt"), "mutated").unwrap();

        let restored = restore_from_dir(&paths, &bundle_dir).unwrap();
        assert!(restored.db);
        assert!(restored.session_db);
        assert!(restored.manifest);
        assert_eq!(restored.uploaded_files, 1);

        let check = Connection::open(&paths.db).unwrap();
        let names: Vec<String> = check
            .prepare("SELECT name FROM items ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(names, vec!["from-wal"]);

        let check_sess = Connection::open(&paths.session_db).unwrap();
        let tok: String = check_sess
            .query_row("SELECT token FROM sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(tok, "tok-1");
        assert_eq!(
            fs::read_to_string(paths.uploads.join("nested/photo.txt")).unwrap(),
            "img-bytes"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn restore_refuses_corrupt_backup_without_clobbering_live_db() {
        let root = unique_tmp_dir("corrupt_refusal");
        let live_dir = root.join("live");
        let bundle_dir = root.join("bundle");
        fs::create_dir_all(&live_dir).unwrap();
        fs::create_dir_all(&bundle_dir).unwrap();

        let paths = BackupPaths {
            db: live_dir.join("pylon.db"),
            session_db: live_dir.join("pylon.db.sessions.db"),
            manifest: live_dir.join("pylon.manifest.json"),
            uploads: live_dir.join("uploads"),
        };

        {
            let conn = Connection::open(&paths.db).unwrap();
            conn.execute_batch(
                "CREATE TABLE keep (id INTEGER PRIMARY KEY);
                 INSERT INTO keep VALUES (42);",
            )
            .unwrap();
        }
        fs::write(&paths.manifest, "live-manifest").unwrap();

        // Corrupt backup DB + updated manifest.
        fs::write(bundle_dir.join(DB_FILE), b"not a valid sqlite database").unwrap();
        fs::write(bundle_dir.join(MANIFEST_FILE), "corrupt-bundle-manifest").unwrap();

        let err = restore_from_dir(&paths, &bundle_dir).unwrap_err();
        assert!(
            err.contains("Refusing to restore corrupt database"),
            "unexpected error: {err}"
        );

        // Neither the live DB nor the live manifest may have been touched.
        let conn = Connection::open(&paths.db).unwrap();
        let val: i64 = conn
            .query_row("SELECT id FROM keep", [], |r| r.get(0))
            .unwrap();
        assert_eq!(val, 42);
        assert_eq!(
            fs::read_to_string(&paths.manifest).unwrap(),
            "live-manifest"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn restore_recovers_legacy_bundle_with_wal_sidecar_without_mutating_bundle() {
        let root = unique_tmp_dir("legacy_wal");
        let live_dir = root.join("live");
        let bundle_dir = root.join("bundle");
        fs::create_dir_all(&live_dir).unwrap();
        fs::create_dir_all(&bundle_dir).unwrap();

        // Create a legacy-style bundle that has uncheckpointed data in pylon.db-wal.
        let legacy_db = bundle_dir.join(DB_FILE);
        {
            let conn = Connection::open(&legacy_db).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode=WAL;
                 PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE legacy (v TEXT);
                 INSERT INTO legacy VALUES ('wal-only-row');",
            )
            .unwrap();
            // Copy raw files to a second bundle dir while WAL is active to
            // simulate a pre-fix backup bundle.
            fs::create_dir_all(root.join("legacy_bundle")).unwrap();
            for ext in ["", "-wal", "-shm"] {
                let s = sidecar_path(&legacy_db, ext);
                if s.exists() {
                    fs::copy(
                        &s,
                        sidecar_path(&root.join("legacy_bundle").join(DB_FILE), ext),
                    )
                    .unwrap();
                }
            }
        }

        let paths = BackupPaths {
            db: live_dir.join("pylon.db"),
            session_db: live_dir.join("pylon.db.sessions.db"),
            manifest: live_dir.join("pylon.manifest.json"),
            uploads: live_dir.join("uploads"),
        };

        let restored = restore_from_dir(&paths, &root.join("legacy_bundle")).unwrap();
        assert!(restored.db);

        let check = Connection::open(&paths.db).unwrap();
        let v: String = check
            .query_row("SELECT v FROM legacy", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, "wal-only-row");

        let _ = fs::remove_dir_all(&root);
    }
}
