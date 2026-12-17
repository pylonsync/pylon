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

const MIGRATE_SUBCOMMANDS: [&str; 8] = [
    "create",
    "list",
    "status",
    "plan",
    "apply",
    "auto",
    "up",
    "change-log",
];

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
            let scheme = url.split("://").next().unwrap_or("unknown");
            return Err(format!(
                "Unsupported DATABASE_URL scheme \"{scheme}://\" for migrations (expected postgres://, postgresql://, or a SQLite file path)"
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
        Some("change-log") => run_change_log(confirm_flag, json_mode),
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
    let next_num = match next_migration_number(migrations_dir) {
        Ok(n) => n,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };
    if let Err(e) = std::fs::create_dir_all(migrations_dir) {
        output::print_error(&format!("failed to create migrations directory: {e}"));
        return ExitCode::Error;
    }

    let filename = format!("{:04}_{}.sql", next_num, name);
    let content = "-- UP\n\n-- DOWN\n";
    let filepath = migrations_dir.join(&filename);

    use std::io::Write;
    let write_res = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&filepath)
        .and_then(|mut f| f.write_all(content.as_bytes()));
    if let Err(e) = write_res {
        output::print_error(&format!(
            "failed to create migration file {}: {e}",
            filepath.display()
        ));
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
        Ok(Some(m)) => m,
        Ok(None) => {
            if json_mode {
                output::print_json(&serde_json::json!({ "migrations": [] }));
            } else {
                eprintln!("No migrations directory found ({MIGRATIONS_DIR}/).");
            }
            return ExitCode::Ok;
        }
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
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
        Ok(Some(m)) => m,
        Ok(None) => {
            if json_mode {
                output::print_json(&serde_json::json!({
                    "total": 0,
                    "applied": 0,
                    "pending": 0,
                }));
            } else {
                eprintln!("No migrations directory found ({MIGRATIONS_DIR}/).");
            }
            return ExitCode::Ok;
        }
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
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
        Ok(Some(m)) => m,
        Ok(None) => {
            if json_mode {
                output::print_json(&serde_json::json!({"applied": 0, "up_to_date": true}));
            } else {
                eprintln!("No migrations directory found ({MIGRATIONS_DIR}/).");
            }
            return ExitCode::Ok;
        }
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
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

    // Load all files up front, verify checksums of already-applied files, and
    // reject files containing top-level transaction-control statements before
    // mutating the database.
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
        let checksum = sql_checksum(&raw);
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
        if let Some(kw) = contains_top_level_tx_control(&up_sql) {
            output::print_error(&format!(
                "Migration {} contains top-level transaction control statement ({kw}); remove it because `pylon migrate up` manages the transaction boundary",
                info.filename
            ));
            return ExitCode::Error;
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

/// Next sequential migration number (`max_existing + 1`), propagating
/// discovery errors (such as duplicate numbers) and rejecting `u32::MAX`
/// overflow so `migrate create` can never collide with an existing file.
fn next_migration_number(dir: &Path) -> Result<u32, String> {
    let list = match read_migrations(dir)? {
        Some(m) => m,
        None => return Ok(1),
    };
    let max_num = list.iter().map(|m| m.number).max().unwrap_or(0);
    max_num
        .checked_add(1)
        .ok_or_else(|| "Migration numbering exhausted (reached u32::MAX)".to_string())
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
/// Returns `Ok(None)` only when the directory does not exist; any unreadable
/// directory or duplicate migration number returns `Err`.
fn read_migrations(dir: &Path) -> Result<Option<Vec<MigrationInfo>>, String> {
    match std::fs::metadata(dir) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Cannot inspect {}: {e}", dir.display())),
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
    Ok(Some(migrations))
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum SqlLexState {
    Normal,
    SingleQuote,
    DoubleQuote,
    BlockComment(usize),
    DollarQuote(String),
}

/// Match a PostgreSQL dollar-quote delimiter starting at `s[0] == '$'`:
/// `$$` or `$tag$` where `tag` contains ASCII alphanumeric / `_`.
fn match_dollar_tag(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    if bytes.first().copied() != Some(b'$') {
        return None;
    }
    let mut i = 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'$' {
            return Some(&s[..=i]);
        }
        if !(b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        i += 1;
    }
    None
}

/// Advance `state` across a single line (without trailing newline) so section
/// marker detection ignores `-- UP` / `-- DOWN` appearing inside SQL strings,
/// block comments, or PostgreSQL dollar-quoted literals.
fn advance_sql_line_state(line: &str, state: &mut SqlLexState) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match state {
            SqlLexState::Normal => {
                if bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'-') {
                    return;
                }
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    *state = SqlLexState::BlockComment(1);
                    i += 2;
                    continue;
                }
                if bytes[i] == b'\'' {
                    *state = SqlLexState::SingleQuote;
                    i += 1;
                    continue;
                }
                if bytes[i] == b'"' {
                    *state = SqlLexState::DoubleQuote;
                    i += 1;
                    continue;
                }
                if bytes[i] == b'$' {
                    if let Some(tag) = match_dollar_tag(&line[i..]) {
                        let len = tag.len();
                        *state = SqlLexState::DollarQuote(tag.to_string());
                        i += len;
                        continue;
                    }
                }
                i += 1;
            }
            SqlLexState::SingleQuote => {
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                        continue;
                    }
                    *state = SqlLexState::Normal;
                }
                i += 1;
            }
            SqlLexState::DoubleQuote => {
                if bytes[i] == b'"' {
                    if bytes.get(i + 1) == Some(&b'"') {
                        i += 2;
                        continue;
                    }
                    *state = SqlLexState::Normal;
                }
                i += 1;
            }
            SqlLexState::BlockComment(depth) => {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    *depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    *depth -= 1;
                    if *depth == 0 {
                        *state = SqlLexState::Normal;
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            SqlLexState::DollarQuote(tag) => {
                if line[i..].starts_with(tag.as_str()) {
                    let len = tag.len();
                    *state = SqlLexState::Normal;
                    i += len;
                } else {
                    i += 1;
                }
            }
        }
    }
}

/// Extract the `-- UP` section from a migration `.sql` file. Recognizes
/// `-- UP` / `-- DOWN` markers only at top-level (outside SQL string literals,
/// block comments, and dollar-quoted strings). If no `-- UP` marker is present,
/// returns everything before a top-level `-- DOWN` (or the whole file).
fn extract_up_sql(raw: &str) -> String {
    let mut in_up = false;
    let mut saw_up_marker = false;
    let mut up_lines: Vec<&str> = Vec::new();
    let mut fallback_lines: Vec<&str> = Vec::new();
    let mut lex_state = SqlLexState::Normal;

    for line in raw.lines() {
        if lex_state == SqlLexState::Normal {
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
        }
        advance_sql_line_state(line, &mut lex_state);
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

/// Detect top-level transaction-control statements (`BEGIN`, `COMMIT`,
/// `ROLLBACK`, `END`, `START TRANSACTION`) outside comments and string/dollar
/// literals so a migration file cannot escape the runner's outer transaction.
fn contains_top_level_tx_control(sql: &str) -> Option<&'static str> {
    let bytes = sql.as_bytes();
    let mut state = SqlLexState::Normal;
    let mut i = 0;
    let mut first_word: Option<String> = None;
    let mut second_word: Option<String> = None;

    let check_stmt = |w1: &Option<String>, w2: &Option<String>| -> Option<&'static str> {
        let first = w1.as_deref()?;
        match first {
            "BEGIN" => Some("BEGIN"),
            "COMMIT" => Some("COMMIT"),
            "END" => Some("END"),
            "ROLLBACK" => {
                if w2.as_deref() == Some("TO") {
                    None
                } else {
                    Some("ROLLBACK")
                }
            }
            "START" if w2.as_deref() == Some("TRANSACTION") => Some("START TRANSACTION"),
            _ => None,
        }
    };

    while i < bytes.len() {
        match &mut state {
            SqlLexState::Normal => {
                if bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'-') {
                    while i < bytes.len() && bytes[i] != b'\n' {
                        i += 1;
                    }
                    continue;
                }
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    state = SqlLexState::BlockComment(1);
                    i += 2;
                    continue;
                }
                if bytes[i] == b'\'' {
                    state = SqlLexState::SingleQuote;
                    i += 1;
                    continue;
                }
                if bytes[i] == b'"' {
                    state = SqlLexState::DoubleQuote;
                    i += 1;
                    continue;
                }
                if bytes[i] == b'$' {
                    if let Some(tag) = match_dollar_tag(&sql[i..]) {
                        let len = tag.len();
                        state = SqlLexState::DollarQuote(tag.to_string());
                        i += len;
                        continue;
                    }
                }
                if bytes[i] == b';' {
                    if let Some(kw) = check_stmt(&first_word, &second_word) {
                        return Some(kw);
                    }
                    first_word = None;
                    second_word = None;
                    i += 1;
                    continue;
                }
                if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
                    let start = i;
                    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_')
                    {
                        i += 1;
                    }
                    let word = sql[start..i].to_ascii_uppercase();
                    if first_word.is_none() {
                        first_word = Some(word);
                    } else if second_word.is_none() {
                        second_word = Some(word);
                    }
                    continue;
                }
                i += 1;
            }
            SqlLexState::SingleQuote => {
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                        continue;
                    }
                    state = SqlLexState::Normal;
                }
                i += 1;
            }
            SqlLexState::DoubleQuote => {
                if bytes[i] == b'"' {
                    if bytes.get(i + 1) == Some(&b'"') {
                        i += 2;
                        continue;
                    }
                    state = SqlLexState::Normal;
                }
                i += 1;
            }
            SqlLexState::BlockComment(depth) => {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    *depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    *depth -= 1;
                    if *depth == 0 {
                        state = SqlLexState::Normal;
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            SqlLexState::DollarQuote(tag) => {
                if sql[i..].starts_with(tag.as_str()) {
                    let len = tag.len();
                    state = SqlLexState::Normal;
                    i += len;
                } else {
                    i += 1;
                }
            }
        }
    }

    check_stmt(&first_word, &second_word)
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
    eprintln!(
        "  change-log [--yes]      Move a Postgres database to this version's change numbering"
    );
    eprintln!();
    eprintln!("Flags:");
    eprintln!("  --allow-destructive     Allow DROP TABLE and DROP COLUMN");
    eprintln!("  --yes, -y               Skip confirmation prompts");
    eprintln!("  --rename-table OLD:NEW  Treat a missing OLD entity as a rename to NEW");
    eprintln!("  --rename-column TBL.OLD:NEW  Treat a missing column as a rename");
}

