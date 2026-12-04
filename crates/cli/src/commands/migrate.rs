use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use pylon_kernel::ExitCode;
use sha2::{Digest, Sha256};

use crate::output;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

const MIGRATIONS_DIR: &str = "migrations";

const MIGRATE_SUBCOMMANDS: [&str; 7] = ["create", "list", "status", "plan", "apply", "auto", "up"];

const MIGRATIONS_TABLE: &str = "_pylon_migrations";
const SQL_MIGRATIONS_TABLE: &str = "_pylon_sql_migrations";

/// Postgres transaction-scoped advisory lock key ("pylon" + 001) used to
/// serialize concurrent `pylon migrate apply` / `pylon migrate up` runs across
/// replicas.
const PG_MIGRATION_LOCK_KEY: i64 = 7_079_108_111_110_001;

const PG_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

// ---------------------------------------------------------------------------
// Target resolution (SQLite + Postgres)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum MigrationTarget {
    Sqlite(PathBuf),
    Postgres(String),
}

impl MigrationTarget {
    fn from_env() -> Result<Self, String> {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let database_url = std::env::var("DATABASE_URL").ok();
        let pylon_db_path = std::env::var("PYLON_DB_PATH").ok();
        resolve_migration_target(&cwd, database_url.as_deref(), pylon_db_path.as_deref())
    }

    fn dialect(&self) -> pylon_migrate::Dialect {
        match self {
            MigrationTarget::Sqlite(_) => pylon_migrate::Dialect::Sqlite,
            MigrationTarget::Postgres(_) => pylon_migrate::Dialect::Postgres,
        }
    }

    fn label(&self) -> String {
        match self {
            MigrationTarget::Sqlite(p) => format!("sqlite ({})", p.display()),
            MigrationTarget::Postgres(_) => "postgres (DATABASE_URL)".to_string(),
        }
    }
}

fn resolve_migration_target(
    cwd: &Path,
    database_url: Option<&str>,
    pylon_db_path: Option<&str>,
) -> Result<MigrationTarget, String> {
    if let Some(url) = database_url.map(str::trim).filter(|u| !u.is_empty()) {
        if url.starts_with("postgres://") || url.starts_with("postgresql://") {
            return Ok(MigrationTarget::Postgres(url.to_string()));
        }
        if url.contains("://") {
            return Err(format!(
                "Unsupported DATABASE_URL scheme for migrations: {url} (expected postgres://, postgresql://, or a SQLite file path)"
            ));
        }
        return Ok(MigrationTarget::Sqlite(PathBuf::from(url)));
    }
    if let Some(path) = pylon_db_path.map(str::trim).filter(|p| !p.is_empty()) {
        return Ok(MigrationTarget::Sqlite(PathBuf::from(path)));
    }
    if cwd.join("pylon.db").exists() && !cwd.join(".pylon/dev.db").exists() {
        return Ok(MigrationTarget::Sqlite(PathBuf::from("pylon.db")));
    }
    Ok(MigrationTarget::Sqlite(PathBuf::from(".pylon/dev.db")))
}

// ---------------------------------------------------------------------------
// Entry point — dispatches to subcommands
// ---------------------------------------------------------------------------

pub fn run(args: &[String], json_mode: bool) -> ExitCode {
    let positional: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(|s| s.as_str())
        .collect();

    let confirm_flag = args.iter().any(|a| a == "--yes" || a == "-y");
    let allow_destructive = args.iter().any(|a| a == "--allow-destructive");
    let hints = parse_rename_hints(args);

    match positional.get(1).copied() {
        Some("create") => run_create(&positional, json_mode),
        Some("list") => run_list(json_mode),
        Some("status") => run_status(json_mode),
        Some("plan") => run_plan(&hints, json_mode),
        Some("apply") => run_apply(&hints, confirm_flag, allow_destructive, json_mode),
        Some("auto") => run_apply(&hints, true, allow_destructive, json_mode),
        Some("up") => run_up(confirm_flag, json_mode),
        Some(sub) => {
            output::print_error(&format!("unknown migrate subcommand: \"{sub}\""));
            if let Some(suggestion) = suggest_subcommand(sub) {
                eprintln!("  Did you mean: {suggestion}?");
            }
            eprintln!();
            print_migrate_usage();
            ExitCode::Usage
        }
        None => {
            output::print_error("migrate requires a subcommand");
            eprintln!();
            print_migrate_usage();
            ExitCode::Usage
        }
    }
}

// ---------------------------------------------------------------------------
// migrate create <name>
// ---------------------------------------------------------------------------

fn run_create(positional: &[&str], json_mode: bool) -> ExitCode {
    let name = match positional.get(2) {
        Some(n) => *n,
        None => {
            output::print_error("migrate create requires a migration name");
            eprintln!("  Usage: pylon migrate create <name>");
            return ExitCode::Usage;
        }
    };

    // Validate: name should be alphanumeric + underscores only.
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        output::print_error(
            "migration name must contain only alphanumeric characters and underscores",
        );
        return ExitCode::Usage;
    }

    let migrations_dir = Path::new(MIGRATIONS_DIR);
    if let Err(e) = std::fs::create_dir_all(migrations_dir) {
        output::print_error(&format!("failed to create migrations directory: {e}"));
        return ExitCode::Error;
    }

    let next_num = next_migration_number(migrations_dir);
    let filename = format!("{:04}_{}.sql", next_num, name);
    let content = "-- UP\n\n-- DOWN\n";
    let filepath = migrations_dir.join(&filename);

    if let Err(e) = std::fs::write(&filepath, content) {
        output::print_error(&format!("failed to write migration file: {e}"));
        return ExitCode::Error;
    }

    if json_mode {
        output::print_json(&serde_json::json!({
            "created": filename,
            "path": filepath.display().to_string(),
            "number": next_num,
        }));
    } else {
        eprintln!("Created migration: {}", filepath.display());
    }

    ExitCode::Ok
}

