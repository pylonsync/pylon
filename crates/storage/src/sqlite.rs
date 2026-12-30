use std::collections::BTreeMap;

use rusqlite::Connection;
use serde::Serialize;

use crate::{
    ColumnSnapshot, FieldSpec, IndexSnapshot, SchemaOperation, SchemaPlan, SchemaSnapshot,
    StorageAdapter, StorageError, TableSnapshot,
};
use pylon_kernel::AppManifest;

/// The code of a failed SQLite write: `SQLITE_BUSY` when the database was
/// busy or locked and `SQLITE_IOERR` on an I/O error (both pass if tried
/// again), else `default`.
pub fn sqlite_write_code(e: &rusqlite::Error, default: &'static str) -> &'static str {
    match e.sqlite_error_code() {
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
            "SQLITE_BUSY"
        }
        Some(rusqlite::ErrorCode::SystemIoFailure) => "SQLITE_IOERR",
        _ => default,
    }
}

// ---------------------------------------------------------------------------
// Type mapping: manifest field types -> SQLite column types
//
//   string    -> TEXT
//   int       -> INTEGER
//   float     -> REAL
//   bool      -> INTEGER
//   datetime  -> TEXT
//   richtext  -> TEXT
//   id(...)   -> TEXT
// ---------------------------------------------------------------------------

fn sqlite_column_type(field_type: &str) -> &'static str {
    match field_type {
        "string" => "TEXT",
        "int" => "INTEGER",
        "float" => "REAL",
        "bool" => "INTEGER",
        "datetime" => "TEXT",
        "richtext" => "TEXT",
        // Serialized JSON. TEXT (not a JSON1 column) — parse-back to the
        // real value happens at the read boundary, keyed off the manifest.
        "json" => "TEXT",
        // Packed little-endian f32 array. Serialize/parse at the
        // read/write boundary, keyed off the manifest, like `json`.
        _ if field_type.starts_with("vector(") => "BLOB",
        _ if field_type.starts_with("id(") => "TEXT",
        _ => "TEXT",
    }
}

// ---------------------------------------------------------------------------
// SQL identifier quoting
// ---------------------------------------------------------------------------

/// Quote a SQLite identifier using double-quotes, escaping any embedded
/// double-quote characters by doubling them (SQL standard).
fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

// ---------------------------------------------------------------------------
// SQL generation
// ---------------------------------------------------------------------------

/// Generate a CREATE TABLE statement for an entity.
pub fn create_table_sql(entity_name: &str, fields: &[FieldSpec]) -> String {
    let mut columns = vec!["id TEXT PRIMARY KEY NOT NULL".to_string()];

    for field in fields {
        let col_type = sqlite_column_type(&field.field_type);
        let not_null = if field.optional { "" } else { " NOT NULL" };
        let unique = if field.unique { " UNIQUE" } else { "" };
        columns.push(format!(
            "{} {}{}{}",
            quote_ident(&field.name),
            col_type,
            not_null,
            unique
        ));
    }

    format!(
        "CREATE TABLE IF NOT EXISTS {} ({})",
        quote_ident(entity_name),
        columns.join(", ")
    )
}

/// Generate an ALTER TABLE ADD COLUMN statement.
///
/// SQLite parity with Postgres ADD COLUMN: required scalar fields
/// get `NOT NULL DEFAULT <typed-zero-value>` so the migration runs
/// on a non-empty table (SQLite refuses NOT NULL without a default
/// when there are existing rows). Reference types (`id(X)`) can't
/// have a sensible default — for those required fields we emit a
/// nullable column and log a warning so the operator writes a
/// real backfill.
///
/// Mirrors the Postgres handler at crates/storage/src/postgres.rs —
/// see the longer commentary there.
/// The column itself. A `unique` field gets its constraint from
/// [`add_column_unique_index_sql`] instead: SQLite refuses
/// `ALTER TABLE … ADD COLUMN … UNIQUE` ("Cannot add a UNIQUE column"), so
/// putting it here failed the whole schema apply and left the column out
/// of every table that existed before the field was declared.
pub fn add_column_sql(entity_name: &str, field: &FieldSpec) -> String {
    let col_type = sqlite_column_type(&field.field_type);
    let null_default = sqlite_add_column_null_default(field);
    format!(
        "ALTER TABLE {} ADD COLUMN {} {}{}",
        quote_ident(entity_name),
        quote_ident(&field.name),
        col_type,
        null_default,
    )
}

/// The unique index that enforces a `unique` field added to an existing
/// table. NULLs stay distinct in a SQLite unique index, so optional unique
/// fields keep working on rows that have no value yet. `None` for a field
/// that is not unique.
pub fn add_column_unique_index_sql(entity_name: &str, field: &FieldSpec) -> Option<String> {
    if !field.unique {
        return None;
    }
    Some(format!(
        "CREATE UNIQUE INDEX IF NOT EXISTS {} ON {} ({})",
        quote_ident(&format!("{}_{}_unique", entity_name, field.name)),
        quote_ident(entity_name),
        quote_ident(&field.name),
    ))
}

/// SQLite parity with the Postgres equivalent at
/// crates/storage/src/postgres.rs::pg_add_column_null_default.
/// Defaults:
///   - string / richtext / datetime → ''
///   - int / bool                   → 0 (bool stored as INTEGER)
///   - float                        → 0
///   - id(X) when required          → NULLABLE + warning
fn sqlite_add_column_null_default(field: &FieldSpec) -> String {
    // A declared `.default(value)` fills the rows that already exist.
    if let Some(value) = &field.default {
        match crate::default_literal(&field.field_type, value, crate::SqlDialect::Sqlite) {
            Some(lit) if field.optional => return format!(" DEFAULT {lit}"),
            Some(lit) => return format!(" NOT NULL DEFAULT {lit}"),
            None => tracing::warn!(
                "[sqlite-migrate] field {} default {} does not fit type {}; existing rows get the type's zero value",
                field.name,
                value,
                field.field_type
            ),
        }
    }
    if field.optional {
        return String::new();
    }
    let default_expr: Option<&'static str> = match field.field_type.as_str() {
        "string" | "richtext" | "datetime" => Some("''"),
        "int" | "bool" => Some("0"),
        "float" => Some("0"),
        // `''` is not valid serialized JSON; the JSON literal `null` is.
        "json" => Some("'null'"),
        // No sensible zero-vector default — like id(X), require a backfill.
        ref t if t.starts_with("vector(") => None,
        ref t if t.starts_with("id(") => None,
        _ => Some("''"),
    };
    match default_expr {
        Some(expr) => format!(" NOT NULL DEFAULT {expr}"),
        None => {
            tracing::warn!(
                "[sqlite-migrate] field {} is required + reference-typed ({}); ADD COLUMN emitted as NULLABLE — write a backfill before relying on NOT NULL enforcement on existing rows",
                field.name,
                field.field_type
            );
            String::new()
        }
    }
}

/// Generate a CREATE INDEX statement. When `where_clause` is `Some`,
/// emits a partial index — `CREATE [UNIQUE] INDEX … WHERE <pred>` —
/// so uniqueness only applies to rows matching the predicate. Both
/// SQLite and Postgres accept the same syntax for this, so the
/// predicate is passed through verbatim.
pub fn create_index_sql(
    entity_name: &str,
    index_name: &str,
    fields: &[String],
    unique: bool,
    where_clause: Option<&str>,
) -> String {
    let unique_str = if unique { "UNIQUE " } else { "" };
    let full_index_name = format!("{}_{}", entity_name, index_name);
    let quoted_fields: Vec<String> = fields.iter().map(|f| quote_ident(f)).collect();
    let where_part = where_clause
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!(" WHERE {s}"))
        .unwrap_or_default();
    format!(
        "CREATE {}INDEX IF NOT EXISTS {} ON {} ({}){}",
        unique_str,
        quote_ident(&full_index_name),
        quote_ident(entity_name),
        quoted_fields.join(", "),
        where_part,
    )
}