// ---------------------------------------------------------------------------
// migrate change-log
// ---------------------------------------------------------------------------

/// How long `migrate change-log` watches the old sequence for a server
/// that still numbers changes with it.
const LEGACY_WRITER_WATCH: Duration = Duration::from_secs(5);

/// Give a Postgres database that older Pylon versions numbered with the
/// `pylon_change_seq` sequence its change-log head. Servers of this
/// version refuse to start on such a database until this runs, because a
/// server of an older version still running would hand out the same
/// numbers. SQLite databases need no step: one server opens the file.
fn run_change_log(skip_confirm: bool, json_mode: bool) -> ExitCode {
    let target = match MigrationTarget::from_env() {
        Ok(t) => t,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };
    let MigrationTarget::Postgres(url) = &target else {
        if json_mode {
            output::print_json(&serde_json::json!({
                "target": target.label(),
                "changed": false,
            }));
        } else {
            eprintln!("SQLite databases move to the new change numbering when the server starts.");
        }
        return ExitCode::Ok;
    };
    if !skip_confirm {
        eprintln!(
            "About to move {} to the change numbering of this Pylon version.",
            target.label()
        );
        eprintln!("Stop every server that uses this database first.");
        eprintln!(
            "A server of an older version that writes after this step loses its change events."
        );
        eprintln!();
        if !prompt_confirm() {
            eprintln!("Aborted.");
            return ExitCode::Ok;
        }
    }
    let pool = match connect_pg(url) {
        Ok(p) => p,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };
    let mut outcome: Result<(pylon_storage::change_log::Head, bool), String> = Err(String::new());
    if let Err(e) = pool.with_client_once(|c| {
        outcome = cut_over_change_log(c);
        Ok(())
    }) {
        output::print_error(&e);
        return ExitCode::Error;
    }
    match outcome {
        Ok((head, changed)) => {
            if json_mode {
                output::print_json(&serde_json::json!({
                    "target": target.label(),
                    "changed": changed,
                    "head": head.seq,
                }));
            } else if changed {
                eprintln!(
                    "Done. Change numbers continue after {}. Start the servers of this version.",
                    head.seq
                );
            } else {
                eprintln!("This database already uses the change numbering of this version.");
            }
            ExitCode::Ok
        }
        Err(e) => {
            output::print_error(&e);
            ExitCode::Error
        }
    }
}