// ---------------------------------------------------------------------------
// migrate list
// ---------------------------------------------------------------------------

fn run_list(json_mode: bool) -> ExitCode {
    let migrations_dir = Path::new(MIGRATIONS_DIR);

    let migrations = match read_migrations(migrations_dir) {
        Ok(m) => m,
        Err(msg) => {
            if json_mode {
                output::print_json(&serde_json::json!({ "migrations": [] }));
            } else {
                eprintln!("{msg}");
            }
            return ExitCode::Ok;
        }
    };

    let target = match MigrationTarget::from_env() {
        Ok(t) => t,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };
    let applied_map = match load_applied_sql_migrations(&target) {
        Ok(m) => m,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };

    if json_mode {
        let items: Vec<serde_json::Value> = migrations
            .iter()
            .map(|m| {
                let status = if applied_map.contains_key(&m.filename) {
                    "applied"
                } else {
                    "pending"
                };
                serde_json::json!({
                    "number": m.number,
                    "name": m.name,
                    "filename": m.filename,
                    "status": status,
                })
            })
            .collect();
        output::print_json(&serde_json::json!({
            "target": target.label(),
            "migrations": items,
        }));
    } else if migrations.is_empty() {
        eprintln!("No migrations found in {MIGRATIONS_DIR}/");
    } else {
        println!("{:<6} {:<12} {}", "NUM", "STATUS", "NAME");
        println!("{}", "-".repeat(40));
        for m in &migrations {
            let status = if applied_map.contains_key(&m.filename) {
                "applied"
            } else {
                "pending"
            };
            println!("{:04}   {:<12} {}", m.number, status, m.name);
        }
    }

    ExitCode::Ok
}

// ---------------------------------------------------------------------------
// migrate status
// ---------------------------------------------------------------------------

fn run_status(json_mode: bool) -> ExitCode {
    let migrations_dir = Path::new(MIGRATIONS_DIR);

    let migrations = match read_migrations(migrations_dir) {
        Ok(m) => m,
        Err(msg) => {
            if json_mode {
                output::print_json(&serde_json::json!({
                    "total": 0,
                    "applied": 0,
                    "pending": 0,
                }));
            } else {
                eprintln!("{msg}");
            }
            return ExitCode::Ok;
        }
    };

    let target = match MigrationTarget::from_env() {
        Ok(t) => t,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };
    let applied_map = match load_applied_sql_migrations(&target) {
        Ok(m) => m,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };

    let total = migrations.len();
    let applied = migrations
        .iter()
        .filter(|m| applied_map.contains_key(&m.filename))
        .count();
    let pending = total.saturating_sub(applied);

    if json_mode {
        output::print_json(&serde_json::json!({
            "target": target.label(),
            "total": total,
            "applied": applied,
            "pending": pending,
        }));
    } else {
        println!("Migration status ({}):", target.label());
        println!("  Total:   {total}");
        println!("  Applied: {applied}");
        println!("  Pending: {pending}");
    }

    ExitCode::Ok
}

// ---------------------------------------------------------------------------
// migrate up — apply pending SQL migration files transactionally
// ---------------------------------------------------------------------------

fn run_up(skip_confirm: bool, json_mode: bool) -> ExitCode {
    let migrations_dir = Path::new(MIGRATIONS_DIR);
    let migrations = match read_migrations(migrations_dir) {
        Ok(m) => m,
        Err(msg) => {
            if json_mode {
                output::print_json(&serde_json::json!({"applied": 0, "up_to_date": true}));
            } else {
                eprintln!("{msg}");
            }
            return ExitCode::Ok;
        }
    };

    let target = match MigrationTarget::from_env() {
        Ok(t) => t,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };

    let applied_map = match load_applied_sql_migrations(&target) {
        Ok(m) => m,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };

    // Load all files up front and verify checksums of already-applied files
    // before mutating the database.
    let mut pending_files: Vec<(MigrationInfo, String, String)> = Vec::new();
    for info in migrations {
        let path = migrations_dir.join(&info.filename);
        let raw = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                output::print_error(&format!("Cannot read {}: {e}", path.display()));
                return ExitCode::Error;
            }
        };
        let up_sql = extract_up_sql(&raw);
        let checksum = sql_checksum(&up_sql);
        if let Some(recorded) = applied_map.get(&info.filename) {
            if recorded != &checksum {
                output::print_error(&format!(
                    "Checksum mismatch for already-applied migration {} (expected {recorded}, found {checksum})",
                    info.filename
                ));
                return ExitCode::Error;
            }
            continue;
        }
        pending_files.push((info, up_sql, checksum));
    }

    if pending_files.is_empty() {
        if json_mode {
            output::print_json(&serde_json::json!({
                "target": target.label(),
                "applied": 0,
                "up_to_date": true,
            }));
        } else {
            eprintln!("All SQL migrations are already applied.");
        }
        return ExitCode::Ok;
    }

    if !skip_confirm {
        eprintln!(
            "About to apply {} SQL migration file(s) to {}:",
            pending_files.len(),
            target.label()
        );
        for (info, _, _) in &pending_files {
            eprintln!("  {}", info.filename);
        }
        eprintln!();
        if !prompt_confirm() {
            eprintln!("Aborted.");
            return ExitCode::Ok;
        }
    }

    let applied_names = match apply_sql_migrations(&target, &pending_files) {
        Ok(names) => names,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };

    if json_mode {
        output::print_json(&serde_json::json!({
            "target": target.label(),
            "applied": applied_names.len(),
            "migrations": applied_names,
        }));
    } else {
        eprintln!(
            "Applied {} SQL migration file(s) to {}.",
            applied_names.len(),
            target.label()
        );
    }

    ExitCode::Ok
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct MigrationInfo {
    number: u32,
    name: String,
    filename: String,
}

