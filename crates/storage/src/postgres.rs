use crate::{FieldSpec, SchemaOperation, SchemaPlan, StorageAdapter, StorageError};
use pylon_kernel::AppManifest;

// ---------------------------------------------------------------------------
// Type mapping: manifest field types -> PostgreSQL column types
//
//   string    -> TEXT
//   int       -> BIGINT   (64-bit, like SQLite's INTEGER; a Postgres
//                          INTEGER is 32-bit and overflowed at 2^31)
//   float     -> DOUBLE PRECISION
//   bool      -> BOOLEAN
//   datetime  -> TIMESTAMPTZ
//   richtext  -> TEXT
//   id(...)   -> TEXT
// ---------------------------------------------------------------------------

fn pg_column_type(field_type: &str) -> &'static str {
    match field_type {
        "string" => "TEXT",
        "int" => "BIGINT",
        "float" => "DOUBLE PRECISION",
        "bool" => "BOOLEAN",
        "datetime" => "TIMESTAMPTZ",
        "richtext" => "TEXT",
        // Serialized JSON as TEXT, symmetric with SQLite — parse-back
        // happens at the read boundary keyed off the manifest. (JSONB
        // would also need a JsonParam variant + binary encoding; a
        // later migration can move the column type without changing
        // the wire shape.)
        "json" => "TEXT",
        // Packed little-endian f32 array, symmetric with SQLite's BLOB.
        // Serialize/parse at the read/write boundary keyed off the
        // manifest, like `json`.
        _ if field_type.starts_with("vector(") => "BYTEA",
        _ if field_type.starts_with("id(") => "TEXT",
        _ => "TEXT",
    }
}

/// True when a manifest `int` field sits on a live 32-bit column. Pylon
/// created `int` fields as INTEGER before it created them as BIGINT; the
/// planner widens those columns in place. `live_type` is the
/// information_schema spelling ("integer"), so a SQLite snapshot
/// ("INTEGER", already 64-bit) never matches.
pub fn needs_int_widening(field_type: &str, live_type: &str) -> bool {
    field_type == "int" && live_type == "integer"
}

// ---------------------------------------------------------------------------
// Identifier quoting
// ---------------------------------------------------------------------------

/// Quote a SQL identifier, escaping embedded double-quotes by doubling them.
///
/// PostgreSQL standard: `"foo""bar"` represents the identifier `foo"bar`.
pub(crate) fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Public re-export for sibling modules (e.g. `pg_tx_store`) that need
/// to build SQL strings against the same dialect rules. Keeping the
/// crate-private function untouched preserves the existing call sites
/// inside this module.
#[cfg(feature = "postgres-live")]
pub fn quote_ident_pub(name: &str) -> String {
    quote_ident(name)
}