/// The head row, when the database has one. Postgres resolves a relation
/// when it plans a statement, so the table is read only after it is known
/// to exist.
fn current_head(
    c: &mut postgres::Client,
) -> Result<Option<pylon_storage::change_log::Head>, String> {
    let pg = |e: postgres::Error| format!("PG statement failed: {e}");
    let has_table: bool = c
        .query_one("SELECT to_regclass('pylon_change_head') IS NOT NULL", &[])
        .map_err(pg)?
        .get(0);
    if !has_table {
        return Ok(None);
    }
    Ok(c.query_opt(
        "SELECT seq, gap_floor FROM pylon_change_head WHERE id = 1",
        &[],
    )
    .map_err(pg)?
    .map(|row| pylon_storage::change_log::Head {
        seq: row.get::<_, i64>(0) as u64,
        gap_floor: row.get::<_, i64>(1) as u64,
    }))
}

/// The old sequence's `(last_value, is_called)`; `None` when it does not
/// exist.
fn legacy_counter(c: &mut postgres::Client) -> Result<Option<(i64, bool)>, String> {
    let pg = |e: postgres::Error| format!("PG statement failed: {e}");
    let has_sequence: bool = c
        .query_one("SELECT to_regclass('pylon_change_seq') IS NOT NULL", &[])
        .map_err(pg)?
        .get(0);
    if !has_sequence {
        return Ok(None);
    }
    c.query_one("SELECT last_value, is_called FROM pylon_change_seq", &[])
        .map(|row| Some((row.get(0), row.get(1))))
        .map_err(pg)
}