/// Next sequential migration number (`max_existing + 1`), so deleting an older
/// file never causes a filename collision with the highest existing number.
fn next_migration_number(dir: &Path) -> u32 {
    read_migrations(dir)
        .map(|list| list.iter().map(|m| m.number).max().unwrap_or(0) + 1)
        .unwrap_or(1)
}

/// Count existing `.sql` migration files in the given directory.
#[cfg(test)]
fn count_migrations(dir: &Path) -> u32 {
    read_migration_files(dir)
        .map(|files| files.len() as u32)
        .unwrap_or(0)
}

/// Read and sort migration `.sql` filenames from the directory.
fn read_migration_files(dir: &Path) -> Result<Vec<String>, String> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("Cannot read {}: {e}", dir.display()))?;

    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if name.ends_with(".sql") {
                Some(name)
            } else {
                None
            }
        })
        .collect();

    names.sort();
    Ok(names)
}

/// Parse migration filenames into structured info sorted by migration number.
fn read_migrations(dir: &Path) -> Result<Vec<MigrationInfo>, String> {
    if !dir.exists() {
        return Err(format!(
            "No migrations directory found ({MIGRATIONS_DIR}/)."
        ));
    }

    let files = read_migration_files(dir)?;
    let mut migrations = Vec::new();
    let mut seen_numbers = HashSet::new();

    for filename in files {
        if let Some(info) = parse_migration_filename(&filename) {
            if !seen_numbers.insert(info.number) {
                return Err(format!(
                    "Duplicate migration number {:04} ({filename})",
                    info.number
                ));
            }
            migrations.push(info);
        }
    }

    migrations.sort_by_key(|m| (m.number, m.filename.clone()));
    Ok(migrations)
}

/// Parse a filename like `0001_add_users.sql` into a `MigrationInfo`.
fn parse_migration_filename(filename: &str) -> Option<MigrationInfo> {
    let stem = filename.strip_suffix(".sql")?;
    let underscore_pos = stem.find('_')?;
    let number: u32 = stem[..underscore_pos].parse().ok()?;
    let name = stem[underscore_pos + 1..].to_string();

    Some(MigrationInfo {
        number,
        name,
        filename: filename.to_string(),
    })
}

/// Extract the `-- UP` section from a migration `.sql` file. Stops at a line
/// starting with `-- DOWN` (case-insensitive). If no `-- UP` marker is present,
/// returns everything before `-- DOWN` (or the whole file).
fn extract_up_sql(raw: &str) -> String {
    let mut in_up = false;
    let mut saw_up_marker = false;
    let mut up_lines: Vec<&str> = Vec::new();
    let mut fallback_lines: Vec<&str> = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        let upper = trimmed.to_ascii_uppercase();
        if upper == "-- UP" || upper.starts_with("-- UP ") {
            in_up = true;
            saw_up_marker = true;
            continue;
        }
        if upper == "-- DOWN" || upper.starts_with("-- DOWN ") {
            if saw_up_marker {
                break;
            }
            return fallback_lines.join("\n").trim().to_string();
        }
        if in_up {
            up_lines.push(line);
        } else {
            fallback_lines.push(line);
        }
    }

    if saw_up_marker {
        up_lines.join("\n").trim().to_string()
    } else {
        fallback_lines.join("\n").trim().to_string()
    }
}