/// Best-effort recovery of a partial-index predicate from the original
/// CREATE INDEX SQL stored in sqlite_master. Looks for a top-level
/// ` WHERE ` token (case-insensitive, parenthesis-aware) and returns
/// the trimmed tail. SQLite's parser canonicalises the predicate when
/// it stores the SQL — but it doesn't normalise quoting or whitespace
/// — so the planner runs it back through `normalise_predicate` before
/// comparing against the manifest's form. Returns None when the SQL
/// has no WHERE (regular index) or when parsing gives up (e.g., the
/// predicate uses tokens we don't recognise).
fn extract_partial_predicate(create_index_sql: &str) -> Option<String> {
    let upper = create_index_sql.to_uppercase();
    // Find " WHERE " outside any parentheses. CREATE INDEX SQL doesn't
    // typically have parens around the column list closing before
    // WHERE, so a simple depth tracker is enough.
    let bytes = upper.as_bytes();
    let mut depth: i32 = 0;
    let needle = b" WHERE ";
    for i in 0..bytes.len().saturating_sub(needle.len()) {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        if depth == 0 && &bytes[i..i + needle.len()] == needle {
            // Slice in the ORIGINAL string (case preserved) past the
            // " WHERE " token.
            let predicate = create_index_sql[i + needle.len()..].trim().to_string();
            if predicate.is_empty() {
                return None;
            }
            return Some(predicate);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// SqliteAdapter
// ---------------------------------------------------------------------------

pub struct SqliteAdapter {
    conn: Connection,
}

impl SqliteAdapter {
    /// Open or create a SQLite database at the given path.
    pub fn open(path: &str) -> Result<Self, StorageError> {
        let conn = Connection::open(path).map_err(|e| StorageError {
            code: "SQLITE_OPEN_FAILED".into(),
            message: format!("Failed to open SQLite database at {path}: {e}"),
        })?;
        tune_connection(&conn, /* in_memory */ false)?;
        Ok(Self { conn })
    }

    /// Create an in-memory SQLite database.
    pub fn in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory().map_err(|e| StorageError {
            code: "SQLITE_OPEN_FAILED".into(),
            message: format!("Failed to open in-memory SQLite database: {e}"),
        })?;
        tune_connection(&conn, /* in_memory */ true)?;
        Ok(Self { conn })
    }
}

/// Apply the production pragma set on a freshly opened SQLite
/// connection. The defaults SQLite ships with are conservative — a
/// 5-page cache, full fsync per commit, no mmap. The values below are
/// what every pragma-tuning post on the internet recommends and they
/// move the needle by 5–10× on write-heavy workloads:
///
/// - `journal_mode=WAL`: writers don't block readers and vice versa.
///   Critical for live queries that need to read while the change-log
///   thread is appending.
/// - `synchronous=NORMAL`: fsync at WAL checkpoint boundaries instead
///   of every commit. Trades ~10ms of unflushed writes on power loss
///   for a ~3× write throughput win. The DB file itself remains
///   consistent — only recently-committed transactions can be lost.
/// - `cache_size=-65536` (negative = KB): 64MB page cache. Every B-tree
///   walk that hits cache skips a syscall. Default of 2MB drops cache
///   on every backup or schema query.
/// - `mmap_size=268435456`: memory-map the first 256MB of the database
///   for reads. Bypasses the read() syscall and OS page cache double-
///   buffering for the hot pages.
/// - `temp_store=MEMORY`: temp tables (used by sort + GROUP BY +
///   the search planner's `_search_hits` projection) live in RAM, not
///   in the temp dir.
/// - `busy_timeout=5000`: when a write conflicts with another
///   connection's transaction, wait 5s before erroring. With WAL the
///   only conflicts are schema migrations.
/// - `foreign_keys=ON`: SQLite has FK declarations off by default.
///   Defensive even though Pylon's policies enforce ownership above.
///
/// In-memory databases skip the persistence-relevant pragmas (WAL,
/// synchronous, mmap) since none apply.
fn tune_connection(conn: &Connection, in_memory: bool) -> Result<(), StorageError> {
    let pragmas: &[(&str, &str)] = if in_memory {
        &[
            ("temp_store", "MEMORY"),
            ("cache_size", "-65536"),
            ("foreign_keys", "ON"),
        ]
    } else {
        &[
            ("journal_mode", "WAL"),
            ("synchronous", "NORMAL"),
            ("cache_size", "-65536"),
            ("mmap_size", "268435456"),
            ("temp_store", "MEMORY"),
            ("busy_timeout", "5000"),
            ("foreign_keys", "ON"),
            // Auto-checkpoint every 1000 pages (~4MB). Smaller values
            // keep WAL bounded for backup/replication; larger values
            // amortize fsync better. 1000 is the SQLite default; we
            // set it explicitly so it isn't surprising.
            ("wal_autocheckpoint", "1000"),
        ]
    };
    for (key, value) in pragmas {
        conn.pragma_update(None, key, value)
            .map_err(|e| StorageError {
                code: "SQLITE_PRAGMA_FAILED".into(),
                message: format!("PRAGMA {key}={value} failed: {e}"),
            })?;
    }
    Ok(())
}

impl SqliteAdapter {
    /// Plan schema changes by comparing the live DB state against the target manifest.
    /// Only plans additive operations: CreateEntity, AddField, AddIndex.
    pub fn plan_from_live(&self, target: &AppManifest) -> Result<SchemaPlan, StorageError> {
        let snapshot = self.read_schema()?;
        Ok(crate::plan_from_snapshot(&snapshot, target))
    }

    fn clear_pylon_search_index_state(&self, entity: &str) -> Result<(), StorageError> {
        self.conn
            .execute_batch(&format!(
                "{}; {}",
                crate::search::create_index_state_table_sql(),
                crate::search::clear_index_state_sql(entity)
            ))
            .map_err(|e| StorageError {
                code: "SQLITE_EXEC_FAILED".into(),
                message: format!("clear search index state for {entity} failed: {e}"),
            })
    }
}

impl StorageAdapter for SqliteAdapter {
    fn plan_schema(&self, target: &AppManifest) -> Result<SchemaPlan, StorageError> {
        // Plan from live DB state.
        self.plan_from_live(target)
    }

    fn apply_schema(&self, plan: &SchemaPlan) -> Result<(), StorageError> {
        // Wrap the whole plan in a single transaction so that if operation N
        // fails, operations 1..N are rolled back. Without this, a partial
        // migration would leave the database in an inconsistent state that
        // doesn't match either the old or the new manifest.
        self.conn.execute("BEGIN", []).map_err(|e| StorageError {
            code: "SQLITE_EXEC_FAILED".into(),
            message: format!("BEGIN failed: {e}"),
        })?;
        match self.apply_schema_impl(plan) {
            Ok(()) => {
                self.conn.execute("COMMIT", []).map_err(|e| StorageError {
                    code: "SQLITE_EXEC_FAILED".into(),
                    message: format!("COMMIT failed after apply: {e}"),
                })?;
                Ok(())
            }
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    // Log both — a failed rollback leaves the connection in
                    // a broken state but the original error is what the
                    // caller cares about.
                    tracing::warn!("[sqlite] ROLLBACK after apply error failed: {rb}");
                }
                Err(e)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Migration history
// ---------------------------------------------------------------------------

const HISTORY_TABLE: &str = "_pylon_schema_history";

/// A single row from the schema push history table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HistoryEntry {
    pub id: String,
    pub manifest_version: i64,
    pub app_version: String,
    pub applied_at: String,
    pub operation_count: i64,
    pub baseline: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<SchemaPlan>,
    pub plan_json: String,
}

/// Metadata for a schema push event.
pub struct PushMetadata<'a> {
    pub manifest_version: u32,
    pub app_version: &'a str,
    pub baseline: &'a str,
}

impl SqliteAdapter {
    /// Ensure the history table exists.
    fn ensure_history_table(&self) -> Result<(), StorageError> {
        let sql = format!(
            "CREATE TABLE IF NOT EXISTS {} (\
                id TEXT PRIMARY KEY NOT NULL, \
                manifest_version INTEGER NOT NULL, \
                app_version TEXT NOT NULL, \
                applied_at TEXT NOT NULL, \
                operation_count INTEGER NOT NULL, \
                baseline TEXT NOT NULL, \
                plan_json TEXT NOT NULL\
            )",
            quote_ident(HISTORY_TABLE)
        );
        self.conn.execute(&sql, []).map_err(|e| StorageError {
            code: "SQLITE_EXEC_FAILED".into(),
            message: format!("Failed to create history table: {e}"),
        })?;
        Ok(())
    }

    /// Apply a schema plan and record the push in the history table —
    /// atomically. If either the DDL or the history INSERT fails, the
    /// whole transaction rolls back so the database never ends up with a
    /// schema change that has no history row, or a history row that
    /// points at a failed migration.
    pub fn apply_with_history(
        &self,
        plan: &SchemaPlan,
        meta: &PushMetadata<'_>,
    ) -> Result<(), StorageError> {
        // History table creation runs OUTSIDE the transaction because
        // CREATE TABLE IF NOT EXISTS is a cheap idempotent bootstrap and
        // can safely predate the real migration atomicity boundary.
        self.ensure_history_table()?;

        self.conn.execute("BEGIN", []).map_err(|e| StorageError {
            code: "SQLITE_EXEC_FAILED".into(),
            message: format!("BEGIN failed: {e}"),
        })?;

        let result = (|| -> Result<(), StorageError> {
            self.apply_schema_impl(plan)?;

            let plan_json = serde_json::to_string(plan).map_err(|e| StorageError {
                code: "SQLITE_SERIALIZE_FAILED".into(),
                message: format!("Failed to serialize plan: {e}"),
            })?;

            let id = generate_push_id();
            let now = now_iso8601();
            let op_count = plan
                .operations
                .iter()
                .filter(|op| !matches!(op, SchemaOperation::Noop))
                .count() as i64;

            self.conn
                .execute(
                    &format!(
                        "INSERT INTO {} (id, manifest_version, app_version, applied_at, operation_count, baseline, plan_json) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        quote_ident(HISTORY_TABLE)
                    ),
                    rusqlite::params![
                        id,
                        meta.manifest_version as i64,
                        meta.app_version,
                        now,
                        op_count,
                        meta.baseline,
                        plan_json,
                    ],
                )
                .map_err(|e| StorageError {
                    code: "SQLITE_EXEC_FAILED".into(),
                    message: format!("Failed to insert history row: {e}"),
                })?;
            Ok(())
        })();

        match result {
            Ok(()) => {
                self.conn.execute("COMMIT", []).map_err(|e| StorageError {
                    code: "SQLITE_EXEC_FAILED".into(),
                    message: format!("COMMIT failed: {e}"),
                })?;
                Ok(())
            }
            Err(e) => {
                if let Err(rb) = self.conn.execute("ROLLBACK", []) {
                    tracing::warn!("[sqlite] ROLLBACK after apply_with_history error failed: {rb}");
                }
                Err(e)
            }
        }
    }

    /// Read schema push history, newest-first.
    /// Returns empty vec if the history table does not exist.
    pub fn read_history(&self, limit: Option<u32>) -> Result<Vec<HistoryEntry>, StorageError> {
        if !self.history_table_exists()? {
            return Ok(Vec::new());
        }

        let quoted = quote_ident(HISTORY_TABLE);
        let sql = match limit {
            Some(n) => format!(
                "SELECT id, manifest_version, app_version, applied_at, operation_count, baseline, plan_json \
                 FROM {} ORDER BY id DESC LIMIT {}",
                quoted, n
            ),
            None => format!(
                "SELECT id, manifest_version, app_version, applied_at, operation_count, baseline, plan_json \
                 FROM {} ORDER BY id DESC",
                quoted
            ),
        };

        let mut stmt = self.conn.prepare_cached(&sql).map_err(sqlite_err)?;

        let entries = stmt
            .query_map([], |row| {
                let plan_json: String = row.get(6)?;
                let plan = serde_json::from_str(&plan_json).ok();
                Ok(HistoryEntry {
                    id: row.get(0)?,
                    manifest_version: row.get(1)?,
                    app_version: row.get(2)?,
                    applied_at: row.get(3)?,
                    operation_count: row.get(4)?,
                    baseline: row.get(5)?,
                    plan,
                    plan_json,
                })
            })
            .map_err(sqlite_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_err)?;

        Ok(entries)
    }

    /// Read a single history entry by ID.
    /// Returns None if the history table doesn't exist or the ID is not found.
    pub fn read_history_entry(&self, entry_id: &str) -> Result<Option<HistoryEntry>, StorageError> {
        if !self.history_table_exists()? {
            return Ok(None);
        }

        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT id, manifest_version, app_version, applied_at, operation_count, baseline, plan_json \
                 FROM {} WHERE id = ?1",
                quote_ident(HISTORY_TABLE)
            ))
            .map_err(sqlite_err)?;

        let mut rows = stmt
            .query_map([entry_id], |row| {
                let plan_json: String = row.get(6)?;
                let plan = serde_json::from_str(&plan_json).ok();
                Ok(HistoryEntry {
                    id: row.get(0)?,
                    manifest_version: row.get(1)?,
                    app_version: row.get(2)?,
                    applied_at: row.get(3)?,
                    operation_count: row.get(4)?,
                    baseline: row.get(5)?,
                    plan,
                    plan_json,
                })
            })
            .map_err(sqlite_err)?;

        match rows.next() {
            Some(Ok(entry)) => Ok(Some(entry)),
            Some(Err(e)) => Err(sqlite_err(e)),
            None => Ok(None),
        }
    }

    fn history_table_exists(&self) -> Result<bool, StorageError> {
        let exists: bool = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                [HISTORY_TABLE],
                |row| row.get::<_, i64>(0),
            )
            .map_err(sqlite_err)?
            > 0;
        Ok(exists)
    }

    /// Internal apply implementation shared by both `apply_schema` and `apply_with_history`.
    fn apply_schema_impl(&self, plan: &SchemaPlan) -> Result<(), StorageError> {
        for op in &plan.operations {
            match op {
                SchemaOperation::CreateEntity { name, fields } => {
                    let sql = create_table_sql(name, fields);
                    self.conn.execute(&sql, []).map_err(|e| StorageError {
                        code: "SQLITE_EXEC_FAILED".into(),
                        message: format!("Failed to create table {name}: {e}"),
                    })?;
                }
                SchemaOperation::AddField { entity, field } => {
                    let sql = add_column_sql(entity, field);
                    self.conn.execute(&sql, []).map_err(|e| StorageError {
                        code: "SQLITE_EXEC_FAILED".into(),
                        message: format!("Failed to add column {}.{}: {e}", entity, field.name),
                    })?;
                    if let Some(index_sql) = add_column_unique_index_sql(entity, field) {
                        self.conn
                            .execute(&index_sql, [])
                            .map_err(|e| StorageError {
                                code: "SQLITE_EXEC_FAILED".into(),
                                message: format!(
                                    "Failed to make {}.{} unique: {e}",
                                    entity, field.name
                                ),
                            })?;
                    }
                }
                SchemaOperation::AlterField {
                    entity,
                    previous: _,
                    target,
                } => {
                    // SQLite has no ALTER COLUMN — nullability lives in
                    // the CREATE TABLE definition, so we run the
                    // documented "create new + copy + drop + rename"
                    // dance from the SQLite docs:
                    // <https://www.sqlite.org/lang_altertable.html#otheralter>.
                    // We're already inside apply_schema's transaction,
                    // so a failure at any step rolls the whole thing
                    // back.
                    self.rebuild_table_with_nullability(entity, &target.name, target.optional)?;
                }
                SchemaOperation::AddIndex {
                    entity,
                    name,
                    fields,
                    unique,
                    where_clause,
                } => {
                    let sql =
                        create_index_sql(entity, name, fields, *unique, where_clause.as_deref());
                    self.conn.execute(&sql, []).map_err(|e| StorageError {
                        code: "SQLITE_EXEC_FAILED".into(),
                        message: format!("Failed to create index {entity}.{name}: {e}"),
                    })?;
                }
                SchemaOperation::RemoveIndex { entity, name } => {
                    // `name` is the logical name from the manifest.
                    // Live indexes are stored prefixed (`<entity>_<name>`)
                    // to match AddIndex's namespace, so we DROP under
                    // the same naming convention. IF EXISTS makes this
                    // idempotent — running twice is harmless.
                    let full = format!("{}_{}", entity, name);
                    let sql = format!("DROP INDEX IF EXISTS {}", quote_ident(&full));
                    self.conn.execute(&sql, []).map_err(|e| StorageError {
                        code: "SQLITE_EXEC_FAILED".into(),
                        message: format!("Failed to drop index {full}: {e}"),
                    })?;
                }
                SchemaOperation::CreateSearchIndex { entity, config } => {
                    // The runtime builds the index from the existing rows on
                    // its next open (`search_reconcile`).
                    self.clear_pylon_search_index_state(entity)?;
                    // Ensure the shared facet table exists. Single
                    // `_facet_bitmap` table holds all entities' bitmaps
                    // keyed by (entity, facet, value); idempotent.
                    self.conn
                        .execute(crate::search::create_facet_table_sql(), [])
                        .map_err(|e| StorageError {
                            code: "SQLITE_EXEC_FAILED".into(),
                            message: format!("create _facet_bitmap failed: {e}"),
                        })?;
                    // Per-entity FTS5 shadow table. Skipped when the
                    // config has no text fields (facet-only search).
                    if let Some(sql) = crate::search::create_fts_table_sql(entity, config) {
                        self.conn.execute(&sql, []).map_err(|e| StorageError {
                            code: "SQLITE_EXEC_FAILED".into(),
                            message: format!("create _fts_{entity} failed: {e}"),
                        })?;
                    }
                    // Auto-index every sortable field. Without these,
                    // `ORDER BY <field> LIMIT n OFFSET m` does a full
                    // table scan + sort — visible in the search bench
                    // as "sort price asc, page 5" running ~50× slower
                    // than the unsorted case. Indexed sort lets SQLite
                    // walk the b-tree and stop at offset+limit.
                    //
                    // Naming convention: `<entity>_sort_<field>` — the
                    // `_sort_` token distinguishes auto-indexes from
                    // user-declared ones so future rebuilds can drop
                    // them without colliding with custom indexes.
                    for field in &config.sortable {
                        let idx_sql = format!(
                            "CREATE INDEX IF NOT EXISTS \"{entity}_sort_{field}\" \
                             ON \"{entity}\" (\"{field}\")"
                        );
                        self.conn.execute(&idx_sql, []).map_err(|e| StorageError {
                            code: "SQLITE_EXEC_FAILED".into(),
                            message: format!("create sort index {entity}.{field} failed: {e}"),
                        })?;
                    }
                }
                SchemaOperation::RemoveSearchIndex { entity } => {
                    self.clear_pylon_search_index_state(entity)?;
                    self.conn
                        .execute(&format!("DROP TABLE IF EXISTS \"_fts_{entity}\""), [])
                        .map_err(|e| StorageError {
                            code: "SQLITE_EXEC_FAILED".into(),
                            message: format!("drop _fts_{entity} failed: {e}"),
                        })?;
                    self.conn
                        .execute("DELETE FROM \"_facet_bitmap\" WHERE entity = ?1", [entity])
                        .map_err(|e| StorageError {
                            code: "SQLITE_EXEC_FAILED".into(),
                            message: format!("clear facet bitmaps for {entity} failed: {e}"),
                        })?;
                }
                SchemaOperation::Noop => {}
                other => {
                    return Err(StorageError {
                        code: "SQLITE_OP_UNSUPPORTED".into(),
                        message: format!("Operation not supported by SQLite adapter: {other:?}"),
                    });
                }
            }
        }
        Ok(())
    }
}

