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

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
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
        use std::io::BufRead;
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
    let has_uploads = match fs::symlink_metadata(&paths.uploads) {
        Ok(_) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => {
            return Err(format!(
                "Cannot inspect uploads directory {}: {e}",
                paths.uploads.display()
            ));
        }
    };

    let target_existed = if target.exists() {
        let mut entries = fs::read_dir(target)
            .map_err(|e| format!("Cannot read backup target {}: {e}", target.display()))?;
        if entries.next().is_some() {
            return Err(format!(
                "Backup target {} is not empty; choose a new or empty directory",
                target.display()
            ));
        }
        true
    } else {
        false
    };

    if has_uploads {
        let canon_uploads = canonicalize_best_effort(&paths.uploads);
        let canon_target = canonicalize_best_effort(target);
        if canon_target.starts_with(&canon_uploads) {
            return Err(format!(
                "Refusing to write backup at {} inside uploads directory {}",
                target.display(),
                paths.uploads.display()
            ));
        }
    }

    if !target_existed {
        ensure_parent_dir(target)?;
    }

    // Build the entire bundle inside a private staging directory and publish it
    // to `target` only after every selected component succeeds, so a failed
    // backup never leaves partial files at `target`.
    // When `target` already exists (e.g., an empty mountpoint), stage inside
    // `target` so publication moves entries within the same filesystem without
    // hitting cross-device EXDEV errors.
    let stage = if target_existed {
        inner_temp_path(target, "backup-stage")
    } else {
        sibling_temp_path(target, "backup-stage")
    };
    let _ = fs::remove_dir_all(&stage);
    create_private_dir(&stage)
        .map_err(|e| format!("Cannot create staging directory {}: {e}", stage.display()))?;

    let build_res = (|| -> Result<BackupSummary, String> {
        write_file_atomically(&stage.join(VERSION_FILE), pylon_kernel::VERSION.as_bytes())
            .map_err(|e| format!("Cannot write VERSION: {e}"))?;

        let mut summary = BackupSummary::default();

        let db_exists = path_exists_checked(&paths.db, "database")?;
        if db_exists {
            snapshot_sqlite_db(&paths.db, &stage.join(DB_FILE))
                .map_err(|e| format!("Cannot snapshot {}: {e}", paths.db.display()))?;
            summary.db = true;
        }

        let session_exists = path_exists_checked(&paths.session_db, "session database")?;
        let same_db_source = paths.session_db == paths.db
            || (db_exists
                && session_exists
                && fs::canonicalize(&paths.db).ok() == fs::canonicalize(&paths.session_db).ok());
        if !same_db_source && session_exists {
            snapshot_sqlite_db(&paths.session_db, &stage.join(SESSION_DB_FILE))
                .map_err(|e| format!("Cannot snapshot {}: {e}", paths.session_db.display()))?;
            summary.session_db = true;
        }

        if path_exists_checked(&paths.manifest, "manifest")? {
            copy_file_atomically(&paths.manifest, &stage.join(MANIFEST_FILE))
                .map_err(|e| format!("Cannot copy manifest: {e}"))?;
            summary.manifest = true;
        }

        if has_uploads {
            let uploads_target = stage.join(UPLOADS_DIR);
            let mut count = 0u64;
            let staged_uploads = stage_tree(&paths.uploads, &uploads_target, &mut count)
                .map_err(|e| format!("Cannot copy uploads: {e}"))?;
            if let Err(e) = fs::rename(&staged_uploads, &uploads_target) {
                let _ = fs::remove_dir_all(&staged_uploads);
                return Err(format!("Cannot publish uploads: {e}"));
            }
            summary.uploaded_files = count;
        }

        sync_dir(&stage);
        Ok(summary)
    })();

    let summary = match build_res {
        Ok(s) => s,
        Err(e) => {
            let _ = fs::remove_dir_all(&stage);
            return Err(e);
        }
    };

    if target_existed {
        // `stage` lives inside `target`, so every rename stays on the same
        // mountpoint even when `target` itself is a mounted filesystem root.
        let mut published_entries: Vec<PathBuf> = Vec::new();
        let move_res = (|| -> io::Result<()> {
            for entry in fs::read_dir(&stage)? {
                let entry = entry?;
                let dst = target.join(entry.file_name());
                fs::rename(entry.path(), &dst)?;
                published_entries.push(dst);
            }
            Ok(())
        })();
        let _ = fs::remove_dir_all(&stage);
        if let Err(e) = move_res {
            for dst in published_entries {
                if dst.is_dir() {
                    let _ = fs::remove_dir_all(&dst);
                } else {
                    let _ = fs::remove_file(&dst);
                }
            }
            return Err(format!(
                "Cannot publish backup to {}: {e}",
                target.display()
            ));
        }
        sync_dir(target);
    } else {
        if let Err(e) = fs::rename(&stage, target) {
            let _ = fs::remove_dir_all(&stage);
            return Err(format!(
                "Cannot publish backup to {}: {e}",
                target.display()
            ));
        }
        sync_parent_dir(target);
    }

    Ok(summary)
}

struct StagedDb<'a> {
    label: &'a str,
    staged: PathBuf,
    target: &'a Path,
}

struct PublishedDb {
    target: PathBuf,
    prev_main: Option<PathBuf>,
    prev_sidecars: Vec<(PathBuf, PathBuf)>,
}

impl PublishedDb {
    fn rollback(self) {
        let _ = fs::remove_file(&self.target);
        if let Some(prev) = self.prev_main {
            let _ = fs::rename(&prev, &self.target);
        }
        for (orig, prev) in self.prev_sidecars {
            let _ = fs::rename(&prev, &orig);
        }
        sync_parent_dir(&self.target);
    }

    fn cleanup_prev(self) {
        if let Some(prev) = self.prev_main {
            let _ = fs::remove_file(prev);
        }
        for (_, prev) in self.prev_sidecars {
            let _ = fs::remove_file(prev);
        }
        sync_parent_dir(&self.target);
    }
}