fn sql_checksum(sql: &str) -> String {
    let digest = Sha256::digest(sql.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn prompt_confirm() -> bool {
    eprint!("Continue? [y/N] ");
    use std::io::{self, BufRead, Write};
    let _ = io::stderr().flush();
    let stdin = io::stdin();
    let mut line = String::new();
    let _ = stdin.lock().read_line(&mut line);
    let answer = line.trim().to_lowercase();
    answer == "y" || answer == "yes"
}

fn print_migrate_usage() {
    eprintln!("Usage: pylon migrate <subcommand>");
    eprintln!();
    eprintln!("Subcommands:");
    eprintln!("  create <name>           Create a new SQL migration file");
    eprintln!("  list                    List all SQL migrations and their status");
    eprintln!("  status                  Show current SQL migration state");
    eprintln!("  up [--yes]              Apply pending SQL migration files transactionally");
    eprintln!("  plan                    Show diff between manifest and DB schema");
    eprintln!("  apply [--yes]           Apply pending manifest schema changes transactionally");
    eprintln!("  auto                    Apply without prompting (alias for apply --yes)");
    eprintln!();
    eprintln!("Flags:");
    eprintln!("  --allow-destructive     Allow DROP TABLE and DROP COLUMN");
    eprintln!("  --yes, -y               Skip confirmation prompts");
    eprintln!("  --rename-table OLD:NEW  Treat a missing OLD entity as a rename to NEW");
    eprintln!("  --rename-column TBL.OLD:NEW  Treat a missing column as a rename");
}

// ---------------------------------------------------------------------------
// --rename-table and --rename-column flag parsing
// ---------------------------------------------------------------------------

fn parse_rename_hints(args: &[String]) -> pylon_migrate::RenameHints {
    let mut hints = pylon_migrate::RenameHints::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--rename-table" => {
                if let Some(spec) = args.get(i + 1) {
                    if let Some((from, to)) = spec.split_once(':') {
                        hints = hints.rename_table(from, to);
                    }
                    i += 2;
                    continue;
                }
            }
            "--rename-column" => {
                if let Some(spec) = args.get(i + 1) {
                    if let Some((tbl_field, to)) = spec.split_once(':') {
                        if let Some((tbl, from)) = tbl_field.split_once('.') {
                            hints = hints.rename_column(tbl, from, to);
                        }
                    }
                    i += 2;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
    hints
}

// ---------------------------------------------------------------------------
// migrate plan — diff current manifest against DB
// ---------------------------------------------------------------------------

fn run_plan(hints: &pylon_migrate::RenameHints, json_mode: bool) -> ExitCode {
    let target = match MigrationTarget::from_env() {
        Ok(t) => t,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };

    let (old, new) = match load_manifests(&target) {
        Ok(x) => x,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };

    let plan = pylon_migrate::diff_full(&old, &new, hints, target.dialect());

    if json_mode {
        output::print_json(&serde_json::to_value(&plan).unwrap_or(serde_json::json!({})));
    } else if plan.is_empty() {
        eprintln!("No schema changes ({}).", target.label());
    } else {
        eprintln!(
            "Migration plan for {} ({} steps):",
            target.label(),
            plan.steps.len()
        );
        for step in &plan.steps {
            let marker = if step.is_destructive() {
                " [DESTRUCTIVE]"
            } else {
                ""
            };
            eprintln!("  {}{marker}", step.sql());
        }
        if plan.has_destructive {
            eprintln!();
            eprintln!(
                "Note: plan includes destructive operations. Use --allow-destructive with apply."
            );
        }
    }

    ExitCode::Ok
}

// ---------------------------------------------------------------------------
// migrate apply — execute the plan transactionally on SQLite or Postgres
// ---------------------------------------------------------------------------

fn run_apply(
    hints: &pylon_migrate::RenameHints,
    skip_confirm: bool,
    allow_destructive: bool,
    json_mode: bool,
) -> ExitCode {
    let target = match MigrationTarget::from_env() {
        Ok(t) => t,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };

    let (old, new) = match load_manifests(&target) {
        Ok(x) => x,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };

    let plan = pylon_migrate::diff_full(&old, &new, hints, target.dialect());

    if plan.is_empty() {
        if json_mode {
            output::print_json(&serde_json::json!({
                "target": target.label(),
                "applied": 0,
                "up_to_date": true,
            }));
        } else {
            eprintln!("Already up to date ({}).", target.label());
        }
        return ExitCode::Ok;
    }

    if plan.has_destructive && !allow_destructive {
        output::print_error(
            "Plan contains destructive operations. Re-run with --allow-destructive to proceed.",
        );
        for step in &plan.steps {
            if step.is_destructive() {
                eprintln!("  [DESTRUCTIVE] {}", step.sql());
            }
        }
        return ExitCode::Error;
    }

    if !skip_confirm {
        eprintln!(
            "About to apply {} migration step(s) to {}:",
            plan.steps.len(),
            target.label()
        );
        for step in &plan.steps {
            eprintln!("  {}", step.sql());
        }
        eprintln!();
        if !prompt_confirm() {
            eprintln!("Aborted.");
            return ExitCode::Ok;
        }
    }

    let applied = match apply_plan(&target, &plan, &new) {
        Ok(steps) => steps,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };

    if json_mode {
        output::print_json(&serde_json::json!({
            "target": target.label(),
            "applied": applied.len(),
            "steps": applied,
        }));
    } else {
        eprintln!(
            "Applied {} migration step(s) to {}.",
            applied.len(),
            target.label()
        );
    }

    ExitCode::Ok
}

// ---------------------------------------------------------------------------
// Transactional DB execution (SQLite + Postgres)
// ---------------------------------------------------------------------------

fn open_sqlite_for_write(path: &Path) -> Result<rusqlite::Connection, String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Cannot create directory {}: {e}", parent.display()))?;
        }
    }
    let conn = rusqlite::Connection::open(path)
        .map_err(|e| format!("Failed to open database {}: {e}", path.display()))?;
    let _ = conn.busy_timeout(Duration::from_secs(30));
    Ok(conn)
}

fn connect_pg(url: &str) -> Result<std::sync::Arc<pylon_storage::pg_datastore::PgPool>, String> {
    pylon_storage::pg_datastore::PgPool::connect(url, 1, PG_CONNECT_TIMEOUT)
        .map_err(|e| format!("Failed to connect to Postgres: {}", e.message))
}

fn apply_plan(
    target: &MigrationTarget,
    plan: &pylon_migrate::MigrationPlan,
    new_manifest: &pylon_kernel::AppManifest,
) -> Result<Vec<String>, String> {
    match target {
        MigrationTarget::Sqlite(path) => {
            let mut conn = open_sqlite_for_write(path)?;
            apply_plan_sqlite(&mut conn, plan, new_manifest)
        }
        MigrationTarget::Postgres(url) => {
            let pool = connect_pg(url)?;
            apply_plan_pg(&pool, plan, new_manifest)
        }
    }
}