fn generate_push_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}.{:09}", ts.as_secs(), ts.subsec_nanos())
}

fn now_iso8601() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    // Simple UTC timestamp. Not worth pulling in chrono for this.
    let secs_per_day: u64 = 86400;
    let days = ts / secs_per_day;
    let rem = ts % secs_per_day;
    let hours = rem / 3600;
    let mins = (rem % 3600) / 60;
    let secs = rem % 60;
    // Approximate date from epoch days (good enough for audit purposes).
    let (year, month, day) = epoch_days_to_date(days);
    format!("{year:04}-{month:02}-{day:02}T{hours:02}:{mins:02}:{secs:02}Z")
}

fn epoch_days_to_date(days: u64) -> (u64, u64, u64) {
    // Civil date from epoch days. Algorithm from Howard Hinnant.
    let z = days + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

// ---------------------------------------------------------------------------
// Introspection
// ---------------------------------------------------------------------------

impl SqliteAdapter {
    /// Read the current schema from the live SQLite database.
    /// Only inspects user tables (not sqlite_* internal tables).
    pub fn read_schema(&self) -> Result<SchemaSnapshot, StorageError> {
        // Get all user tables, sorted for determinism.
        let mut stmt = self
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '_pylon_%' ORDER BY name")
            .map_err(sqlite_err)?;

        let table_names: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .map_err(sqlite_err)?
            .collect::<Result<Vec<String>, _>>()
            .map_err(sqlite_err)?;

        let mut tables = Vec::new();
        for table_name in &table_names {
            let columns = self.read_columns(table_name)?;
            let indexes = self.read_indexes(table_name)?;
            tables.push(TableSnapshot {
                name: table_name.clone(),
                columns,
                indexes,
            });
        }

        Ok(SchemaSnapshot { tables })
    }

    /// Rebuild `table` with `column`'s NOT NULL flipped to match
    /// `optional`, preserving all data, defaults, primary keys, unique
    /// constraints, and explicit indexes. SQLite's documented path for
    /// any column alteration it has no ALTER syntax for:
    /// create-new → copy → drop-old → rename → recreate indexes.
    ///
    /// Caller must hold an open transaction (apply_schema does).
    fn rebuild_table_with_nullability(
        &self,
        table: &str,
        column: &str,
        optional: bool,
    ) -> Result<(), StorageError> {
        let exec_err = |what: &str| {
            let what = what.to_string();
            move |e: rusqlite::Error| StorageError {
                code: "SQLITE_EXEC_FAILED".into(),
                message: format!("{what}: {e}"),
            }
        };

        // Tightening (optional → required) must not strand NULL rows.
        if !optional {
            let nulls: i64 = self
                .conn
                .query_row(
                    &format!(
                        "SELECT COUNT(*) FROM {} WHERE {} IS NULL",
                        quote_ident(table),
                        quote_ident(column)
                    ),
                    [],
                    |row| row.get(0),
                )
                .map_err(exec_err("null-count probe failed"))?;
            if nulls > 0 {
                return Err(StorageError {
                    code: "SQLITE_ALTER_WOULD_VIOLATE".into(),
                    message: format!(
                        "cannot make {table}.{column} required: {nulls} existing row(s) are NULL — backfill first"
                    ),
                });
            }
        }

        // Live column shapes, including DEFAULT expressions (returned
        // verbatim as SQL text by PRAGMA table_info column 4).
        struct LiveCol {
            name: String,
            col_type: String,
            notnull: bool,
            dflt: Option<String>,
            pk: bool,
        }
        let mut stmt = self
            .conn
            .prepare(&format!("PRAGMA table_info({})", quote_ident(table)))
            .map_err(sqlite_err)?;
        let live_cols: Vec<LiveCol> = stmt
            .query_map([], |row| {
                Ok(LiveCol {
                    name: row.get(1)?,
                    col_type: row.get(2)?,
                    notnull: row.get::<_, i32>(3)? != 0,
                    dflt: row.get(4)?,
                    pk: row.get::<_, i32>(5)? != 0,
                })
            })
            .map_err(sqlite_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_err)?;
        drop(stmt);
        if !live_cols.iter().any(|c| c.name == column) {
            // Column already gone (e.g. plan replayed) — nothing to do.
            return Ok(());
        }

        // Unique constraints baked into the original CREATE TABLE show
        // up as `origin = 'u'` autoindexes (PRAGMA index_list). They
        // die with the old table, so collect their column sets and bake
        // them into the new DDL. Explicit indexes (`origin = 'c'`) are
        // recreated from their sqlite_master SQL after the rename.
        let mut unique_sets: Vec<Vec<String>> = Vec::new();
        {
            let mut list = self
                .conn
                .prepare(&format!("PRAGMA index_list({})", quote_ident(table)))
                .map_err(sqlite_err)?;
            let entries: Vec<(String, String)> = list
                .query_map([], |row| {
                    Ok((row.get::<_, String>(1)?, row.get::<_, String>(3)?))
                })
                .map_err(sqlite_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sqlite_err)?;
            for (idx_name, origin) in entries {
                if origin != "u" {
                    continue;
                }
                let mut info = self
                    .conn
                    .prepare(&format!("PRAGMA index_info({})", quote_ident(&idx_name)))
                    .map_err(sqlite_err)?;
                let cols: Vec<String> = info
                    .query_map([], |row| row.get::<_, String>(2))
                    .map_err(sqlite_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(sqlite_err)?;
                if !cols.is_empty() {
                    unique_sets.push(cols);
                }
            }
        }
        let explicit_index_sql: Vec<String> = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT sql FROM sqlite_master \
                     WHERE type='index' AND tbl_name = ?1 AND sql IS NOT NULL",
                )
                .map_err(sqlite_err)?;
            let sqls = stmt
                .query_map([table], |row| row.get::<_, String>(0))
                .map_err(sqlite_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sqlite_err)?;
            sqls
        };

        // New table DDL: same shape, target column's NOT NULL flipped.
        let single_col_uniques: Vec<&str> = unique_sets
            .iter()
            .filter(|s| s.len() == 1)
            .map(|s| s[0].as_str())
            .collect();
        let pk_cols: Vec<&LiveCol> = live_cols.iter().filter(|c| c.pk).collect();
        let composite_pk = pk_cols.len() > 1;
        let mut defs: Vec<String> = Vec::with_capacity(live_cols.len());
        for col in &live_cols {
            let notnull = if col.name == column {
                !optional
            } else {
                col.notnull
            };
            let mut def = format!("{} {}", quote_ident(&col.name), col.col_type);
            if col.pk && !composite_pk {
                def.push_str(" PRIMARY KEY");
            }
            if notnull {
                def.push_str(" NOT NULL");
            }
            if let Some(d) = &col.dflt {
                def.push_str(&format!(" DEFAULT {d}"));
            }
            if single_col_uniques.contains(&col.name.as_str()) {
                def.push_str(" UNIQUE");
            }
            defs.push(def);
        }
        if composite_pk {
            let cols: Vec<String> = pk_cols.iter().map(|c| quote_ident(&c.name)).collect();
            defs.push(format!("PRIMARY KEY ({})", cols.join(", ")));
        }
        for set in unique_sets.iter().filter(|s| s.len() > 1) {
            let cols: Vec<String> = set.iter().map(|c| quote_ident(c)).collect();
            defs.push(format!("UNIQUE ({})", cols.join(", ")));
        }

        let tmp = format!("{table}__pylon_rebuild");
        let col_list: Vec<String> = live_cols.iter().map(|c| quote_ident(&c.name)).collect();
        let col_list = col_list.join(", ");

        self.conn
            .execute(&format!("DROP TABLE IF EXISTS {}", quote_ident(&tmp)), [])
            .map_err(exec_err("drop stale rebuild table failed"))?;
        self.conn
            .execute(
                &format!("CREATE TABLE {} ({})", quote_ident(&tmp), defs.join(", ")),
                [],
            )
            .map_err(exec_err("create rebuild table failed"))?;
        self.conn
            .execute(
                &format!(
                    "INSERT INTO {} ({col_list}) SELECT {col_list} FROM {}",
                    quote_ident(&tmp),
                    quote_ident(table)
                ),
                [],
            )
            .map_err(exec_err("copy rows into rebuild table failed"))?;
        self.conn
            .execute(&format!("DROP TABLE {}", quote_ident(table)), [])
            .map_err(exec_err("drop original table failed"))?;
        self.conn
            .execute(
                &format!(
                    "ALTER TABLE {} RENAME TO {}",
                    quote_ident(&tmp),
                    quote_ident(table)
                ),
                [],
            )
            .map_err(exec_err("rename rebuild table failed"))?;
        for sql in &explicit_index_sql {
            self.conn
                .execute(sql, [])
                .map_err(exec_err("recreate index after rebuild failed"))?;
        }

        tracing::info!(
            "[sqlite] rebuilt {table}: {column} is now {}",
            if optional { "NULLABLE" } else { "NOT NULL" }
        );
        Ok(())
    }

    fn read_columns(&self, table: &str) -> Result<Vec<ColumnSnapshot>, StorageError> {
        let mut stmt = self
            .conn
            .prepare(&format!("PRAGMA table_info({})", quote_ident(table)))
            .map_err(sqlite_err)?;

        let columns: Vec<ColumnSnapshot> = stmt
            .query_map([], |row| {
                Ok(ColumnSnapshot {
                    name: row.get(1)?,
                    column_type: row.get(2)?,
                    notnull: row.get::<_, i32>(3)? != 0,
                    primary_key: row.get::<_, i32>(5)? != 0,
                    // PRAGMA table_info column 4 = dflt_value (NULL when
                    // the column has no DEFAULT expression).
                    has_default: row.get::<_, Option<String>>(4)?.is_some(),
                })
            })
            .map_err(sqlite_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_err)?;

        Ok(columns)
    }

    fn read_indexes(&self, table: &str) -> Result<Vec<IndexSnapshot>, StorageError> {
        let mut stmt = self
            .conn
            .prepare(&format!("PRAGMA index_list({})", quote_ident(table)))
            .map_err(sqlite_err)?;

        // Collect index metadata: (name, unique).
        let index_meta: Vec<(String, bool)> = stmt
            .query_map([], |row| {
                let name: String = row.get(1)?;
                let unique: bool = row.get::<_, i32>(2)? != 0;
                Ok((name, unique))
            })
            .map_err(sqlite_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_err)?;

        // Build ordered map for determinism, then read columns for each index.
        let ordered: BTreeMap<String, bool> = index_meta.into_iter().collect();

        let mut indexes = Vec::new();
        for (name, unique) in &ordered {
            // Skip SQLite autoindexes (internal unique constraint indexes).
            if name.starts_with("sqlite_autoindex_") {
                continue;
            }

            let mut col_stmt = self
                .conn
                .prepare(&format!("PRAGMA index_info({})", quote_ident(name)))
                .map_err(sqlite_err)?;

            let columns: Vec<String> = col_stmt
                .query_map([], |row| row.get(2))
                .map_err(sqlite_err)?
                .collect::<Result<Vec<String>, _>>()
                .map_err(sqlite_err)?;

            // Recover the WHERE predicate (if this is a partial index)
            // by parsing the original CREATE INDEX SQL out of
            // sqlite_master. PRAGMA introspection doesn't expose the
            // predicate directly. Best-effort string match — anything
            // we can't parse comes back as None, which the planner
            // treats as "no partial predicate" (a manifest with a
            // WHERE clause then drift-rebuilds, which is the safe
            // behaviour).
            let mut sql_stmt = self
                .conn
                .prepare("SELECT sql FROM sqlite_master WHERE type='index' AND name=?1")
                .map_err(sqlite_err)?;
            let where_clause: Option<String> = sql_stmt
                .query_row([name], |row| row.get::<_, Option<String>>(0))
                .ok()
                .flatten()
                .and_then(|sql| extract_partial_predicate(&sql));

            indexes.push(IndexSnapshot {
                name: name.clone(),
                columns,
                unique: *unique,
                where_clause,
            });
        }

        Ok(indexes)
    }
}