struct PublishedFile {
    target: PathBuf,
    prev: Option<PathBuf>,
}

impl PublishedFile {
    fn rollback(self) {
        let _ = fs::remove_file(&self.target);
        if let Some(prev) = self.prev {
            let _ = fs::rename(&prev, &self.target);
        }
        sync_parent_dir(&self.target);
    }

    fn cleanup_prev(self) {
        if let Some(prev) = self.prev {
            let _ = fs::remove_file(prev);
        }
        sync_parent_dir(&self.target);
    }
}

struct PublishedTree {
    target: PathBuf,
    prev: Option<PathBuf>,
}

impl PublishedTree {
    fn cleanup_prev(self) {
        if let Some(prev) = self.prev {
            let _ = fs::remove_dir_all(prev);
        }
        sync_parent_dir(&self.target);
    }
}

fn validate_db_target(target: &Path, label: &str) -> Result<PathBuf, String> {
    match fs::symlink_metadata(target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "Refusing to overwrite symlink {label} destination: {}",
                    target.display()
                ));
            }
            if meta.is_dir() {
                return Err(format!(
                    "Configured {label} destination is a directory: {}",
                    target.display()
                ));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!(
                "Cannot inspect {label} destination {}: {e}",
                target.display()
            ));
        }
    }
    ensure_parent_dir(target)?;
    let file_name = target.file_name().ok_or_else(|| {
        format!(
            "Configured {label} destination has no filename: {}",
            target.display()
        )
    })?;
    let parent = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let canon_parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    Ok(canon_parent.join(file_name))
}

fn restore_from_dir(paths: &BackupPaths, source: &Path) -> Result<BackupSummary, String> {
    if !source.exists() {
        return Err(format!("Source directory not found: {}", source.display()));
    }

    let db_src = source.join(DB_FILE);
    let session_db_src = source.join(SESSION_DB_FILE);
    let manifest_src = source.join(MANIFEST_FILE);
    let uploads_src = source.join(UPLOADS_DIR);

    let has_db = path_exists_checked(&db_src, "backup database")?;
    let has_session_db_in_bundle = path_exists_checked(&session_db_src, "backup session database")?;
    let has_manifest = path_exists_checked(&manifest_src, "backup manifest")?;
    let has_uploads = match fs::symlink_metadata(&uploads_src) {
        Ok(_) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => {
            return Err(format!(
                "Cannot inspect backup uploads directory {}: {e}",
                uploads_src.display()
            ));
        }
    };

    // Validate database destinations up-front (rejecting symlinks, directories,
    // same-destination collisions including session-only restores targeting the
    // main DB, and SQLite -wal/-shm sidecar path collisions).
    let canon_db = if has_db {
        Some(validate_db_target(&paths.db, "database")?)
    } else {
        None
    };
    let canon_session_db = if has_session_db_in_bundle {
        Some(validate_db_target(&paths.session_db, "session database")?)
    } else {
        None
    };
    let resolved_db = canon_db
        .clone()
        .unwrap_or_else(|| canonicalize_best_effort(&paths.db));
    let resolved_session = canon_session_db
        .clone()
        .unwrap_or_else(|| canonicalize_best_effort(&paths.session_db));
    if (has_session_db_in_bundle && sqlite_paths_collide(&resolved_db, &resolved_session))
        || (has_db
            && (resolved_db == sidecar_path(&resolved_session, "-wal")
                || resolved_db == sidecar_path(&resolved_session, "-shm")))
    {
        return Err(format!(
            "Refusing to restore when database ({}) and session database ({}) resolve to the same or SQLite sidecar path",
            resolved_db.display(),
            resolved_session.display()
        ));
    }

    // Reject an uploads directory swap that would overlap with (and remove) any
    // restored database or manifest destination, or overwrite a symlink target.
    if has_uploads {
        match fs::symlink_metadata(&paths.uploads) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "Refusing to overwrite symlink uploads destination: {}",
                    paths.uploads.display()
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "Cannot inspect uploads destination {}: {e}",
                    paths.uploads.display()
                ));
            }
        }
        let canon_uploads = canonicalize_best_effort(&paths.uploads);
        let mut protected: Vec<(&str, PathBuf)> = Vec::new();
        if let Some(ref p) = canon_db {
            protected.push(("database", p.clone()));
        }
        if let Some(ref p) = canon_session_db {
            protected.push(("session database", p.clone()));
        }
        if has_manifest {
            protected.push(("manifest", canonicalize_best_effort(&paths.manifest)));
        }
        for (label, dest) in protected {
            if dest.starts_with(&canon_uploads) || canon_uploads.starts_with(&dest) {
                return Err(format!(
                    "Refusing to swap uploads directory {} because it overlaps with {label} destination {}",
                    paths.uploads.display(),
                    dest.display()
                ));
            }
        }
    }
    let has_session_db = canon_session_db.is_some();

    // Stage and validate EVERY component (DBs, manifest, and uploads) BEFORE
    // mutating any live file so a bad backup or symlink root never leaves a
    // partially-applied restore.
    let mut staged_dbs: Vec<StagedDb<'_>> = Vec::new();
    let mut staged_manifest: Option<PathBuf> = None;
    let mut staged_uploads: Option<PathBuf> = None;
    let mut restored_files = 0u64;

    let cleanup_staged =
        |dbs: &[StagedDb<'_>], manifest: &Option<PathBuf>, uploads: &Option<PathBuf>| {
            for s in dbs {
                let _ = fs::remove_file(&s.staged);
            }
            if let Some(m) = manifest {
                let _ = fs::remove_file(m);
            }
            if let Some(u) = uploads {
                let _ = fs::remove_dir_all(u);
            }
        };

    if has_db {
        let staged = stage_verified_sqlite_restore(&db_src, &paths.db)?;
        staged_dbs.push(StagedDb {
            label: "db",
            staged,
            target: &paths.db,
        });
    }

    if has_session_db {
        match stage_verified_sqlite_restore(&session_db_src, &paths.session_db) {
            Ok(staged) => staged_dbs.push(StagedDb {
                label: "session db",
                staged,
                target: &paths.session_db,
            }),
            Err(e) => {
                cleanup_staged(&staged_dbs, &staged_manifest, &staged_uploads);
                return Err(e);
            }
        }
    }

    for entry in &staged_dbs {
        if let Err(e) = preserve_target_access(&entry.staged, entry.target) {
            let err = format!("Cannot preserve {} access: {e}", entry.label);
            cleanup_staged(&staged_dbs, &staged_manifest, &staged_uploads);
            return Err(err);
        }
    }

    if has_manifest {
        match stage_file_copy(&manifest_src, &paths.manifest) {
            Ok(staged) => staged_manifest = Some(staged),
            Err(e) => {
                cleanup_staged(&staged_dbs, &staged_manifest, &staged_uploads);
                return Err(format!("Cannot stage manifest: {e}"));
            }
        }
    }

    if has_uploads {
        match stage_tree(&uploads_src, &paths.uploads, &mut restored_files) {
            Ok(staged) => {
                if let Err(e) = preserve_target_access(&staged, &paths.uploads) {
                    let _ = fs::remove_dir_all(&staged);
                    cleanup_staged(&staged_dbs, &staged_manifest, &staged_uploads);
                    return Err(format!("Cannot preserve uploads access: {e}"));
                }
                staged_uploads = Some(staged);
            }
            Err(e) => {
                cleanup_staged(&staged_dbs, &staged_manifest, &staged_uploads);
                return Err(format!("Cannot restore uploads: {e}"));
            }
        }
    }

    // Publish all components as one rollback-safe generation, keeping original
    // files aside until every component has published successfully.
    let mut published_dbs: Vec<PublishedDb> = Vec::with_capacity(staged_dbs.len());
    let mut remaining_dbs = staged_dbs.into_iter();
    while let Some(entry) = remaining_dbs.next() {
        match publish_staged_sqlite(&entry.staged, entry.target) {
            Ok(pub_db) => published_dbs.push(pub_db),
            Err(e) => {
                let _ = fs::remove_file(&entry.staged);
                for rest in remaining_dbs {
                    let _ = fs::remove_file(rest.staged);
                }
                if let Some(m) = staged_manifest {
                    let _ = fs::remove_file(m);
                }
                if let Some(u) = staged_uploads {
                    let _ = fs::remove_dir_all(u);
                }
                while let Some(prev) = published_dbs.pop() {
                    prev.rollback();
                }
                return Err(format!("Cannot restore {}: {e}", entry.label));
            }
        }
    }

    let published_manifest = if let Some(staged) = staged_manifest {
        match publish_staged_file(&staged, &paths.manifest) {
            Ok(pub_file) => Some(pub_file),
            Err(e) => {
                let _ = fs::remove_file(&staged);
                if let Some(u) = staged_uploads {
                    let _ = fs::remove_dir_all(u);
                }
                while let Some(prev) = published_dbs.pop() {
                    prev.rollback();
                }
                return Err(format!("Cannot restore manifest: {e}"));
            }
        }
    } else {
        None
    };

    let published_uploads = if let Some(staged) = staged_uploads {
        match publish_staged_tree(&staged, &paths.uploads) {
            Ok(pub_tree) => Some(pub_tree),
            Err(e) => {
                let _ = fs::remove_dir_all(&staged);
                if let Some(m) = published_manifest {
                    m.rollback();
                }
                while let Some(prev) = published_dbs.pop() {
                    prev.rollback();
                }
                return Err(format!("Cannot restore uploads: {e}"));
            }
        }
    } else {
        None
    };

    let manifest_restored = published_manifest.is_some();
    for pub_db in published_dbs {
        pub_db.cleanup_prev();
    }
    if let Some(pub_file) = published_manifest {
        pub_file.cleanup_prev();
    }
    if let Some(pub_tree) = published_uploads {
        pub_tree.cleanup_prev();
    }

    Ok(BackupSummary {
        db: has_db,
        session_db: has_session_db,
        manifest: manifest_restored,
        uploaded_files: restored_files,
    })
}