fn apply_plan_sqlite(
    conn: &mut rusqlite::Connection,
    plan: &pylon_migrate::MigrationPlan,
    new_manifest: &pylon_kernel::AppManifest,
) -> Result<Vec<String>, String> {
    ensure_migrations_table_sqlite(conn)?;
    let manifest_json = serde_json::to_string(new_manifest)
        .map_err(|e| format!("Failed to serialize manifest snapshot: {e}"))?;

    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| format!("Failed to begin SQLite migration transaction: {e}"))?;

    let mut applied: Vec<String> = Vec::with_capacity(plan.steps.len());
    for step in &plan.steps {
        tx.execute(step.sql(), []).map_err(|e| {
            format!(
                "Step failed (transaction rolled back): {}\nSQL: {}",
                e,
                step.sql()
            )
        })?;
        applied.push(step.sql().to_string());
    }

    tx.execute(
        &format!("INSERT INTO {MIGRATIONS_TABLE} (applied_at, manifest) VALUES (?1, ?2)"),
        rusqlite::params![chrono_now_iso(), manifest_json],
    )
    .map_err(|e| format!("Failed to record migration snapshot (transaction rolled back): {e}"))?;

    tx.commit()
        .map_err(|e| format!("Failed to commit SQLite migration transaction: {e}"))?;

    Ok(applied)
}

fn apply_plan_pg(
    pool: &pylon_storage::pg_datastore::PgPool,
    plan: &pylon_migrate::MigrationPlan,
    new_manifest: &pylon_kernel::AppManifest,
) -> Result<Vec<String>, String> {
    let manifest_json = serde_json::to_string(new_manifest)
        .map_err(|e| format!("Failed to serialize manifest snapshot: {e}"))?;
    let applied_at = chrono_now_iso();

    pool.with_client_once(|client| {
        let mut tx = client.transaction()?;
        tx.query_one(
            "SELECT pg_advisory_xact_lock($1)",
            &[&PG_MIGRATION_LOCK_KEY],
        )?;
        tx.batch_execute(&format!(
            "CREATE TABLE IF NOT EXISTS {MIGRATIONS_TABLE} (
                id BIGSERIAL PRIMARY KEY,
                applied_at TEXT NOT NULL,
                manifest TEXT NOT NULL
            )"
        ))?;

        let mut applied: Vec<String> = Vec::with_capacity(plan.steps.len());
        for step in &plan.steps {
            tx.batch_execute(step.sql())?;
            applied.push(step.sql().to_string());
        }

        tx.execute(
            &format!("INSERT INTO {MIGRATIONS_TABLE} (applied_at, manifest) VALUES ($1, $2)"),
            &[&applied_at, &manifest_json],
        )?;

        tx.commit()?;
        Ok(applied)
    })
    .map_err(|e| format!("Postgres migration failed (transaction rolled back): {e}"))
}

fn load_applied_sql_migrations(
    target: &MigrationTarget,
) -> Result<HashMap<String, String>, String> {
    match target {
        MigrationTarget::Sqlite(path) => {
            if !path.exists() {
                return Ok(HashMap::new());
            }
            let conn = rusqlite::Connection::open(path)
                .map_err(|e| format!("Failed to open database {}: {e}", path.display()))?;
            load_applied_sql_migrations_sqlite(&conn)
        }
        MigrationTarget::Postgres(url) => {
            let pool = connect_pg(url)?;
            load_applied_sql_migrations_pg(&pool)
        }
    }
}

fn load_applied_sql_migrations_sqlite(
    conn: &rusqlite::Connection,
) -> Result<HashMap<String, String>, String> {
    if !sqlite_table_exists(conn, SQL_MIGRATIONS_TABLE)? {
        return Ok(HashMap::new());
    }
    let mut stmt = conn
        .prepare(&format!(
            "SELECT filename, checksum FROM {SQL_MIGRATIONS_TABLE}"
        ))
        .map_err(|e| format!("Failed to read {SQL_MIGRATIONS_TABLE}: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|e| format!("Failed to query {SQL_MIGRATIONS_TABLE}: {e}"))?;
    let mut map = HashMap::new();
    for row in rows {
        let (filename, checksum) =
            row.map_err(|e| format!("Failed to decode {SQL_MIGRATIONS_TABLE} row: {e}"))?;
        map.insert(filename, checksum);
    }
    Ok(map)
}

fn load_applied_sql_migrations_pg(
    pool: &pylon_storage::pg_datastore::PgPool,
) -> Result<HashMap<String, String>, String> {
    pool.with_client(|client| {
        let exists: Option<String> = client
            .query_one("SELECT to_regclass($1)::text", &[&SQL_MIGRATIONS_TABLE])?
            .get(0);
        if exists.is_none() {
            return Ok(HashMap::new());
        }
        let rows = client.query(
            &format!("SELECT filename, checksum FROM {SQL_MIGRATIONS_TABLE}"),
            &[],
        )?;
        let mut map = HashMap::with_capacity(rows.len());
        for row in rows {
            map.insert(row.get::<_, String>(0), row.get::<_, String>(1));
        }
        Ok(map)
    })
}

fn apply_sql_migrations(
    target: &MigrationTarget,
    pending: &[(MigrationInfo, String, String)],
) -> Result<Vec<String>, String> {
    match target {
        MigrationTarget::Sqlite(path) => {
            let mut conn = open_sqlite_for_write(path)?;
            apply_sql_migrations_sqlite(&mut conn, pending)
        }
        MigrationTarget::Postgres(url) => {
            let pool = connect_pg(url)?;
            apply_sql_migrations_pg(&pool, pending)
        }
    }
}

fn apply_sql_migrations_sqlite(
    conn: &mut rusqlite::Connection,
    pending: &[(MigrationInfo, String, String)],
) -> Result<Vec<String>, String> {
    ensure_sql_migrations_table_sqlite(conn)?;
    let mut applied = Vec::with_capacity(pending.len());
    for (info, up_sql, checksum) in pending {
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| format!("Failed to begin transaction for {}: {e}", info.filename))?;
        if !up_sql.is_empty() {
            tx.execute_batch(up_sql).map_err(|e| {
                format!(
                    "SQL migration {} failed (transaction rolled back): {e}",
                    info.filename
                )
            })?;
        }
        tx.execute(
            &format!(
                "INSERT INTO {SQL_MIGRATIONS_TABLE} (filename, checksum, applied_at) VALUES (?1, ?2, ?3)"
            ),
            rusqlite::params![info.filename, checksum, chrono_now_iso()],
        )
        .map_err(|e| {
            format!(
                "Failed to record SQL migration {} (transaction rolled back): {e}",
                info.filename
            )
        })?;
        tx.commit()
            .map_err(|e| format!("Failed to commit SQL migration {}: {e}", info.filename))?;
        applied.push(info.filename.clone());
    }
    Ok(applied)
}

fn apply_sql_migrations_pg(
    pool: &pylon_storage::pg_datastore::PgPool,
    pending: &[(MigrationInfo, String, String)],
) -> Result<Vec<String>, String> {
    let mut applied = Vec::with_capacity(pending.len());
    for (info, up_sql, checksum) in pending {
        let filename = info.filename.clone();
        let applied_at = chrono_now_iso();
        pool.with_client_once(|client| {
            let mut tx = client.transaction()?;
            tx.query_one(
                "SELECT pg_advisory_xact_lock($1)",
                &[&PG_MIGRATION_LOCK_KEY],
            )?;
            tx.batch_execute(&format!(
                "CREATE TABLE IF NOT EXISTS {SQL_MIGRATIONS_TABLE} (
                    filename TEXT PRIMARY KEY,
                    checksum TEXT NOT NULL,
                    applied_at TEXT NOT NULL
                )"
            ))?;
            if !up_sql.is_empty() {
                tx.batch_execute(up_sql)?;
            }
            tx.execute(
                &format!(
                    "INSERT INTO {SQL_MIGRATIONS_TABLE} (filename, checksum, applied_at) VALUES ($1, $2, $3)"
                ),
                &[&filename, checksum, &applied_at],
            )?;
            tx.commit()?;
            Ok(())
        })
        .map_err(|e| {
            format!(
                "Postgres SQL migration {} failed (transaction rolled back): {e}",
                info.filename
            )
        })?;
        applied.push(info.filename.clone());
    }
    Ok(applied)
}