fn sqlite_err(e: rusqlite::Error) -> StorageError {
    StorageError {
        code: "SQLITE_QUERY_FAILED".into(),
        message: format!("SQLite query failed: {e}"),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_kernel::*;

    fn test_manifest() -> AppManifest {
        AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "test".into(),
            version: "0.1.0".into(),
            entities: vec![ManifestEntity {
                name: "User".into(),
                fields: vec![
                    ManifestField {
                        name: "email".into(),
                        field_type: "string".into(),
                        optional: false,
                        unique: true,
                        crdt: None,
                        server_only: false,
                        readonly: false,
                        default: None,
                        enum_values: None,
                        encrypted: false,
                        sync_omit: false,
                        max_length: None,
                        unsearchable: false,
                    },
                    ManifestField {
                        name: "displayName".into(),
                        field_type: "string".into(),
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
                    },
                    ManifestField {
                        name: "age".into(),
                        field_type: "int".into(),
                        optional: true,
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
                    },
                ],
                indexes: vec![ManifestIndex {
                    name: "by_email".into(),
                    fields: vec!["email".into()],
                    unique: true,
                    where_clause: None,
                }],
                relations: vec![],
                search: None,
                crdt: true,
                sync: true,
                ..Default::default()
            }],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        }
    }

    #[test]
    fn create_table_sql_basic() {
        let fields = vec![
            FieldSpec {
                name: "email".into(),
                field_type: "string".into(),
                optional: false,
                unique: true,
                default: None,
            },
            FieldSpec {
                name: "age".into(),
                field_type: "int".into(),
                optional: true,
                unique: false,
                default: None,
            },
        ];
        let sql = create_table_sql("User", &fields);
        assert_eq!(
            sql,
            "CREATE TABLE IF NOT EXISTS \"User\" (id TEXT PRIMARY KEY NOT NULL, \"email\" TEXT NOT NULL UNIQUE, \"age\" INTEGER)"
        );
    }

    #[test]
    fn create_index_sql_basic() {
        let sql = create_index_sql("User", "by_email", &["email".into()], true, None);
        assert_eq!(
            sql,
            "CREATE UNIQUE INDEX IF NOT EXISTS \"User_by_email\" ON \"User\" (\"email\")"
        );
    }

    #[test]
    fn create_index_sql_non_unique() {
        let sql = create_index_sql("Todo", "by_user", &["userId".into()], false, None);
        assert_eq!(
            sql,
            "CREATE INDEX IF NOT EXISTS \"Todo_by_user\" ON \"Todo\" (\"userId\")"
        );
    }

    #[test]
    fn create_index_sql_partial() {
        // Partial unique index: enforces uniqueness only for rows
        // matching the predicate. Used by createOrganization to cap
        // hobby tier at 1 org per user without restricting paid tiers.
        let sql = create_index_sql(
            "Organization",
            "uniq_hobby_owner",
            &["createdBy".into()],
            true,
            Some("plan = 'hobby'"),
        );
        assert_eq!(
            sql,
            "CREATE UNIQUE INDEX IF NOT EXISTS \"Organization_uniq_hobby_owner\" ON \"Organization\" (\"createdBy\") WHERE plan = 'hobby'"
        );
    }

    #[test]
    fn add_column_sql_basic() {
        let field = FieldSpec {
            name: "bio".into(),
            field_type: "string".into(),
            optional: true,
            unique: false,
            default: None,
        };
        let sql = add_column_sql("User", &field);
        assert_eq!(sql, "ALTER TABLE \"User\" ADD COLUMN \"bio\" TEXT");
    }

    #[test]
    fn add_column_required_string_gets_not_null_default() {
        // Parity with the Postgres add_column path. Required fields
        // added via migration now enforce NOT NULL on the new column
        // AND default existing rows to '' so the ADD COLUMN doesn't
        // fail on a non-empty table.
        let field = FieldSpec {
            name: "status".into(),
            field_type: "string".into(),
            optional: false,
            unique: false,
            default: None,
        };
        let sql = add_column_sql("Render", &field);
        assert_eq!(
            sql,
            "ALTER TABLE \"Render\" ADD COLUMN \"status\" TEXT NOT NULL DEFAULT ''"
        );
    }

    #[test]
    fn add_column_required_int_defaults_zero() {
        let field = FieldSpec {
            name: "count".into(),
            field_type: "int".into(),
            optional: false,
            unique: false,
            default: None,
        };
        let sql = add_column_sql("Render", &field);
        assert_eq!(
            sql,
            "ALTER TABLE \"Render\" ADD COLUMN \"count\" INTEGER NOT NULL DEFAULT 0"
        );
    }

    #[test]
    fn add_column_uses_the_declared_default_for_existing_rows() {
        let spec = |ty: &str, optional: bool, default: serde_json::Value| FieldSpec {
            name: "f".into(),
            field_type: ty.into(),
            optional,
            unique: false,
            default: Some(default),
        };
        assert!(add_column_sql("T", &spec("bool", false, true.into()))
            .ends_with("INTEGER NOT NULL DEFAULT 1"));
        assert!(add_column_sql("T", &spec("int", true, 7.into())).ends_with("INTEGER DEFAULT 7"));
        assert!(add_column_sql("T", &spec("string", false, "it's".into()))
            .ends_with("TEXT NOT NULL DEFAULT 'it''s'"));
        assert!(
            add_column_sql("T", &spec("json", true, serde_json::json!({"a": 1})))
                .ends_with("TEXT DEFAULT '{\"a\":1}'")
        );
        // A default that does not fit the type keeps the zero value.
        assert!(add_column_sql("T", &spec("bool", false, "yes".into()))
            .ends_with("INTEGER NOT NULL DEFAULT 0"));
    }

    #[test]
    fn add_column_required_bool_defaults_zero() {
        // SQLite stores bool as INTEGER; 0 = false. Postgres uses
        // BOOLEAN + FALSE; both end up at the same logical default.
        let field = FieldSpec {
            name: "active".into(),
            field_type: "bool".into(),
            optional: false,
            unique: false,
            default: None,
        };
        let sql = add_column_sql("Render", &field);
        assert_eq!(
            sql,
            "ALTER TABLE \"Render\" ADD COLUMN \"active\" INTEGER NOT NULL DEFAULT 0"
        );
    }

    #[test]
    fn add_column_required_reference_stays_nullable() {
        let field = FieldSpec {
            name: "orgId".into(),
            field_type: "id(Organization)".into(),
            optional: false,
            unique: false,
            default: None,
        };
        let sql = add_column_sql("Project", &field);
        // Reference types can't default to a sensible foreign id —
        // we leave the column nullable + log a warning. Matches PG.
        assert_eq!(sql, "ALTER TABLE \"Project\" ADD COLUMN \"orgId\" TEXT");
    }

    #[test]
    fn quote_ident_escapes_double_quotes() {
        assert_eq!(quote_ident("normal"), "\"normal\"");
        assert_eq!(quote_ident("has\"quote"), "\"has\"\"quote\"");
        assert_eq!(
            quote_ident("Robert'); DROP TABLE Students;--"),
            "\"Robert'); DROP TABLE Students;--\""
        );
    }

    #[test]
    fn sqlite_adapter_creates_table() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();
        let plan = adapter.plan_schema(&manifest).unwrap();
        adapter.apply_schema(&plan).unwrap();

        // Verify table exists by querying sqlite_master.
        let table_count: i64 = adapter
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='User'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(table_count, 1);
    }

    #[test]
    fn sqlite_adapter_creates_index() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();
        let plan = adapter.plan_schema(&manifest).unwrap();
        adapter.apply_schema(&plan).unwrap();

        // Verify index exists.
        let index_count: i64 = adapter
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='User_by_email'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(index_count, 1);
    }

    #[test]
    fn sqlite_adapter_add_field() {
        let adapter = SqliteAdapter::in_memory().unwrap();

        // Create table first.
        let manifest = test_manifest();
        let plan = adapter.plan_schema(&manifest).unwrap();
        adapter.apply_schema(&plan).unwrap();

        // Add a field.
        let add_plan = SchemaPlan {
            operations: vec![SchemaOperation::AddField {
                entity: "User".into(),
                field: FieldSpec {
                    name: "bio".into(),
                    field_type: "string".into(),
                    optional: true,
                    unique: false,
                    default: None,
                },
            }],
        };
        adapter.apply_schema(&add_plan).unwrap();

        // Verify column exists by checking pragma.
        let has_bio: bool = adapter
            .conn
            .prepare("PRAGMA table_info(\"User\")")
            .unwrap()
            .query_map([], |row| {
                let name: String = row.get(1)?;
                Ok(name)
            })
            .unwrap()
            .any(|r| r.unwrap() == "bio");
        assert!(has_bio);
    }

    #[test]
    fn sqlite_adapter_adds_unique_field_to_existing_table() {
        // Found in production: an app declared `externalId:
        // field.string().optional().unique()` on an Org table that already
        // had rows. SQLite refused `ADD COLUMN … UNIQUE`, the column never
        // arrived, and every federated sign-in failed its insert.
        let adapter = SqliteAdapter::in_memory().unwrap();
        let plan = adapter.plan_schema(&test_manifest()).unwrap();
        adapter.apply_schema(&plan).unwrap();
        adapter
            .conn
            .execute(
                "INSERT INTO \"User\" (id, email, displayName) VALUES ('u1', 'a@x.co', 'A'), ('u2', 'b@x.co', 'B')",
                [],
            )
            .unwrap();

        let add_plan = SchemaPlan {
            operations: vec![SchemaOperation::AddField {
                entity: "User".into(),
                field: FieldSpec {
                    name: "externalId".into(),
                    field_type: "string".into(),
                    optional: true,
                    unique: true,
                    default: None,
                },
            }],
        };
        adapter.apply_schema(&add_plan).unwrap();

        // Existing rows keep NULL, and two NULLs do not collide.
        adapter
            .conn
            .execute(
                "UPDATE \"User\" SET externalId = 'org_1' WHERE id = 'u1'",
                [],
            )
            .unwrap();
        let dup = adapter.conn.execute(
            "UPDATE \"User\" SET externalId = 'org_1' WHERE id = 'u2'",
            [],
        );
        assert!(dup.is_err(), "the unique index must refuse a second org_1");
    }

    #[test]
    fn add_column_unique_is_an_index_not_a_column_constraint() {
        let field = FieldSpec {
            name: "externalId".into(),
            field_type: "string".into(),
            optional: true,
            unique: true,
            default: None,
        };
        assert_eq!(
            add_column_sql("Org", &field),
            "ALTER TABLE \"Org\" ADD COLUMN \"externalId\" TEXT"
        );
        assert_eq!(
            add_column_unique_index_sql("Org", &field).as_deref(),
            Some("CREATE UNIQUE INDEX IF NOT EXISTS \"Org_externalId_unique\" ON \"Org\" (\"externalId\")")
        );
        let plain = FieldSpec {
            unique: false,
            ..field
        };
        assert_eq!(add_column_unique_index_sql("Org", &plain), None);
    }

    #[test]
    fn sqlite_adapter_rejects_remove_entity() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let plan = SchemaPlan {
            operations: vec![SchemaOperation::RemoveEntity {
                name: "User".into(),
            }],
        };
        let result = adapter.apply_schema(&plan);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().code, "SQLITE_OP_UNSUPPORTED");
    }

    #[test]
    fn sqlite_adapter_rejects_remove_field() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let plan = SchemaPlan {
            operations: vec![SchemaOperation::RemoveField {
                entity: "User".into(),
                field_name: "email".into(),
            }],
        };
        let result = adapter.apply_schema(&plan);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().code, "SQLITE_OP_UNSUPPORTED");
    }

    #[test]
    fn sqlite_adapter_column_types() {
        assert_eq!(sqlite_column_type("string"), "TEXT");
        assert_eq!(sqlite_column_type("int"), "INTEGER");
        assert_eq!(sqlite_column_type("float"), "REAL");
        assert_eq!(sqlite_column_type("bool"), "INTEGER");
        assert_eq!(sqlite_column_type("datetime"), "TEXT");
        assert_eq!(sqlite_column_type("richtext"), "TEXT");
        assert_eq!(sqlite_column_type("json"), "TEXT");
        assert_eq!(sqlite_column_type("id(User)"), "TEXT");
    }

    // -- Introspection tests --

    #[test]
    fn introspect_empty_db() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let snapshot = adapter.read_schema().unwrap();
        assert!(snapshot.tables.is_empty());
    }

    #[test]
    fn introspect_after_apply() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();
        let plan = adapter.plan_schema(&manifest).unwrap();
        adapter.apply_schema(&plan).unwrap();

        let snapshot = adapter.read_schema().unwrap();

        // Should have one table.
        assert_eq!(snapshot.tables.len(), 1);
        let user = &snapshot.tables[0];
        assert_eq!(user.name, "User");

        // id + 3 manifest fields = 4 columns.
        assert_eq!(user.columns.len(), 4);
        assert_eq!(user.columns[0].name, "id");
        assert!(user.columns[0].primary_key);
        assert_eq!(user.columns[1].name, "email");
        assert_eq!(user.columns[1].column_type, "TEXT");
        assert!(user.columns[1].notnull);
        assert_eq!(user.columns[2].name, "displayName");
        assert_eq!(user.columns[3].name, "age");
        assert!(!user.columns[3].notnull); // optional

        // Should have the by_email index.
        assert_eq!(user.indexes.len(), 1);
        assert_eq!(user.indexes[0].name, "User_by_email");
        assert_eq!(user.indexes[0].columns, vec!["email"]);
        assert!(user.indexes[0].unique);
    }

    #[test]
    fn introspect_multiple_tables() {
        let adapter = SqliteAdapter::in_memory().unwrap();

        let manifest = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "test".into(),
            version: "0.1.0".into(),
            entities: vec![
                ManifestEntity {
                    name: "Post".into(),
                    fields: vec![ManifestField {
                        name: "title".into(),
                        field_type: "string".into(),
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
                    }],
                    indexes: vec![],
                    relations: vec![],
                    search: None,
                    crdt: true,
                    sync: true,
                    ..Default::default()
                },
                ManifestEntity {
                    name: "User".into(),
                    fields: vec![ManifestField {
                        name: "email".into(),
                        field_type: "string".into(),
                        optional: false,
                        unique: true,
                        crdt: None,
                        server_only: false,
                        readonly: false,
                        default: None,
                        enum_values: None,
                        encrypted: false,
                        sync_omit: false,
                        max_length: None,
                        unsearchable: false,
                    }],
                    indexes: vec![],
                    relations: vec![],
                    search: None,
                    crdt: true,
                    sync: true,
                    ..Default::default()
                },
            ],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        };

        let plan = adapter.plan_schema(&manifest).unwrap();
        adapter.apply_schema(&plan).unwrap();

        let snapshot = adapter.read_schema().unwrap();

        // Sorted alphabetically.
        assert_eq!(snapshot.tables.len(), 2);
        assert_eq!(snapshot.tables[0].name, "Post");
        assert_eq!(snapshot.tables[1].name, "User");
    }

    #[test]
    fn introspect_after_add_field() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();
        let plan = adapter.plan_schema(&manifest).unwrap();
        adapter.apply_schema(&plan).unwrap();

        // Add a column.
        let add_plan = SchemaPlan {
            operations: vec![SchemaOperation::AddField {
                entity: "User".into(),
                field: FieldSpec {
                    name: "bio".into(),
                    field_type: "string".into(),
                    optional: true,
                    unique: false,
                    default: None,
                },
            }],
        };
        adapter.apply_schema(&add_plan).unwrap();

        let snapshot = adapter.read_schema().unwrap();
        let user = &snapshot.tables[0];

        // id + 3 original + 1 added = 5.
        assert_eq!(user.columns.len(), 5);
        assert!(user.columns.iter().any(|c| c.name == "bio"));
    }

    #[test]
    fn introspect_snapshot_is_deterministic() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();
        let plan = adapter.plan_schema(&manifest).unwrap();
        adapter.apply_schema(&plan).unwrap();

        let s1 = adapter.read_schema().unwrap();
        let s2 = adapter.read_schema().unwrap();
        assert_eq!(s1, s2);
    }

    // -- Live planning tests --

    #[test]
    fn plan_from_empty_db_creates_everything() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();

        let plan = adapter.plan_from_live(&manifest).unwrap();

        // Should create the table and its index.
        assert!(plan.operations.iter().any(|op| matches!(
            op,
            SchemaOperation::CreateEntity { name, .. } if name == "User"
        )));
        assert!(plan.operations.iter().any(|op| matches!(
            op,
            SchemaOperation::AddIndex { entity, name, .. } if entity == "User" && name == "by_email"
        )));
    }

    #[test]
    fn plan_from_fully_applied_db_is_noop() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();

        // Apply everything first.
        let initial = adapter.plan_from_live(&manifest).unwrap();
        adapter.apply_schema(&initial).unwrap();

        // Plan again — should be noop.
        let plan = adapter.plan_from_live(&manifest).unwrap();
        assert!(plan.is_empty(), "expected noop, got: {:?}", plan.operations);
    }

    #[test]
    fn plan_detects_missing_column() {
        let adapter = SqliteAdapter::in_memory().unwrap();

        // Create table with only email.
        adapter
            .conn
            .execute(
                "CREATE TABLE \"User\" (id TEXT PRIMARY KEY NOT NULL, email TEXT NOT NULL UNIQUE)",
                [],
            )
            .unwrap();

        let manifest = test_manifest();
        let plan = adapter.plan_from_live(&manifest).unwrap();

        // Should plan AddField for displayName and age.
        let add_fields: Vec<_> = plan
            .operations
            .iter()
            .filter(|op| matches!(op, SchemaOperation::AddField { .. }))
            .collect();
        assert_eq!(add_fields.len(), 2);
    }

    #[test]
    fn orphaned_not_null_column_heals_and_inserts_work() {
        // Regression: a column REMOVED from the manifest but still NOT
        // NULL in the live table rejected every insert ("NOT NULL
        // constraint failed"). The planner must emit an AlterField
        // relax and the SQLite rebuild must apply it without losing
        // data, indexes, or unique constraints.
        let adapter = SqliteAdapter::in_memory().unwrap();
        adapter
            .conn
            .execute(
                "CREATE TABLE \"User\" (id TEXT PRIMARY KEY NOT NULL, email TEXT NOT NULL UNIQUE, \
                 \"displayName\" TEXT NOT NULL, age INTEGER, \"isBot\" INTEGER NOT NULL)",
                [],
            )
            .unwrap();
        adapter
            .conn
            .execute("CREATE INDEX \"User_by_email\" ON \"User\" (email)", [])
            .unwrap();
        adapter
            .conn
            .execute(
                "INSERT INTO \"User\" (id, email, \"displayName\", age, \"isBot\") \
                 VALUES ('u1', 'a@b.c', 'Alice', 30, 1)",
                [],
            )
            .unwrap();

        // Manifest has no isBot field → planner must heal the orphan.
        let manifest = test_manifest();
        let plan = adapter.plan_from_live(&manifest).unwrap();
        assert!(
            plan.operations.iter().any(|op| matches!(
                op,
                SchemaOperation::AlterField { entity, target, .. }
                    if entity == "User" && target.name == "isBot" && target.optional
            )),
            "expected AlterField relaxing isBot, got: {:?}",
            plan.operations
        );
        adapter.apply_schema(&plan).unwrap();

        // The insert-breaking case: omit isBot entirely.
        adapter
            .conn
            .execute(
                "INSERT INTO \"User\" (id, email, \"displayName\", age) \
                 VALUES ('u2', 'x@y.z', 'Bob', 25)",
                [],
            )
            .unwrap();

        // Existing data survived the rebuild.
        let (email, is_bot): (String, i64) = adapter
            .conn
            .query_row(
                "SELECT email, \"isBot\" FROM \"User\" WHERE id = 'u1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(email, "a@b.c");
        assert_eq!(is_bot, 1);

        // UNIQUE on email survived the rebuild.
        let dup = adapter.conn.execute(
            "INSERT INTO \"User\" (id, email, \"displayName\") VALUES ('u3', 'a@b.c', 'Eve')",
            [],
        );
        assert!(
            dup.is_err(),
            "unique constraint on email was lost in rebuild"
        );

        // Explicit index survived the rebuild.
        let idx: i64 = adapter
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='User_by_email'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(idx, 1, "explicit index was lost in rebuild");

        // Healed plan is stable: planning again is a no-op (no rebuild loop).
        let again = adapter.plan_from_live(&manifest).unwrap();
        assert!(
            again.is_empty(),
            "healed schema must plan as noop, got: {:?}",
            again.operations
        );
    }

    #[test]
    fn orphaned_nullable_or_defaulted_columns_are_left_alone() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        // Orphans that can't break inserts: nullable, or NOT NULL with
        // a DEFAULT. Neither should trigger a table rebuild.
        adapter
            .conn
            .execute(
                "CREATE TABLE \"User\" (id TEXT PRIMARY KEY NOT NULL, email TEXT NOT NULL UNIQUE, \
                 \"displayName\" TEXT NOT NULL, age INTEGER, \
                 legacy TEXT, flagged INTEGER NOT NULL DEFAULT 0)",
                [],
            )
            .unwrap();

        let manifest = test_manifest();
        let plan = adapter.plan_from_live(&manifest).unwrap();
        assert!(
            !plan
                .operations
                .iter()
                .any(|op| matches!(op, SchemaOperation::AlterField { .. })),
            "harmless orphans must not trigger rebuilds, got: {:?}",
            plan.operations
        );
    }

    #[test]
    fn tightening_to_required_refuses_when_nulls_exist() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        adapter
            .conn
            .execute(
                "CREATE TABLE \"User\" (id TEXT PRIMARY KEY NOT NULL, email TEXT)",
                [],
            )
            .unwrap();
        adapter
            .conn
            .execute("INSERT INTO \"User\" (id, email) VALUES ('u1', NULL)", [])
            .unwrap();

        let err = adapter
            .rebuild_table_with_nullability("User", "email", false)
            .unwrap_err();
        assert_eq!(err.code, "SQLITE_ALTER_WOULD_VIOLATE");

        // And with the NULL backfilled, tightening succeeds.
        adapter
            .conn
            .execute("UPDATE \"User\" SET email = 'a@b.c' WHERE id = 'u1'", [])
            .unwrap();
        adapter
            .rebuild_table_with_nullability("User", "email", false)
            .unwrap();
        let nullable_insert = adapter
            .conn
            .execute("INSERT INTO \"User\" (id) VALUES ('u2')", []);
        assert!(
            nullable_insert.is_err(),
            "email should now be NOT NULL after tightening"
        );
    }

    #[test]
    fn plan_detects_missing_index() {
        let adapter = SqliteAdapter::in_memory().unwrap();

        // Create table with all columns but no index.
        adapter
            .conn
            .execute(
                "CREATE TABLE \"User\" (id TEXT PRIMARY KEY NOT NULL, email TEXT NOT NULL UNIQUE, \"displayName\" TEXT NOT NULL, age INTEGER)",
                [],
            )
            .unwrap();

        let manifest = test_manifest();
        let plan = adapter.plan_from_live(&manifest).unwrap();

        // Should plan AddIndex only.
        assert!(plan.operations.iter().any(|op| matches!(
            op,
            SchemaOperation::AddIndex { entity, name, .. } if entity == "User" && name == "by_email"
        )));
        assert!(!plan
            .operations
            .iter()
            .any(|op| matches!(op, SchemaOperation::CreateEntity { .. })));
    }

    // -- Migration history tests --

    fn push_meta(baseline: &str) -> PushMetadata<'_> {
        PushMetadata {
            manifest_version: 1,
            app_version: "0.1.0",
            baseline,
        }
    }

    fn history_count(adapter: &SqliteAdapter) -> i64 {
        adapter
            .conn
            .query_row(
                &format!("SELECT COUNT(*) FROM {}", quote_ident(HISTORY_TABLE)),
                [],
                |row| row.get(0),
            )
            .unwrap()
    }

    #[test]
    fn history_table_created_on_apply() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();
        let plan = adapter.plan_from_live(&manifest).unwrap();
        adapter
            .apply_with_history(&plan, &push_meta("live_sqlite"))
            .unwrap();

        let table_exists: i64 = adapter
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                [HISTORY_TABLE],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(table_exists, 1);
    }

    #[test]
    fn history_row_inserted_on_apply() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();
        let plan = adapter.plan_from_live(&manifest).unwrap();
        adapter
            .apply_with_history(&plan, &push_meta("live_sqlite"))
            .unwrap();

        assert_eq!(history_count(&adapter), 1);

        // Verify stored data.
        let (mv, av, baseline, op_count): (i64, String, String, i64) = adapter
            .conn
            .query_row(
                &format!(
                    "SELECT manifest_version, app_version, baseline, operation_count FROM {} LIMIT 1",
                    quote_ident(HISTORY_TABLE)
                ),
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(mv, 1);
        assert_eq!(av, "0.1.0");
        assert_eq!(baseline, "live_sqlite");
        assert_eq!(op_count, 2); // CreateEntity + AddIndex (Noop not counted)
    }

    #[test]
    fn noop_push_also_recorded() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();

        // First push creates tables.
        let plan1 = adapter.plan_from_live(&manifest).unwrap();
        adapter
            .apply_with_history(&plan1, &push_meta("live_sqlite"))
            .unwrap();

        // Second push is noop.
        let plan2 = adapter.plan_from_live(&manifest).unwrap();
        assert!(plan2.is_empty());
        adapter
            .apply_with_history(&plan2, &push_meta("live_sqlite"))
            .unwrap();

        // Both pushes recorded.
        assert_eq!(history_count(&adapter), 2);

        // Second row has 0 operations.
        let op_count: i64 = adapter
            .conn
            .query_row(
                &format!(
                    "SELECT operation_count FROM {} ORDER BY id DESC LIMIT 1",
                    quote_ident(HISTORY_TABLE)
                ),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(op_count, 0);
    }

    #[test]
    fn history_plan_json_is_valid() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();
        let plan = adapter.plan_from_live(&manifest).unwrap();
        adapter
            .apply_with_history(&plan, &push_meta("live_sqlite"))
            .unwrap();

        let plan_json: String = adapter
            .conn
            .query_row(
                &format!(
                    "SELECT plan_json FROM {} LIMIT 1",
                    quote_ident(HISTORY_TABLE)
                ),
                [],
                |row| row.get(0),
            )
            .unwrap();

        // Should be valid JSON.
        let parsed: serde_json::Value = serde_json::from_str(&plan_json).unwrap();
        assert!(parsed.get("operations").unwrap().is_array());
    }

    #[test]
    fn history_table_excluded_from_introspection() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();
        let plan = adapter.plan_from_live(&manifest).unwrap();
        adapter
            .apply_with_history(&plan, &push_meta("live_sqlite"))
            .unwrap();

        let snapshot = adapter.read_schema().unwrap();
        assert!(!snapshot.tables.iter().any(|t| t.name.starts_with("_pylon")));
    }

    // -- read_history tests --

    #[test]
    fn read_history_empty_db() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let entries = adapter.read_history(None).unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn read_history_after_one_push() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();
        let plan = adapter.plan_from_live(&manifest).unwrap();
        adapter
            .apply_with_history(&plan, &push_meta("live_sqlite"))
            .unwrap();

        let entries = adapter.read_history(None).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].manifest_version, 1);
        assert_eq!(entries[0].app_version, "0.1.0");
        assert_eq!(entries[0].baseline, "live_sqlite");
        assert_eq!(entries[0].operation_count, 2); // CreateEntity + AddIndex
    }

    #[test]
    fn read_history_after_noop_push() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();

        let plan1 = adapter.plan_from_live(&manifest).unwrap();
        adapter
            .apply_with_history(&plan1, &push_meta("live_sqlite"))
            .unwrap();

        let plan2 = adapter.plan_from_live(&manifest).unwrap();
        adapter
            .apply_with_history(&plan2, &push_meta("live_sqlite"))
            .unwrap();

        let entries = adapter.read_history(None).unwrap();
        assert_eq!(entries.len(), 2);
        // Newest first.
        assert_eq!(entries[0].operation_count, 0);
        assert_eq!(entries[1].operation_count, 2);
    }

    #[test]
    fn read_history_newest_first() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();

        let plan = adapter.plan_from_live(&manifest).unwrap();
        adapter
            .apply_with_history(
                &plan,
                &PushMetadata {
                    manifest_version: 1,
                    app_version: "0.1.0",
                    baseline: "first",
                },
            )
            .unwrap();

        // Small delay not needed — timestamps have nanosecond precision.
        let plan2 = adapter.plan_from_live(&manifest).unwrap();
        adapter
            .apply_with_history(
                &plan2,
                &PushMetadata {
                    manifest_version: 1,
                    app_version: "0.2.0",
                    baseline: "second",
                },
            )
            .unwrap();

        let entries = adapter.read_history(None).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].baseline, "second");
        assert_eq!(entries[1].baseline, "first");
    }

    #[test]
    fn read_history_with_limit() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();

        // Push twice.
        let plan1 = adapter.plan_from_live(&manifest).unwrap();
        adapter
            .apply_with_history(&plan1, &push_meta("live_sqlite"))
            .unwrap();
        let plan2 = adapter.plan_from_live(&manifest).unwrap();
        adapter
            .apply_with_history(&plan2, &push_meta("live_sqlite"))
            .unwrap();

        let all = adapter.read_history(None).unwrap();
        assert_eq!(all.len(), 2);

        let limited = adapter.read_history(Some(1)).unwrap();
        assert_eq!(limited.len(), 1);
    }

    #[test]
    fn read_history_entry_by_id() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();

        let plan = adapter.plan_from_live(&manifest).unwrap();
        adapter
            .apply_with_history(&plan, &push_meta("live_sqlite"))
            .unwrap();

        let entries = adapter.read_history(None).unwrap();
        let id = &entries[0].id;

        let entry = adapter.read_history_entry(id).unwrap().unwrap();
        assert_eq!(&entry.id, id);
        assert_eq!(entry.operation_count, 2);
    }

    #[test]
    fn read_history_entry_missing_id() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let result = adapter.read_history_entry("nonexistent").unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn history_entry_has_parsed_plan() {
        let adapter = SqliteAdapter::in_memory().unwrap();
        let manifest = test_manifest();

        let plan = adapter.plan_from_live(&manifest).unwrap();
        adapter
            .apply_with_history(&plan, &push_meta("live_sqlite"))
            .unwrap();

        let entries = adapter.read_history(None).unwrap();
        let entry = &entries[0];

        // plan should be parsed from plan_json.
        assert!(entry.plan.is_some());
        let parsed_plan = entry.plan.as_ref().unwrap();
        assert!(!parsed_plan.operations.is_empty());

        // plan_json should still be present as raw string.
        assert!(!entry.plan_json.is_empty());
    }
}