/// Produce a consistent, standalone SQLite snapshot of `src` at `dst` using
/// SQLite's transactional `VACUUM INTO` (safe against concurrent WAL writers),
/// verify `PRAGMA integrity_check`, fsync, and atomically rename into place.
fn snapshot_sqlite_db(src: &Path, dst: &Path) -> Result<(), String> {
    ensure_parent_dir(dst)?;
    let tmp = sibling_temp_path(dst, "tmp");
    // Exclusively pre-create the empty snapshot file with owner-only
    // permissions (0600 on Unix) and leave it in place for SQLite's
    // `VACUUM INTO` so session tokens and row data are never world-readable.
    create_private_empty_file(&tmp).map_err(|e| format!("create private snapshot file: {e}"))?;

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
    .map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("open source db: {e}")
    })?;
    let _ = conn.busy_timeout(Duration::from_secs(30));

    let tmp_str = tmp.to_str().ok_or_else(|| {
        let _ = fs::remove_file(&tmp);
        "backup destination path is not valid UTF-8".to_string()
    })?;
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

    let pub_db = publish_staged_sqlite(&tmp, dst).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename snapshot into place: {e}")
    })?;
    pub_db.cleanup_prev();
    Ok(())
}

/// Stage a verified, self-contained SQLite file next to `target_db` without
/// mutating the backup bundle in `bundle_db`. Handles legacy backup bundles
/// that shipped alongside `-wal`/`-shm` sidecars by recovering them inside a
/// temporary staging directory first.
fn stage_verified_sqlite_restore(bundle_db: &Path, target_db: &Path) -> Result<PathBuf, String> {
    ensure_parent_dir(target_db)?;
    let staged = sibling_temp_path(target_db, "restore-tmp");

    let bundle_wal = sidecar_path(bundle_db, "-wal");
    if bundle_wal.exists() {
        // Reject legacy bundles where BOTH the main database and the WAL
        // sidecar are zero bytes (SQLite treats an empty DB + empty WAL as an
        // empty database and reports `ok` from `PRAGMA integrity_check`).
        // Preserve valid legacy bundles where data lives purely in a non-empty WAL.
        let db_len = fs::metadata(bundle_db)
            .map_err(|e| format!("Cannot stat {}: {e}", bundle_db.display()))?
            .len();
        let wal_len = fs::metadata(&bundle_wal)
            .map_err(|e| format!("Cannot stat {}: {e}", bundle_wal.display()))?
            .len();
        if db_len == 0 && wal_len == 0 {
            return Err(format!(
                "Refusing to restore corrupt database {}: file is empty (0 bytes)",
                bundle_db.display()
            ));
        }
        create_private_empty_file(&staged)
            .map_err(|e| format!("create private staged file: {e}"))?;
        // Legacy bundle with WAL sidecar: copy into a temporary staging dir so
        // SQLite can checkpoint/recover the WAL without writing to the bundle.
        let stage_dir = sibling_temp_path(target_db, "restore-wal-stage");
        let _ = fs::remove_dir_all(&stage_dir);
        fs::create_dir_all(&stage_dir)
            .map_err(|e| format!("Cannot create WAL staging dir: {e}"))?;
        let stage_in = stage_dir.join(DB_FILE);
        let copy_res = (|| -> Result<(), String> {
            copy_bytes_writable(bundle_db, &stage_in).map_err(|e| format!("stage db: {e}"))?;
            for ext in ["-wal", "-shm"] {
                let s = sidecar_path(bundle_db, ext);
                if s.exists() {
                    copy_bytes_writable(&s, &sidecar_path(&stage_in, ext))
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
        if db_len == 0 {
            let schema_count: i64 = Connection::open_with_flags(
                &staged,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .and_then(|c| c.query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| r.get(0)))
            .map_err(|e| {
                let _ = fs::remove_file(&staged);
                format!("Cannot verify recovered WAL snapshot: {e}")
            })?;
            if schema_count == 0 {
                let _ = fs::remove_file(&staged);
                return Err(format!(
                    "Refusing to restore corrupt database {}: 0-byte file with unrecoverable WAL produced an empty database",
                    bundle_db.display()
                ));
            }
        }
        sync_file(&staged).map_err(|e| {
            let _ = fs::remove_file(&staged);
            format!("fsync staged restore: {e}")
        })?;
    } else {
        // Reject zero-byte standalone databases: SQLite treats a 0-byte file as
        // an empty DB and returns `ok` from `PRAGMA integrity_check`.
        let meta = fs::metadata(bundle_db)
            .map_err(|e| format!("Cannot stat {}: {e}", bundle_db.display()))?;
        if meta.len() == 0 {
            return Err(format!(
                "Refusing to restore corrupt database {}: file is empty (0 bytes)",
                bundle_db.display()
            ));
        }
        let mut src_file = fs::File::open(bundle_db)
            .map_err(|e| format!("Cannot open {}: {e}", bundle_db.display()))?;
        let mut dst_file = create_private_writable_file(&staged)
            .map_err(|e| format!("Cannot stage {}: {e}", bundle_db.display()))?;
        if let Err(e) = io::copy(&mut src_file, &mut dst_file).and_then(|_| dst_file.sync_all()) {
            drop(dst_file);
            let _ = fs::remove_file(&staged);
            return Err(format!("Cannot stage {}: {e}", bundle_db.display()));
        }
    }

    // Reject empty recovered snapshots as well: a zero-byte legacy DB paired
    // with an unrecoverable WAL can make SQLite produce an empty database that
    // still passes `PRAGMA integrity_check`.
    let staged_len = fs::metadata(&staged)
        .map_err(|e| {
            let _ = fs::remove_file(&staged);
            format!("Cannot stat staged restore {}: {e}", staged.display())
        })?
        .len();
    if staged_len == 0 {
        let _ = fs::remove_file(&staged);
        return Err(format!(
            "Refusing to restore corrupt database {}: recovered snapshot is empty (0 bytes)",
            bundle_db.display()
        ));
    }

    if let Err(e) = verify_sqlite_integrity(&staged) {
        let _ = fs::remove_file(&staged);
        return Err(format!(
            "Refusing to restore corrupt database {}: {e}",
            bundle_db.display()
        ));
    }

    Ok(staged)
}

/// Move any existing WAL/SHM sidecars and the original DB aside before
/// renaming `staged` into `target`. Fails and restores moved sidecars if any
/// sidecar cannot be moved (so SQLite can never replay a stale WAL over the
/// restored database).
fn publish_staged_sqlite(staged: &Path, target: &Path) -> Result<PublishedDb, String> {
    let mut prev_sidecars: Vec<(PathBuf, PathBuf)> = Vec::new();
    for ext in ["-wal", "-shm"] {
        let sidecar = sidecar_path(target, ext);
        let prev = sibling_temp_path(&sidecar, "restore-prev");
        match fs::rename(&sidecar, &prev) {
            Ok(()) => prev_sidecars.push((sidecar, prev)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                for (orig, moved) in prev_sidecars {
                    let _ = fs::rename(&moved, &orig);
                }
                return Err(format!(
                    "cannot move stale sidecar {}: {e}",
                    sidecar.display()
                ));
            }
        }
    }

    let prev_main = {
        let prev = sibling_temp_path(target, "restore-prev");
        match fs::rename(target, &prev) {
            Ok(()) => Some(prev),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => {
                for (orig, moved) in prev_sidecars {
                    let _ = fs::rename(&moved, &orig);
                }
                return Err(format!(
                    "cannot move existing database {}: {e}",
                    target.display()
                ));
            }
        }
    };

    if let Err(e) = fs::rename(staged, target) {
        if let Some(prev) = prev_main {
            let _ = fs::rename(&prev, target);
        }
        for (orig, moved) in prev_sidecars {
            let _ = fs::rename(&moved, &orig);
        }
        return Err(e.to_string());
    }

    Ok(PublishedDb {
        target: target.to_path_buf(),
        prev_main,
        prev_sidecars,
    })
}

/// Apply the existing destination's permissions (and on Unix, owner/group) to
/// `staged` before publishing it over `target`.
fn preserve_target_access(staged: &Path, target: &Path) -> Result<(), String> {
    let target_meta = match fs::metadata(target) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("stat {}: {e}", target.display())),
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let staged_meta = fs::metadata(staged)
            .map_err(|e| format!("stat staged file {}: {e}", staged.display()))?;
        let target_uid = target_meta.uid();
        let target_gid = target_meta.gid();
        if staged_meta.uid() != target_uid || staged_meta.gid() != target_gid {
            std::os::unix::fs::chown(staged, Some(target_uid), Some(target_gid)).map_err(|e| {
                format!(
                    "cannot preserve owner ({target_uid}:{target_gid}) of {}: {e}",
                    target.display()
                )
            })?;
        }
    }

    fs::set_permissions(staged, target_meta.permissions())
        .map_err(|e| format!("cannot preserve permissions of {}: {e}", target.display()))?;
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

/// Matches `pylon start`'s SQLite path resolution: a non-Postgres
/// `DATABASE_URL` without a URL scheme wins over `PYLON_DB_PATH`, falling back
/// to `pylon.db` when an existing legacy `pylon.db` is present without
/// `.pylon/dev.db`, and otherwise `.pylon/dev.db` (the default workspace path).
fn resolve_db_path() -> String {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let database_url = std::env::var("DATABASE_URL").ok();
    let pylon_db_path = std::env::var("PYLON_DB_PATH").ok();
    resolve_db_path_in(&cwd, database_url.as_deref(), pylon_db_path.as_deref())
}

fn resolve_db_path_in(
    cwd: &Path,
    database_url: Option<&str>,
    pylon_db_path: Option<&str>,
) -> String {
    if let Some(url) = database_url.map(str::trim).filter(|u| !u.is_empty()) {
        if !url.starts_with("postgres://")
            && !url.starts_with("postgresql://")
            && !url.contains("://")
        {
            return url.to_string();
        }
    }
    if let Some(path) = pylon_db_path.map(str::trim).filter(|p| !p.is_empty()) {
        return path.to_string();
    }
    if cwd.join("pylon.db").exists() && !cwd.join(".pylon/dev.db").exists() {
        return "pylon.db".to_string();
    }
    ".pylon/dev.db".to_string()
}

fn resolve_session_db_path(db_path: &str) -> String {
    let override_path = std::env::var("PYLON_SESSION_DB").ok();
    resolve_session_db_path_from(db_path, override_path.as_deref())
}

fn resolve_session_db_path_from(db_path: &str, override_path: Option<&str>) -> String {
    if let Some(path) = override_path.map(str::trim).filter(|p| !p.is_empty()) {
        return path.to_string();
    }
    format!("{db_path}.sessions.db")
}

fn resolve_manifest_path() -> String {
    std::env::var("PYLON_MANIFEST").unwrap_or_else(|_| "pylon.manifest.json".to_string())
}

fn resolve_uploads_dir() -> String {
    std::env::var("PYLON_FILES_DIR").unwrap_or_else(|_| "uploads".to_string())
}

fn path_exists_checked(path: &Path, label: &str) -> Result<bool, String> {
    path.try_exists()
        .map_err(|e| format!("Cannot inspect {label} {}: {e}", path.display()))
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

fn sqlite_paths_collide(a: &Path, b: &Path) -> bool {
    a == b
        || b == sidecar_path(a, "-wal")
        || b == sidecar_path(a, "-shm")
        || a == sidecar_path(b, "-wal")
        || a == sidecar_path(b, "-shm")
}

/// Resolve `path` to an absolute, symlink-resolved path even when the leaf or
/// intermediate subdirectories do not yet exist on disk.
fn canonicalize_best_effort(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    if let Ok(c) = fs::canonicalize(&normalized) {
        return c;
    }
    let mut existing = normalized.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while let Some(parent) = existing.parent() {
        if let Some(name) = existing.file_name() {
            tail.push(name.to_os_string());
        }
        existing = parent;
        if let Ok(mut canon) = fs::canonicalize(existing) {
            for part in tail.into_iter().rev() {
                canon.push(part);
            }
            return canon;
        }
    }
    normalized
}

fn inner_temp_path(dir: &Path, tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    dir.join(format!(".pylon-{tag}.{pid}.{nanos}"))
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

/// Open with read+write access so `FlushFileBuffers` succeeds on Windows
/// (where a read-only handle returns `ERROR_ACCESS_DENIED`).
fn sync_file(path: &Path) -> io::Result<()> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?
        .sync_all()
}

/// Best-effort directory fsync so newly renamed entries are durable on Unix.
#[cfg(unix)]
fn sync_dir(dir: &Path) {
    if let Ok(f) = fs::File::open(dir) {
        let _ = f.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) {}

fn sync_parent_dir(path: &Path) {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    sync_dir(parent);
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn create_private_writable_file(path: &Path) -> io::Result<fs::File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

fn create_private_empty_file(path: &Path) -> io::Result<()> {
    let _file = create_private_writable_file(path)?;
    Ok(())
}

fn copy_bytes_writable(src: &Path, dst: &Path) -> io::Result<()> {
    let mut src_file = fs::File::open(src)?;
    let mut dst_file = create_private_writable_file(dst)?;
    io::copy(&mut src_file, &mut dst_file)?;
    Ok(())
}

fn write_file_atomically(dst: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp = sibling_temp_path(dst, "tmp");
    let res = (|| -> io::Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, dst) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    sync_parent_dir(dst);
    Ok(())
}

fn stage_file_copy(src: &Path, dst: &Path) -> io::Result<PathBuf> {
    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp = sibling_temp_path(dst, "tmp");
    let res = (|| -> io::Result<()> {
        let mut src_file = fs::File::open(src)?;
        let src_perms = src_file.metadata()?.permissions();
        let mut tmp_file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        io::copy(&mut src_file, &mut tmp_file)?;
        tmp_file.sync_all()?;
        drop(tmp_file);
        // Apply inherited permissions AFTER syncing so read-only source files
        // never fail FlushFileBuffers on Windows.
        let _ = fs::set_permissions(&tmp, src_perms);
        Ok(())
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(tmp)
}

fn publish_staged_file(staged: &Path, dst: &Path) -> io::Result<PublishedFile> {
    let prev = {
        let p = sibling_temp_path(dst, "restore-prev");
        match fs::rename(dst, &p) {
            Ok(()) => Some(p),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        }
    };
    if let Err(e) = fs::rename(staged, dst) {
        if let Some(p) = prev {
            let _ = fs::rename(&p, dst);
        }
        return Err(e);
    }
    Ok(PublishedFile {
        target: dst.to_path_buf(),
        prev,
    })
}

fn copy_file_atomically(src: &Path, dst: &Path) -> io::Result<()> {
    let tmp = stage_file_copy(src, dst)?;
    if let Err(e) = fs::rename(&tmp, dst) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    sync_parent_dir(dst);
    Ok(())
}

/// Validate `src` (rejecting symlinks and non-directories) and copy it into a
/// sibling staging directory next to `dst` without touching `dst`.
fn stage_tree(src: &Path, dst: &Path, counter: &mut u64) -> io::Result<PathBuf> {
    let src_meta = fs::symlink_metadata(src)?;
    if src_meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing to follow symlink directory: {}", src.display()),
        ));
    }
    if !src_meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("expected directory: {}", src.display()),
        ));
    }
    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp = sibling_temp_path(dst, "tree-tmp");
    let _ = fs::remove_dir_all(&tmp);
    create_private_dir(&tmp)?;
    if let Err(e) = copy_tree(src, &tmp, counter) {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }
    Ok(tmp)
}

fn publish_staged_tree(staged: &Path, dst: &Path) -> io::Result<PublishedTree> {
    let prev = if dst.exists() {
        let old = sibling_temp_path(dst, "tree-old");
        let _ = fs::remove_dir_all(&old);
        fs::rename(dst, &old)?;
        Some(old)
    } else {
        None
    };
    if let Err(e) = fs::rename(staged, dst) {
        if let Some(ref old) = prev {
            let _ = fs::rename(old, dst);
        }
        return Err(e);
    }
    Ok(PublishedTree {
        target: dst.to_path_buf(),
        prev,
    })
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

    fn unique_tmp_dir(name: &str) -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix(&format!("pylon_backup_test_{name}_"))
            .tempdir()
            .unwrap()
    }

    #[test]
    fn resolve_db_path_matches_start_precedence() {
        let empty = unique_tmp_dir("resolve_empty");
        assert_eq!(
            resolve_db_path_in(
                empty.path(),
                Some("/srv/pylon/app.db"),
                Some("/other/pylon.db")
            ),
            "/srv/pylon/app.db"
        );
        assert_eq!(
            resolve_session_db_path_from("/srv/pylon/app.db", None),
            "/srv/pylon/app.db.sessions.db"
        );
        assert_eq!(
            resolve_session_db_path_from("/srv/pylon/app.db", Some("/custom/sessions.db")),
            "/custom/sessions.db"
        );
        assert_eq!(
            resolve_db_path_in(
                empty.path(),
                Some("postgres://user:pass@host/db"),
                Some("/data/app.db")
            ),
            "/data/app.db"
        );
        assert_eq!(
            resolve_db_path_in(empty.path(), None, None),
            ".pylon/dev.db"
        );

        // Legacy workspace with only `pylon.db` still resolves to `pylon.db`.
        let legacy = unique_tmp_dir("resolve_legacy");
        fs::write(legacy.path().join("pylon.db"), b"").unwrap();
        assert_eq!(resolve_db_path_in(legacy.path(), None, None), "pylon.db");
    }

    #[test]
    fn copy_tree_roundtrip() {
        let tmp = unique_tmp_dir("copy_tree");
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a.txt"), "hello").unwrap();
        fs::write(src.join("sub/b.txt"), "world").unwrap();

        let mut counter = 0u64;
        copy_tree(&src, &dst, &mut counter).unwrap();
        assert_eq!(counter, 2);
        assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "hello");
        assert_eq!(fs::read_to_string(dst.join("sub/b.txt")).unwrap(), "world");
    }

    #[test]
    fn backup_and_restore_live_wal_db_and_sessions_db_roundtrip() {
        let root = unique_tmp_dir("wal_roundtrip");
        let live_dir = root.path().join("live");
        let bundle_dir = root.path().join("bundle");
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

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let db_mode = fs::metadata(bundle_dir.join(DB_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let sess_mode = fs::metadata(bundle_dir.join(SESSION_DB_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(db_mode, 0o600);
            assert_eq!(sess_mode, 0o600);
        }

        // Reusing a non-empty backup target is rejected without mutating it.
        let reuse_err = backup_to_dir(&paths, &bundle_dir).unwrap_err();
        assert!(
            reuse_err.contains("not empty"),
            "unexpected err: {reuse_err}"
        );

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
    }

    #[test]
    fn restore_refuses_corrupt_and_zero_byte_backup_without_clobbering_live_db() {
        let root = unique_tmp_dir("corrupt_refusal");
        let live_dir = root.path().join("live");
        let bundle_dir = root.path().join("bundle");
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

        // 1. Corrupt backup DB + updated manifest.
        fs::write(bundle_dir.join(DB_FILE), b"not a valid sqlite database").unwrap();
        fs::write(bundle_dir.join(MANIFEST_FILE), "corrupt-bundle-manifest").unwrap();

        let err = restore_from_dir(&paths, &bundle_dir).unwrap_err();
        assert!(
            err.contains("Refusing to restore corrupt database"),
            "unexpected error: {err}"
        );

        // 2. Zero-byte truncated standalone DB must also be rejected.
        fs::write(bundle_dir.join(DB_FILE), b"").unwrap();
        let zero_err = restore_from_dir(&paths, &bundle_dir).unwrap_err();
        assert!(
            zero_err.contains("empty (0 bytes)"),
            "unexpected zero-byte error: {zero_err}"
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
    }

    #[cfg(unix)]
    #[test]
    fn restore_rejects_uploads_symlink_at_bundle_root() {
        let root = unique_tmp_dir("symlink_uploads");
        let live_dir = root.path().join("live");
        let bundle_dir = root.path().join("bundle");
        let outside = root.path().join("outside");
        fs::create_dir_all(&live_dir).unwrap();
        fs::create_dir_all(&bundle_dir).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "do-not-copy").unwrap();
        std::os::unix::fs::symlink(&outside, bundle_dir.join(UPLOADS_DIR)).unwrap();

        let paths = BackupPaths {
            db: live_dir.join("pylon.db"),
            session_db: live_dir.join("pylon.db.sessions.db"),
            manifest: live_dir.join("pylon.manifest.json"),
            uploads: live_dir.join("uploads"),
        };

        let err = restore_from_dir(&paths, &bundle_dir).unwrap_err();
        assert!(
            err.contains("symlink"),
            "expected symlink rejection, got: {err}"
        );
        assert!(!paths.uploads.exists());
    }

    #[test]
    fn restore_recovers_legacy_bundle_with_wal_sidecar_without_mutating_bundle() {
        let root = unique_tmp_dir("legacy_wal");
        let live_dir = root.path().join("live");
        let bundle_dir = root.path().join("bundle");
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
            fs::create_dir_all(root.path().join("legacy_bundle")).unwrap();
            for ext in ["", "-wal", "-shm"] {
                let s = sidecar_path(&legacy_db, ext);
                if s.exists() {
                    fs::copy(
                        &s,
                        sidecar_path(&root.path().join("legacy_bundle").join(DB_FILE), ext),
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

        let restored = restore_from_dir(&paths, &root.path().join("legacy_bundle")).unwrap();
        assert!(restored.db);

        let check = Connection::open(&paths.db).unwrap();
        let v: String = check
            .query_row("SELECT v FROM legacy", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, "wal-only-row");
    }

    #[test]
    fn failed_backup_leaves_target_absent_for_clean_retry() {
        let root = unique_tmp_dir("failed_backup_retry");
        let live_dir = root.path().join("live");
        let target_dir = root.path().join("out");
        fs::create_dir_all(&live_dir).unwrap();

        let paths = BackupPaths {
            db: live_dir.join("pylon.db"),
            session_db: live_dir.join("pylon.db.sessions.db"),
            manifest: live_dir.join("pylon.manifest.json"),
            uploads: live_dir.join("uploads"),
        };
        // Corrupt source DB causes backup to fail mid-run.
        fs::write(&paths.db, b"corrupt-source").unwrap();
        assert!(backup_to_dir(&paths, &target_dir).is_err());
        assert!(
            !target_dir.exists(),
            "failed backup must not publish partial files at target"
        );

        // Fix source DB and retry at the exact same target path.
        fs::remove_file(&paths.db).unwrap();
        {
            let conn = Connection::open(&paths.db).unwrap();
            conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY);")
                .unwrap();
        }
        let summary = backup_to_dir(&paths, &target_dir).unwrap();
        assert!(summary.db);
    }

    #[test]
    fn restore_rejects_zero_byte_legacy_wal_and_colliding_db_targets() {
        let root = unique_tmp_dir("zero_wal_and_collide");
        let live_dir = root.path().join("live");
        let bundle_dir = root.path().join("bundle");
        fs::create_dir_all(&live_dir).unwrap();
        fs::create_dir_all(&bundle_dir).unwrap();

        // 1. Both main DB and WAL sidecar are 0 bytes -> refused.
        fs::write(bundle_dir.join(DB_FILE), b"").unwrap();
        fs::write(sidecar_path(&bundle_dir.join(DB_FILE), "-wal"), b"").unwrap();
        let paths = BackupPaths {
            db: live_dir.join("pylon.db"),
            session_db: live_dir.join("pylon.db.sessions.db"),
            manifest: live_dir.join("pylon.manifest.json"),
            uploads: live_dir.join("uploads"),
        };
        let err = restore_from_dir(&paths, &bundle_dir).unwrap_err();
        assert!(err.contains("empty (0 bytes)"), "unexpected err: {err}");

        // 2. Two-file restore whose resolved db and session_db collide -> refused.
        let bundle2 = root.path().join("bundle2");
        fs::create_dir_all(&bundle2).unwrap();
        for name in [DB_FILE, SESSION_DB_FILE] {
            let conn = Connection::open(bundle2.join(name)).unwrap();
            conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY);")
                .unwrap();
        }
        let colliding = BackupPaths {
            db: live_dir.join("pylon.db"),
            session_db: live_dir.join(".").join("pylon.db"),
            manifest: live_dir.join("pylon.manifest.json"),
            uploads: live_dir.join("uploads"),
        };
        let collide_err = restore_from_dir(&colliding, &bundle2).unwrap_err();
        assert!(
            collide_err.contains("same or SQLite sidecar path"),
            "unexpected err: {collide_err}"
        );

        // 3. Session-only restore targeting main DB -> refused.
        let session_only_bundle = root.path().join("session_only");
        fs::create_dir_all(&session_only_bundle).unwrap();
        {
            let conn = Connection::open(session_only_bundle.join(SESSION_DB_FILE)).unwrap();
            conn.execute_batch("CREATE TABLE s (id INTEGER PRIMARY KEY);")
                .unwrap();
        }
        let session_only_err = restore_from_dir(&colliding, &session_only_bundle).unwrap_err();
        assert!(
            session_only_err.contains("same or SQLite sidecar path"),
            "unexpected err: {session_only_err}"
        );

        // 4. Session DB targeting main DB's -wal sidecar -> refused.
        let sidecar_colliding = BackupPaths {
            db: live_dir.join("pylon.db"),
            session_db: sidecar_path(&live_dir.join("pylon.db"), "-wal"),
            manifest: live_dir.join("pylon.manifest.json"),
            uploads: live_dir.join("uploads"),
        };
        let sidecar_err = restore_from_dir(&sidecar_colliding, &bundle2).unwrap_err();
        assert!(
            sidecar_err.contains("same or SQLite sidecar path"),
            "unexpected err: {sidecar_err}"
        );

        // 5. Zero-byte legacy DB paired with an unrecoverable garbage WAL -> refused.
        let bad_wal_bundle = root.path().join("bad_wal");
        fs::create_dir_all(&bad_wal_bundle).unwrap();
        fs::write(bad_wal_bundle.join(DB_FILE), b"").unwrap();
        fs::write(
            sidecar_path(&bad_wal_bundle.join(DB_FILE), "-wal"),
            b"not-a-valid-sqlite-wal-frame-at-all",
        )
        .unwrap();
        let bad_wal_err = restore_from_dir(&paths, &bad_wal_bundle).unwrap_err();
        assert!(
            bad_wal_err.contains("unrecoverable WAL")
                || bad_wal_err.contains("empty (0 bytes)")
                || bad_wal_err.contains("invalid"),
            "unexpected err: {bad_wal_err}"
        );

        // 6. Backup target inside uploads source -> refused before staging.
        fs::create_dir_all(&paths.uploads).unwrap();
        let nested_backup = paths.uploads.join("backups/nightly");
        let inside_err = backup_to_dir(&paths, &nested_backup).unwrap_err();
        assert!(
            inside_err.contains("inside uploads directory"),
            "unexpected err: {inside_err}"
        );

        // 7. Restore uploads swap overlapping a restored DB destination -> refused.
        let overlap_bundle = root.path().join("overlap_bundle");
        fs::create_dir_all(overlap_bundle.join(UPLOADS_DIR)).unwrap();
        fs::write(overlap_bundle.join(UPLOADS_DIR).join("a.txt"), "hi").unwrap();
        {
            let conn = Connection::open(overlap_bundle.join(DB_FILE)).unwrap();
            conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY);")
                .unwrap();
        }
        let overlapping_paths = BackupPaths {
            db: live_dir.join("uploads/state/app.db"),
            session_db: live_dir.join("sessions.db"),
            manifest: live_dir.join("pylon.manifest.json"),
            uploads: live_dir.join("uploads"),
        };
        let overlap_err = restore_from_dir(&overlapping_paths, &overlap_bundle).unwrap_err();
        assert!(
            overlap_err.contains("overlaps with database destination"),
            "unexpected err: {overlap_err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn restore_preserves_private_uploads_directory_mode() {
        use std::os::unix::fs::PermissionsExt;

        let root = unique_tmp_dir("uploads_mode");
        let live_dir = root.path().join("live");
        let bundle_dir = root.path().join("bundle");
        let live_uploads = live_dir.join("uploads");
        fs::create_dir_all(&live_uploads).unwrap();
        fs::set_permissions(&live_uploads, fs::Permissions::from_mode(0o700)).unwrap();

        fs::create_dir_all(bundle_dir.join(UPLOADS_DIR)).unwrap();
        fs::write(bundle_dir.join(UPLOADS_DIR).join("doc.txt"), "secret").unwrap();

        let paths = BackupPaths {
            db: live_dir.join("pylon.db"),
            session_db: live_dir.join("pylon.db.sessions.db"),
            manifest: live_dir.join("pylon.manifest.json"),
            uploads: live_uploads.clone(),
        };
        let summary = restore_from_dir(&paths, &bundle_dir).unwrap();
        assert_eq!(summary.uploaded_files, 1);
        let mode = fs::metadata(&live_uploads).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "live uploads root must preserve 0700 mode");
    }

    #[cfg(unix)]
    #[test]
    fn restore_rejects_symlink_db_destination_without_touching_target() {
        let root = unique_tmp_dir("symlink_db_dest");
        let live_dir = root.path().join("live");
        let bundle_dir = root.path().join("bundle");
        fs::create_dir_all(&live_dir).unwrap();
        fs::create_dir_all(&bundle_dir).unwrap();

        let real_db = root.path().join("real.db");
        {
            let conn = Connection::open(&real_db).unwrap();
            conn.execute_batch("CREATE TABLE keep (v TEXT); INSERT INTO keep VALUES ('orig');")
                .unwrap();
        }
        let symlink_db = live_dir.join("pylon.db");
        std::os::unix::fs::symlink(&real_db, &symlink_db).unwrap();

        {
            let conn = Connection::open(bundle_dir.join(DB_FILE)).unwrap();
            conn.execute_batch("CREATE TABLE keep (v TEXT); INSERT INTO keep VALUES ('new');")
                .unwrap();
        }

        let paths = BackupPaths {
            db: symlink_db.clone(),
            session_db: live_dir.join("pylon.db.sessions.db"),
            manifest: live_dir.join("pylon.manifest.json"),
            uploads: live_dir.join("uploads"),
        };
        let err = restore_from_dir(&paths, &bundle_dir).unwrap_err();
        assert!(err.contains("symlink"), "unexpected err: {err}");
        assert!(fs::symlink_metadata(&symlink_db)
            .unwrap()
            .file_type()
            .is_symlink());
    }
}