// ---------------------------------------------------------------------------
// Manifest loading and DB state
// ---------------------------------------------------------------------------

fn load_manifests(
    target: &MigrationTarget,
) -> Result<(pylon_kernel::AppManifest, pylon_kernel::AppManifest), String> {
    // Current (on-disk) manifest.
    let manifest_path =
        std::env::var("PYLON_MANIFEST").unwrap_or_else(|_| "pylon.manifest.json".into());
    let current = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("Cannot read manifest {manifest_path}: {e}"))?;
    let mut new: pylon_kernel::AppManifest =
        serde_json::from_str(&current).map_err(|e| format!("Invalid manifest JSON: {e}"))?;
    // Same normalization as `parse_manifest`, so the plan includes the
    // relation indexes the runtime creates on boot.
    new.ensure_relation_indexes();

    // Previously-applied manifest (from DB). Empty if fresh DB.
    let old = match target {
        MigrationTarget::Sqlite(path) => {
            if path.exists() {
                let conn = rusqlite::Connection::open(path)
                    .map_err(|e| format!("Failed to open database {}: {e}", path.display()))?;
                load_applied_manifest_sqlite(&conn)?
            } else {
                empty_manifest()
            }
        }
        MigrationTarget::Postgres(url) => {
            let pool = connect_pg(url)?;
            load_applied_manifest_pg(&pool)?
        }
    };

    Ok((old, new))
}

fn sqlite_table_exists(conn: &rusqlite::Connection, table: &str) -> Result<bool, String> {
    let exists: Option<String> = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?1",
            rusqlite::params![table],
            |row| row.get(0),
        )
        .ok();
    Ok(exists.is_some())
}

fn load_applied_manifest_sqlite(
    conn: &rusqlite::Connection,
) -> Result<pylon_kernel::AppManifest, String> {
    if !sqlite_table_exists(conn, MIGRATIONS_TABLE)? {
        return Ok(empty_manifest());
    }

    // `ORDER BY rowid DESC` works on both legacy `(applied_at, manifest)`
    // tables and newer `(id INTEGER PRIMARY KEY AUTOINCREMENT, ...)` tables,
    // and stays strictly monotonic even when two migrations run in the same
    // second.
    let query = format!("SELECT manifest FROM {MIGRATIONS_TABLE} ORDER BY rowid DESC LIMIT 1");
    let manifest_json: Option<String> = match conn.query_row(&query, [], |row| row.get(0)) {
        Ok(json) => Some(json),
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(e) => return Err(format!("Failed to read {MIGRATIONS_TABLE}: {e}")),
    };

    match manifest_json {
        Some(json) => {
            serde_json::from_str(&json).map_err(|e| format!("Corrupted migration state: {e}"))
        }
        None => Ok(empty_manifest()),
    }
}

fn load_applied_manifest_pg(
    pool: &pylon_storage::pg_datastore::PgPool,
) -> Result<pylon_kernel::AppManifest, String> {
    let manifest_json: Option<String> = pool.with_client(|client| {
        let exists: Option<String> = client
            .query_one("SELECT to_regclass($1)::text", &[&MIGRATIONS_TABLE])?
            .get(0);
        if exists.is_none() {
            return Ok(None);
        }
        let has_id: bool = client
            .query_one(
                "SELECT EXISTS (
                    SELECT 1 FROM information_schema.columns
                    WHERE table_name = $1 AND column_name = 'id'
                )",
                &[&MIGRATIONS_TABLE],
            )?
            .get(0);
        let order_col = if has_id { "id" } else { "applied_at" };
        let row = client.query_opt(
            &format!("SELECT manifest FROM {MIGRATIONS_TABLE} ORDER BY {order_col} DESC LIMIT 1"),
            &[],
        )?;
        Ok(row.map(|r| r.get::<_, String>(0)))
    })?;

    match manifest_json {
        Some(json) => {
            serde_json::from_str(&json).map_err(|e| format!("Corrupted migration state: {e}"))
        }
        None => Ok(empty_manifest()),
    }
}