/// Render a timestamp read from Postgres in the stored `datetime` form
/// (`pylon_kernel::util::canonical_datetime`): UTC, always three
/// fractional digits (`2026-04-29T14:28:34.500Z`). The runtime writes that
/// form on SQLite too, so both backends return the same string for the
/// same value and string order is time order.
#[cfg(feature = "postgres-live")]
pub(crate) fn format_timestamp(dt: chrono::DateTime<chrono::Utc>) -> String {
    dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Public re-export of [`live::row_to_json`] for sibling modules. Used
/// by `pg_tx_store` so transactional reads return rows in the same
/// JSON shape as the non-transactional path.
#[cfg(feature = "postgres-live")]
pub fn row_to_json_pub(row: &postgres::Row) -> serde_json::Value {
    live::row_to_json(row)
}

/// Public re-export of the filter builder so the in-tx PgTxStore can
/// reuse the same operator surface ($eq, $like, $in, $order, $limit,
/// $offset, $not, $gt, $gte, $lt, $lte) as the non-tx path. Returns
/// `(sql, params)` ready to feed to either `client.query` or
/// `transaction.query`.
#[cfg(feature = "postgres-live")]
pub fn build_query_filtered_sql_pub(
    entity: &str,
    filter: &serde_json::Value,
    valid_columns: &[String],
) -> Result<(String, Vec<JsonParam>), StorageError> {
    live::LivePostgresAdapter::build_query_filtered_sql(entity, filter, valid_columns)
}

/// The `SELECT COUNT(*)` statement for every row that matches `filter`: no
/// order, limit or offset. Same operators as
/// [`build_query_filtered_sql_pub`].
#[cfg(feature = "postgres-live")]
pub fn build_count_matching_sql_pub(
    entity: &str,
    filter: &serde_json::Value,
    valid_columns: &[String],
) -> Result<(String, Vec<JsonParam>), StorageError> {
    live::LivePostgresAdapter::build_filtered_sql(entity, filter, valid_columns, true)
}

/// The `SELECT EXISTS(SELECT 1 FROM ...)` statement for whether at least one
/// row matches `filter`, preserving any caller-supplied `$limit` and defaulting
/// to `$limit: 1` when omitted. Same operators as
/// [`build_query_filtered_sql_pub`].
#[cfg(feature = "postgres-live")]
pub fn build_exists_matching_sql_pub(
    entity: &str,
    filter: &serde_json::Value,
    valid_columns: &[String],
) -> Result<(String, Vec<JsonParam>), StorageError> {
    live::LivePostgresAdapter::build_exists_matching_sql(entity, filter, valid_columns)
}

/// Public re-export of the aggregate builder. Returns
/// `(sql, params, column_names)` — the column_names list drives the
/// per-row projection in `aggregate_rows_to_json_pub`.
#[cfg(feature = "postgres-live")]
pub fn build_aggregate_sql_pub(
    entity: &str,
    spec: &serde_json::Value,
    valid_columns: &[String],
) -> Result<(String, Vec<JsonParam>, Vec<String>), StorageError> {
    live::LivePostgresAdapter::build_aggregate_sql(entity, spec, valid_columns)
}

/// Public re-export of the post-processing helper that converts raw
/// aggregate `Row`s into the `{ rows: [{...}] }` JSON shape.
#[cfg(feature = "postgres-live")]
pub fn aggregate_rows_to_json_pub(
    rows: &[postgres::Row],
    column_names: &[String],
) -> Result<serde_json::Value, StorageError> {
    live::aggregate_rows_to_json(rows, column_names)
}

// ---------------------------------------------------------------------------
// SQL generation
// ---------------------------------------------------------------------------

/// Generate a Postgres CREATE TABLE statement.
pub fn create_table_sql(entity_name: &str, fields: &[FieldSpec]) -> String {
    let mut columns = vec!["id TEXT PRIMARY KEY NOT NULL".to_string()];

    for field in fields {
        let col_type = pg_column_type(&field.field_type);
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

/// Generate a Postgres ALTER TABLE ADD COLUMN statement.
///
/// Honors `required: true` on scalar types by emitting both
/// `NOT NULL` AND a sensible DEFAULT so the migration succeeds on
/// tables with existing rows (Postgres requires either NULLABLE or
/// a DEFAULT when adding a NOT NULL column to a non-empty table).
/// Reference types (`id(X)`) can't have a sensible default — for
/// those required fields we fall back to nullable with a logged
/// warning so the operator knows to write a real backfill.
///
/// Defaults per scalar type:
///   - string / richtext           → ''
///   - int                         → 0
///   - float                       → 0
///   - bool                        → false
///   - datetime                    → '1970-01-01T00:00:00Z'::TIMESTAMPTZ
///                                   (deterministic sentinel; app
///                                    should treat as "unset" and
///                                    backfill at its own pace)
///   - id(X) when required         → NULLABLE (operator backfills)
///   - any type when optional      → NULLABLE
pub fn add_column_sql(entity_name: &str, field: &FieldSpec) -> String {
    let col_type = pg_column_type(&field.field_type);
    let unique = if field.unique { " UNIQUE" } else { "" };
    let null_default = pg_add_column_null_default(field);
    format!(
        "ALTER TABLE {} ADD COLUMN {} {}{}{}",
        quote_ident(entity_name),
        quote_ident(&field.name),
        col_type,
        null_default,
        unique
    )
}

/// Decide the NOT NULL + DEFAULT suffix for an ADD COLUMN statement.
/// Returns the empty string for nullable / unsupported-default-shape
/// fields; returns ` NOT NULL DEFAULT <expr>` for required scalar
/// types. Reference types (`id(X)`) get the empty string AND log a
/// warning so the operator knows the migration left the column
/// nullable.
fn pg_add_column_null_default(field: &FieldSpec) -> String {
    // A declared `.default(value)` fills the rows that already exist.
    if let Some(value) = &field.default {
        match crate::default_literal(&field.field_type, value, crate::SqlDialect::Postgres) {
            Some(lit) if field.optional => return format!(" DEFAULT {lit}"),
            Some(lit) => return format!(" NOT NULL DEFAULT {lit}"),
            None => tracing::warn!(
                "[pg-migrate] field {} default {} does not fit type {}; existing rows get the type's zero value",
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
        "string" | "richtext" => Some("''"),
        "int" => Some("0"),
        "float" => Some("0"),
        "bool" => Some("FALSE"),
        "datetime" => Some("'1970-01-01T00:00:00Z'::TIMESTAMPTZ"),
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
            // Reference-typed required fields can't default to
            // anything sensible (no valid foreign id to point at).
            // Emit a nullable column and surface the gap loudly so
            // the operator writes a real backfill instead of being
            // surprised at runtime when the column is unexpectedly
            // nullable.
            tracing::warn!(
                "[pg-migrate] field {} is required + reference-typed ({}); ADD COLUMN emitted as NULLABLE — write a backfill + ALTER COLUMN SET NOT NULL to make it required on existing rows",
                field.name,
                field.field_type
            );
            String::new()
        }
    }
}

/// Generate a Postgres CREATE INDEX statement. When `where_clause` is
/// `Some`, emits a partial index — Postgres calls this a "partial
/// index" and uses identical `CREATE [UNIQUE] INDEX … WHERE` syntax
/// to SQLite. Predicate is passed through verbatim; do NOT
/// interpolate user input.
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

// ---------------------------------------------------------------------------
// PostgresAdapter — planning-only adapter
// ---------------------------------------------------------------------------

/// A Postgres storage adapter. Currently supports planning only.
/// No live connection — SQL generation and planning from manifest.
pub struct PostgresAdapter;

impl StorageAdapter for PostgresAdapter {
    fn plan_schema(&self, target: &AppManifest) -> Result<SchemaPlan, StorageError> {
        // Plan from empty baseline.
        let mut operations = Vec::new();

        for entity in &target.entities {
            let fields: Vec<FieldSpec> = entity
                .fields
                .iter()
                .map(|f| FieldSpec {
                    name: f.name.clone(),
                    field_type: f.field_type.clone(),
                    optional: f.optional,
                    unique: f.unique,
                    default: None,
                })
                .collect();

            operations.push(SchemaOperation::CreateEntity {
                name: entity.name.clone(),
                fields,
            });

            for index in &entity.indexes {
                operations.push(SchemaOperation::AddIndex {
                    entity: entity.name.clone(),
                    name: index.name.clone(),
                    fields: index.fields.clone(),
                    unique: index.unique,
                    where_clause: index.where_clause.clone(),
                });
            }
        }

        if operations.is_empty() {
            operations.push(SchemaOperation::Noop);
        }

        Ok(SchemaPlan { operations })
    }

    // apply_schema intentionally not implemented — uses default trait error.
}

/// Generate all SQL statements for a plan, in order.
/// Useful for dry-run preview of what Postgres DDL would be executed.
pub fn plan_to_sql(plan: &SchemaPlan) -> Result<Vec<String>, StorageError> {
    let mut statements = Vec::new();

    for op in &plan.operations {
        match op {
            SchemaOperation::CreateEntity { name, fields } => {
                statements.push(create_table_sql(name, fields));
            }
            SchemaOperation::AddField { entity, field } => {
                statements.push(add_column_sql(entity, field));
            }
            SchemaOperation::AlterField {
                entity,
                previous,
                target,
            } => {
                // Only nullable transitions today. SET / DROP NOT NULL is
                // safe on a populated table when going from required →
                // optional (existing rows already satisfy NOT NULL); the
                // reverse direction (optional → required) succeeds only
                // if every row has a non-null value, which the planner
                // has no way to know — Postgres will fail the migration
                // if it can't and the operator gets a clear error from
                // the apply step.
                if needs_int_widening(&target.field_type, &previous.field_type) {
                    // Widening INTEGER to BIGINT keeps every value. Postgres
                    // rewrites the table under an ACCESS EXCLUSIVE lock, once.
                    statements.push(format!(
                        "ALTER TABLE {} ALTER COLUMN {} TYPE BIGINT",
                        quote_ident(entity),
                        quote_ident(&target.name)
                    ));
                }
                if previous.optional && !target.optional {
                    statements.push(format!(
                        "ALTER TABLE {} ALTER COLUMN {} SET NOT NULL",
                        quote_ident(entity),
                        quote_ident(&target.name)
                    ));
                } else if !previous.optional && target.optional {
                    statements.push(format!(
                        "ALTER TABLE {} ALTER COLUMN {} DROP NOT NULL",
                        quote_ident(entity),
                        quote_ident(&target.name)
                    ));
                }
                // Nothing emitted when neither nullable nor type changed
                // — falls through silently. AlterField with no actual
                // shape change shouldn't happen in practice (the planner
                // only emits it on real drift), but guard against
                // emitting empty SQL just in case.
            }
            SchemaOperation::AddIndex {
                entity,
                name,
                fields,
                unique,
                where_clause,
            } => {
                statements.push(create_index_sql(
                    entity,
                    name,
                    fields,
                    *unique,
                    where_clause.as_deref(),
                ));
            }
            SchemaOperation::RemoveIndex { entity, name } => {
                // Dropping an index is non-destructive (queries that
                // used it just fall back to seq scan) and idempotent
                // when guarded with IF EXISTS — safe to run from the
                // auto-migrate boot path.
                //
                // `name` is the logical (manifest-side) name; the DB
                // stores it prefixed with `<entity>_` to match the
                // namespace AddIndex creates.
                //
                // Emit BOTH a DROP CONSTRAINT (for constraint-backed
                // indexes — PG refuses `DROP INDEX` on those with
                // `ERROR: cannot drop index because constraint requires
                // it`) and a fallback `DROP INDEX IF EXISTS` (for
                // standalone indexes). Both are idempotent with IF
                // EXISTS guards. v0.3.95 also filters constraint-backed
                // indexes out of the snapshot so this path should never
                // see them — this is defense-in-depth.
                let full = format!("{}_{}", entity, name);
                statements.push(format!(
                    "ALTER TABLE {} DROP CONSTRAINT IF EXISTS {} CASCADE",
                    quote_ident(entity),
                    quote_ident(&full)
                ));
                statements.push(format!("DROP INDEX IF EXISTS {}", quote_ident(&full)));
            }
            SchemaOperation::CreateSearchIndex { entity, config } => {
                #[cfg(feature = "postgres-live")]
                {
                    statements.extend(crate::pg_search::create_search_index_sql(entity, config));
                }
                statements.push(crate::search::create_index_state_table_sql().to_string());
                statements.push(crate::search::clear_index_state_sql(entity));
                #[cfg(not(feature = "postgres-live"))]
                {
                    let _ = (entity, config);
                    return Err(StorageError {
                        code: "PG_SEARCH_FEATURE_OFF".into(),
                        message: "CreateSearchIndex requires the `postgres-live` feature".into(),
                    });
                }
            }
            SchemaOperation::RemoveSearchIndex { entity } => {
                statements.push(crate::search::create_index_state_table_sql().to_string());
                statements.push(crate::search::clear_index_state_sql(entity));
                // Without the original config we don't know which
                // facet/sort indexes were created. Drop the FTS table
                // and the GIN index by their fixed names; per-field
                // facet/sort indexes are dropped automatically by the
                // entity DROP path. Operators removing search via
                // schema diff will see leftover indexes only if the
                // entity table itself still exists — at which point
                // the next CREATE INDEX IF NOT EXISTS catches up.
                //
                // quote_ident on the synthetic table/index names so a
                // malicious entity name with embedded `"` can't break
                // out of the identifier.
                statements.push(format!(
                    "DROP TABLE IF EXISTS {} CASCADE",
                    quote_ident(&format!("_fts_{entity}"))
                ));
                statements.push(format!(
                    "DROP INDEX IF EXISTS {}",
                    quote_ident(&format!("{entity}_fts_gin"))
                ));
            }
            SchemaOperation::Noop => {}
            other => {
                return Err(StorageError {
                    code: "PG_OP_UNSUPPORTED".into(),
                    message: format!("Operation not supported by Postgres adapter: {other:?}"),
                });
            }
        }
    }

    Ok(statements)
}

// ---------------------------------------------------------------------------
// Schema fingerprint — the reason a deploy is not a database event
// ---------------------------------------------------------------------------

/// Table holding the fingerprint of the manifest last applied to this database.
pub const SCHEMA_STATE_DDL: &str = "\
    CREATE TABLE IF NOT EXISTS _pylon_schema_state( \
        id integer PRIMARY KEY, \
        fingerprint text NOT NULL, \
        pylon_version text NOT NULL, \
        applied_at timestamptz NOT NULL DEFAULT now())";

/// Fingerprint of everything about a manifest that can change the DATABASE.
///
/// `pylon start` reflects the live schema on every boot to diff it against the
/// manifest, and that reflection is brutally expensive on Postgres: measured on
/// a real deployment, `INTROSPECT_COLUMNS_SQL` read **8.2 million rows to
/// return 16 thousand** (a correlated `information_schema.table_constraints`
/// subquery per column, per table), and the index query another 930k. At 33
/// tables that is one reflection per boot, and 48 boots in a day — sixteen of
/// them ordinary deploys — pinned a small primary at 100% CPU until it stopped
/// accepting connections and the app, which fails closed on a bad DATABASE_URL,
/// could no longer boot at all. Deploying should not be able to do that.
///
/// So: hash the manifest's schema-relevant shape, store it after a successful
/// apply, and on the next boot compare hashes instead of interrogating the
/// catalog. Identical manifest → one indexed SELECT and no reflection.
///
/// Covers entity names, every field's name/type/optionality/uniqueness/default,
/// and every index — the inputs the plan is derived from. NOT policies,
/// functions or routes: those never emit DDL, and including them would re-
/// reflect on deploys that cannot possibly have changed the schema, which is
/// exactly the cost being removed.
///
/// The pylon version is mixed in deliberately. If a release changes how a field
/// type maps to a column, the same manifest must be re-planned once on the new
/// binary rather than skipped because its hash matches.
pub fn schema_fingerprint(manifest: &AppManifest) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(env!("CARGO_PKG_VERSION").as_bytes());
    h.update([0x1f]);
    // Sort so map/vec ordering in the manifest can't produce a different hash
    // for an identical schema — a spurious mismatch costs a full reflection.
    let mut entities: Vec<_> = manifest.entities.iter().collect();
    entities.sort_by(|a, b| a.name.cmp(&b.name));
    for e in entities {
        h.update(e.name.as_bytes());
        h.update([0x1e]);
        let mut fields: Vec<_> = e.fields.iter().collect();
        fields.sort_by(|a, b| a.name.cmp(&b.name));
        for f in fields {
            h.update(f.name.as_bytes());
            h.update([0x1d]);
            h.update(f.field_type.as_bytes());
            h.update([
                u8::from(f.optional),
                u8::from(f.unique),
                // A default changes the column definition.
                u8::from(f.default.is_some()),
            ]);
            h.update([0x1d]);
        }
        let mut indexes: Vec<_> = e.indexes.iter().collect();
        indexes.sort_by(|a, b| a.name.cmp(&b.name));
        for i in indexes {
            h.update(i.name.as_bytes());
            h.update([u8::from(i.unique)]);
            for c in &i.fields {
                h.update(c.as_bytes());
                h.update([0x1c]);
            }
        }
    }
    format!("{:x}", h.finalize())
}

// ---------------------------------------------------------------------------
// Introspection SQL helpers
//
// These generate the SQL queries that a live Postgres connection would run
// to read the current schema. No connection required — just SQL strings.
// ---------------------------------------------------------------------------

/// SQL to list user tables in the public schema.
pub const INTROSPECT_TABLES_SQL: &str = "\
    SELECT table_name \
    FROM information_schema.tables \
    WHERE table_schema = 'public' \
      AND table_type = 'BASE TABLE' \
      AND table_name NOT LIKE '_pylon_%' \
    ORDER BY table_name";

/// SQL to list columns for a given table.
/// Use with parameter: table_name.
pub const INTROSPECT_COLUMNS_SQL: &str = "\
    SELECT column_name, data_type, is_nullable, \
           (SELECT COUNT(*) FROM information_schema.table_constraints tc \
            JOIN information_schema.key_column_usage kcu \
              ON tc.constraint_name = kcu.constraint_name \
            WHERE tc.table_name = c.table_name \
              AND kcu.column_name = c.column_name \
              AND tc.constraint_type = 'PRIMARY KEY') as is_pk, \
           (column_default IS NOT NULL) as has_default \
    FROM information_schema.columns c \
    WHERE table_schema = 'public' AND table_name = $1 \
    ORDER BY ordinal_position";

/// SQL to list indexes for a given table. Returns one row per index
/// with: index_name, is_unique, columns array, and the partial-index
/// WHERE predicate (NULL for full-table indexes). The predicate is
/// rendered through pg_get_expr so it comes back in canonical form
/// (`(plan = 'hobby'::text)`) — the planner normalises that against
/// the manifest's raw form before deciding the index has drifted.
///
/// Constraint-backed indexes (the auto-generated `<table>_<col>_key`
/// PG creates to back a column-level `UNIQUE` declaration) are
/// EXCLUDED. They aren't standalone indexes from Pylon's perspective —
/// they're a side effect of field-level `unique: true` in the manifest.
/// Pre-0.3.95 the snapshot pulled them in alongside real indexes; the
/// diff then saw them in the live schema but not in the manifest's
/// (empty) index list and emitted `DROP INDEX User_email_key`, which
/// PG refuses because the index backs a constraint. Result: every
/// migration after the first failed silently on that statement and
/// every subsequent ADD COLUMN / CREATE INDEX in the same plan was
/// skipped. The LEFT JOIN on pg_constraint catches both UNIQUE
/// constraint indexes (contype='u') and primary-key indexes (already
/// filtered via `indisprimary`, but redundant guard is cheap).
pub const INTROSPECT_INDEXES_SQL: &str = "\
    SELECT i.relname as index_name, \
           ix.indisunique as is_unique, \
           array_agg(a.attname ORDER BY array_position(ix.indkey, a.attnum)) as columns, \
           pg_get_expr(ix.indpred, ix.indrelid) as where_clause \
    FROM pg_index ix \
    JOIN pg_class t ON t.oid = ix.indrelid \
    JOIN pg_class i ON i.oid = ix.indexrelid \
    JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = ANY(ix.indkey) \
    JOIN pg_namespace n ON n.oid = t.relnamespace \
    LEFT JOIN pg_constraint pc ON pc.conindid = ix.indexrelid AND pc.contype IN ('u', 'p') \
    WHERE n.nspname = 'public' \
      AND t.relname = $1 \
      AND NOT ix.indisprimary \
      AND pc.oid IS NULL \
    GROUP BY i.relname, ix.indisunique, ix.indpred, ix.indrelid \
    ORDER BY i.relname";

/// Plan from a snapshot (reuses the shared plan_from_snapshot).
/// This allows Postgres to plan incrementally once introspection data is available.
pub fn plan_from_snapshot(snapshot: &crate::SchemaSnapshot, target: &AppManifest) -> SchemaPlan {
    crate::plan_from_snapshot(snapshot, target)
}

// ---------------------------------------------------------------------------
// CRUD SQL generation helpers (used by live adapter, testable without a DB)
// ---------------------------------------------------------------------------

pub use pylon_kernel::util::generate_id;

/// Convert a JSON value to its string representation for use as a SQL parameter.
///
/// Kept for back-compat with callers that need a textual fallback (e.g.
/// human-readable logs). New code should bind through [`JsonParam`] so
/// integers/booleans/nulls reach Postgres in their typed form instead of
/// collapsing to TEXT, which the driver can't coerce into INTEGER /
/// BOOLEAN / TIMESTAMPTZ columns and which silently turns JSON `null`
/// into an empty string for FK columns.
pub fn json_value_to_string(val: &serde_json::Value) -> String {
    match val {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// A typed wrapper around a JSON scalar that implements
/// [`postgres::types::ToSql`] for INSERT/UPDATE parameters.
///
/// The previous implementation passed every value as `String`, which broke
/// non-text columns (the postgres driver can't bind a string literal into
/// an INTEGER / BOOLEAN / TIMESTAMPTZ slot) and silently turned JSON
/// `null` into the empty string for nullable FKs (so `unlink` left
/// dangling `""` references instead of NULL). `JsonParam` carries the
/// JSON variant tag through to `to_sql` so the driver can pick the
/// correct binary representation per column type.
///
/// JSON arrays/objects collapse to their JSON-string form (TEXT) — the
/// runtime layer doesn't currently model array/object columns at the
/// manifest level on Postgres, so anything that lands here came from
/// caller-supplied prose that's expected to fit into a TEXT column.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonParam {
    Null,
    Text(String),
    Int(i64),
    Float(f64),
    Bool(bool),
}

impl JsonParam {
    /// Lift a `serde_json::Value` into the typed parameter form. Numbers
    /// that fit `i64` go through as Int; everything else goes through as
    /// Float to preserve fractional / large-magnitude values.
    pub fn from_json(val: &serde_json::Value) -> Self {
        match val {
            serde_json::Value::Null => JsonParam::Null,
            serde_json::Value::String(s) => JsonParam::Text(s.clone()),
            serde_json::Value::Bool(b) => JsonParam::Bool(*b),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    JsonParam::Int(i)
                } else if let Some(f) = n.as_f64() {
                    JsonParam::Float(f)
                } else {
                    JsonParam::Text(n.to_string())
                }
            }
            other => JsonParam::Text(other.to_string()),
        }
    }
}

#[cfg(feature = "postgres-live")]
fn out_of_range(value: f64, column: &str) -> Box<dyn std::error::Error + Sync + Send> {
    format!("value {value} is out of range for a {column} column").into()
}

#[cfg(feature = "postgres-live")]
impl postgres::types::ToSql for JsonParam {
    fn to_sql(
        &self,
        ty: &postgres::types::Type,
        out: &mut bytes::BytesMut,
    ) -> Result<postgres::types::IsNull, Box<dyn std::error::Error + Sync + Send>> {
        use postgres::types::Type;

        // Null binds as SQL NULL regardless of the column's declared
        // type — the postgres driver treats `IsNull::Yes` as a null
        // value of the requested type.
        if matches!(self, JsonParam::Null) {
            return Ok(postgres::types::IsNull::Yes);
        }

        // Match each JsonParam variant against the COLUMN's declared
        // type so the binary encoding actually fits the target slot.
        // Postgres rejects "binary data of wrong size" if you bind an
        // `i64` (BIGINT, 8 bytes) into an INTEGER (4 bytes) — which is
        // exactly what the previous "everything is a String" path did
        // on every non-TEXT column.
        match (self, ty) {
            (JsonParam::Bool(b), &Type::BOOL) => b.to_sql(ty, out),

            // Out-of-range values are an error, never a wrap: `as i32` turned
            // 2_500_000_000 into a negative number and stored it without a
            // word (the Stack0 Cloud usage ledger, 2026-09).
            (JsonParam::Int(n), &Type::INT2) => i16::try_from(*n)
                .map_err(|_| out_of_range(*n as f64, "SMALLINT"))?
                .to_sql(ty, out),
            (JsonParam::Int(n), &Type::INT4) => i32::try_from(*n)
                .map_err(|_| out_of_range(*n as f64, "INTEGER"))?
                .to_sql(ty, out),
            (JsonParam::Int(n), &Type::INT8) => n.to_sql(ty, out),
            (JsonParam::Int(n), &Type::FLOAT4) => (*n as f32).to_sql(ty, out),
            (JsonParam::Int(n), &Type::FLOAT8) => (*n as f64).to_sql(ty, out),

            (JsonParam::Float(f), &Type::FLOAT4) => (*f as f32).to_sql(ty, out),
            (JsonParam::Float(f), &Type::FLOAT8) => f.to_sql(ty, out),
            (JsonParam::Float(f), &Type::INT4) => {
                if !(f.is_finite() && *f >= i32::MIN as f64 && *f <= i32::MAX as f64) {
                    return Err(out_of_range(*f, "INTEGER"));
                }
                (*f as i32).to_sql(ty, out)
            }
            (JsonParam::Float(f), &Type::INT8) => {
                // i64::MAX as f64 rounds up to 2^63, so the bound is exclusive.
                if !(f.is_finite() && *f >= i64::MIN as f64 && *f < i64::MAX as f64) {
                    return Err(out_of_range(*f, "BIGINT"));
                }
                (*f as i64).to_sql(ty, out)
            }

            (JsonParam::Text(s), &Type::TEXT)
            | (JsonParam::Text(s), &Type::VARCHAR)
            | (JsonParam::Text(s), &Type::BPCHAR)
            | (JsonParam::Text(s), &Type::NAME) => s.to_sql(ty, out),
            (JsonParam::Text(s), &Type::TIMESTAMPTZ) => {
                // The runtime models datetimes as ISO 8601 strings
                // (`pylon_kernel::util::now_iso` shape, plus
                // user-supplied RFC 3339). Postgres's TIMESTAMPTZ
                // binary wire format is `i64` microseconds since
                // 2000-01-01 UTC — NOT the bytes of an ISO string.
                // The previous impl bound via `&str::to_sql(TIMESTAMPTZ, ...)`,
                // which advertised TIMESTAMPTZ format but wrote raw
                // ASCII; Postgres rejected with "incorrect binary
                // data format in bind parameter N". This was the
                // OAuth-callback failure mode on pylon-cloud
                // (User.createdAt). Parse via chrono and let the
                // postgres crate's `with-chrono-0_4` ToSql impl
                // emit the proper binary format.
                let dt = chrono::DateTime::parse_from_rfc3339(s)
                    .map_err(|e| format!("invalid TIMESTAMPTZ string {s:?}: {e}"))?
                    .with_timezone(&chrono::Utc);
                dt.to_sql(ty, out)
            }
            (JsonParam::Text(s), &Type::TIMESTAMP) => {
                // TIMESTAMP (no timezone) — same conversion shape but
                // bind as NaiveDateTime so chrono picks the right
                // binary encoding for the column.
                let dt = chrono::DateTime::parse_from_rfc3339(s)
                    .map_err(|e| format!("invalid TIMESTAMP string {s:?}: {e}"))?
                    .with_timezone(&chrono::Utc)
                    .naive_utc();
                dt.to_sql(ty, out)
            }
            (JsonParam::Text(s), &Type::DATE) => {
                let dt = chrono::DateTime::parse_from_rfc3339(s)
                    .map_err(|e| format!("invalid DATE string {s:?}: {e}"))?
                    .with_timezone(&chrono::Utc)
                    .date_naive();
                dt.to_sql(ty, out)
            }
            (JsonParam::Text(s), &Type::BYTEA) => {
                // BYTEA columns only come from `vector(dims)` fields. The
                // runtime pre-serializes the number array to its JSON text
                // (see `serialize_json_fields_for_storage`); parse it back
                // and bind the packed little-endian f32 bytes. The literal
                // "null" clears an optional embedding.
                if s == "null" {
                    return Ok(postgres::types::IsNull::Yes);
                }
                let parsed: serde_json::Value = serde_json::from_str(s)
                    .map_err(|e| format!("invalid vector value for BYTEA column: {e}"))?;
                let arr = parsed
                    .as_array()
                    .ok_or("vector value for BYTEA column must be a number array")?;
                let mut floats: Vec<f32> = Vec::with_capacity(arr.len());
                for v in arr {
                    let f = v
                        .as_f64()
                        .ok_or("vector value contains a non-number element")?;
                    floats.push(f as f32);
                }
                crate::vector::pack_f32(&floats).to_sql(ty, out)
            }

            // Cross-type fallback: render as text and bind into a TEXT
            // slot, OR error if the target column doesn't accept text.
            // Catches "manifest says INT but caller sent a stringified
            // number" — better to fail loudly than silently coerce.
            (other, _) => {
                let s = match other {
                    JsonParam::Bool(b) => b.to_string(),
                    JsonParam::Int(n) => n.to_string(),
                    JsonParam::Float(f) => f.to_string(),
                    JsonParam::Text(s) => s.clone(),
                    JsonParam::Null => unreachable!(),
                };
                s.to_sql(ty, out)
            }
        }
    }

    fn accepts(_ty: &postgres::types::Type) -> bool {
        // Defer per-variant acceptance to to_sql_checked, which dispatches
        // to the inner type's ToSql impl. Returning `true` here matches
        // the postgres crate's recommended pattern for sum-type wrappers.
        true
    }

    postgres::types::to_sql_checked!();
}

/// Build an INSERT SQL statement and collect typed parameter values.
/// Returns `(sql, params)` where `params[0]` is the generated ID
/// (always `JsonParam::Text`). Subsequent params carry the JSON-typed
/// value so the postgres driver can bind them to typed columns
/// (INTEGER / BOOLEAN / TIMESTAMPTZ / TEXT) and so JSON `null` reaches
/// the database as SQL NULL — the previous string-collapsing path stored
/// `""` for nullable FKs and broke any non-text column.
pub fn build_insert_sql(
    entity: &str,
    data: &serde_json::Value,
) -> Result<(String, Vec<JsonParam>), StorageError> {
    let (columns, values) = insert_columns(data)?;
    let placeholders: Vec<String> = (1..=values.len()).map(|n| format!("${n}")).collect();
    let sql = format!(
        "INSERT INTO {} ({}) VALUES ({})",
        quote_ident(entity),
        columns.join(", "),
        placeholders.join(", ")
    );
    Ok((sql, values))
}

/// The quoted columns and typed values of an insert, `id` first (as
/// `JsonParam::Text`). See [`build_insert_sql`].
pub fn insert_columns(
    data: &serde_json::Value,
) -> Result<(Vec<String>, Vec<JsonParam>), StorageError> {
    let obj = data.as_object().ok_or_else(|| StorageError {
        code: "PG_INVALID_DATA".into(),
        message: "Insert data must be a JSON object".into(),
    })?;

    // Honor caller-supplied `id` (used by the CRDT path that needs to
    // share the row id with the LoroDoc snapshot key it just wrote).
    // Fall back to a fresh ULID-shaped id when absent. A non-string
    // `id` value is rejected explicitly — silently regenerating would
    // mask schema bugs (e.g. a caller passing an int id) and let the
    // CRDT snapshot key drift from the materialized row id.
    let id = match obj.get("id") {
        None | Some(serde_json::Value::Null) => generate_id(),
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(other) => {
            return Err(StorageError {
                code: "PG_INVALID_ID".into(),
                message: format!(
                    "Insert data carried a non-string `id` value: {other}. Pylon row ids \
                     are always strings (40-char hex). Drop the `id` field to let the \
                     server generate one, or supply a string."
                ),
            });
        }
    };

    let mut columns = vec!["id".to_string()];
    let mut values: Vec<JsonParam> = vec![JsonParam::Text(id)];
    for (key, val) in obj {
        if key == "id" {
            // Already emitted via the synthetic first column; skipping
            // here avoids `INSERT ... (id, id, ...)` which Postgres
            // rejects with `duplicate key value`.
            continue;
        }
        columns.push(quote_ident(key));
        values.push(JsonParam::from_json(val));
    }
    Ok((columns, values))
}

/// Build an UPDATE SQL statement and collect typed parameter values.
/// Returns `(sql, params)` where `params[0]` is the row ID.
pub fn build_update_sql(
    entity: &str,
    id: &str,
    data: &serde_json::Value,
) -> Result<(String, Vec<JsonParam>), StorageError> {
    let columns = update_columns(data)?;
    let set_clauses: Vec<String> = columns
        .iter()
        .enumerate()
        .map(|(i, (key, _))| format!("{} = ${}", quote_ident(key), i + 2))
        .collect();
    let mut values: Vec<JsonParam> = vec![JsonParam::Text(id.to_string())];
    values.extend(columns.into_iter().map(|(_, value)| value));
    let sql = format!(
        "UPDATE {} SET {} WHERE id = $1",
        quote_ident(entity),
        set_clauses.join(", ")
    );
    Ok((sql, values))
}

/// The fields of an update patch with their typed values, in the patch's
/// order. Refuses a patch that is not an object, is empty, or sets `id`.
/// See [`build_update_sql`].
pub fn update_columns(data: &serde_json::Value) -> Result<Vec<(String, JsonParam)>, StorageError> {
    let obj = data.as_object().ok_or_else(|| StorageError {
        code: "PG_INVALID_DATA".into(),
        message: "Update data must be a JSON object".into(),
    })?;

    if obj.is_empty() {
        return Err(StorageError {
            code: "PG_INVALID_DATA".into(),
            message: "Update data must contain at least one field".into(),
        });
    }

    let mut columns = Vec::with_capacity(obj.len());
    for (key, val) in obj {
        if key == "id" {
            // Reject primary-key mutation. Letting `id` into the SET
            // clause lets a client move a row out from under its CRDT
            // sidecar (which is keyed by the original row_id) and its
            // FTS shadow row (FK-bound to the original id). The SQLite
            // path silently drops `id` here too — keep the same
            // shape, but errors so the caller sees the bug.
            return Err(StorageError {
                code: "PG_INVALID_UPDATE".into(),
                message: "Updating the `id` column is not allowed — Pylon row ids are immutable; \
                     drop the field from the patch."
                    .into(),
            });
        }
        columns.push((key.clone(), JsonParam::from_json(val)));
    }
    Ok(columns)
}

/// Helper for the existing `Vec<JsonParam>` → `&[&dyn ToSql + Sync]` lift
/// at insert/update/transact call sites. The postgres driver wants a
/// slice of trait objects; this avoids repeating the same map at each site.
#[cfg(feature = "postgres-live")]
fn as_pg_params(values: &[JsonParam]) -> Vec<&(dyn postgres::types::ToSql + Sync)> {
    values
        .iter()
        .map(|v| v as &(dyn postgres::types::ToSql + Sync))
        .collect()
}

// ---------------------------------------------------------------------------
// Live Postgres adapter (requires "postgres-live" feature)
// ---------------------------------------------------------------------------

#[cfg(feature = "postgres-live")]
pub mod live {
    use super::*;
    use crate::{
        ColumnSnapshot, IndexSnapshot, SchemaSnapshot, StorageAdapter, StorageError, TableSnapshot,
    };

    /// Connect to Postgres with the same TLS handling the entity
    /// store uses. Strips libpq-only URL params (`sslmode=verify-full`,
    /// `sslrootcert=system`) and uses rustls + native CA store when
    /// the URL asks for TLS. Used by the auxiliary auth backends
    /// (sessions, OAuth state, magic codes, accounts, API keys, orgs)
    /// so they all behave identically to the entity store on managed
    /// providers (Fly Postgres, PlanetScale, Neon, Supabase).
    ///
    /// `sslrootcert=<path>` is honored: the PEM file at that path is
    /// loaded and used as the (only) trust root for this connection.
    /// Common case: self-hosted Postgres with a private CA where the
    /// public OS trust store wouldn't have the cert. `sslrootcert=system`
    /// (or absent) still uses the OS trust store via rustls-native-certs.
    pub fn connect_pg(url: &str) -> Result<postgres::Client, String> {
        connect_pg_inner(url, None)
    }

    /// Like [`connect_pg`], additionally enabling TCP keepalives so a silently
    /// blackholed connection (e.g. a long-lived `LISTEN` socket or stalled
    /// heartbeat) fails within a bounded deadline instead of waiting on the OS
    /// default keepalive timer.
    pub fn connect_pg_with_keepalives(
        url: &str,
        idle: std::time::Duration,
        interval: std::time::Duration,
        retries: u32,
    ) -> Result<postgres::Client, String> {
        connect_pg_inner(url, Some((idle, interval, retries)))
    }

    /// Build a [`tokio_postgres::Config`] plus optional rustls TLS connector
    /// using the exact same SSL/CA/timeout parsing as [`connect_pg`], allowing
    /// async callers (such as `PgBus`) to establish cancellable connections
    /// under `tokio::time::timeout`.
    pub fn pg_connect_config_with_keepalives(
        url: &str,
        idle: std::time::Duration,
        interval: std::time::Duration,
        retries: u32,
    ) -> Result<
        (
            tokio_postgres::Config,
            Option<tokio_postgres_rustls::MakeRustlsConnect>,
        ),
        String,
    > {
        build_pg_config_and_tls(url, Some((idle, interval, retries)))
    }

    fn build_pg_config_and_tls(
        url: &str,
        keepalives: Option<(std::time::Duration, std::time::Duration, u32)>,
    ) -> Result<
        (
            tokio_postgres::Config,
            Option<tokio_postgres_rustls::MakeRustlsConnect>,
        ),
        String,
    > {
        let (cleaned, ssl) = parse_pg_url_ssl(url);
        let mut config: tokio_postgres::Config = cleaned
            .parse()
            .map_err(|e| format!("PG connect: {}", error_chain(&e)))?;
        // Without a connect timeout, a database host that drops packets
        // leaves the connect blocked on the OS TCP timeout (minutes), and a
        // booting server sits there without listening or logging.
        if config.get_connect_timeout().is_none() {
            config.connect_timeout(connect_timeout_from_env());
        }
        if let Some((idle, interval, retries)) = keepalives {
            config
                .keepalives(true)
                .keepalives_idle(idle)
                .keepalives_interval(interval)
                .keepalives_retries(retries);
        }
        if ssl.use_tls {
            // Whenever TLS is enabled (including `sslrootcert=system` without an
            // explicit `sslmode`), require TLS rather than letting the driver's
            // default `Prefer` mode silently downgrade to plaintext if a peer
            // refuses SSL (CWE-319).
            config.ssl_mode(tokio_postgres::config::SslMode::Require);
            let mut roots = rustls::RootCertStore::empty();
            if let Some(path) = ssl.ca_path.as_deref() {
                // Explicit CA file — replace native roots with this
                // PEM bundle so the chain only verifies against the
                // operator's chosen trust anchor. Anything else is a
                // genuine cert error.
                let pem_bytes = std::fs::read(path)
                    .map_err(|e| format!("PG connect: failed to read sslrootcert {path}: {e}"))?;
                let mut cursor = std::io::Cursor::new(pem_bytes);
                let mut added = 0usize;
                for cert in rustls_pemfile::certs(&mut cursor) {
                    let cert =
                        cert.map_err(|e| format!("PG connect: bad PEM cert in {path}: {e}"))?;
                    roots.add(cert).map_err(|e| {
                        format!("PG connect: rustls rejected cert from {path}: {e}")
                    })?;
                    added += 1;
                }
                if added == 0 {
                    return Err(format!(
                        "PG connect: sslrootcert {path} contained no PEM certificates"
                    ));
                }
                tracing::info!(
                    "[pg] sslrootcert={path} loaded ({added} cert{}); native roots ignored",
                    if added == 1 { "" } else { "s" }
                );
            } else {
                // No custom CA — use the OS trust store. Matches what
                // libpq does when `sslrootcert` is unset or `=system`.
                let native_certs = rustls_native_certs::load_native_certs();
                for cert in native_certs.certs {
                    let _ = roots.add(cert);
                }
                if !native_certs.errors.is_empty() {
                    tracing::warn!(
                        "[pg] rustls native cert load reported {} non-fatal errors",
                        native_certs.errors.len()
                    );
                }
            }
            let tls_config = rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth();
            let tls = tokio_postgres_rustls::MakeRustlsConnect::new(tls_config);
            Ok((config, Some(tls)))
        } else {
            Ok((config, None))
        }
    }

    fn connect_pg_inner(
        url: &str,
        keepalives: Option<(std::time::Duration, std::time::Duration, u32)>,
    ) -> Result<postgres::Client, String> {
        let (async_cfg, tls_opt) = build_pg_config_and_tls(url, keepalives)?;
        let config = postgres::Config::from(async_cfg);
        if let Some(tls) = tls_opt {
            config
                .connect(tls)
                .map_err(|e| format!("PG connect: {}", error_chain(&e)))
        } else {
            config
                .connect(postgres::NoTls)
                .map_err(|e| format!("PG connect: {}", error_chain(&e)))
        }
    }

    /// The error and every cause under it, joined with ": ". The postgres
    /// crate's own message for a failed connect is only "error connecting to
    /// server"; the cause (refused, timed out, TLS, DNS) is in the source.
    pub fn error_chain(e: &(dyn std::error::Error + 'static)) -> String {
        let mut out = e.to_string();
        let mut source = e.source();
        while let Some(cause) = source {
            let text = cause.to_string();
            if !out.ends_with(&text) {
                out.push_str(": ");
                out.push_str(&text);
            }
            source = cause.source();
        }
        out
    }

    /// Default for how long one connect attempt waits, when the URL has no
    /// `connect_timeout` and `PYLON_PG_CONNECT_TIMEOUT_SECS` is unset.
    const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 10;

    fn connect_timeout_from_env() -> std::time::Duration {
        parse_connect_timeout(
            std::env::var("PYLON_PG_CONNECT_TIMEOUT_SECS")
                .ok()
                .as_deref(),
        )
    }

    /// Zero or an unparseable value falls back to the default: zero would
    /// mean "wait forever", which is the problem this setting removes.
    pub(crate) fn parse_connect_timeout(raw: Option<&str>) -> std::time::Duration {
        let secs = raw
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_CONNECT_TIMEOUT_SECS);
        std::time::Duration::from_secs(secs)
    }

    /// A single Postgres connection that heals itself when the server
    /// (or a proxy in between) drops it.
    ///
    /// Managed providers close idle connections aggressively —
    /// PlanetScale kills them after ~24h idle, PgBouncer/Neon/Supabase
    /// have their own timeouts, and any NAT hop can silently reap a
    /// quiet TCP session. A client held for the process lifetime WILL
    /// eventually go dead, and every operation on it then fails until
    /// the process restarts. The entity store heals via
    /// `PostgresDataStore::checkout`; this wrapper gives the auxiliary
    /// auth backends (sessions, API keys, OAuth state, …) the same
    /// property for their single dedicated connection.
    ///
    /// Healing strategy in `with_client`:
    ///   1. If the connection is known-dead at entry (`is_closed`),
    ///      reconnect before running the operation.
    ///   2. If the operation fails AND the connection died mid-flight,
    ///      reconnect and retry the operation exactly once. SQL-level
    ///      errors on a live connection are returned as-is — retrying
    ///      those would double-execute valid-but-rejected statements.
    pub struct ReconnectingPgClient {
        url: String,
        client: std::sync::Mutex<postgres::Client>,
    }

    impl ReconnectingPgClient {
        pub fn connect(url: &str) -> Result<Self, String> {
            let client = connect_pg(url)?;
            Ok(Self {
                url: url.to_string(),
                client: std::sync::Mutex::new(client),
            })
        }

        /// Run `op` against the live client, reconnecting through dead
        /// connections. Returns the operation's success value, or a
        /// string error when the statement failed on a live connection
        /// (or the reconnect itself failed).
        pub fn with_client<T>(
            &self,
            mut op: impl FnMut(&mut postgres::Client) -> Result<T, postgres::Error>,
        ) -> Result<T, String> {
            // A poisoned mutex means a previous caller panicked while
            // holding the lock. The client itself is still structurally
            // valid (each op is a self-contained statement), so recover
            // the guard rather than wedging every auth operation forever.
            let mut guard = self
                .client
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            if guard.is_closed() {
                *guard = connect_pg(&self.url)?;
            }

            match op(&mut guard) {
                Ok(v) => Ok(v),
                Err(first_err) => {
                    if guard.is_closed() {
                        // Connection died mid-operation (idle-timeout race,
                        // server restart). Heal and retry once.
                        *guard = connect_pg(&self.url)?;
                        op(&mut guard).map_err(|e| format!("PG statement failed: {e}"))
                    } else {
                        Err(format!("PG statement failed: {first_err}"))
                    }
                }
            }
        }
    }

    /// SSL parsing result for `parse_pg_url_ssl`. Carries:
    ///   - `use_tls`: should TLS be enabled for this connection
    ///   - `ca_path`: optional path to a PEM bundle to use as the
    ///     trust root instead of the OS CA store (`sslrootcert=<path>`)
    pub struct PgUrlSsl {
        pub use_tls: bool,
        pub ca_path: Option<String>,
    }

    /// Pre-process a Postgres URL: strip libpq-specific query params
    /// the Rust `postgres` crate's URL parser doesn't accept, and
    /// figure out whether TLS should be enabled for the connection.
    ///
    /// Recognizes:
    ///   - sslmode=disable / prefer / allow → no TLS
    ///   - sslmode=require / verify-ca / verify-full → TLS
    ///   - sslrootcert=system → TLS, use OS CA store
    ///   - sslrootcert=<path> → TLS, load the PEM bundle at <path>
    ///     and use it as the only trust root for the connection.
    ///     The path is captured in `PgUrlSsl::ca_path`; `connect_pg`
    ///     reads + parses it at connect time.
    ///
    /// Anything we don't understand is dropped from the URL silently
    /// (defense against future libpq additions confusing the parser).
    /// Percent-decode a PostgreSQL URL query component (`%XX` bytes, matching
    /// `tokio-postgres`'s `percent_encoding::percent_decode_str` handling).
    fn percent_decode_url_component(input: &str) -> String {
        let bytes = input.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                if let (Some(hi), Some(lo)) = (
                    (bytes[i + 1] as char).to_digit(16),
                    (bytes[i + 2] as char).to_digit(16),
                ) {
                    out.push(((hi << 4) | lo) as u8);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    pub fn parse_pg_url_ssl(url: &str) -> (String, PgUrlSsl) {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum SslModeIntent {
            Unset,
            Disable,
            Prefer,
            Require,
        }

        let (base, query) = match url.find('?') {
            Some(idx) => (&url[..idx], &url[idx + 1..]),
            None => {
                return (
                    url.to_string(),
                    PgUrlSsl {
                        use_tls: false,
                        ca_path: None,
                    },
                )
            }
        };

        let mut mode_intent = SslModeIntent::Unset;
        let mut saw_sslrootcert = false;
        let mut raw_ca_path: Option<String> = None;
        let mut kept: Vec<String> = Vec::new();
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (raw_k, raw_v) = match pair.find('=') {
                Some(i) => (&pair[..i], &pair[i + 1..]),
                None => (pair, ""),
            };
            let k = percent_decode_url_component(raw_k);
            match k.as_str() {
                "sslmode" => {
                    let v = percent_decode_url_component(raw_v);
                    match v.to_ascii_lowercase().as_str() {
                        "disable" | "allow" => {
                            // Track final `sslmode` independently from `sslrootcert` so
                            // a single `disable` keeps TLS off (and skips CA reads),
                            // while a subsequent TLS mode still retains `sslrootcert`.
                            mode_intent = SslModeIntent::Disable;
                            kept.push("sslmode=disable".to_string());
                        }
                        "prefer" => {
                            // Postgres crate's default; let it through.
                            mode_intent = SslModeIntent::Prefer;
                            kept.push("sslmode=prefer".to_string());
                        }
                        "require" | "verify-ca" | "verify-full" | "" => {
                            // All the "use TLS" modes. Rust crate only
                            // accepts `require`; verify-* would be
                            // rejected. Normalize to `require` and let
                            // our TLS connector handle cert verification.
                            mode_intent = SslModeIntent::Require;
                            kept.push("sslmode=require".to_string());
                        }
                        other => {
                            tracing::warn!(
                                "[pg] unknown sslmode='{other}' — defaulting to require + TLS"
                            );
                            mode_intent = SslModeIntent::Require;
                            kept.push("sslmode=require".to_string());
                        }
                    }
                }
                "sslrootcert" => {
                    saw_sslrootcert = true;
                    let v = percent_decode_url_component(raw_v);
                    if v.is_empty() || v == "system" {
                        // Use the OS trust store. Matches libpq when
                        // `sslrootcert` is unset.
                        raw_ca_path = None;
                    } else {
                        // Explicit CA file — captured here, loaded by
                        // `build_pg_config_and_tls` at connect time. Strip
                        // from the cleaned URL because the postgres crate
                        // rejects it.
                        raw_ca_path = Some(v);
                    }
                }
                _ => {
                    // Forward everything else (search_path, application_name,
                    // connect_timeout, etc.) so libpq-style URLs that work
                    // for the rest of the world keep working here.
                    kept.push(pair.to_string());
                }
            }
        }

        let (use_tls, ca_path) = match mode_intent {
            SslModeIntent::Disable => (false, None),
            SslModeIntent::Require => (true, raw_ca_path),
            SslModeIntent::Unset | SslModeIntent::Prefer => {
                if saw_sslrootcert {
                    (true, raw_ca_path)
                } else {
                    (false, None)
                }
            }
        };

        let cleaned = if kept.is_empty() {
            base.to_string()
        } else {
            format!("{}?{}", base, kept.join("&"))
        };
        (cleaned, PgUrlSsl { use_tls, ca_path })
    }

    #[cfg(test)]
    mod connect_tests {
        use super::{connect_pg, error_chain, parse_connect_timeout};
        use std::time::{Duration, Instant};

        #[test]
        fn connect_timeout_defaults_and_parses() {
            assert_eq!(parse_connect_timeout(None), Duration::from_secs(10));
            assert_eq!(parse_connect_timeout(Some("0")), Duration::from_secs(10));
            assert_eq!(parse_connect_timeout(Some("nope")), Duration::from_secs(10));
            assert_eq!(parse_connect_timeout(Some(" 3 ")), Duration::from_secs(3));
        }

        #[test]
        fn error_chain_includes_the_cause() {
            let inner = std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out");
            let outer = std::io::Error::other(inner);
            // io::Error::other wraps: the outer message is the inner one,
            // so the chain must not repeat it.
            assert_eq!(error_chain(&outer), "timed out");
        }

        /// A host that drops packets fails within the connect timeout
        /// instead of blocking on the OS TCP timeout. 10.255.255.1 is a
        /// non-routable address; no Postgres is needed.
        #[test]
        fn connect_to_a_silent_host_gives_up_within_the_timeout() {
            let started = Instant::now();
            let Err(err) = connect_pg("postgres://u:p@10.255.255.1:5432/db?connect_timeout=1")
            else {
                panic!("nothing listens there");
            };
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "took {:?}",
                started.elapsed()
            );
            assert!(err.starts_with("PG connect: "), "{err}");
        }
    }

    #[cfg(test)]
    mod url_tests {
        use super::parse_pg_url_ssl;

        #[test]
        fn strips_libpq_only_sslmode_verify_full() {
            let (cleaned, ssl) =
                parse_pg_url_ssl("postgres://u:p@h:5432/db?sslmode=verify-full&sslrootcert=system");
            assert!(ssl.use_tls);
            // verify-full normalized to require; sslrootcert dropped.
            assert_eq!(cleaned, "postgres://u:p@h:5432/db?sslmode=require");
        }

        #[test]
        fn passes_through_disable() {
            let (cleaned, ssl) = parse_pg_url_ssl("postgres://h/db?sslmode=disable");
            assert!(!ssl.use_tls);
            assert_eq!(cleaned, "postgres://h/db?sslmode=disable");
        }

        #[test]
        fn no_query_string_no_tls() {
            let (cleaned, ssl) = parse_pg_url_ssl("postgres://h/db");
            assert!(!ssl.use_tls);
            assert_eq!(cleaned, "postgres://h/db");
        }

        #[test]
        fn unknown_params_pass_through() {
            let (cleaned, _) =
                parse_pg_url_ssl("postgres://h/db?application_name=pylon&connect_timeout=5");
            assert!(cleaned.contains("application_name=pylon"));
            assert!(cleaned.contains("connect_timeout=5"));
        }

        #[test]
        fn sslrootcert_alone_enables_tls() {
            // Rare but valid — sslrootcert=system implies TLS even
            // without an explicit sslmode.
            let (cleaned, ssl) = parse_pg_url_ssl("postgres://h/db?sslrootcert=system");
            assert!(ssl.use_tls);
            // No sslmode synthesized — the postgres crate defaults
            // to `prefer` which happily upgrades to our TLS connector.
            assert_eq!(cleaned, "postgres://h/db");
            assert!(ssl.ca_path.is_none(), "system roots → no ca_path");
        }

        #[test]
        fn sslrootcert_path_captured() {
            // Explicit CA file. The path must end up in `ca_path` so
            // connect_pg can load + use it as the trust root. The
            // libpq query param is stripped from the cleaned URL
            // (the postgres crate would otherwise reject it).
            let (cleaned, ssl) = parse_pg_url_ssl(
                "postgres://h/db?sslmode=verify-full&sslrootcert=/etc/pylon/ca.pem",
            );
            assert!(ssl.use_tls);
            assert_eq!(ssl.ca_path.as_deref(), Some("/etc/pylon/ca.pem"));
            assert_eq!(cleaned, "postgres://h/db?sslmode=require");
        }

        #[test]
        fn explicit_sslmode_disable_takes_precedence_over_sslrootcert() {
            for url in [
                "postgres://h/db?sslmode=disable&sslrootcert=system",
                "postgres://h/db?sslrootcert=system&sslmode=disable",
                "postgres://h/db?sslmode=disable&sslrootcert=/etc/pylon/ca.pem",
                "postgres://h/db?sslrootcert=/etc/pylon/ca.pem&sslmode=disable",
                "postgres://h/db?%73slmode=disable&sslrootcert=system",
                "postgres://h/db?sslrootcert=/etc/pylon/ca.pem&%73slmode=%64isable",
            ] {
                let (cleaned, ssl) = parse_pg_url_ssl(url);
                assert!(!ssl.use_tls, "disable must win for {url}");
                assert!(ssl.ca_path.is_none(), "disable must drop ca_path for {url}");
                assert_eq!(cleaned, "postgres://h/db?sslmode=disable");
                let (cfg, tls) = super::pg_connect_config_with_keepalives(
                    url,
                    std::time::Duration::from_secs(10),
                    std::time::Duration::from_secs(2),
                    3,
                )
                .expect("config must parse");
                assert_eq!(
                    cfg.get_ssl_mode(),
                    tokio_postgres::config::SslMode::Disable,
                    "disable mode must survive build_pg_config_and_tls for {url}"
                );
                assert!(tls.is_none());
            }
        }

        #[test]
        fn tls_mode_after_disable_retains_sslrootcert_in_either_order() {
            for url in [
                "postgres://h/db?sslrootcert=/etc/pylon/ca.pem&sslmode=disable&sslmode=verify-full",
                "postgres://h/db?sslmode=disable&sslrootcert=/etc/pylon/ca.pem&sslmode=verify-full",
                "postgres://h/db?sslmode=disable&sslmode=verify-full&sslrootcert=/etc/pylon/ca.pem",
            ] {
                let (cleaned, ssl) = parse_pg_url_ssl(url);
                assert!(ssl.use_tls, "later TLS mode must enable TLS for {url}");
                assert_eq!(
                    ssl.ca_path.as_deref(),
                    Some("/etc/pylon/ca.pem"),
                    "CA path must be retained for {url}"
                );
                assert_eq!(cleaned, "postgres://h/db?sslmode=disable&sslmode=require");
            }
        }

        #[test]
        fn sslrootcert_system_without_sslmode_requires_tls_and_fails_on_refusal() {
            use std::io::{Read, Write};
            use std::net::TcpListener;
            use std::time::{Duration, Instant};

            // Postgres v3 SSLRequest packet: length=8, code=80877103 (0x04d2162f).
            const PG_SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 4, 210, 22, 47];

            // Mock Postgres server with a bounded accept wait that verifies the
            // SSLRequest, replies `'N'` (TLS refused), and requires clean EOF
            // without any plaintext Startup fallback.
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            listener
                .set_nonblocking(true)
                .expect("nonblocking listener");
            let port = listener.local_addr().unwrap().port();
            let server = std::thread::spawn(move || -> Result<(), String> {
                let deadline = Instant::now() + Duration::from_secs(5);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((s, _)) => break s,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            if Instant::now() >= deadline {
                                return Err("timed out waiting for client dial".into());
                            }
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(e) => return Err(format!("accept failed: {e}")),
                    }
                };
                stream
                    .set_nonblocking(false)
                    .map_err(|e| format!("set blocking: {e}"))?;
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .map_err(|e| format!("set read timeout: {e}"))?;
                let mut req = [0u8; 8];
                stream
                    .read_exact(&mut req)
                    .map_err(|e| format!("did not receive SSLRequest: {e}"))?;
                if req != PG_SSL_REQUEST {
                    return Err(format!("unexpected initial packet: {req:?}"));
                }
                stream
                    .write_all(b"N")
                    .and_then(|_| stream.flush())
                    .map_err(|e| format!("failed to send TLS refusal: {e}"))?;
                let mut extra = [0u8; 4];
                match stream.read(&mut extra) {
                    Ok(0) => Ok(()),
                    Ok(n) => Err(format!(
                        "client fell back to plaintext after TLS refusal ({n} bytes: {:?})",
                        &extra[..n]
                    )),
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
                        ) =>
                    {
                        Ok(())
                    }
                    Err(e) => Err(format!("unexpected read error after refusal: {e}")),
                }
            });

            let url = format!("postgres://u:p@127.0.0.1:{port}/db?sslrootcert=system");
            let (cfg, tls) = super::pg_connect_config_with_keepalives(
                &url,
                Duration::from_secs(10),
                Duration::from_secs(2),
                3,
            )
            .expect("config must parse");
            assert_eq!(cfg.get_ssl_mode(), tokio_postgres::config::SslMode::Require);
            assert!(tls.is_some());

            let _err = super::connect_pg(&url)
                .err()
                .expect("peer TLS refusal must fail");
            server
                .join()
                .expect("mock server thread panicked")
                .expect("mock server must observe valid SSLRequest refusal and clean close");
        }
    }

    /// A live Postgres adapter with a real database connection.
    pub struct LivePostgresAdapter {
        client: postgres::Client,
    }

    impl LivePostgresAdapter {
        /// Borrow the underlying postgres client mutably. Used by
        /// `PostgresDataStore::with_transaction` to start an
        /// interactive transaction across multiple TS-function
        /// `ctx.db` calls. `pub(crate)` because exposing raw
        /// `&mut Client` outside pylon-storage would let callers
        /// issue arbitrary SQL, bypassing the typed `DataStore`
        /// surface that the rest of the framework relies on.
        pub(crate) fn client_mut(&mut self) -> &mut postgres::Client {
            &mut self.client
        }

        /// True if the underlying connection is known-dead (server restart,
        /// idle timeout, network drop — the postgres crate's background task
        /// has ended). `PostgresDataStore::checkout` checks this on every pool
        /// acquire and reconnects the slot in place, so a dropped connection
        /// heals on the next use instead of poisoning the pool.
        pub(crate) fn is_closed(&self) -> bool {
            self.client.is_closed()
        }

        /// Connect to a Postgres database.
        ///
        /// Honors libpq-style URL params the Rust postgres crate doesn't
        /// natively understand:
        ///   - `sslmode=verify-full`, `verify-ca`, `require` → use TLS
        ///     via rustls + the OS trust store. The Rust postgres crate
        ///     only knows `disable`/`prefer`/`require` — it rejects the
        ///     libpq extras with "invalid connection string".
        ///   - `sslrootcert=system` → trust the OS CA store (rustls-
        ///     native-certs reads it via SecurityFramework / SChannel /
        ///     /etc/ssl). `sslrootcert=<path>` is not yet supported and
        ///     falls back to system roots with a warning.
        ///
        /// Strips the libpq-only params from the URL before passing to
        /// the postgres crate's parser, so it doesn't choke. Common
        /// real-world example that was failing pre-fix: Fly Postgres
        /// emits `?sslmode=verify-full&sslrootcert=system` URLs.
        ///
        /// Uses rustls (not native-tls/openssl) so binary builds
        /// cross-compile cleanly on musl + arm64 without needing
        /// OPENSSL_DIR. Pure Rust all the way down.
        pub fn connect(url: &str) -> Result<Self, StorageError> {
            let client = connect_pg(url).map_err(|e| StorageError {
                code: "PG_CONNECT_FAILED".into(),
                message: format!("Failed to connect to Postgres: {e}"),
            })?;
            Ok(Self { client })
        }

        /// Fingerprint of the manifest last successfully applied here, if any.
        ///
        /// `None` means "no idea" — the table is missing, empty, or was written
        /// by a different pylon version — and the caller must reflect. Failing
        /// OPEN would be the wrong default: skipping a needed migration breaks
        /// the app, while an unnecessary reflection only costs time.
        pub fn read_schema_fingerprint(&mut self) -> Result<Option<String>, StorageError> {
            // One statement, no round-trip wasted on a missing table.
            self.client
                .batch_execute(super::SCHEMA_STATE_DDL)
                .map_err(pg_err)?;
            let rows = self
                .client
                .query(
                    "SELECT fingerprint, pylon_version FROM _pylon_schema_state WHERE id = 1",
                    &[],
                )
                .map_err(pg_err)?;
            let Some(row) = rows.first() else {
                return Ok(None);
            };
            let fingerprint: String = row.get(0);
            let version: String = row.get(1);
            // The fingerprint already mixes in the version, but a mismatch here
            // is a clearer signal and keeps the stored row self-describing.
            if version != env!("CARGO_PKG_VERSION") {
                return Ok(None);
            }
            Ok(Some(fingerprint))
        }

        /// Record the manifest fingerprint. Call ONLY after a successful apply —
        /// storing it first would let a failed migration mark itself done and
        /// every later boot skip the work.
        pub fn write_schema_fingerprint(&mut self, fingerprint: &str) -> Result<(), StorageError> {
            self.client
                .batch_execute(super::SCHEMA_STATE_DDL)
                .map_err(pg_err)?;
            self.client
                .execute(
                    "INSERT INTO _pylon_schema_state(id, fingerprint, pylon_version, applied_at) \
                     VALUES (1, $1, $2, now()) \
                     ON CONFLICT (id) DO UPDATE SET fingerprint = excluded.fingerprint, \
                       pylon_version = excluded.pylon_version, applied_at = excluded.applied_at",
                    &[&fingerprint, &env!("CARGO_PKG_VERSION")],
                )
                .map_err(pg_err)?;
            Ok(())
        }

        /// Read the current schema from the live database.
        pub fn read_schema(&mut self) -> Result<SchemaSnapshot, StorageError> {
            let table_rows = self
                .client
                .query(INTROSPECT_TABLES_SQL, &[])
                .map_err(pg_err)?;

            let mut tables = Vec::new();
            for row in &table_rows {
                let table_name: String = row.get(0);
                let columns = self.read_columns(&table_name)?;
                let indexes = self.read_indexes(&table_name)?;
                tables.push(TableSnapshot {
                    name: table_name,
                    columns,
                    indexes,
                });
            }

            Ok(SchemaSnapshot { tables })
        }

        fn read_columns(&mut self, table: &str) -> Result<Vec<ColumnSnapshot>, StorageError> {
            let rows = self
                .client
                .query(INTROSPECT_COLUMNS_SQL, &[&table])
                .map_err(pg_err)?;

            let mut columns = Vec::new();
            for row in &rows {
                let name: String = row.get(0);
                let data_type: String = row.get(1);
                let is_nullable: String = row.get(2);
                let is_pk: i64 = row.get(3);
                let has_default: bool = row.get(4);
                columns.push(ColumnSnapshot {
                    name,
                    column_type: data_type,
                    notnull: is_nullable == "NO",
                    primary_key: is_pk > 0,
                    has_default,
                });
            }
            Ok(columns)
        }

        fn read_indexes(&mut self, table: &str) -> Result<Vec<IndexSnapshot>, StorageError> {
            let rows = self
                .client
                .query(INTROSPECT_INDEXES_SQL, &[&table])
                .map_err(pg_err)?;

            let mut indexes = Vec::new();
            for row in &rows {
                let name: String = row.get(0);
                let unique: bool = row.get(1);
                let columns: Vec<String> = row.get(2);
                let where_clause: Option<String> = row.get(3);
                indexes.push(IndexSnapshot {
                    name,
                    columns,
                    unique,
                    where_clause,
                });
            }
            Ok(indexes)
        }

        /// Plan from live database state.
        pub fn plan_from_live(&mut self, target: &AppManifest) -> Result<SchemaPlan, StorageError> {
            let snapshot = self.read_schema()?;
            Ok(crate::plan_from_snapshot(&snapshot, target))
        }
    }

    impl StorageAdapter for LivePostgresAdapter {
        fn plan_schema(&self, _target: &AppManifest) -> Result<SchemaPlan, StorageError> {
            Err(StorageError {
                code: "PG_PLAN_NEEDS_MUTABLE".into(),
                message: "Use plan_from_live() instead for live Postgres planning".into(),
            })
        }

        fn apply_schema(&self, _plan: &SchemaPlan) -> Result<(), StorageError> {
            Err(StorageError {
                code: "PG_APPLY_USE_METHOD".into(),
                message: "Use apply_plan() instead of the trait method for live Postgres".into(),
            })
        }
    }

    impl LivePostgresAdapter {
        /// Apply a schema plan to the live database.
        ///
        /// Statements run sequentially WITHOUT a wrapping transaction.
        /// On failure of a single statement, log + continue to the next
        /// rather than bailing out: a single bad statement (e.g. `DROP
        /// INDEX` on a constraint-backed index PG refuses) would
        /// otherwise abort the entire plan and silently skip every
        /// subsequent `ADD COLUMN` / `CREATE INDEX`, leading to
        /// "migration succeeded according to logs but the column doesn't
        /// exist" failure modes that surface days later.
        ///
        /// Continuing is safe because pylon's schema ops are designed
        /// to be expand-compatible (no destructive writes that would
        /// corrupt data on partial completion). The worst case after a
        /// partial apply is an inconsistent schema vs manifest, which
        /// the NEXT boot's plan_from_live picks up and re-attempts.
        /// First error in the batch IS returned so the caller's logs
        /// surface a failure signal — even when the rest succeeds.
        pub fn apply_plan(&mut self, plan: &SchemaPlan) -> Result<(), StorageError> {
            let statements = plan_to_sql(plan)?;
            let mut first_err: Option<StorageError> = None;
            for sql in &statements {
                if let Err(e) = self.client.execute(sql.as_str(), &[]) {
                    let err = pg_err(e);
                    tracing::error!(
                        sql = %sql,
                        code = %err.code,
                        message = %err.message,
                        "[pg-migrate] statement failed; continuing with remaining statements",
                    );
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
            if let Some(e) = first_err {
                return Err(e);
            }
            Ok(())
        }

        /// Execute a raw SQL statement against the live database. Used by
        /// integration tests for setup/teardown (DROP TABLE, TRUNCATE) —
        /// production code should go through `apply_plan` so changes are
        /// represented in the migration history. Returns the number of
        /// rows affected.
        pub fn exec_raw(&mut self, sql: &str) -> Result<u64, StorageError> {
            self.client.execute(sql, &[]).map_err(pg_err)
        }

        /// Insert a row. Returns the generated ID.
        pub fn insert(
            &mut self,
            entity: &str,
            data: &serde_json::Value,
        ) -> Result<String, StorageError> {
            let (sql, values) = build_insert_sql(entity, data)?;
            // The first param is always the generated ID — extract it before
            // we hand `values` off to the postgres driver as borrowed slices.
            let id = match &values[0] {
                JsonParam::Text(s) => s.clone(),
                _ => {
                    return Err(StorageError {
                        code: "PG_INTERNAL".into(),
                        message: "build_insert_sql produced non-text id param".into(),
                    });
                }
            };
            let params = as_pg_params(&values);
            self.client.execute(sql.as_str(), &params).map_err(pg_err)?;
            Ok(id)
        }

        /// Get a row by ID.
        pub fn get_by_id(
            &mut self,
            entity: &str,
            id: &str,
        ) -> Result<Option<serde_json::Value>, StorageError> {
            let sql = format!("SELECT * FROM {} WHERE id = $1", quote_ident(entity));
            let rows = self.client.query(sql.as_str(), &[&id]).map_err(pg_err)?;

            match rows.first() {
                Some(row) => Ok(Some(row_to_json(row))),
                None => Ok(None),
            }
        }

        /// List all rows from an entity.
        pub fn list(&mut self, entity: &str) -> Result<Vec<serde_json::Value>, StorageError> {
            let sql = format!("SELECT * FROM {}", quote_ident(entity));
            let rows = self.client.query(sql.as_str(), &[]).map_err(pg_err)?;

            Ok(rows.iter().map(row_to_json).collect())
        }

        /// Cursor-paginated list. `after` is the last `id` from the previous
        /// page; the result contains rows with `id > after` (lex order),
        /// limited to `limit`. Used for sync push/pull.
        pub fn list_after(
            &mut self,
            entity: &str,
            after: Option<&str>,
            limit: usize,
        ) -> Result<Vec<serde_json::Value>, StorageError> {
            // Cap limit at a sensible upper bound so a malicious client can't
            // stream the whole table by passing limit=u64::MAX.
            let capped: i64 = limit.min(10_000) as i64;
            let sql = match after {
                Some(_) => format!(
                    "SELECT * FROM {} WHERE id > $1 ORDER BY id ASC LIMIT $2",
                    quote_ident(entity)
                ),
                None => format!(
                    "SELECT * FROM {} ORDER BY id ASC LIMIT $1",
                    quote_ident(entity)
                ),
            };
            let rows = match after {
                Some(cursor) => self
                    .client
                    .query(sql.as_str(), &[&cursor, &capped])
                    .map_err(pg_err)?,
                None => self
                    .client
                    .query(sql.as_str(), &[&capped])
                    .map_err(pg_err)?,
            };
            Ok(rows.iter().map(row_to_json).collect())
        }

        /// Update a row by ID. Returns true if the row was found and updated.
        pub fn update(
            &mut self,
            entity: &str,
            id: &str,
            data: &serde_json::Value,
        ) -> Result<bool, StorageError> {
            let (sql, values) = build_update_sql(entity, id, data)?;
            let params = as_pg_params(&values);
            let rows_affected = self.client.execute(sql.as_str(), &params).map_err(pg_err)?;
            Ok(rows_affected > 0)
        }

        /// Delete a row by ID. Returns true if the row was found and deleted.
        pub fn delete(&mut self, entity: &str, id: &str) -> Result<bool, StorageError> {
            let sql = format!("DELETE FROM {} WHERE id = $1", quote_ident(entity));
            let rows_affected = self.client.execute(sql.as_str(), &[&id]).map_err(pg_err)?;
            Ok(rows_affected > 0)
        }

        /// Look up a row by `field = value`. Caller must validate `field`
        /// against the manifest before calling — we still `quote_ident` it
        /// but won't catch a typo against the entity definition.
        pub fn lookup_field(
            &mut self,
            entity: &str,
            field: &str,
            value: &str,
        ) -> Result<Option<serde_json::Value>, StorageError> {
            let sql = format!(
                "SELECT * FROM {} WHERE {} = $1 LIMIT 1",
                quote_ident(entity),
                quote_ident(field),
            );
            let rows = self.client.query(sql.as_str(), &[&value]).map_err(pg_err)?;
            Ok(rows.first().map(row_to_json))
        }

        /// Push a `query_filtered` filter down to a real Postgres `WHERE`.
        ///
        /// Supported operators (parity with the SQLite path):
        /// - Equality (`field: value`)
        /// - `$not`: emits `field != value`
        /// - `$gt` / `$gte` / `$lt` / `$lte`
        /// - `$like`: emits `field LIKE value` (use `%`/`_` wildcards in
        ///   the value; case-sensitive — pass `$ilike` for case-insensitive
        ///   if/when the SQLite side adds it)
        /// - `$in: [..]`: emits `field IN ($1, $2, ...)`
        ///
        /// Top-level meta operators: `$order`, `$limit`, `$offset`.
        ///
        /// `$search` (FTS5 on SQLite) is NOT supported here — Postgres
        /// would need a tsvector column or a generic ILIKE OR-fold across
        /// every text field, neither of which is wired up yet. Returns
        /// `SEARCH_NOT_SUPPORTED` so callers can branch instead of
        /// receiving silently-broad results.
        ///
        /// Anything else is silently ignored (matches the in-memory fallback's
        /// permissive behavior). Field names are validated against `valid_columns`
        /// to prevent SQL injection — pass the entity's column set.
        pub fn query_filtered(
            &mut self,
            entity: &str,
            filter: &serde_json::Value,
            valid_columns: &[String],
        ) -> Result<Vec<serde_json::Value>, StorageError> {
            self.query_filtered_while(entity, filter, valid_columns, &mut |_| Ok(()))
        }

        /// [`query_filtered`](Self::query_filtered), passing each row to
        /// `take` as it arrives. An error of `take` ends the read.
        pub fn query_filtered_while(
            &mut self,
            entity: &str,
            filter: &serde_json::Value,
            valid_columns: &[String],
            take: &mut dyn FnMut(&serde_json::Value) -> Result<(), StorageError>,
        ) -> Result<Vec<serde_json::Value>, StorageError> {
            let (sql, params) = Self::build_query_filtered_sql(entity, filter, valid_columns)?;
            let pg_params = as_pg_params(&params);
            let mut rows = Vec::new();
            let mut refused = None;
            crate::pg_exec::PgConn::query_while(&mut self.client, &sql, &pg_params, &mut |row| {
                let row = row_to_json(&row);
                refused = take(&row).err();
                rows.push(row);
                refused.is_none()
            })
            .map_err(pg_err)?;
            match refused {
                Some(e) => Err(e),
                None => Ok(rows),
            }
        }

        pub fn count_filtered(
            &mut self,
            entity: &str,
            filter: &serde_json::Value,
            valid_columns: &[String],
        ) -> Result<usize, StorageError> {
            let (sql, params) = Self::build_query_filtered_sql(entity, filter, valid_columns)?;
            let pg_params = as_pg_params(&params);
            let row = self
                .client
                .query_one(
                    &format!("SELECT COUNT(*) FROM ({sql}) AS pylon_count"),
                    &pg_params,
                )
                .map_err(pg_err)?;
            Ok(row.get::<_, i64>(0) as usize)
        }

        pub(crate) fn build_exists_matching_sql(
            entity: &str,
            filter: &serde_json::Value,
            valid_columns: &[String],
        ) -> Result<(String, Vec<JsonParam>), StorageError> {
            let mut limited = match filter.as_object() {
                Some(obj) => obj.clone(),
                None => serde_json::Map::new(),
            };
            limited
                .entry("$limit".to_string())
                .or_insert_with(|| serde_json::json!(1));
            let limited = serde_json::Value::Object(limited);
            let (sql, params) = Self::build_query_filtered_sql(entity, &limited, valid_columns)?;
            let exists_sql = rewrite_select_star_to_one(&sql);
            Ok((format!("SELECT EXISTS({exists_sql})"), params))
        }

        pub fn exists_matching(
            &mut self,
            entity: &str,
            filter: &serde_json::Value,
            valid_columns: &[String],
        ) -> Result<bool, StorageError> {
            let (sql, params) = Self::build_exists_matching_sql(entity, filter, valid_columns)?;
            let pg_params = as_pg_params(&params);
            let row = self
                .client
                .query_one(sql.as_str(), &pg_params)
                .map_err(|e| {
                    // A policy's `exists(...)` needs to know a refused
                    // query from one that can pass if tried again.
                    let refused = crate::pg_tx_store::pg_error_code(&e) == "PG_REJECTED";
                    let mut e = pg_err(e);
                    if refused {
                        e.code = "PG_REJECTED".into();
                    }
                    e
                })?;
            Ok(row.get::<_, bool>(0))
        }

        /// Build the `SELECT ... FROM entity ...` SQL + bound params for
        /// a `query_filtered` request. Pure: takes a manifest's column
        /// list, returns text. Both the live adapter and the in-tx
        /// `PgTxStore` call this so the operator surface ($eq, $like,
        /// $in, $order, $limit, $offset) stays identical regardless of
        /// where the query runs.
        pub(crate) fn build_query_filtered_sql(
            entity: &str,
            filter: &serde_json::Value,
            valid_columns: &[String],
        ) -> Result<(String, Vec<JsonParam>), StorageError> {
            Self::build_filtered_sql(entity, filter, valid_columns, false)
        }

        /// Count every row that matches `filter`. `$order`, `$limit` and
        /// `$offset` are ignored and the query row cap does not apply.
        pub fn count_matching(
            &mut self,
            entity: &str,
            filter: &serde_json::Value,
            valid_columns: &[String],
        ) -> Result<u64, StorageError> {
            let (sql, params) = Self::build_filtered_sql(entity, filter, valid_columns, true)?;
            let pg_params = as_pg_params(&params);
            let row = self
                .client
                .query_one(sql.as_str(), &pg_params)
                .map_err(pg_err)?;
            Ok(row.get::<_, i64>(0).max(0) as u64)
        }

        /// The statement for a filter. With `count`, it is `SELECT COUNT(*)`
        /// over every matching row: no order, limit or offset. Otherwise it
        /// selects the rows, ordered and bounded by the query row cap.
        pub(crate) fn build_filtered_sql(
            entity: &str,
            filter: &serde_json::Value,
            valid_columns: &[String],
            count: bool,
        ) -> Result<(String, Vec<JsonParam>), StorageError> {
            Self::build_filtered_sql_with_extra(
                entity,
                filter,
                valid_columns,
                count,
                false,
                |_, _| None,
            )
        }

        /// Variant of [`Self::build_filtered_sql`] that aliases the main table
        /// as `t` when `alias_t` is true and invokes `extra_where(first_param,
        /// &mut params)` to append a store-side `RowFilter` SQL predicate to
        /// the `WHERE` clause before `ORDER BY` / `LIMIT` / `OFFSET`.
        pub(crate) fn build_filtered_sql_with_extra<F>(
            entity: &str,
            filter: &serde_json::Value,
            valid_columns: &[String],
            count: bool,
            alias_t: bool,
            extra_where: F,
        ) -> Result<(String, Vec<JsonParam>), StorageError>
        where
            F: FnOnce(usize, &mut Vec<JsonParam>) -> Option<String>,
        {
            let empty = serde_json::Map::new();
            let obj = filter.as_object().unwrap_or(&empty);

            let validate = |col: &str| -> Result<(), StorageError> {
                if col == "id" || valid_columns.iter().any(|c| c == col) {
                    Ok(())
                } else {
                    Err(StorageError {
                        code: "UNKNOWN_COLUMN".into(),
                        message: format!("Unknown column \"{col}\" on entity \"{entity}\""),
                    })
                }
            };
            let col_ref = |col: &str| -> String {
                if alias_t {
                    format!("t.{}", quote_ident(col))
                } else {
                    quote_ident(col)
                }
            };

            let mut where_clauses: Vec<String> = Vec::new();
            let mut order_clause = String::new();
            // Captured raw, then bounded before the SQL is built (see
            // query_max_limit): clamp a client $limit and default a missing
            // one to the cap so an uncapped SELECT can't scan a whole table
            // into memory (and, here, pin the connection for the whole scan).
            let mut client_limit: Option<u64> = None;
            let mut client_offset: Option<u64> = None;
            // Collect (col, op, value) so placeholder numbers can be assigned
            // in a single materialization pass after the parse loop. Values
            // are JsonParam (typed) — see `value_to_pg`.
            let mut planned: Vec<(String, String, JsonParam)> = Vec::new();

            for (key, val) in obj {
                match key.as_str() {
                    "$search" => {
                        let raw = match val {
                            serde_json::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        let placeholder_n = planned.len() + 1;
                        let id_ref = if alias_t {
                            "t.id".to_string()
                        } else {
                            format!("{}.id", quote_ident(entity))
                        };
                        where_clauses.push(format!(
                            "{id_ref} IN (SELECT entity_id FROM \"_fts_{entity}\" \
                                       WHERE tsv @@ plainto_tsquery('english', ${placeholder_n}))",
                        ));
                        planned.push((
                            format!("__search_{}", planned.len()),
                            "__INLINE__".into(),
                            JsonParam::Text(raw),
                        ));
                    }
                    "$order" => {
                        if let Some(ord) = val.as_object() {
                            let mut parts = Vec::new();
                            for (col, dir) in ord {
                                validate(col)?;
                                let d = match dir.as_str().unwrap_or("asc") {
                                    "desc" | "DESC" => "DESC",
                                    _ => "ASC",
                                };
                                parts.push(format!("{} {d}", col_ref(col)));
                            }
                            if !parts.is_empty() {
                                order_clause = format!(" ORDER BY {}", parts.join(", "));
                            }
                        }
                    }
                    "$limit" => {
                        if let Some(n) = val.as_u64() {
                            client_limit = Some(n);
                        }
                    }
                    "$offset" => {
                        if let Some(n) = val.as_u64() {
                            client_offset = Some(n);
                        }
                    }
                    field => {
                        validate(field)?;
                        match val {
                            // A JSON field compared to a whole object: the
                            // column holds its text.
                            serde_json::Value::Object(o)
                                if !o.is_empty() && !o.keys().any(|k| k.starts_with('$')) =>
                            {
                                planned.push((field.into(), "=".into(), value_to_pg(val)))
                            }
                            serde_json::Value::Object(ops) => {
                                pylon_kernel::util::check_filter_operators(field, ops).map_err(
                                    |message| StorageError {
                                        code: "INVALID_FILTER".into(),
                                        message,
                                    },
                                )?;
                                for (op, v) in ops {
                                    match op.as_str() {
                                        "$not" if v.is_null() => where_clauses
                                            .push(format!("{} IS NOT NULL", col_ref(field))),
                                        "$not" => planned.push((
                                            field.into(),
                                            "!=".into(),
                                            value_to_pg(v),
                                        )),
                                        "$eq" if v.is_null() => where_clauses
                                            .push(format!("{} IS NULL", col_ref(field))),
                                        "$eq" => {
                                            planned.push((field.into(), "=".into(), value_to_pg(v)))
                                        }
                                        "$eqAll" => {
                                            if let Some(arr) = v.as_array() {
                                                for x in arr {
                                                    if x.is_null() {
                                                        where_clauses.push(format!(
                                                            "{} IS NULL",
                                                            col_ref(field)
                                                        ));
                                                    } else {
                                                        planned.push((
                                                            field.into(),
                                                            "=".into(),
                                                            value_to_pg(x),
                                                        ));
                                                    }
                                                }
                                            }
                                        }
                                        "$distinct" if v.is_null() => where_clauses
                                            .push(format!("{} IS NOT NULL", col_ref(field))),
                                        "$distinct" => planned.push((
                                            field.into(),
                                            "IS DISTINCT FROM".into(),
                                            value_to_pg(v),
                                        )),
                                        "$distinctAll" => {
                                            if let Some(arr) = v.as_array() {
                                                for x in arr {
                                                    if x.is_null() {
                                                        where_clauses.push(format!(
                                                            "{} IS NOT NULL",
                                                            col_ref(field)
                                                        ));
                                                    } else {
                                                        planned.push((
                                                            field.into(),
                                                            "IS DISTINCT FROM".into(),
                                                            value_to_pg(x),
                                                        ));
                                                    }
                                                }
                                            }
                                        }
                                        "$gt" => {
                                            planned.push((field.into(), ">".into(), value_to_pg(v)))
                                        }
                                        "$gte" => planned.push((
                                            field.into(),
                                            ">=".into(),
                                            value_to_pg(v),
                                        )),
                                        "$lt" => {
                                            planned.push((field.into(), "<".into(), value_to_pg(v)))
                                        }
                                        "$lte" => planned.push((
                                            field.into(),
                                            "<=".into(),
                                            value_to_pg(v),
                                        )),
                                        "$like" => {
                                            let raw = match v {
                                                serde_json::Value::String(s) => s.clone(),
                                                other => other.to_string(),
                                            };
                                            planned.push((
                                                field.into(),
                                                "LIKE".into(),
                                                JsonParam::Text(format!("%{raw}%")),
                                            ));
                                        }
                                        "$in" => {
                                            if let Some(arr) = v.as_array() {
                                                if arr.is_empty() {
                                                    where_clauses.push("FALSE".into());
                                                } else {
                                                    let placeholders: Vec<String> = (0..arr.len())
                                                        .map(|i| {
                                                            format!("${}", planned.len() + 1 + i)
                                                        })
                                                        .collect();
                                                    where_clauses.push(format!(
                                                        "{} IN ({})",
                                                        col_ref(field),
                                                        placeholders.join(", "),
                                                    ));
                                                    for x in arr {
                                                        planned.push((
                                                            format!("__inline_{}", planned.len()),
                                                            "__INLINE__".into(),
                                                            value_to_pg(x),
                                                        ));
                                                    }
                                                }
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            serde_json::Value::Null => {
                                where_clauses.push(format!("{} IS NULL", col_ref(field)))
                            }
                            _ => planned.push((field.into(), "=".into(), value_to_pg(val))),
                        }
                    }
                }
            }

            // Materialize planned -> SQL + params.
            let mut params: Vec<JsonParam> = Vec::with_capacity(planned.len());
            for (field, op, v) in &planned {
                if op == "__INLINE__" {
                    params.push(v.clone());
                } else {
                    let placeholder = format!("${}", params.len() + 1);
                    where_clauses.push(format!("{} {} {}", col_ref(field), op, placeholder));
                    params.push(v.clone());
                }
            }

            if let Some(extra) = extra_where(params.len() + 1, &mut params) {
                if extra != "TRUE" {
                    where_clauses.push(format!("({extra})"));
                }
            }

            let where_sql = if where_clauses.is_empty() {
                String::new()
            } else {
                format!(" WHERE {}", where_clauses.join(" AND "))
            };
            let from_sql = if alias_t {
                format!("{} t", quote_ident(entity))
            } else {
                quote_ident(entity)
            };
            if count {
                let sql = format!("SELECT COUNT(*) FROM {from_sql}{where_sql}");
                return Ok((sql, params));
            }
            let final_order = if order_clause.is_empty() {
                format!(" ORDER BY {}", col_ref("id"))
            } else {
                order_clause
            };
            let effective_limit = pylon_kernel::util::effective_query_limit(client_limit);
            let limit_clause = format!(" LIMIT {effective_limit}");
            let offset_clause = match client_offset {
                Some(off) => format!(" OFFSET {off}"),
                None => String::new(),
            };
            let select_cols = if alias_t { "t.*" } else { "*" };
            let sql = format!(
                "SELECT {select_cols} FROM {from_sql}{where_sql}{final_order}{limit_clause}{offset_clause}"
            );

            Ok((sql, params))
        }

        /// Run a `DataStore::aggregate` spec against Postgres. Mirrors the
        /// SQLite path in `pylon-runtime` — supports `count`, `sum`, `avg`,
        /// `min`, `max`, `countDistinct`, `groupBy` (plain field names or
        /// `{field, bucket: hour|day|week|month|year}` for date bucketing
        /// via `date_trunc`), and a flat-equality `where` filter.
        ///
        /// Spec format (same JSON shape used by the SQLite path):
        /// ```json
        /// { "count": "*",
        ///   "sum": ["amount"],
        ///   "groupBy": [{"field": "createdAt", "bucket": "day"}],
        ///   "where": {"status": "paid"} }
        /// ```
        ///
        /// `valid_columns` is used to validate every field name before it's
        /// quoted into SQL — same pattern as `query_filtered`. Caller (the
        /// `DataStore` impl in this crate) supplies the entity's column set
        /// from the manifest.
        pub fn aggregate(
            &mut self,
            entity: &str,
            spec: &serde_json::Value,
            valid_columns: &[String],
        ) -> Result<serde_json::Value, StorageError> {
            let (sql, params, column_names) =
                Self::build_aggregate_sql(entity, spec, valid_columns)?;
            let pg_params = as_pg_params(&params);
            let rows = self
                .client
                .query(sql.as_str(), &pg_params)
                .map_err(pg_err)?;
            aggregate_rows_to_json(&rows, &column_names)
        }

        /// Build the aggregate `SELECT` SQL + bound params + the
        /// expected output column names. Pure: takes the entity's
        /// validated column list, returns text. Both the live adapter
        /// and the in-tx `PgTxStore` call this so spec parsing
        /// (validation, bucket vocabulary, where-clause translation)
        /// stays identical regardless of where the query runs.
        pub(crate) fn build_aggregate_sql(
            entity: &str,
            spec: &serde_json::Value,
            valid_columns: &[String],
        ) -> Result<(String, Vec<JsonParam>, Vec<String>), StorageError> {
            let obj = spec.as_object().ok_or_else(|| StorageError {
                code: "INVALID_QUERY".into(),
                message: "aggregate spec must be a JSON object".into(),
            })?;

            let validate = |col: &str| -> Result<(), StorageError> {
                if col == "id" || valid_columns.iter().any(|c| c == col) {
                    Ok(())
                } else {
                    Err(StorageError {
                        code: "UNKNOWN_COLUMN".into(),
                        message: format!("Unknown column \"{col}\" on entity \"{entity}\""),
                    })
                }
            };

            let mut select_parts: Vec<String> = Vec::new();
            let mut result_fields: Vec<String> = Vec::new();

            if let Some(count) = obj.get("count") {
                match count {
                    serde_json::Value::String(s) if s == "*" => {
                        select_parts.push("COUNT(*) AS count".into());
                        result_fields.push("count".into());
                    }
                    serde_json::Value::String(field) => {
                        validate(field)?;
                        let alias = format!("count_{field}");
                        select_parts.push(format!(
                            "COUNT({}) AS {}",
                            quote_ident(field),
                            quote_ident(&alias),
                        ));
                        result_fields.push(alias);
                    }
                    _ => {}
                }
            }

            for (fn_name, prefix) in [
                ("sum", "sum_"),
                ("avg", "avg_"),
                ("min", "min_"),
                ("max", "max_"),
            ] {
                if let Some(fields) = obj.get(fn_name).and_then(|v| v.as_array()) {
                    for field in fields {
                        if let Some(f) = field.as_str() {
                            validate(f)?;
                            let alias = format!("{prefix}{f}");
                            let sql_fn = fn_name.to_uppercase();
                            select_parts.push(format!(
                                "{}({}) AS {}",
                                sql_fn,
                                quote_ident(f),
                                quote_ident(&alias),
                            ));
                            result_fields.push(alias);
                        }
                    }
                }
            }

            if let Some(fields) = obj.get("countDistinct").and_then(|v| v.as_array()) {
                for field in fields {
                    if let Some(f) = field.as_str() {
                        validate(f)?;
                        let alias = format!("count_distinct_{f}");
                        select_parts.push(format!(
                            "COUNT(DISTINCT {}) AS {}",
                            quote_ident(f),
                            quote_ident(&alias),
                        ));
                        result_fields.push(alias);
                    }
                }
            }

            // groupBy: column name or { field, bucket } — same vocabulary as
            // the SQLite path. Buckets translate to Postgres `date_trunc`
            // (SQLite uses `strftime`); both collapse rows to the bucket
            // boundary identically.
            let mut group_by: Vec<String> = Vec::new();
            let mut group_select: Vec<String> = Vec::new();
            let mut group_field_names: Vec<String> = Vec::new();
            if let Some(groups) = obj.get("groupBy").and_then(|v| v.as_array()) {
                for g in groups {
                    if let Some(f) = g.as_str() {
                        validate(f)?;
                        let q = quote_ident(f);
                        group_by.push(q.clone());
                        group_select.push(q);
                        group_field_names.push(f.to_string());
                    } else if let Some(spec) = g.as_object() {
                        let field =
                            spec.get("field").and_then(|v| v.as_str()).ok_or_else(|| {
                                StorageError {
                                    code: "INVALID_QUERY".into(),
                                    message: "groupBy object spec requires `field`".into(),
                                }
                            })?;
                        validate(field)?;
                        let bucket = spec.get("bucket").and_then(|v| v.as_str()).unwrap_or("day");
                        let trunc_unit = match bucket {
                            "hour" | "day" | "week" | "month" | "year" => bucket,
                            _ => {
                                return Err(StorageError {
                                    code: "INVALID_QUERY".into(),
                                    message: format!(
                                        "bucket must be one of hour/day/week/month/year, got {bucket}"
                                    ),
                                });
                            }
                        };
                        let alias = format!("{field}_{bucket}");
                        let expr = format!("date_trunc('{}', {})", trunc_unit, quote_ident(field),);
                        group_by.push(expr.clone());
                        group_select.push(format!("{} AS {}", expr, quote_ident(&alias)));
                        group_field_names.push(alias);
                    }
                }
            }

            let mut full_select = group_select.clone();
            full_select.extend(select_parts.iter().cloned());
            if full_select.is_empty() {
                return Err(StorageError {
                    code: "INVALID_QUERY".into(),
                    message: "aggregate spec must include count/sum/avg/min/max/groupBy".into(),
                });
            }

            let mut where_clauses: Vec<String> = Vec::new();
            let mut params: Vec<JsonParam> = Vec::new();
            if let Some(w) = obj.get("where").and_then(|v| v.as_object()) {
                for (k, v) in w {
                    validate(k)?;
                    let placeholder = format!("${}", params.len() + 1);
                    where_clauses.push(format!("{} = {}", quote_ident(k), placeholder));
                    params.push(value_to_pg(v));
                }
            }
            let where_sql = if where_clauses.is_empty() {
                String::new()
            } else {
                format!(" WHERE {}", where_clauses.join(" AND "))
            };
            let group_sql = if group_by.is_empty() {
                String::new()
            } else {
                format!(" GROUP BY {}", group_by.join(", "))
            };

            // One group over the limit is enough to know that there are too
            // many. `aggregate_rows_to_json` checks the count.
            let sql = format!(
                "SELECT {} FROM {}{}{} LIMIT {}",
                full_select.join(", "),
                quote_ident(entity),
                where_sql,
                group_sql,
                pylon_kernel::util::query_max_limit().saturating_add(1),
            );

            let column_names: Vec<String> = group_field_names
                .iter()
                .chain(result_fields.iter())
                .cloned()
                .collect();

            Ok((sql, params, column_names))
        }
    }

    /// Project rows from an aggregate `SELECT` into the
    /// `{ rows: [{...}] }` JSON shape both the SQLite path and the
    /// PG path return. Pure post-processing — works on rows produced
    /// from either `Client::query` or `Transaction::query`.
    pub fn aggregate_rows_to_json(
        rows: &[postgres::Row],
        column_names: &[String],
    ) -> Result<serde_json::Value, StorageError> {
        pylon_kernel::util::check_group_count(rows.len()).map_err(|message| StorageError {
            code: "TOO_MANY_GROUPS".into(),
            message,
        })?;
        let mut out: Vec<serde_json::Value> = Vec::with_capacity(rows.len());
        for row in rows {
            let row_json = row_to_json(row);
            if let serde_json::Value::Object(map) = &row_json {
                let mut filtered = serde_json::Map::new();
                for name in column_names {
                    if let Some(v) = map.get(name) {
                        filtered.insert(name.clone(), v.clone());
                    }
                }
                out.push(serde_json::Value::Object(filtered));
            } else {
                out.push(row_json);
            }
        }
        Ok(serde_json::json!({ "rows": out }))
    }

    /// Atomic operation describing a single mutation inside [`LivePostgresAdapter::transact`].
    pub enum TxOp<'a> {
        Insert {
            entity: &'a str,
            data: &'a serde_json::Value,
        },
        Update {
            entity: &'a str,
            id: &'a str,
            data: &'a serde_json::Value,
        },
        Delete {
            entity: &'a str,
            id: &'a str,
        },
    }

    /// Result of a single op inside a transaction.
    #[derive(Debug, Clone)]
    pub enum TxResult {
        Inserted(String),
        Updated(bool),
        Deleted(bool),
    }

    impl LivePostgresAdapter {
        /// Run `ops` inside a single Postgres transaction. Either all of them
        /// commit together or none of them do — there is no partial state on
        /// failure. The ROLLBACK happens implicitly when the `Transaction`
        /// guard is dropped without `commit()` being called.
        pub fn transact(&mut self, ops: &[TxOp<'_>]) -> Result<Vec<TxResult>, StorageError> {
            let mut tx = self.client.transaction().map_err(pg_err)?;
            let mut results: Vec<TxResult> = Vec::with_capacity(ops.len());

            for op in ops {
                match op {
                    TxOp::Insert { entity, data } => {
                        let (sql, values) = build_insert_sql(entity, data)?;
                        let id = match &values[0] {
                            JsonParam::Text(s) => s.clone(),
                            _ => {
                                return Err(StorageError {
                                    code: "PG_INTERNAL".into(),
                                    message: "build_insert_sql produced non-text id param".into(),
                                });
                            }
                        };
                        let params = as_pg_params(&values);
                        tx.execute(sql.as_str(), &params).map_err(pg_err)?;
                        results.push(TxResult::Inserted(id));
                    }
                    TxOp::Update { entity, id, data } => {
                        let (sql, values) = build_update_sql(entity, id, data)?;
                        let params = as_pg_params(&values);
                        let n = tx.execute(sql.as_str(), &params).map_err(pg_err)?;
                        results.push(TxResult::Updated(n > 0));
                    }
                    TxOp::Delete { entity, id } => {
                        let sql = format!("DELETE FROM {} WHERE id = $1", quote_ident(entity));
                        let n = tx.execute(sql.as_str(), &[id]).map_err(pg_err)?;
                        results.push(TxResult::Deleted(n > 0));
                    }
                }
            }

            tx.commit().map_err(pg_err)?;
            Ok(results)
        }
    }

    /// Lift a JSON value into a typed Postgres parameter. The previous
    /// implementation collapsed everything to `String`, which silently
    /// stringified ints/bools and turned JSON `null` into `""` for
    /// nullable columns. Forwarding through `JsonParam` keeps the column
    /// type honest and lets callers `unlink` (set FK to NULL) cleanly.
    fn value_to_pg(v: &serde_json::Value) -> JsonParam {
        JsonParam::from_json(v)
    }

    pub(super) fn row_to_json(row: &postgres::Row) -> serde_json::Value {
        use postgres::types::Type;
        let mut obj = serde_json::Map::new();
        for (i, col) in row.columns().iter().enumerate() {
            let name = col.name().to_string();

            // Use `try_get` everywhere — `Row::get` panics on decode mismatch,
            // and a panic in a query handler poisons the connection mutex,
            // taking down all subsequent reads on this datastore. Anything
            // that fails to decode becomes Null with a one-shot warning.
            //
            // Timestamps and the catch-all path explicitly DON'T request
            // `String` — the postgres crate uses binary protocol by default
            // and there's no `FromSql<String>` impl for TIMESTAMPTZ etc. We
            // ask for `Vec<u8>` and lossy-stringify, which works for all
            // text-shaped columns in either protocol.
            let value: serde_json::Value = match *col.type_() {
                Type::BOOL => try_get_or_null::<Option<bool>>(row, i)
                    .flatten()
                    .map(serde_json::Value::Bool)
                    .unwrap_or(serde_json::Value::Null),
                Type::INT2 => try_get_or_null::<Option<i16>>(row, i)
                    .flatten()
                    .map(|v| serde_json::Value::Number(v.into()))
                    .unwrap_or(serde_json::Value::Null),
                Type::INT4 => try_get_or_null::<Option<i32>>(row, i)
                    .flatten()
                    .map(|v| serde_json::Value::Number(v.into()))
                    .unwrap_or(serde_json::Value::Null),
                Type::INT8 => try_get_or_null::<Option<i64>>(row, i)
                    .flatten()
                    .map(|v| serde_json::Value::Number(v.into()))
                    .unwrap_or(serde_json::Value::Null),
                Type::FLOAT4 => try_get_or_null::<Option<f32>>(row, i)
                    .flatten()
                    .and_then(|v| serde_json::Number::from_f64(v as f64))
                    .map(serde_json::Value::Number)
                    .unwrap_or(serde_json::Value::Null),
                Type::FLOAT8 => try_get_or_null::<Option<f64>>(row, i)
                    .flatten()
                    .and_then(serde_json::Number::from_f64)
                    .map(serde_json::Value::Number)
                    .unwrap_or(serde_json::Value::Null),
                Type::JSON | Type::JSONB => try_get_or_null::<Option<serde_json::Value>>(row, i)
                    .flatten()
                    .unwrap_or(serde_json::Value::Null),
                Type::BYTEA => try_get_or_null::<Option<Vec<u8>>>(row, i)
                    .flatten()
                    .map(|b| serde_json::Value::String(b64(&b)))
                    .unwrap_or(serde_json::Value::Null),
                Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN => {
                    try_get_or_null::<Option<String>>(row, i)
                        .flatten()
                        .map(serde_json::Value::String)
                        .unwrap_or(serde_json::Value::Null)
                }
                Type::TIMESTAMPTZ => {
                    // Decode via chrono::DateTime<Utc> (postgres's
                    // `with-chrono-0_4` feature provides FromSql) and
                    // re-format as ISO 8601 (see `format_timestamp`).
                    try_get_or_null::<Option<chrono::DateTime<chrono::Utc>>>(row, i)
                        .flatten()
                        .map(|dt| serde_json::Value::String(super::format_timestamp(dt)))
                        .unwrap_or(serde_json::Value::Null)
                }
                Type::TIMESTAMP => try_get_or_null::<Option<chrono::NaiveDateTime>>(row, i)
                    .flatten()
                    .map(|dt| serde_json::Value::String(super::format_timestamp(dt.and_utc())))
                    .unwrap_or(serde_json::Value::Null),
                Type::DATE => try_get_or_null::<Option<chrono::NaiveDate>>(row, i)
                    .flatten()
                    .map(|d| serde_json::Value::String(d.format("%Y-%m-%d").to_string()))
                    .unwrap_or(serde_json::Value::Null),
                _ => {
                    // Last resort: ask Postgres to render anything else as
                    // text via a stringifying decode through Vec<u8>. If even
                    // that fails (rare — Postgres types not implementing the
                    // text format), fall through to Null with a warning.
                    match row.try_get::<_, Option<String>>(i) {
                        Ok(Some(s)) => serde_json::Value::String(s),
                        Ok(None) => serde_json::Value::Null,
                        Err(_) => match row.try_get::<_, Option<Vec<u8>>>(i) {
                            Ok(Some(bytes)) => serde_json::Value::String(
                                String::from_utf8_lossy(&bytes).into_owned(),
                            ),
                            _ => serde_json::Value::Null,
                        },
                    }
                }
            };
            obj.insert(name, value);
        }
        serde_json::Value::Object(obj)
    }

    fn try_get_or_null<'a, T>(row: &'a postgres::Row, i: usize) -> Option<T>
    where
        T: postgres::types::FromSql<'a>,
    {
        match row.try_get::<_, T>(i) {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!(
                    "[postgres] decode failed for column {} ({}): {e}",
                    i,
                    row.columns()[i].name()
                );
                None
            }
        }
    }

    /// Minimal base64 encoder so we don't need another dependency just for
    /// the BYTEA column edge case.
    fn b64(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
        let chunks = bytes.chunks(3);
        for chunk in chunks {
            let b = [
                chunk.first().copied().unwrap_or(0),
                chunk.get(1).copied().unwrap_or(0),
                chunk.get(2).copied().unwrap_or(0),
            ];
            out.push(TABLE[(b[0] >> 2) as usize] as char);
            out.push(TABLE[((b[0] & 0x03) << 4 | b[1] >> 4) as usize] as char);
            if chunk.len() > 1 {
                out.push(TABLE[((b[1] & 0x0F) << 2 | b[2] >> 6) as usize] as char);
            } else {
                out.push('=');
            }
            if chunk.len() > 2 {
                out.push(TABLE[(b[2] & 0x3F) as usize] as char);
            } else {
                out.push('=');
            }
        }
        out
    }

    /// The error of a failed statement: `QUERY_TIMEOUT` when it ran past the
    /// statement time limit, as on SQLite, `PG_TX_QUERY_FAILED` when it can
    /// pass if tried again, else `PG_QUERY_FAILED`.
    pub(crate) fn pg_err(e: postgres::Error) -> StorageError {
        // postgres::Error's Display is intentionally short ("db error",
        // "connection error" etc.) — the actual SQLSTATE / detail lives
        // on the source chain. Walk the chain so the final message has
        // enough signal to debug a failed insert/update without
        // attaching a debugger.
        use std::error::Error;
        let mut detail = format!("{e}");
        let mut src: Option<&dyn Error> = e.source();
        while let Some(s) = src {
            detail.push_str(": ");
            detail.push_str(&format!("{s}"));
            src = s.source();
        }
        if e.code() == Some(&postgres::error::SqlState::QUERY_CANCELED) {
            return StorageError {
                code: "QUERY_TIMEOUT".into(),
                message: format!(
                    "Postgres stopped the query: {detail}. Add an index or a narrower filter, or \
                     raise PYLON_PG_STATEMENT_TIMEOUT_MS."
                ),
            };
        }
        let code = match crate::pg_tx_store::pg_error_code(&e) {
            "PG_REJECTED" => "PG_QUERY_FAILED",
            transient => transient,
        };
        StorageError {
            code: code.into(),
            message: format!("Postgres query failed: {detail}"),
        }
    }

    /// Rewrite the leading `SELECT * FROM ` projection produced by
    /// `build_query_filtered_sql` into `SELECT 1 FROM ` so an `EXISTS(...)`
    /// probe avoids reading row columns and can use covering index-only scans.
    pub(crate) fn rewrite_select_star_to_one(sql: &str) -> String {
        match sql.strip_prefix("SELECT * FROM ") {
            Some(rest) => format!("SELECT 1 FROM {rest}"),
            None => sql.to_string(),
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "postgres-live")]
    #[test]
    fn timestamps_keep_their_fractional_seconds() {
        let at = |s: &str| {
            chrono::DateTime::parse_from_rfc3339(s)
                .unwrap()
                .with_timezone(&chrono::Utc)
        };
        // Always milliseconds, the form the runtime stores on SQLite, so
        // the two backends return the same string.
        for (input, stored) in [
            ("2026-04-29T14:28:34Z", "2026-04-29T14:28:34.000Z"),
            ("2026-04-29T14:28:34.789Z", "2026-04-29T14:28:34.789Z"),
            ("2026-04-29T14:28:34.1Z", "2026-04-29T14:28:34.100Z"),
            ("2026-04-29T16:28:34.5+02:00", "2026-04-29T14:28:34.500Z"),
        ] {
            assert_eq!(format_timestamp(at(input)), stored, "{input}");
            assert_eq!(
                pylon_kernel::util::canonical_datetime(input).as_deref(),
                Some(stored),
                "{input}"
            );
        }
        // String order is time order across precisions.
        assert!(
            format_timestamp(at("2026-04-29T14:28:34Z"))
                < format_timestamp(at("2026-04-29T14:28:34.5Z"))
        );
    }

    /// Hand-rolled fixture that matches the snapshots in the tests
    /// below. Decoupled from any example's `pylon.manifest.json` so
    /// changing an example schema doesn't bleed into adapter tests.
    fn test_manifest() -> AppManifest {
        use pylon_kernel::{ManifestEntity, ManifestField, ManifestIndex};
        let f = |name: &str, ty: &str, opt: bool, uniq: bool| ManifestField {
            name: name.into(),
            field_type: ty.into(),
            optional: opt,
            unique: uniq,
            crdt: None,
            server_only: false,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        };
        AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: 1,
            name: "test".into(),
            version: "0.0.0".into(),
            entities: vec![
                ManifestEntity {
                    name: "User".into(),
                    fields: vec![
                        f("email", "string", false, true),
                        f("displayName", "string", false, false),
                        f("createdAt", "datetime", false, false),
                    ],
                    indexes: vec![],
                    relations: vec![],
                    search: None,
                    crdt: true,
                    sync: true,
                    ..Default::default()
                },
                ManifestEntity {
                    name: "Todo".into(),
                    fields: vec![
                        f("title", "string", false, false),
                        f("done", "bool", false, false),
                        f("userId", "id(User)", false, false),
                        f("createdAt", "datetime", false, false),
                    ],
                    indexes: vec![ManifestIndex {
                        name: "by_user".into(),
                        fields: vec!["userId".into()],
                        unique: false,
                        where_clause: None,
                    }],
                    relations: vec![],
                    search: None,
                    crdt: true,
                    sync: true,
                    ..Default::default()
                },
            ],
            queries: vec![],
            actions: vec![],
            policies: vec![],
            routes: vec![],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        }
    }

    #[test]
    fn pg_type_mapping() {
        assert_eq!(pg_column_type("string"), "TEXT");
        assert_eq!(pg_column_type("int"), "BIGINT");
        assert_eq!(pg_column_type("float"), "DOUBLE PRECISION");
        assert_eq!(pg_column_type("bool"), "BOOLEAN");
        assert_eq!(pg_column_type("datetime"), "TIMESTAMPTZ");
        assert_eq!(pg_column_type("richtext"), "TEXT");
        assert_eq!(pg_column_type("json"), "TEXT");
        assert_eq!(pg_column_type("id(User)"), "TEXT");
    }

    #[test]
    fn quote_ident_simple() {
        assert_eq!(quote_ident("User"), "\"User\"");
        assert_eq!(quote_ident("email"), "\"email\"");
    }

    #[test]
    fn quote_ident_escapes_embedded_double_quotes() {
        assert_eq!(quote_ident("col\"name"), "\"col\"\"name\"");
        assert_eq!(quote_ident("a\"b\"c"), "\"a\"\"b\"\"c\"");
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
            "CREATE TABLE IF NOT EXISTS \"User\" (id TEXT PRIMARY KEY NOT NULL, \"email\" TEXT NOT NULL UNIQUE, \"age\" BIGINT)"
        );
    }

    #[test]
    fn create_table_sql_escapes_identifiers() {
        let fields = vec![FieldSpec {
            name: "col\"x".into(),
            field_type: "string".into(),
            optional: false,
            unique: false,
            default: None,
        }];
        let sql = create_table_sql("my\"table", &fields);
        assert!(sql.contains("\"my\"\"table\""));
        assert!(sql.contains("\"col\"\"x\""));
    }

    #[test]
    fn create_index_sql_unique() {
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
        // The whole point of the v0.3.108 fix: a required field
        // added via migration enforces NOT NULL on the new column
        // AND defaults existing rows to '' so the ADD COLUMN doesn't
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
            "ALTER TABLE \"Render\" ADD COLUMN \"count\" BIGINT NOT NULL DEFAULT 0"
        );
    }

    #[test]
    fn add_column_required_bool_defaults_false() {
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
            "ALTER TABLE \"Render\" ADD COLUMN \"active\" BOOLEAN NOT NULL DEFAULT FALSE"
        );
    }

    #[test]
    fn add_column_required_datetime_defaults_epoch() {
        let field = FieldSpec {
            name: "deletedAt".into(),
            field_type: "datetime".into(),
            optional: false,
            unique: false,
            default: None,
        };
        let sql = add_column_sql("Render", &field);
        assert!(
            sql.contains("NOT NULL DEFAULT '1970-01-01T00:00:00Z'::TIMESTAMPTZ"),
            "got {sql}"
        );
    }

    #[test]
    fn add_column_required_reference_stays_nullable() {
        // id(X) refs have no sensible default — we emit a nullable
        // column and log a warning. The operator's expected to write
        // a backfill + ALTER COLUMN SET NOT NULL in a follow-up
        // migration.
        let field = FieldSpec {
            name: "orgId".into(),
            field_type: "id(Organization)".into(),
            optional: false,
            unique: false,
            default: None,
        };
        let sql = add_column_sql("Project", &field);
        assert_eq!(sql, "ALTER TABLE \"Project\" ADD COLUMN \"orgId\" TEXT");
    }

    #[test]
    fn add_column_required_string_unique_gets_both() {
        // NOT NULL DEFAULT '' + UNIQUE simultaneously. The single
        // empty-string default would collide on a non-empty table if
        // multiple new rows landed at once, but at migration time
        // there's exactly one row's worth of default value being
        // backfilled per existing row — operators should treat the
        // unique constraint as effectively "you have to backfill
        // unique values before adding a real second row to this
        // column" and pylon's runtime validation catches that
        // separately.
        let field = FieldSpec {
            name: "slug".into(),
            field_type: "string".into(),
            optional: false,
            unique: true,
            default: None,
        };
        let sql = add_column_sql("Org", &field);
        assert_eq!(
            sql,
            "ALTER TABLE \"Org\" ADD COLUMN \"slug\" TEXT NOT NULL DEFAULT '' UNIQUE"
        );
    }

    #[test]
    fn plan_from_manifest() {
        let adapter = PostgresAdapter;
        let manifest = test_manifest();
        let plan = adapter.plan_schema(&manifest).unwrap();

        // Should have CreateEntity for User and Todo, plus AddIndex for by_user.
        assert!(plan.operations.iter().any(|op| matches!(
            op,
            SchemaOperation::CreateEntity { name, .. } if name == "User"
        )));
        assert!(plan.operations.iter().any(|op| matches!(
            op,
            SchemaOperation::CreateEntity { name, .. } if name == "Todo"
        )));
        assert!(plan.operations.iter().any(|op| matches!(
            op,
            SchemaOperation::AddIndex { entity, name, .. } if entity == "Todo" && name == "by_user"
        )));
    }

    #[test]
    fn plan_to_sql_produces_statements() {
        let adapter = PostgresAdapter;
        let manifest = test_manifest();
        let plan = adapter.plan_schema(&manifest).unwrap();
        let stmts = plan_to_sql(&plan).unwrap();

        // 2 CREATE TABLE (User, Todo) + 1 CREATE INDEX for Todo.by_user
        // + 1 CREATE INDEX for Todo.by_user_done. The Todo manifest also
        // declares a unique by_email index on User which lands as part of
        // the table. Final count: 2 tables + 2 indexes.
        let create_tables = stmts
            .iter()
            .filter(|s| s.starts_with("CREATE TABLE"))
            .count();
        let create_indexes = stmts
            .iter()
            .filter(|s| s.starts_with("CREATE INDEX") || s.starts_with("CREATE UNIQUE INDEX"))
            .count();
        assert_eq!(create_tables, 2);
        assert!(create_indexes >= 1);
        assert!(stmts[0].starts_with("CREATE TABLE"));
        assert!(stmts[1].starts_with("CREATE TABLE"));
    }

    #[test]
    fn plan_to_sql_rejects_unsupported() {
        let plan = SchemaPlan {
            operations: vec![SchemaOperation::RemoveEntity {
                name: "User".into(),
            }],
        };
        let result = plan_to_sql(&plan);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().code, "PG_OP_UNSUPPORTED");
    }

    #[test]
    fn apply_not_implemented() {
        let adapter = PostgresAdapter;
        let plan = SchemaPlan {
            operations: vec![SchemaOperation::Noop],
        };
        let result = adapter.apply_schema(&plan);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().code, "APPLY_NOT_IMPLEMENTED");
    }

    #[test]
    fn sql_uses_quoted_identifiers() {
        let fields = vec![FieldSpec {
            name: "createdAt".into(),
            field_type: "datetime".into(),
            optional: false,
            unique: false,
            default: None,
        }];
        let sql = create_table_sql("User", &fields);
        // Postgres identifiers should be quoted for case-sensitivity.
        assert!(sql.contains("\"User\""));
        assert!(sql.contains("\"createdAt\""));
        assert!(sql.contains("TIMESTAMPTZ"));
    }

    // -- Introspection SQL tests --

    #[test]
    fn schema_fingerprint_is_stable_for_the_same_manifest() {
        // The whole feature: an unchanged manifest must hash identically, or a
        // deploy reflects the catalog again and we are back to 8.2M rows read
        // per boot.
        assert_eq!(
            schema_fingerprint(&test_manifest()),
            schema_fingerprint(&test_manifest())
        );
    }

    #[test]
    fn schema_fingerprint_ignores_manifest_ordering() {
        // Entity/field order is not schema. If it moved the hash, reordering an
        // app.ts export list would trigger a full reflection for nothing.
        let a = test_manifest();
        let mut b = test_manifest();
        b.entities.reverse();
        for e in b.entities.iter_mut() {
            e.fields.reverse();
        }
        assert_eq!(schema_fingerprint(&a), schema_fingerprint(&b));
    }

    #[test]
    fn schema_fingerprint_changes_when_the_schema_does() {
        // The other half: a real DDL-affecting change must NOT be skipped, or
        // the app runs against a database missing its column.
        let base = schema_fingerprint(&test_manifest());

        let mut added_field = test_manifest();
        added_field.entities[0]
            .fields
            .push(pylon_kernel::ManifestField {
                name: "nickname".into(),
                field_type: "string".into(),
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
            });
        assert_ne!(base, schema_fingerprint(&added_field), "new column");

        let mut retyped = test_manifest();
        retyped.entities[0].fields[0].field_type = "int".into();
        assert_ne!(base, schema_fingerprint(&retyped), "column type");

        let mut nullable = test_manifest();
        nullable.entities[0].fields[0].optional = true;
        assert_ne!(base, schema_fingerprint(&nullable), "nullability");

        let mut uniq = test_manifest();
        uniq.entities[0].fields[1].unique = true;
        assert_ne!(base, schema_fingerprint(&uniq), "uniqueness");

        let mut renamed = test_manifest();
        renamed.entities[0].name = "Person".into();
        assert_ne!(base, schema_fingerprint(&renamed), "entity name");

        let mut indexed = test_manifest();
        indexed.entities[0]
            .indexes
            .push(pylon_kernel::ManifestIndex {
                name: "by_nickname".into(),
                fields: vec!["nickname".into()],
                unique: false,
                where_clause: None,
            });
        assert_ne!(base, schema_fingerprint(&indexed), "new index");
    }

    #[test]
    fn schema_fingerprint_ignores_things_that_emit_no_ddl() {
        // Policies, functions and routes cannot change the database, and most
        // deploys only touch those. Hashing them would re-reflect on exactly
        // the deploys this is meant to make free.
        let base = schema_fingerprint(&test_manifest());
        let mut m = test_manifest();
        m.version = "9.9.9".into();
        m.policies.push(pylon_kernel::ManifestPolicy {
            name: "p".into(),
            entity: Some("User".into()),
            allow: "true".into(),
            ..Default::default()
        });
        assert_eq!(base, schema_fingerprint(&m));
    }

    #[test]
    fn schema_state_ddl_is_idempotent_and_single_row() {
        // Runs on every boot, including concurrent ones.
        assert!(SCHEMA_STATE_DDL.contains("IF NOT EXISTS"));
        assert!(SCHEMA_STATE_DDL.contains("id integer PRIMARY KEY"));
    }

    #[test]
    fn introspect_sql_constants_are_valid() {
        // Sanity checks that the SQL strings exist and look reasonable.
        assert!(INTROSPECT_TABLES_SQL.contains("information_schema.tables"));
        assert!(INTROSPECT_COLUMNS_SQL.contains("$1"));
        assert!(INTROSPECT_INDEXES_SQL.contains("$1"));
        assert!(INTROSPECT_TABLES_SQL.contains("_pylon_"));
    }

    // -- Plan from snapshot tests --

    #[test]
    fn plan_from_empty_snapshot_creates_all() {
        let snapshot = crate::SchemaSnapshot { tables: vec![] };
        let manifest = test_manifest();
        let plan = plan_from_snapshot(&snapshot, &manifest);

        assert!(plan.operations.iter().any(|op| matches!(
            op,
            SchemaOperation::CreateEntity { name, .. } if name == "User"
        )));
        assert!(plan.operations.iter().any(|op| matches!(
            op,
            SchemaOperation::CreateEntity { name, .. } if name == "Todo"
        )));
        assert!(plan.operations.iter().any(|op| matches!(
            op,
            SchemaOperation::AddIndex { entity, name, .. } if entity == "Todo" && name == "by_user"
        )));
    }

    #[test]
    fn plan_from_full_snapshot_is_noop() {
        let snapshot = crate::SchemaSnapshot {
            tables: vec![
                crate::TableSnapshot {
                    name: "User".into(),
                    columns: vec![
                        crate::ColumnSnapshot {
                            name: "id".into(),
                            column_type: "TEXT".into(),
                            notnull: true,
                            primary_key: true,
                            has_default: false,
                        },
                        crate::ColumnSnapshot {
                            name: "email".into(),
                            column_type: "TEXT".into(),
                            notnull: true,
                            primary_key: false,
                            has_default: false,
                        },
                        crate::ColumnSnapshot {
                            name: "displayName".into(),
                            column_type: "TEXT".into(),
                            notnull: true,
                            primary_key: false,
                            has_default: false,
                        },
                        crate::ColumnSnapshot {
                            name: "createdAt".into(),
                            column_type: "TIMESTAMPTZ".into(),
                            notnull: true,
                            primary_key: false,
                            has_default: false,
                        },
                    ],
                    indexes: vec![],
                },
                crate::TableSnapshot {
                    name: "Todo".into(),
                    columns: vec![
                        crate::ColumnSnapshot {
                            name: "id".into(),
                            column_type: "TEXT".into(),
                            notnull: true,
                            primary_key: true,
                            has_default: false,
                        },
                        crate::ColumnSnapshot {
                            name: "title".into(),
                            column_type: "TEXT".into(),
                            notnull: true,
                            primary_key: false,
                            has_default: false,
                        },
                        crate::ColumnSnapshot {
                            name: "done".into(),
                            column_type: "BOOLEAN".into(),
                            notnull: true,
                            primary_key: false,
                            has_default: false,
                        },
                        crate::ColumnSnapshot {
                            name: "userId".into(),
                            column_type: "TEXT".into(),
                            notnull: true,
                            primary_key: false,
                            has_default: false,
                        },
                        crate::ColumnSnapshot {
                            name: "createdAt".into(),
                            column_type: "TIMESTAMPTZ".into(),
                            notnull: true,
                            primary_key: false,
                            has_default: false,
                        },
                    ],
                    indexes: vec![crate::IndexSnapshot {
                        name: "Todo_by_user".into(),
                        columns: vec!["userId".into()],
                        unique: false,
                        where_clause: None,
                    }],
                },
            ],
        };
        let manifest = test_manifest();
        let plan = plan_from_snapshot(&snapshot, &manifest);
        assert!(plan.is_empty());
    }

    #[test]
    fn plan_detects_missing_column_in_snapshot() {
        let snapshot = crate::SchemaSnapshot {
            tables: vec![
                crate::TableSnapshot {
                    name: "User".into(),
                    columns: vec![
                        crate::ColumnSnapshot {
                            name: "id".into(),
                            column_type: "TEXT".into(),
                            notnull: true,
                            primary_key: true,
                            has_default: false,
                        },
                        crate::ColumnSnapshot {
                            name: "email".into(),
                            column_type: "TEXT".into(),
                            notnull: true,
                            primary_key: false,
                            has_default: false,
                        },
                        // missing displayName and createdAt
                    ],
                    indexes: vec![],
                },
                crate::TableSnapshot {
                    name: "Todo".into(),
                    columns: vec![
                        crate::ColumnSnapshot {
                            name: "id".into(),
                            column_type: "TEXT".into(),
                            notnull: true,
                            primary_key: true,
                            has_default: false,
                        },
                        crate::ColumnSnapshot {
                            name: "title".into(),
                            column_type: "TEXT".into(),
                            notnull: true,
                            primary_key: false,
                            has_default: false,
                        },
                        crate::ColumnSnapshot {
                            name: "done".into(),
                            column_type: "BOOLEAN".into(),
                            notnull: true,
                            primary_key: false,
                            has_default: false,
                        },
                        crate::ColumnSnapshot {
                            name: "userId".into(),
                            column_type: "TEXT".into(),
                            notnull: true,
                            primary_key: false,
                            has_default: false,
                        },
                        crate::ColumnSnapshot {
                            name: "createdAt".into(),
                            column_type: "TIMESTAMPTZ".into(),
                            notnull: true,
                            primary_key: false,
                            has_default: false,
                        },
                    ],
                    indexes: vec![crate::IndexSnapshot {
                        name: "Todo_by_user".into(),
                        columns: vec!["userId".into()],
                        unique: false,
                        where_clause: None,
                    }],
                },
            ],
        };
        let manifest = test_manifest();
        let plan = plan_from_snapshot(&snapshot, &manifest);

        let add_fields: Vec<_> = plan
            .operations
            .iter()
            .filter(|op| matches!(op, SchemaOperation::AddField { .. }))
            .collect();
        assert_eq!(add_fields.len(), 2); // displayName + createdAt
    }

    // -- CRUD helper tests (no live database required) --

    #[test]
    fn json_value_to_string_handles_all_types() {
        assert_eq!(
            json_value_to_string(&serde_json::Value::String("hello".into())),
            "hello"
        );
        assert_eq!(json_value_to_string(&serde_json::json!(42)), "42");
        assert_eq!(json_value_to_string(&serde_json::json!(1.5)), "1.5");
        assert_eq!(json_value_to_string(&serde_json::Value::Bool(true)), "true");
        assert_eq!(
            json_value_to_string(&serde_json::Value::Bool(false)),
            "false"
        );
        assert_eq!(json_value_to_string(&serde_json::Value::Null), "");
        // Arrays and objects get their JSON representation.
        assert_eq!(
            json_value_to_string(&serde_json::json!([1, 2, 3])),
            "[1,2,3]"
        );
        assert_eq!(
            json_value_to_string(&serde_json::json!({"a": 1})),
            "{\"a\":1}"
        );
    }

    #[test]
    fn generate_id_returns_hex_string() {
        let id = generate_id();
        assert!(!id.is_empty());
        // Must be valid hex characters.
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn generate_id_is_unique_across_calls() {
        let id1 = generate_id();
        let id2 = generate_id();
        assert_ne!(id1, id2);
    }

    #[test]
    fn generate_id_is_lex_sortable() {
        // 1000 IDs back-to-back must come out in monotonically increasing
        // lexicographic order. This is what makes cursor pagination correct.
        let mut ids: Vec<String> = (0..1000).map(|_| generate_id()).collect();
        let sorted = {
            let mut s = ids.clone();
            s.sort();
            s
        };
        assert_eq!(ids, sorted, "generate_id must be lex-monotonic");
        // And every id must be the same width (otherwise lex comparison is
        // wrong at width boundaries).
        let len0 = ids[0].len();
        assert!(ids.iter().all(|id| id.len() == len0));
        ids.dedup();
        assert_eq!(ids.len(), 1000, "no collisions in a tight loop");
    }

    #[test]
    fn build_insert_sql_simple() {
        let data = serde_json::json!({
            "email": "alice@example.com",
            "displayName": "Alice"
        });
        let (sql, values) = build_insert_sql("User", &data).unwrap();

        assert!(sql.starts_with("INSERT INTO \"User\""));
        assert!(sql.contains("id"));
        assert!(sql.contains("$1"));
        assert!(sql.contains("$2"));
        assert!(sql.contains("$3"));
        // First value is the generated ID — JsonParam::Text variant.
        match &values[0] {
            JsonParam::Text(s) => assert!(!s.is_empty()),
            other => panic!("expected Text id param, got {other:?}"),
        }
        assert_eq!(values.len(), 3); // id + 2 fields
    }

    #[test]
    fn build_insert_sql_preserves_json_types() {
        let data = serde_json::json!({
            "n": 42,
            "f": 1.5,
            "b": true,
            "s": "hi",
            "z": null,
        });
        let (_sql, values) = build_insert_sql("T", &data).unwrap();
        // values[0] is the id; remaining are in BTreeMap order ("b","f","n","s","z").
        let kinds: Vec<&JsonParam> = values.iter().skip(1).collect();
        assert!(matches!(kinds[0], JsonParam::Bool(true)));
        assert!(matches!(kinds[1], JsonParam::Float(_)));
        assert!(matches!(kinds[2], JsonParam::Int(42)));
        assert!(matches!(kinds[3], JsonParam::Text(_)));
        assert!(matches!(kinds[4], JsonParam::Null));
    }

    #[test]
    fn build_insert_sql_quotes_column_names() {
        let data = serde_json::json!({"createdAt": "2026-01-01"});
        let (sql, _) = build_insert_sql("Todo", &data).unwrap();
        assert!(sql.contains("\"createdAt\""));
        assert!(sql.contains("\"Todo\""));
    }

    #[test]
    fn build_insert_sql_rejects_non_object() {
        let data = serde_json::json!("not an object");
        let result = build_insert_sql("User", &data);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().code, "PG_INVALID_DATA");
    }

    #[test]
    fn build_update_sql_simple() {
        let data = serde_json::json!({
            "displayName": "Bob",
            "email": "bob@example.com"
        });
        let (sql, values) = build_update_sql("User", "abc123", &data).unwrap();

        assert!(sql.starts_with("UPDATE \"User\" SET"));
        assert!(sql.contains("WHERE id = $1"));
        assert!(sql.contains("$2"));
        assert!(sql.contains("$3"));
        match &values[0] {
            JsonParam::Text(s) => assert_eq!(s, "abc123"),
            other => panic!("expected Text id param, got {other:?}"),
        }
        assert_eq!(values.len(), 3); // id + 2 fields
    }

    #[test]
    fn build_update_sql_quotes_column_names() {
        let data = serde_json::json!({"displayName": "Carol"});
        let (sql, _) = build_update_sql("User", "id1", &data).unwrap();
        assert!(sql.contains("\"displayName\" = $2"));
    }

    #[test]
    fn build_update_sql_rejects_non_object() {
        let data = serde_json::json!(42);
        let result = build_update_sql("User", "id1", &data);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().code, "PG_INVALID_DATA");
    }

    #[test]
    fn build_update_sql_rejects_empty_object() {
        let data = serde_json::json!({});
        let err = build_update_sql("User", "id1", &data).unwrap_err();
        assert_eq!(err.code, "PG_INVALID_DATA");
        assert!(err.message.contains("at least one field"));
    }

    #[cfg(feature = "postgres-live")]
    #[test]
    fn rewrite_select_star_to_one_rewrites_build_query_filtered_sql() {
        let cols = vec!["orgId".to_string(), "userId".to_string()];
        let filter = serde_json::json!({
            "orgId": "org_1",
            "userId": "usr_1",
            "$limit": 1,
        });
        let (sql, params) =
            live::LivePostgresAdapter::build_query_filtered_sql("OrgMember", &filter, &cols)
                .unwrap();
        assert!(sql.starts_with("SELECT * FROM \"OrgMember\""));
        let rewritten = live::rewrite_select_star_to_one(&sql);
        assert!(
            rewritten.starts_with("SELECT 1 FROM \"OrgMember\""),
            "unexpected rewritten SQL: {rewritten}"
        );
        assert!(!rewritten.contains("SELECT *"));
        assert!(rewritten.contains("LIMIT 1"));
        assert_eq!(params.len(), 2);
    }

    #[cfg(feature = "postgres-live")]
    #[test]
    fn build_exists_matching_sql_pub_wraps_select_one_and_preserves_limit() {
        let cols = vec!["orgId".to_string(), "userId".to_string()];
        let (sql, params) = build_exists_matching_sql_pub(
            "OrgMember",
            &serde_json::json!({ "orgId": "org_1", "userId": "usr_1" }),
            &cols,
        )
        .unwrap();
        assert!(
            sql.starts_with("SELECT EXISTS(SELECT 1 FROM \"OrgMember\"") && sql.ends_with(')'),
            "unexpected exists SQL: {sql}"
        );
        assert!(!sql.contains("SELECT *"));
        assert!(sql.contains("LIMIT 1"));
        assert_eq!(params.len(), 2);

        let (explicit_sql, _) = build_exists_matching_sql_pub(
            "OrgMember",
            &serde_json::json!({ "orgId": "org_1", "$limit": 5 }),
            &cols,
        )
        .unwrap();
        assert!(
            explicit_sql.contains("LIMIT 5"),
            "explicit $limit should be preserved: {explicit_sql}"
        );
    }

    #[cfg(feature = "postgres-live")]
    #[test]
    fn build_filtered_sql_with_extra_aliases_table_and_appends_row_filter() {
        let cols = vec!["orgId".to_string(), "status".to_string()];
        let filter = serde_json::json!({
            "status": "open",
            "$search": "urgent",
            "$order": { "status": "desc" },
            "$limit": 10,
            "$offset": 5,
        });
        let (sql, params) = live::LivePostgresAdapter::build_filtered_sql_with_extra(
            "Task",
            &filter,
            &cols,
            false,
            true,
            |first_param, params| {
                params.push(JsonParam::Text("org_me".into()));
                Some(format!("t.\"orgId\" = ${first_param}"))
            },
        )
        .unwrap();

        assert!(
            sql.starts_with("SELECT t.* FROM \"Task\" t WHERE "),
            "expected aliased SELECT: {sql}"
        );
        assert!(
            sql.contains("t.id IN (SELECT entity_id FROM \"_fts_Task\""),
            "expected aliased $search id ref: {sql}"
        );
        assert!(
            sql.contains("(t.\"orgId\" = $3)"),
            "expected pushed row filter with next param index: {sql}"
        );
        assert!(sql.contains("ORDER BY t.\"status\" DESC"), "{sql}");
        assert!(sql.contains("LIMIT 10 OFFSET 5"), "{sql}");
        assert_eq!(params.len(), 3);
    }
}