/// Returns the head and whether this run created it.
fn cut_over_change_log(
    c: &mut postgres::Client,
) -> Result<(pylon_storage::change_log::Head, bool), String> {
    if let Some(head) = current_head(c)? {
        return Ok((head, false));
    }
    let before = legacy_counter(c)?;
    if before.is_some() {
        std::thread::sleep(LEGACY_WRITER_WATCH);
        if legacy_counter(c)? != before {
            return Err(
                "a server still numbers changes with pylon_change_seq. Stop it, then run this again"
                    .into(),
            );
        }
    }
    let head = pylon_storage::change_log::pg_bootstrap(c, pylon_storage::change_log::PgLegacy::Cut)
        .map_err(|e| e.message)?;
    Ok((head, true))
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
        if let Some(kw) = contains_top_level_tx_control(up_sql) {
            return Err(format!(
                "SQL migration {} contains top-level transaction control statement ({kw}); remove it because the runner manages the transaction",
                info.filename
            ));
        }
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| format!("Failed to begin transaction for {}: {e}", info.filename))?;
        let existing: Option<String> = match tx.query_row(
            &format!("SELECT checksum FROM {SQL_MIGRATIONS_TABLE} WHERE filename = ?1"),
            rusqlite::params![info.filename],
            |row| row.get(0),
        ) {
            Ok(c) => Some(c),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => {
                return Err(format!(
                    "Failed to check applied state for {}: {e}",
                    info.filename
                ));
            }
        };
        if let Some(recorded) = existing {
            if &recorded != checksum {
                return Err(format!(
                    "Checksum mismatch for already-applied migration {} (expected {recorded}, found {checksum})",
                    info.filename
                ));
            }
            continue;
        }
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
        if let Some(kw) = contains_top_level_tx_control(up_sql) {
            return Err(format!(
                "SQL migration {} contains top-level transaction control statement ({kw}); remove it because the runner manages the transaction",
                info.filename
            ));
        }
        let filename = info.filename.clone();
        let applied_at = chrono_now_iso();
        let outcome = pool.with_client_once(|client| {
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
                if let Some(row) = tx.query_opt(
                    &format!("SELECT checksum FROM {SQL_MIGRATIONS_TABLE} WHERE filename = $1"),
                    &[&filename],
                )? {
                    let recorded: String = row.get(0);
                    if &recorded != checksum {
                        return Ok(Err(format!(
                            "Checksum mismatch for already-applied migration {} (expected {recorded}, found {checksum})",
                            filename
                        )));
                    }
                    return Ok(Ok(false));
                }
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
                Ok(Ok(true))
            });
        match outcome {
            Ok(Ok(true)) => applied.push(info.filename.clone()),
            Ok(Ok(false)) => {}
            Ok(Err(drift)) => return Err(drift),
            Err(e) => {
                return Err(format!(
                    "Postgres SQL migration {} failed (transaction rolled back): {e}",
                    info.filename
                ));
            }
        }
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
    match conn.query_row(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?1",
        rusqlite::params![table],
        |row| row.get::<_, String>(0),
    ) {
        Ok(_) => Ok(true),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
        Err(e) => Err(format!("Failed to inspect SQLite schema for {table}: {e}")),
    }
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
                    SELECT 1 FROM pg_attribute
                    WHERE attrelid = to_regclass($1)
                      AND attname = 'id'
                      AND NOT attisdropped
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
            unsearchable: false,
            nullable: false,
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
        let bad_err =
            resolve_migration_target(empty.path(), Some("mysql://secret_user:pw@h/db"), None)
                .unwrap_err();
        assert!(bad_err.contains("mysql://"), "{bad_err}");
        assert!(
            !bad_err.contains("secret_user") && !bad_err.contains("pw"),
            "unsupported URL error must redact credentials: {bad_err}"
        );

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

        // Re-running the same pending slice under the write lock skips
        // already-applied migrations idempotently when the checksum matches.
        let skipped = apply_sql_migrations_sqlite(&mut conn, &pending).unwrap();
        assert!(skipped.is_empty());

        // Re-running with a different checksum under the write lock fails closed.
        let tampered = vec![(
            MigrationInfo {
                number: 1,
                name: "create_notes".into(),
                filename: "0001_create_notes.sql".into(),
            },
            up1.clone(),
            sql_checksum("different"),
        )];
        let drift_err = apply_sql_migrations_sqlite(&mut conn, &tampered).unwrap_err();
        assert!(drift_err.contains("Checksum mismatch"), "{drift_err}");

        // Top-level COMMIT inside a migration file is rejected before execution.
        let tx_escape = vec![(
            MigrationInfo {
                number: 2,
                name: "escape".into(),
                filename: "0002_escape.sql".into(),
            },
            "CREATE TABLE sneaky (id TEXT); COMMIT;".into(),
            sql_checksum("escape"),
        )];
        let tx_err = apply_sql_migrations_sqlite(&mut conn, &tx_escape).unwrap_err();
        assert!(tx_err.contains("COMMIT"), "{tx_err}");
        assert!(!sqlite_table_exists(&conn, "sneaky").unwrap());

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
        assert_eq!(next_migration_number(dir.path()).unwrap(), 1);
    }

    #[test]
    fn count_migrations_with_files_and_next_number() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("0001_first.sql"), "-- UP\n-- DOWN\n").unwrap();
        std::fs::write(dir.path().join("0004_fourth.sql"), "-- UP\n-- DOWN\n").unwrap();
        std::fs::write(dir.path().join("readme.txt"), "ignore me").unwrap();
        assert_eq!(count_migrations(dir.path()), 2);
        // Uses max(number) + 1 so non-contiguous numbers never collide.
        assert_eq!(next_migration_number(dir.path()).unwrap(), 5);

        // Duplicate migration numbers must fail closed rather than resetting to 1.
        std::fs::write(dir.path().join("0004_duplicate.sql"), "-- UP\n-- DOWN\n").unwrap();
        assert!(next_migration_number(dir.path()).is_err());

        // u32::MAX overflow must return a clear error.
        let max_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            max_dir.path().join("4294967295_last.sql"),
            "-- UP\n-- DOWN\n",
        )
        .unwrap();
        assert!(next_migration_number(max_dir.path()).is_err());
    }

    #[test]
    fn extract_up_sql_and_tx_control_ignore_string_and_dollar_literals() {
        let raw = "-- UP\nINSERT INTO docs(body) VALUES ($doc$\n-- DOWN\nCOMMIT;\n$doc$);\n-- DOWN\nDELETE FROM docs;\n";
        let up = extract_up_sql(raw);
        assert!(up.contains("$doc$\n-- DOWN\nCOMMIT;\n$doc$"), "{up}");
        assert!(!up.contains("DELETE FROM docs"), "{up}");
        assert_eq!(contains_top_level_tx_control(&up), None);

        assert_eq!(
            contains_top_level_tx_control("CREATE TABLE a(x INT); COMMIT;"),
            Some("COMMIT")
        );
        assert_eq!(
            contains_top_level_tx_control("/* COMMIT; */ INSERT INTO t VALUES ('BEGIN;');"),
            None
        );
        assert_eq!(
            contains_top_level_tx_control("SAVEPOINT s1; ROLLBACK TO s1;"),
            None
        );
        assert_eq!(
            contains_top_level_tx_control("START TRANSACTION;"),
            Some("START TRANSACTION")
        );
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

        let next = next_migration_number(dir.path()).unwrap();
        assert_eq!(next, 2);

        let filename = format!("{:04}_add_posts.sql", next);
        let content = "-- UP\n\n-- DOWN\n";
        std::fs::write(dir.path().join(&filename), content).unwrap();

        let written = std::fs::read_to_string(dir.path().join(&filename)).unwrap();
        assert_eq!(written, content);
        assert_eq!(filename, "0002_add_posts.sql");
    }
}