fn ensure_migrations_table_sqlite(conn: &rusqlite::Connection) -> Result<(), String> {
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS {MIGRATIONS_TABLE} (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            applied_at TEXT NOT NULL,
            manifest TEXT NOT NULL
        )"
    ))
    .map_err(|e| format!("Failed to create migrations table: {e}"))
}

fn ensure_sql_migrations_table_sqlite(conn: &rusqlite::Connection) -> Result<(), String> {
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS {SQL_MIGRATIONS_TABLE} (
            filename TEXT PRIMARY KEY,
            checksum TEXT NOT NULL,
            applied_at TEXT NOT NULL
        )"
    ))
    .map_err(|e| format!("Failed to create SQL migrations table: {e}"))
}

fn empty_manifest() -> pylon_kernel::AppManifest {
    pylon_kernel::AppManifest {
        manifest_version: pylon_kernel::MANIFEST_VERSION,
        name: "".into(),
        version: "".into(),
        entities: vec![],
        routes: vec![],
        queries: vec![],
        actions: vec![],
        policies: vec![],
        auth: Default::default(),
        llm: Default::default(),
        connections: vec![],
        crons: vec![],
        fonts: vec![],
        required_env: vec![],
        build: Default::default(),
        shards: Vec::new(),
        services: Vec::new(),
        offline: None,
    }
}

fn chrono_now_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("{secs}")
}

/// Simple Levenshtein-based suggestion for migrate subcommands.
fn suggest_subcommand(input: &str) -> Option<&'static str> {
    let mut best: Option<(&str, usize)> = None;
    for &cmd in &MIGRATE_SUBCOMMANDS {
        let dist = levenshtein(input, cmd);
        if dist <= 3 {
            if best.map_or(true, |(_, d)| dist < d) {
                best = Some((cmd, dist));
            }
        }
    }
    best.map(|(cmd, _)| cmd)
}

fn levenshtein(a: &str, b: &str) -> usize {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        curr[0] = i;
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_kernel::{ManifestEntity, ManifestField};

    fn field(name: &str, field_type: &str) -> ManifestField {
        ManifestField {
            name: name.into(),
            field_type: field_type.into(),
            optional: false,
            unique: false,
            crdt: None,
            server_only: false,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
        }
    }

    fn manifest_with(entities: Vec<ManifestEntity>) -> pylon_kernel::AppManifest {
        let mut m = empty_manifest();
        m.entities = entities;
        m
    }

    #[test]
    fn resolve_migration_target_handles_postgres_sqlite_and_defaults() {
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            resolve_migration_target(empty.path(), Some("postgres://u:p@h/db"), Some("a.db"))
                .unwrap(),
            MigrationTarget::Postgres("postgres://u:p@h/db".into())
        );
        assert_eq!(
            resolve_migration_target(empty.path(), Some("postgresql://u:p@h/db"), None).unwrap(),
            MigrationTarget::Postgres("postgresql://u:p@h/db".into())
        );
        assert_eq!(
            resolve_migration_target(empty.path(), Some("/srv/app.db"), Some("/other.db")).unwrap(),
            MigrationTarget::Sqlite(PathBuf::from("/srv/app.db"))
        );
        assert_eq!(
            resolve_migration_target(empty.path(), None, Some("/data/app.db")).unwrap(),
            MigrationTarget::Sqlite(PathBuf::from("/data/app.db"))
        );
        assert_eq!(
            resolve_migration_target(empty.path(), None, None).unwrap(),
            MigrationTarget::Sqlite(PathBuf::from(".pylon/dev.db"))
        );
        assert!(resolve_migration_target(empty.path(), Some("mysql://u:p@h/db"), None).is_err());

        let legacy = tempfile::tempdir().unwrap();
        std::fs::write(legacy.path().join("pylon.db"), b"").unwrap();
        assert_eq!(
            resolve_migration_target(legacy.path(), None, None).unwrap(),
            MigrationTarget::Sqlite(PathBuf::from("pylon.db"))
        );
    }

    #[test]
    fn apply_plan_sqlite_rolls_back_all_steps_on_failure() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        let bad_plan = pylon_migrate::MigrationPlan {
            steps: vec![
                pylon_migrate::MigrationStep::CreateTable {
                    entity: "GoodTable".into(),
                    sql: "CREATE TABLE \"GoodTable\" (\"id\" TEXT PRIMARY KEY)".into(),
                },
                pylon_migrate::MigrationStep::AddColumn {
                    entity: "MissingTable".into(),
                    field: "x".into(),
                    sql: "ALTER TABLE \"DoesNotExist\" ADD COLUMN \"x\" TEXT".into(),
                },
            ],
            has_destructive: false,
        };
        let m = manifest_with(vec![ManifestEntity {
            name: "GoodTable".into(),
            fields: vec![field("name", "string")],
            ..Default::default()
        }]);

        let err = apply_plan_sqlite(&mut conn, &bad_plan, &m).unwrap_err();
        assert!(
            err.contains("rolled back"),
            "expected rollback error, got: {err}"
        );
        assert!(
            !sqlite_table_exists(&conn, "GoodTable").unwrap(),
            "first DDL step must be rolled back when a later step fails"
        );
        assert!(
            load_applied_manifest_sqlite(&conn)
                .unwrap()
                .entities
                .is_empty(),
            "_pylon_migrations must not record a failed migration"
        );
    }

    #[test]
    fn apply_plan_sqlite_same_second_ordering_and_legacy_table_compat() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        // Simulate a legacy _pylon_migrations table without an `id` column.
        conn.execute_batch(
            "CREATE TABLE _pylon_migrations (applied_at TEXT NOT NULL, manifest TEXT NOT NULL)",
        )
        .unwrap();

        let v1 = manifest_with(vec![ManifestEntity {
            name: "Item".into(),
            fields: vec![field("title", "string")],
            ..Default::default()
        }]);
        let plan1 = pylon_migrate::diff(&empty_manifest(), &v1);
        apply_plan_sqlite(&mut conn, &plan1, &v1).unwrap();

        let v2 = manifest_with(vec![ManifestEntity {
            name: "Item".into(),
            fields: vec![field("title", "string"), field("done", "bool")],
            ..Default::default()
        }]);
        let plan2 = pylon_migrate::diff(&v1, &v2);
        apply_plan_sqlite(&mut conn, &plan2, &v2).unwrap();

        let latest = load_applied_manifest_sqlite(&conn).unwrap();
        assert_eq!(latest.entities.len(), 1);
        assert_eq!(latest.entities[0].fields.len(), 2);
        assert_eq!(latest.entities[0].fields[1].name, "done");
    }

    #[test]
    fn sql_migrations_apply_track_and_rollback_transactionally() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        let up1 = extract_up_sql(
            "-- UP\nCREATE TABLE notes (id TEXT PRIMARY KEY);\n-- DOWN\nDROP TABLE notes;\n",
        );
        let pending = vec![(
            MigrationInfo {
                number: 1,
                name: "create_notes".into(),
                filename: "0001_create_notes.sql".into(),
            },
            up1.clone(),
            sql_checksum(&up1),
        )];

        let applied = apply_sql_migrations_sqlite(&mut conn, &pending).unwrap();
        assert_eq!(applied, vec!["0001_create_notes.sql"]);

        let recorded = load_applied_sql_migrations_sqlite(&conn).unwrap();
        assert_eq!(
            recorded.get("0001_create_notes.sql").map(String::as_str),
            Some(sql_checksum(&up1).as_str())
        );

        // A failing multi-statement migration must roll back cleanly.
        let bad_up = "CREATE TABLE temp_ok (id TEXT); THIS IS INVALID SQL;";
        let bad = vec![(
            MigrationInfo {
                number: 2,
                name: "broken".into(),
                filename: "0002_broken.sql".into(),
            },
            bad_up.to_string(),
            sql_checksum(bad_up),
        )];
        assert!(apply_sql_migrations_sqlite(&mut conn, &bad).is_err());
        assert!(!sqlite_table_exists(&conn, "temp_ok").unwrap());
        let recorded_after = load_applied_sql_migrations_sqlite(&conn).unwrap();
        assert!(!recorded_after.contains_key("0002_broken.sql"));
    }

    #[test]
    fn parse_valid_migration_filename() {
        let info = parse_migration_filename("0001_add_users.sql").unwrap();
        assert_eq!(info.number, 1);
        assert_eq!(info.name, "add_users");
        assert_eq!(info.filename, "0001_add_users.sql");
    }

    #[test]
    fn parse_migration_filename_high_number() {
        let info = parse_migration_filename("0042_create_orders.sql").unwrap();
        assert_eq!(info.number, 42);
        assert_eq!(info.name, "create_orders");
    }

    #[test]
    fn parse_migration_filename_no_extension() {
        assert!(parse_migration_filename("0001_test").is_none());
    }

    #[test]
    fn parse_migration_filename_no_underscore() {
        assert!(parse_migration_filename("0001.sql").is_none());
    }

    #[test]
    fn parse_migration_filename_bad_number() {
        assert!(parse_migration_filename("abcd_test.sql").is_none());
    }

    #[test]
    fn count_migrations_empty_dir() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(count_migrations(dir.path()), 0);
        assert_eq!(next_migration_number(dir.path()), 1);
    }

    #[test]
    fn count_migrations_with_files_and_next_number() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("0001_first.sql"), "-- UP\n-- DOWN\n").unwrap();
        std::fs::write(dir.path().join("0004_fourth.sql"), "-- UP\n-- DOWN\n").unwrap();
        std::fs::write(dir.path().join("readme.txt"), "ignore me").unwrap();
        assert_eq!(count_migrations(dir.path()), 2);
        // Uses max(number) + 1 so non-contiguous numbers never collide.
        assert_eq!(next_migration_number(dir.path()), 5);
    }

    #[test]
    fn suggest_subcommand_close_typo() {
        assert_eq!(suggest_subcommand("creat"), Some("create"));
        assert_eq!(suggest_subcommand("lst"), Some("list"));
        assert_eq!(suggest_subcommand("staus"), Some("status"));
    }

    #[test]
    fn suggest_subcommand_too_far() {
        assert_eq!(suggest_subcommand("zzzzzzz"), None);
    }

    #[test]
    fn create_migration_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("0001_init.sql"), "-- UP\n-- DOWN\n").unwrap();

        let next = next_migration_number(dir.path());
        assert_eq!(next, 2);

        let filename = format!("{:04}_add_posts.sql", next);
        let content = "-- UP\n\n-- DOWN\n";
        std::fs::write(dir.path().join(&filename), content).unwrap();

        let written = std::fs::read_to_string(dir.path().join(&filename)).unwrap();
        assert_eq!(written, content);
        assert_eq!(filename, "0002_add_posts.sql");
    }
}
