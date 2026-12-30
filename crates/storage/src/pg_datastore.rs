//! [`DataStore`] implementation backed by Postgres.
//!
//! Only available with the `postgres-live` feature. Holds a pool of
//! [`LivePostgresAdapter`] connections and checks one out per operation,
//! so concurrent reads (and writes against distinct rows) run in parallel
//! instead of serializing behind a single connection.
//!
//! SQL dialect differences from SQLite:
//! - Parameters use `$1, $2, ...` instead of `?1, ?2, ...`
//! - `id` column is `TEXT PRIMARY KEY`
//! - No `PRAGMA` statements
//!
//! For now, the advanced operations (lookup with field validation,
//! query_filtered with operators, query_graph, link, unlink, transact)
//! reuse the SQLite quote_ident strategy but issue Postgres-dialect SQL.

#![cfg(feature = "postgres-live")]

use std::sync::Arc;
use std::time::Duration;

use pylon_http::{DataError, DataStore};
use pylon_kernel::AppManifest;

use crate::pg_tx_store;
use crate::pool::{ConnectionPool, PooledConnection};
use crate::postgres::live::LivePostgresAdapter;

/// Number of pooled connections when `PYLON_PG_POOL_SIZE` is unset.
const DEFAULT_POOL_SIZE: usize = 8;
/// How long `checkout` waits for a free connection before returning a
/// `PG_POOL_TIMEOUT` error, when `PYLON_PG_CHECKOUT_TIMEOUT_MS` is unset.
const DEFAULT_CHECKOUT_TIMEOUT_MS: u64 = 10_000;
/// Longest one statement may run on a pooled connection, when
/// `PYLON_PG_STATEMENT_TIMEOUT_MS` is unset. Schema changes do not use the
/// pool: `pylon start` and `pylon schema push` open their own connection.
const DEFAULT_STATEMENT_TIMEOUT_MS: u64 = 60_000;
/// Longest a pooled connection may sit inside an open transaction doing
/// nothing, when `PYLON_PG_IDLE_IN_TX_TIMEOUT_MS` is unset. Postgres ends
/// the session after that, which frees its locks and its pool slot.
const DEFAULT_IDLE_IN_TX_TIMEOUT_MS: u64 = 60_000;

fn map_storage_err(e: crate::StorageError) -> DataError {
    DataError {
        code: e.code.to_string(),
        message: e.message,
    }
}

/// Advisory lock of [`PgPool::create_schema`].
const SCHEMA_LOCK_ID: i64 = 0x5059_5343;

/// A shareable pool of live Postgres connections.
///
/// Owns the connection pool, the DSN (to heal a dropped slot in place), and
/// the checkout timeout. The entity store AND every auxiliary auth backend
/// (sessions, OAuth state, accounts, API keys, magic codes, ...) hold an
/// `Arc<PgPool>` and check a connection out per operation. So one app opens
/// ONE pool of connections instead of the datastore pool PLUS a dedicated
/// connection per backend. On a small managed Postgres (PlanetScale PS_5,
/// ~25 connections) that is the difference between fitting with headroom and
/// sitting at the cap, where the next redeploy is refused.
pub struct PgPool {
    pool: ConnectionPool<LivePostgresAdapter>,
    /// Held so `checkout` can reconnect a dropped slot in place.
    url: String,
    /// How long a checkout blocks before timing out.
    checkout_timeout: Duration,
}

impl PgPool {
    /// Open `size` connections eagerly. The first must succeed — a dead
    /// database fails boot loudly. Later failures are non-fatal: the pool
    /// runs with fewer connections (still correct, just less parallel) and
    /// `checkout` heals slots over time. We keep going rather than `break` so
    /// one transient failure doesn't cap the pool below what the database can
    /// actually serve.
    pub fn connect(
        url: &str,
        size: usize,
        checkout_timeout: Duration,
    ) -> Result<Arc<Self>, DataError> {
        let pool = ConnectionPool::new(size);
        let first = open_pooled(url)?;
        pool.add(first);
        for i in 1..size {
            match open_pooled(url) {
                Ok(conn) => pool.add(conn),
                Err(e) => {
                    eprintln!(
                        "[pylon] PG pool: connection {}/{} failed to open ({}); \
                         starting with fewer",
                        i + 1,
                        size,
                        e.message
                    );
                }
            }
        }
        Ok(Arc::new(Self {
            pool,
            url: url.to_string(),
            checkout_timeout,
        }))
    }

    /// Acquire a live connection from the pool, blocking up to
    /// `checkout_timeout`. If the slot we get is known-dead (server restart,
    /// idle timeout), reconnect it in place so the caller always receives a
    /// usable client and the slot stays in rotation — a dropped connection
    /// heals on next use instead of permanently shrinking the pool.
    pub(crate) fn checkout(&self) -> Result<PooledConnection<'_, LivePostgresAdapter>, DataError> {
        let mut conn = self
            .pool
            .get(self.checkout_timeout)
            .map_err(|e| DataError {
                code: "PG_POOL_TIMEOUT".into(),
                message: e.to_string(),
            })?;
        if conn.is_closed() {
            *conn = open_pooled(&self.url)?;
        }
        Ok(conn)
    }

    /// Run `op` against a pooled client, matching `ReconnectingPgClient`'s
    /// contract so the auxiliary auth backends can share this pool without
    /// changing their call sites. `checkout` heals a slot that was dead at
    /// entry (the common idle-timeout case). If the statement then fails
    /// because the connection died mid-flight, reconnect that slot and retry
    /// the op exactly once. A SQL-level error on a live connection is
    /// returned as-is — retrying those would double-execute a valid-but-
    /// rejected statement.
    pub fn with_client<T>(
        &self,
        mut op: impl FnMut(&mut postgres::Client) -> Result<T, postgres::Error>,
    ) -> Result<T, String> {
        let mut conn = self.checkout().map_err(|e| e.message)?;
        match op(conn.client_mut()) {
            Ok(v) => Ok(v),
            Err(first_err) => {
                if conn.is_closed() {
                    *conn = open_pooled(&self.url).map_err(|e| e.message)?;
                    op(conn.client_mut()).map_err(|e| format!("PG statement failed: {e}"))
                } else {
                    Err(format!("PG statement failed: {first_err}"))
                }
            }
        }
    }

    /// Run the statements in `sql` that create or extend the tables of one
    /// store. They are one transaction. Servers that start at the same time
    /// take turns: `CREATE TABLE IF NOT EXISTS` on its own fails when another
    /// connection creates the same table at that moment.
    pub fn create_schema(&self, sql: &str) -> Result<(), String> {
        let sql = format!("SELECT pg_advisory_xact_lock({SCHEMA_LOCK_ID});\n{sql}");
        self.with_client(|c| c.batch_execute(&sql))
            .map_err(|e| format!("PG init schema: {e}"))
    }

    /// Run one operation without replaying it after a mid-flight connection
    /// failure. Use this for operations such as distributed claims where a
    /// retry could acquire a second row after the first transaction committed.
    pub fn with_client_once<T>(
        &self,
        op: impl FnOnce(&mut postgres::Client) -> Result<T, postgres::Error>,
    ) -> Result<T, String> {
        let mut conn = self.checkout().map_err(|e| e.message)?;
        op(conn.client_mut()).map_err(|e| format!("PG statement failed: {e}"))
    }

    /// Check that the pool can hand out a working connection: wait up to
    /// `timeout` for a free slot, then run `SELECT 1`. For the deep health
    /// check, so a full pool or an unreachable database shows as unhealthy.
    pub fn health_probe(&self, timeout: Duration) -> Result<(), String> {
        let mut conn = self.pool.get(timeout).map_err(|_| {
            format!(
                "no free database connection within {}ms",
                timeout.as_millis()
            )
        })?;
        if conn.is_closed() {
            *conn = open_pooled(&self.url).map_err(|e| e.message)?;
        }
        conn.client_mut()
            .simple_query("SELECT 1")
            .map(|_| ())
            .map_err(|e| format!("database query failed: {e}"))
    }

    /// The size of the current database in bytes. Waits up to `timeout` for
    /// a free connection, so a full pool cannot hold the caller.
    pub fn database_size_bytes(&self, timeout: Duration) -> Result<i64, String> {
        let mut conn = self.pool.get(timeout).map_err(|_| {
            format!(
                "no free database connection within {}ms",
                timeout.as_millis()
            )
        })?;
        if conn.is_closed() {
            *conn = open_pooled(&self.url).map_err(|e| e.message)?;
        }
        conn.client_mut()
            .query_one("SELECT pg_database_size(current_database())", &[])
            .map(|row| row.get::<_, i64>(0))
            .map_err(|e| format!("database query failed: {e}"))
    }

    /// Connections checked out and not yet returned.
    pub fn in_use_count(&self) -> usize {
        self.pool.in_use_count()
    }

    /// Idle connections currently in the pool (for diagnostics/tests).
    pub fn available_count(&self) -> usize {
        self.pool.available_count()
    }

    /// Pool capacity — the app's steady-state Postgres connection footprint
    /// (plus the scheduler-leader session, which stays dedicated).
    pub fn max_size(&self) -> usize {
        self.pool.max_size()
    }
}

/// Wrapper that implements `DataStore` around a shared [`PgPool`].
///
/// Each `DataStore` read checks out its own connection, so N reads run on
/// N connections concurrently. Transactions (`with_transaction*`, `transact`)
/// pin ONE connection for the closure body — different transactions take
/// different connections, so they don't serialize behind a global lock;
/// Postgres' own row locking arbitrates conflicts. Pool size is governed by
/// `PYLON_PG_POOL_SIZE` (default 8). The pool is `Arc`-shared with the
/// auxiliary auth backends via [`shared_pool`](Self::shared_pool).
pub struct PostgresDataStore {
    pool: Arc<PgPool>,
    manifest: AppManifest,
    /// Column types per table, for [`DataStore::list_after_filtered`].
    column_types: std::sync::Mutex<crate::pg_row_filter::ColumnTypes>,
}

/// Which way [`PostgresDataStore::scan_filtered`] walks ids.
#[derive(Clone, Copy)]
enum ScanOrder {
    Ascending,
    Descending,
}

/// Transaction-scoped Postgres safety timeouts applied via `SET LOCAL`
/// right after `BEGIN` so they never leak onto the pooled connection after
/// commit/rollback. Used by mutation handlers to bound lock contention and
/// stalled Bun IPC round-trips.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PgTxTimeouts {
    pub lock_timeout: Option<Duration>,
    pub idle_in_transaction_session_timeout: Option<Duration>,
}

fn format_pg_local_timeout_sql(setting: &str, timeout: Duration) -> String {
    let ms = timeout.as_millis().clamp(1, u32::MAX as u128);
    format!("SET LOCAL {setting} = '{ms}ms'")
}

impl PostgresDataStore {
    pub fn connect(url: &str, manifest: AppManifest) -> Result<Self, DataError> {
        let pool = PgPool::connect(url, pool_size_from_env(), checkout_timeout_from_env())?;
        Ok(Self {
            pool,
            manifest,
            column_types: Default::default(),
        })
    }

    /// Hand out an `Arc` to the underlying connection pool so the auxiliary
    /// auth backends share it instead of each opening a dedicated connection.
    pub fn shared_pool(&self) -> Arc<PgPool> {
        Arc::clone(&self.pool)
    }

    /// The column types of `tables`, from the cache unless `fresh` or a
    /// table is not in it yet.
    fn column_types(
        &self,
        client: &mut postgres::Client,
        tables: &[&str],
        fresh: bool,
    ) -> Result<crate::pg_row_filter::ColumnTypes, DataError> {
        let cached = {
            let cache = self.column_types.lock().unwrap_or_else(|e| e.into_inner());
            tables
                .iter()
                .map(|t| Some((t.to_string(), cache.get(*t)?.clone())))
                .collect::<Option<crate::pg_row_filter::ColumnTypes>>()
        };
        if let Some(types) = cached.filter(|_| !fresh) {
            return Ok(types);
        }
        let mut read = crate::pg_row_filter::column_types(client, tables)
            .map_err(pg_tx_store::pg_err_to_data)?;
        for table in tables {
            read.entry(table.to_string()).or_default();
        }
        let mut cache = self.column_types.lock().unwrap_or_else(|e| e.into_inner());
        for (table, types) in &read {
            cache.insert(table.clone(), types.clone());
        }
        Ok(read)
    }

    /// Up to `limit` rows past the `from` id in `order` that can pass
    /// `filter` (every row when `None`). The filter runs in the query; a
    /// part of it on a column the table lacks, or holds as another type,
    /// keeps more rows (see [`crate::pg_row_filter::render`]).
    fn scan_filtered(
        &self,
        entity: &str,
        from: Option<&str>,
        limit: usize,
        filter: Option<&pylon_kernel::row_filter::RowFilter>,
        order: ScanOrder,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        use crate::pg_row_filter;
        let mut conn = self.checkout()?;
        let first_param = if from.is_some() { 3 } else { 2 };
        let mut tables = Vec::new();
        if let Some(filter) = filter {
            pg_row_filter::tables(entity, filter, &mut tables);
        }
        let (cursor_op, direction) = match order {
            ScanOrder::Ascending => (">", "ASC"),
            ScanOrder::Descending => ("<", "DESC"),
        };
        let table = crate::postgres::quote_ident_pub(entity);
        let capped: i64 = limit.min(10_000) as i64;
        // Cached column types first. A column the cache lacks (added
        // since), or a statement the cached types got wrong (a column
        // dropped or changed since), reads them again once.
        let mut fresh = false;
        loop {
            let mut params: Vec<crate::postgres::JsonParam> = Vec::new();
            let condition = match filter {
                Some(filter) => {
                    let types = self.column_types(conn.client_mut(), &tables, fresh)?;
                    let rendered =
                        pg_row_filter::render(entity, filter, &types, first_param, &mut params);
                    if !rendered.exact && !fresh {
                        fresh = true;
                        continue;
                    }
                    rendered.sql
                }
                None => "TRUE".to_string(),
            };
            let mut bound: Vec<&(dyn postgres::types::ToSql + Sync)> = Vec::new();
            let mut clauses = Vec::new();
            if let Some(cursor) = &from {
                bound.push(cursor);
                clauses.push(format!("t.id {cursor_op} $1"));
            }
            if condition != "TRUE" {
                clauses.push(condition);
            }
            bound.push(&capped);
            bound.extend(
                params
                    .iter()
                    .map(|p| p as &(dyn postgres::types::ToSql + Sync)),
            );
            let where_clause = if clauses.is_empty() {
                String::new()
            } else {
                format!(" WHERE {}", clauses.join(" AND "))
            };
            let limit_param = first_param - 1;
            let sql = format!(
                "SELECT * FROM {table} t{where_clause} ORDER BY t.id {direction} LIMIT ${limit_param}"
            );
            match conn.client_mut().query(sql.as_str(), &bound) {
                Ok(rows) => return Ok(rows.iter().map(crate::postgres::row_to_json_pub).collect()),
                Err(_) if filter.is_some() && !fresh => fresh = true,
                Err(e) => return Err(pg_tx_store::pg_err_to_data(e)),
            }
        }
    }

    /// Acquire a live connection from the shared pool. See [`PgPool::checkout`].
    fn checkout(&self) -> Result<PooledConnection<'_, LivePostgresAdapter>, DataError> {
        self.pool.checkout()
    }

    fn map_err(e: crate::StorageError) -> DataError {
        map_storage_err(e)
    }

    /// Borrow one pooled postgres client for the duration of the closure.
    /// Used for one-shot bootstrap work (e.g. creating the CRDT sidecar
    /// table on runtime open) that doesn't need an explicit transaction.
    /// The connection is checked out for the closure body and returned to
    /// the pool on return, so other operations keep running on the other
    /// connections. Errors acquiring a connection (checkout timeout)
    /// propagate as `E::from(DataError)`.
    pub fn with_client<F, T, E>(&self, body: F) -> Result<T, E>
    where
        F: FnOnce(&mut postgres::Client) -> Result<T, E>,
        E: From<DataError>,
    {
        let mut conn = self.checkout().map_err(E::from)?;
        body(conn.client_mut())
    }

    /// Run `body` inside a real Postgres transaction, exposing the
    /// raw `&mut Transaction` so the caller can interleave CRDT
    /// snapshot writes, materialized entity writes, and FTS shadow
    /// maintenance through the SAME transaction. This is the
    /// atomicity primitive the runtime layer needs — without it, the
    /// snapshot persists as one autocommit and the row write as
    /// another, and a failure between them desyncs the CRDT layer
    /// from the materialized columns.
    ///
    /// Commits on `Ok`, rolls back (via Drop) on `Err`. Errors from
    /// the transaction infrastructure itself (checkout timeout, BEGIN,
    /// COMMIT) propagate as `E::from(DataError)`.
    ///
    /// **Don't re-enter the store from inside the closure.** This pins
    /// one pooled connection for the whole closure; calling back into
    /// `with_transaction`/`with_client`/`transact` from `body` checks out
    /// a SECOND connection, and deep nesting can exhaust the pool (a
    /// checkout then blocks up to the timeout). The runtime path enforces
    /// this by structure: the closures only call free functions in
    /// `pg_tx_store` and `pg_search` that take the `&mut Transaction`
    /// directly.
    pub fn with_transaction_raw<F, T, E>(&self, body: F) -> Result<T, E>
    where
        F: FnOnce(&mut crate::pg_exec::CachedTransaction<'_>) -> Result<T, E>,
        E: From<DataError>,
    {
        let mut conn = self.checkout().map_err(E::from)?;
        let tx = conn.client_mut().transaction().map_err(|e| {
            E::from(DataError {
                code: "PG_BEGIN_FAILED".into(),
                message: format!("BEGIN failed: {e}"),
            })
        })?;
        let mut tx = crate::pg_exec::CachedTransaction::new(tx);
        match body(&mut tx) {
            Ok(value) => {
                tx.commit().map_err(|e| E::from(commit_error(e)))?;
                Ok(value)
            }
            Err(e) => {
                // Drop runs implicit ROLLBACK against the postgres
                // connection. Caller's Err propagates as-is.
                drop(tx);
                Err(e)
            }
        }
    }

    /// Run a search query against an entity's PG-side FTS shadow
    /// (`_fts_<entity>`). Checks out one connection for the three
    /// round-trips (hits / total / facet counts); concurrent searches run
    /// on the other pooled connections.
    pub fn run_search(
        &self,
        entity: &str,
        config: &crate::search::SearchConfig,
        query: &crate::search::SearchQuery,
    ) -> Result<crate::search::SearchResult, crate::StorageError> {
        let mut conn = self.checkout().map_err(|e| crate::StorageError {
            code: e.code,
            message: e.message,
        })?;
        crate::pg_search::run_search(conn.client_mut(), entity, config, query)
    }

    /// Fetch vector hit documents without embedding columns.
    pub fn vector_documents(
        &self,
        entity: &pylon_kernel::ManifestEntity,
        ids: &[String],
    ) -> Result<Vec<serde_json::Value>, DataError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut conn = self.checkout()?;
        crate::pg_vector::fetch_documents(conn.client_mut(), entity, ids).map_err(Self::map_err)
    }

    /// Exact k-NN scan over a `vector(dims)` column. Returns
    /// `(id, score)` best-first; the runtime layer fetches + normalizes
    /// the hit rows.
    pub fn run_vector_scan(
        &self,
        entity: &str,
        field: &str,
        query_vec: &[f32],
        metric: crate::vector::VectorMetric,
        limit: usize,
        filter: &std::collections::HashMap<String, serde_json::Value>,
    ) -> Result<Vec<(String, f64)>, crate::StorageError> {
        let mut conn = self.checkout().map_err(|e| crate::StorageError {
            code: e.code,
            message: e.message,
        })?;
        crate::pg_vector::scan_topk(
            conn.client_mut(),
            entity,
            field,
            query_vec,
            metric,
            limit,
            filter,
        )
    }

    pub fn with_transaction<F, T, E>(&self, body: F) -> Result<T, E>
    where
        F: FnOnce(&dyn DataStore) -> Result<T, E>,
        E: From<DataError>,
    {
        self.with_transaction_inner(None, PgTxTimeouts::default(), body)
    }

    /// Variant of `with_transaction` that installs a runtime-supplied
    /// CRDT hook on the underlying `PgTxStore`. Used by FnOpsImpl's
    /// PG mutation path so a TS handler's `ctx.db.X` calls on
    /// `crdt: true` entities maintain the CRDT sidecar in the same
    /// transaction. Without the hook, those writes commit the
    /// materialized row but skip the LoroDoc snapshot — codex
    /// flagged this as a desync vector.
    pub fn with_transaction_crdt<F, T, E>(
        &self,
        crdt_hook: std::sync::Arc<dyn pg_tx_store::PgCrdtHook>,
        body: F,
    ) -> Result<T, E>
    where
        F: FnOnce(&dyn DataStore) -> Result<T, E>,
        E: From<DataError>,
    {
        self.with_transaction_inner(Some(crdt_hook), PgTxTimeouts::default(), body)
    }

    /// Variant of [`with_transaction_crdt`] that also applies transaction-local
    /// `lock_timeout` and `idle_in_transaction_session_timeout` via `SET LOCAL`
    /// right after `BEGIN`, bounding lock waits and stalled Bun IPC calls.
    pub fn with_transaction_crdt_timeouts<F, T, E>(
        &self,
        crdt_hook: std::sync::Arc<dyn pg_tx_store::PgCrdtHook>,
        timeouts: PgTxTimeouts,
        body: F,
    ) -> Result<T, E>
    where
        F: FnOnce(&dyn DataStore) -> Result<T, E>,
        E: From<DataError>,
    {
        self.with_transaction_inner(Some(crdt_hook), timeouts, body)
    }

    fn with_transaction_inner<F, T, E>(
        &self,
        crdt_hook: Option<std::sync::Arc<dyn pg_tx_store::PgCrdtHook>>,
        timeouts: PgTxTimeouts,
        body: F,
    ) -> Result<T, E>
    where
        F: FnOnce(&dyn DataStore) -> Result<T, E>,
        E: From<DataError>,
    {
        let mut conn = self.checkout().map_err(E::from)?;
        let mut tx = conn.client_mut().transaction().map_err(|e| {
            E::from(DataError {
                code: "PG_BEGIN_FAILED".into(),
                message: format!("BEGIN failed: {e}"),
            })
        })?;
        if let Some(lock_timeout) = timeouts.lock_timeout {
            let sql = format_pg_local_timeout_sql("lock_timeout", lock_timeout);
            tx.batch_execute(&sql).map_err(|e| {
                E::from(DataError {
                    code: "PG_BEGIN_FAILED".into(),
                    message: format!("SET LOCAL lock_timeout failed: {e}"),
                })
            })?;
        }
        if let Some(idle_timeout) = timeouts.idle_in_transaction_session_timeout {
            let sql =
                format_pg_local_timeout_sql("idle_in_transaction_session_timeout", idle_timeout);
            tx.batch_execute(&sql).map_err(|e| {
                E::from(DataError {
                    code: "PG_BEGIN_FAILED".into(),
                    message: format!("SET LOCAL idle_in_transaction_session_timeout failed: {e}"),
                })
            })?;
        }
        let store = match crdt_hook {
            Some(hook) => pg_tx_store::PgTxStore::with_crdt(tx, &self.manifest, hook),
            None => pg_tx_store::PgTxStore::new(tx, &self.manifest),
        };
        match body(&store) {
            Ok(value) => {
                store.commit().map_err(|e| E::from(commit_error(e)))?;
                Ok(value)
            }
            Err(e) => {
                // PgTxStore::Drop runs ROLLBACK + on_rollback hook.
                drop(store);
                Err(e)
            }
        }
    }
}

/// The error of a failed COMMIT. After an `ERROR` from Postgres the
/// transaction is rolled back, and the code tells whether it can pass if
/// tried again. A lost connection, or a `FATAL` that ends it, can come after
/// the commit: `PG_COMMIT_FAILED`.
fn commit_error(e: postgres::Error) -> DataError {
    use postgres::error::Severity;
    let severity = e.as_db_error().and_then(|db| db.parsed_severity());
    if severity == Some(Severity::Error) {
        return pg_tx_store::pg_err_to_data(e);
    }
    DataError {
        code: "PG_COMMIT_FAILED".into(),
        message: format!("COMMIT failed: {e}"),
    }
}

impl PostgresDataStore {
    /// `query_filtered`, passing each row to `take` as it arrives. An error
    /// of `take` ends the read.
    pub fn query_filtered_while(
        &self,
        entity: &str,
        filter: &serde_json::Value,
        take: &mut dyn FnMut(&serde_json::Value) -> Result<(), crate::StorageError>,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        let ent = self
            .manifest
            .entities
            .iter()
            .find(|e| e.name == entity)
            .ok_or_else(|| DataError {
                code: "ENTITY_NOT_FOUND".into(),
                message: format!("Unknown entity: \"{entity}\""),
            })?;
        let columns: Vec<String> = ent.fields.iter().map(|f| f.name.clone()).collect();

        let mut conn = self.checkout()?;
        conn.query_filtered_while(entity, filter, &columns, take)
            .map_err(Self::map_err)
    }
}

impl DataStore for PostgresDataStore {
    fn manifest(&self) -> &AppManifest {
        &self.manifest
    }

    fn insert(&self, entity: &str, data: &serde_json::Value) -> Result<String, DataError> {
        // Wrap CRUD + search maintenance in one transaction so a failure
        // on the FTS shadow row rolls the entity insert back too. Without
        // this the entity row would commit on its own and the FTS row
        // would lag — search results would silently miss the new row.
        self.with_transaction(|store| store.insert(entity, data))
    }

    fn get_by_id(&self, entity: &str, id: &str) -> Result<Option<serde_json::Value>, DataError> {
        let mut conn = self.checkout()?;
        conn.get_by_id(entity, id).map_err(Self::map_err)
    }

    fn list(&self, entity: &str) -> Result<Vec<serde_json::Value>, DataError> {
        let mut conn = self.checkout()?;
        conn.list(entity).map_err(Self::map_err)
    }

    fn list_after(
        &self,
        entity: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        let mut conn = self.checkout()?;
        conn.list_after(entity, after, limit).map_err(Self::map_err)
    }

    /// Runs the filter in the query: `WHERE id > $1 AND (<filter>)`.
    fn list_after_filtered(
        &self,
        entity: &str,
        after: Option<&str>,
        limit: usize,
        filter: &pylon_kernel::row_filter::RowFilter,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        self.scan_filtered(entity, after, limit, Some(filter), ScanOrder::Ascending)
    }

    fn list_last(
        &self,
        entity: &str,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Option<Vec<serde_json::Value>>, DataError> {
        self.scan_filtered(entity, before, limit, None, ScanOrder::Descending)
            .map(Some)
    }

    fn list_last_filtered(
        &self,
        entity: &str,
        before: Option<&str>,
        limit: usize,
        filter: &pylon_kernel::row_filter::RowFilter,
    ) -> Result<Option<Vec<serde_json::Value>>, DataError> {
        self.scan_filtered(entity, before, limit, Some(filter), ScanOrder::Descending)
            .map(Some)
    }

    fn update(&self, entity: &str, id: &str, data: &serde_json::Value) -> Result<bool, DataError> {
        // Same atomicity as `insert` — entity write + FTS rebuild share
        // one BEGIN/COMMIT.
        self.with_transaction(|store| store.update(entity, id, data))
    }

    fn delete(&self, entity: &str, id: &str) -> Result<bool, DataError> {
        // FK CASCADE on `_fts_<entity>.entity_id` would clean up
        // automatically, but PgTxStore::delete also runs the explicit
        // `apply_delete` so the maintenance contract matches SQLite.
        self.with_transaction(|store| store.delete(entity, id))
    }

    fn lookup(
        &self,
        entity: &str,
        field: &str,
        value: &str,
    ) -> Result<Option<serde_json::Value>, DataError> {
        // Validate the field against the manifest BEFORE quoting it into SQL.
        // Otherwise a caller could pass any string and we'd happily query an
        // arbitrary column (or get a Postgres error from a missing one).
        let ent = self
            .manifest
            .entities
            .iter()
            .find(|e| e.name == entity)
            .ok_or_else(|| DataError {
                code: "ENTITY_NOT_FOUND".into(),
                message: format!("Unknown entity: \"{entity}\""),
            })?;
        if field != "id" && !ent.fields.iter().any(|f| f.name == field) {
            return Err(DataError {
                code: "UNKNOWN_COLUMN".into(),
                message: format!("Unknown column \"{field}\" on entity \"{entity}\""),
            });
        }

        let mut conn = self.checkout()?;
        conn.lookup_field(entity, field, value)
            .map_err(Self::map_err)
    }

    fn link(
        &self,
        entity: &str,
        id: &str,
        relation: &str,
        target_id: &str,
    ) -> Result<bool, DataError> {
        let ent = self
            .manifest
            .entities
            .iter()
            .find(|e| e.name == entity)
            .ok_or_else(|| DataError {
                code: "ENTITY_NOT_FOUND".into(),
                message: format!("Unknown entity: \"{entity}\""),
            })?;
        let rel = ent
            .relations
            .iter()
            .find(|r| r.name == relation)
            .ok_or_else(|| DataError {
                code: "RELATION_NOT_FOUND".into(),
                message: format!("Relation \"{relation}\" not found"),
            })?;
        let data = serde_json::json!({ rel.field.clone(): target_id });
        self.update(entity, id, &data)
    }

    fn unlink(&self, entity: &str, id: &str, relation: &str) -> Result<bool, DataError> {
        let ent = self
            .manifest
            .entities
            .iter()
            .find(|e| e.name == entity)
            .ok_or_else(|| DataError {
                code: "ENTITY_NOT_FOUND".into(),
                message: format!("Unknown entity: \"{entity}\""),
            })?;
        let rel = ent
            .relations
            .iter()
            .find(|r| r.name == relation)
            .ok_or_else(|| DataError {
                code: "RELATION_NOT_FOUND".into(),
                message: format!("Relation \"{relation}\" not found"),
            })?;
        let data = serde_json::json!({ rel.field.clone(): serde_json::Value::Null });
        self.update(entity, id, &data)
    }

    fn aggregate(
        &self,
        entity: &str,
        spec: &serde_json::Value,
    ) -> Result<serde_json::Value, DataError> {
        let ent = self
            .manifest
            .entities
            .iter()
            .find(|e| e.name == entity)
            .ok_or_else(|| DataError {
                code: "ENTITY_NOT_FOUND".into(),
                message: format!("Unknown entity: \"{entity}\""),
            })?;
        let columns: Vec<String> = ent.fields.iter().map(|f| f.name.clone()).collect();

        let mut conn = self.checkout()?;
        conn.aggregate(entity, spec, &columns)
            .map_err(Self::map_err)
    }

    fn count_filtered(&self, entity: &str, filter: &serde_json::Value) -> Result<usize, DataError> {
        let ent = self
            .manifest
            .entities
            .iter()
            .find(|e| e.name == entity)
            .ok_or_else(|| DataError {
                code: "ENTITY_NOT_FOUND".into(),
                message: format!("Unknown entity: \"{entity}\""),
            })?;
        let columns: Vec<String> = ent.fields.iter().map(|f| f.name.clone()).collect();

        let mut conn = self.checkout()?;
        conn.count_filtered(entity, filter, &columns)
            .map_err(Self::map_err)
    }

    fn count_filtered_with_row_filter(
        &self,
        entity: &str,
        filter: &serde_json::Value,
        row_filter: &pylon_kernel::row_filter::RowFilter,
    ) -> Result<usize, DataError> {
        let ent = self
            .manifest
            .entities
            .iter()
            .find(|e| e.name == entity)
            .ok_or_else(|| DataError {
                code: "ENTITY_NOT_FOUND".into(),
                message: format!("Unknown entity: \"{entity}\""),
            })?;
        let columns: Vec<String> = ent.fields.iter().map(|f| f.name.clone()).collect();

        let mut conn = self.checkout()?;
        let mut tables = Vec::new();
        crate::pg_row_filter::tables(entity, row_filter, &mut tables);
        let mut fresh = false;
        loop {
            let types = self.column_types(conn.client_mut(), &tables, fresh)?;
            let mut exact = true;
            let (inner_sql, params) = LivePostgresAdapter::build_filtered_sql_with_extra(
                entity,
                filter,
                &columns,
                false,
                true,
                |first_param, params| {
                    let rendered = crate::pg_row_filter::render(
                        entity,
                        row_filter,
                        &types,
                        first_param,
                        params,
                    );
                    exact = rendered.exact;
                    Some(rendered.sql)
                },
            )
            .map_err(Self::map_err)?;
            if !exact && !fresh {
                fresh = true;
                continue;
            }
            let bound: Vec<&(dyn postgres::types::ToSql + Sync)> = params
                .iter()
                .map(|p| p as &(dyn postgres::types::ToSql + Sync))
                .collect();
            let count_sql = format!("SELECT COUNT(*) FROM ({inner_sql}) AS pylon_count");
            match conn.client_mut().query_one(count_sql.as_str(), &bound) {
                Ok(row) => return Ok(row.get::<_, i64>(0).max(0) as usize),
                Err(_) if !fresh => fresh = true,
                Err(e) => return Err(pg_tx_store::pg_err_to_data(e)),
            }
        }
    }

    fn count_matching(&self, entity: &str, filter: &serde_json::Value) -> Result<u64, DataError> {
        let ent = self
            .manifest
            .entities
            .iter()
            .find(|e| e.name == entity)
            .ok_or_else(|| DataError {
                code: "ENTITY_NOT_FOUND".into(),
                message: format!("Unknown entity: \"{entity}\""),
            })?;
        let columns: Vec<String> = ent.fields.iter().map(|f| f.name.clone()).collect();

        let mut conn = self.checkout()?;
        conn.count_matching(entity, filter, &columns)
            .map_err(Self::map_err)
    }

    fn exists_matching(&self, entity: &str, filter: &serde_json::Value) -> Result<bool, DataError> {
        let ent = self
            .manifest
            .entities
            .iter()
            .find(|e| e.name == entity)
            .ok_or_else(|| DataError {
                code: "ENTITY_NOT_FOUND".into(),
                message: format!("Unknown entity: \"{entity}\""),
            })?;
        let columns: Vec<String> = ent.fields.iter().map(|f| f.name.clone()).collect();

        let mut conn = self.checkout()?;
        conn.exists_matching(entity, filter, &columns)
            .map_err(Self::map_err)
    }

    fn query_filtered(
        &self,
        entity: &str,
        filter: &serde_json::Value,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        self.query_filtered_while(entity, filter, &mut |_| Ok(()))
    }

    fn query_filtered_with_row_filter(
        &self,
        entity: &str,
        filter: &serde_json::Value,
        row_filter: &pylon_kernel::row_filter::RowFilter,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        let ent = self
            .manifest
            .entities
            .iter()
            .find(|e| e.name == entity)
            .ok_or_else(|| DataError {
                code: "ENTITY_NOT_FOUND".into(),
                message: format!("Unknown entity: \"{entity}\""),
            })?;
        let columns: Vec<String> = ent.fields.iter().map(|f| f.name.clone()).collect();

        let mut conn = self.checkout()?;
        let mut tables = Vec::new();
        crate::pg_row_filter::tables(entity, row_filter, &mut tables);
        let mut fresh = false;
        loop {
            let types = self.column_types(conn.client_mut(), &tables, fresh)?;
            let mut exact = true;
            let (sql, params) = LivePostgresAdapter::build_filtered_sql_with_extra(
                entity,
                filter,
                &columns,
                false,
                true,
                |first_param, params| {
                    let rendered = crate::pg_row_filter::render(
                        entity,
                        row_filter,
                        &types,
                        first_param,
                        params,
                    );
                    exact = rendered.exact;
                    Some(rendered.sql)
                },
            )
            .map_err(Self::map_err)?;
            if !exact && !fresh {
                fresh = true;
                continue;
            }
            let bound: Vec<&(dyn postgres::types::ToSql + Sync)> = params
                .iter()
                .map(|p| p as &(dyn postgres::types::ToSql + Sync))
                .collect();
            match conn.client_mut().query(sql.as_str(), &bound) {
                Ok(rows) => return Ok(rows.iter().map(crate::postgres::row_to_json_pub).collect()),
                Err(_) if !fresh => fresh = true,
                Err(e) => return Err(pg_tx_store::pg_err_to_data(e)),
            }
        }
    }

    fn query_graph(&self, query: &serde_json::Value) -> Result<serde_json::Value, DataError> {
        let obj = query.as_object().ok_or_else(|| DataError {
            code: "INVALID_QUERY".into(),
            message: "Graph query must be a JSON object".into(),
        })?;
        let mut results = serde_json::Map::new();
        let mut budget = crate::graph::GraphBudget::from_env();
        for (entity_name, opts) in obj {
            // Validate entity exists up front so the error matches the
            // SQLite path (`ENTITY_NOT_FOUND` not `PG_QUERY_FAILED`).
            let ent = self
                .manifest
                .entities
                .iter()
                .find(|e| e.name == *entity_name)
                .ok_or_else(|| DataError {
                    code: "ENTITY_NOT_FOUND".into(),
                    message: format!("Unknown entity: \"{entity_name}\""),
                })?;

            let filter = crate::graph::parent_filter(opts);
            let rows = self.query_filtered(entity_name, &filter)?;

            // Fetch each relation once for all selected parents.
            let rows = if let Some(include) = opts.get("include").and_then(|v| v.as_object()) {
                crate::pg_graph::expand_includes(
                    rows,
                    ent,
                    include,
                    &mut budget,
                    |relation, keys, limit| {
                        let mut conn = self.checkout()?;
                        crate::pg_graph::fetch_relation(
                            conn.client_mut(),
                            &self.manifest,
                            relation,
                            keys,
                            limit,
                        )
                    },
                )?
            } else {
                rows
            };
            results.insert(entity_name.clone(), serde_json::Value::Array(rows));
        }
        Ok(serde_json::Value::Object(results))
    }

    fn transact(
        &self,
        ops: &[serde_json::Value],
    ) -> Result<(bool, Vec<serde_json::Value>), DataError> {
        use crate::pg_tx_store::{tx_delete, tx_insert, tx_update};

        // Validate every op shape up front so a malformed payload
        // doesn't open a tx and immediately roll back.
        #[derive(Clone)]
        enum Op<'a> {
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

        let mut typed: Vec<Op<'_>> = Vec::with_capacity(ops.len());
        for op in ops {
            let op_type = op.get("op").and_then(|v| v.as_str()).unwrap_or("");
            let entity = op
                .get("entity")
                .and_then(|v| v.as_str())
                .ok_or_else(|| DataError {
                    code: "TX_INVALID_OP".into(),
                    message: "Each transact op must have an \"entity\" field".into(),
                })?;
            match op_type {
                "insert" => {
                    let data = op.get("data").ok_or_else(|| DataError {
                        code: "TX_INVALID_OP".into(),
                        message: "insert op requires \"data\"".into(),
                    })?;
                    typed.push(Op::Insert { entity, data });
                }
                "update" => {
                    let id = op
                        .get("id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| DataError {
                            code: "TX_INVALID_OP".into(),
                            message: "update op requires \"id\"".into(),
                        })?;
                    let data = op.get("data").ok_or_else(|| DataError {
                        code: "TX_INVALID_OP".into(),
                        message: "update op requires \"data\"".into(),
                    })?;
                    typed.push(Op::Update { entity, id, data });
                }
                "delete" => {
                    let id = op
                        .get("id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| DataError {
                            code: "TX_INVALID_OP".into(),
                            message: "delete op requires \"id\"".into(),
                        })?;
                    typed.push(Op::Delete { entity, id });
                }
                other => {
                    return Err(DataError {
                        code: "TX_INVALID_OP".into(),
                        message: format!("unknown op \"{other}\""),
                    });
                }
            }
        }

        // Run each op through the same `tx_*` helpers PgTxStore uses
        // — so FTS shadow rows + future maintenance hooks stay
        // consistent whether the batch arrived via /api/transact or
        // a TS mutation handler. Codex flagged that the previous path
        // bypassed FTS via `LivePostgresAdapter::transact`.
        let manifest = self.manifest.clone();
        self.with_transaction_raw(|tx| -> Result<(bool, Vec<serde_json::Value>), DataError> {
            let mut json_results: Vec<serde_json::Value> = Vec::with_capacity(typed.len());
            for op in &typed {
                let result = match op {
                    Op::Insert { entity, data } => {
                        let id = tx_insert(tx, &manifest, entity, data)?;
                        serde_json::json!({ "op": "insert", "id": id })
                    }
                    Op::Update { entity, id, data } => {
                        let updated = tx_update(tx, &manifest, entity, id, data)?;
                        serde_json::json!({ "op": "update", "id": id, "updated": updated })
                    }
                    Op::Delete { entity, id } => {
                        let deleted = tx_delete(tx, &manifest, entity, id)?;
                        serde_json::json!({ "op": "delete", "id": id, "deleted": deleted })
                    }
                };
                json_results.push(result);
            }
            Ok((true, json_results))
        })
    }
}

/// Open one pooled connection with the session limits applied, so a stuck
/// statement or an abandoned transaction cannot keep a pool slot forever.
fn open_pooled(url: &str) -> Result<LivePostgresAdapter, DataError> {
    let mut conn = LivePostgresAdapter::connect(url).map_err(map_storage_err)?;
    let limits = session_limits_sql(
        env_ms(
            "PYLON_PG_STATEMENT_TIMEOUT_MS",
            DEFAULT_STATEMENT_TIMEOUT_MS,
        ),
        env_ms(
            "PYLON_PG_IDLE_IN_TX_TIMEOUT_MS",
            DEFAULT_IDLE_IN_TX_TIMEOUT_MS,
        ),
    );
    conn.client_mut()
        .batch_execute(&limits)
        .map_err(|e| DataError {
            code: "PG_CONNECT_FAILED".into(),
            message: format!("set the session limits: {e}"),
        })?;
    Ok(conn)
}

/// The `SET` statements for the pooled-session limits. 0 turns a limit off.
fn session_limits_sql(statement_ms: u64, idle_in_tx_ms: u64) -> String {
    format!(
        "SET statement_timeout = {statement_ms}; \
         SET idle_in_transaction_session_timeout = {idle_in_tx_ms};"
    )
}

/// Milliseconds from `name`. Unset or unparseable falls back to `default`;
/// an explicit 0 is kept (it turns the limit off).
fn env_ms(name: &str, default: u64) -> u64 {
    parse_ms(std::env::var(name).ok().as_deref(), default)
}

fn parse_ms(raw: Option<&str>, default: u64) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

/// Pool size from `PYLON_PG_POOL_SIZE`, clamped to at least 1 (the pool
/// rejects a zero capacity). Falls back to [`DEFAULT_POOL_SIZE`].
fn pool_size_from_env() -> usize {
    parse_pool_size(std::env::var("PYLON_PG_POOL_SIZE").ok().as_deref())
}

/// Checkout timeout from `PYLON_PG_CHECKOUT_TIMEOUT_MS` (must be > 0).
/// Falls back to [`DEFAULT_CHECKOUT_TIMEOUT_MS`].
fn checkout_timeout_from_env() -> Duration {
    parse_checkout_timeout(
        std::env::var("PYLON_PG_CHECKOUT_TIMEOUT_MS")
            .ok()
            .as_deref(),
    )
}

/// Pure parse of the pool-size config (split out so it's testable without
/// touching the process-global environment). Unparseable / zero / negative
/// values fall back: a zero would panic `ConnectionPool::new`.
fn parse_pool_size(raw: Option<&str>) -> usize {
    raw.and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.max(1))
        .unwrap_or(DEFAULT_POOL_SIZE)
}

/// Pure parse of the checkout-timeout config. Zero / unparseable falls back
/// to the default so a misconfigured `0` can't turn every checkout into an
/// instant timeout.
fn parse_checkout_timeout(raw: Option<&str>) -> Duration {
    let ms = raw
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_CHECKOUT_TIMEOUT_MS);
    Duration::from_millis(ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pooled connections carry the session limits, and the health probe
    /// fails when no slot frees up in time. Env-gated: PYLON_TEST_PG_URL.
    #[test]
    fn pooled_sessions_have_limits_and_probe_reports_a_full_pool() {
        let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
            eprintln!("skipping: PYLON_TEST_PG_URL not set");
            return;
        };
        let pool = PgPool::connect(&url, 1, Duration::from_secs(1)).expect("pool");
        pool.health_probe(Duration::from_millis(500))
            .expect("a free pool is healthy");
        {
            let mut conn = pool.checkout().expect("checkout");
            let row = conn
                .client_mut()
                .query_one(
                    "SELECT current_setting('statement_timeout'), \
                            current_setting('idle_in_transaction_session_timeout')",
                    &[],
                )
                .unwrap();
            assert_eq!(row.get::<_, String>(0), "1min");
            assert_eq!(row.get::<_, String>(1), "1min");
            // The only slot is in use, so the probe cannot get one.
            let err = pool
                .health_probe(Duration::from_millis(100))
                .expect_err("a full pool is unhealthy");
            assert!(err.contains("no free database connection"), "{err}");
        }
    }

    /// A COMMIT that Postgres refused did not store anything. One that ended
    /// with the connection perhaps did. Env-gated: PYLON_TEST_PG_URL.
    #[test]
    fn a_failed_commit_is_told_from_an_unknown_one() {
        let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
            eprintln!("skipping: PYLON_TEST_PG_URL not set");
            return;
        };
        for (action, code) in [
            (
                "RAISE EXCEPTION 'x' USING ERRCODE = '40001'",
                "PG_TX_QUERY_FAILED",
            ),
            (
                "RAISE EXCEPTION 'x' USING ERRCODE = '53200'",
                "PG_TX_QUERY_FAILED",
            ),
            ("RAISE EXCEPTION 'x' USING ERRCODE = '23505'", "PG_REJECTED"),
            (
                "PERFORM pg_terminate_backend(pg_backend_pid())",
                "PG_COMMIT_FAILED",
            ),
        ] {
            let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
            // The trigger runs in the COMMIT.
            client
                .batch_execute(&format!(
                    "CREATE TEMP TABLE commit_test (id int);
                     CREATE FUNCTION pg_temp.commit_test() RETURNS trigger AS $$
                     BEGIN {action}; RETURN NULL; END $$ LANGUAGE plpgsql;
                     CREATE CONSTRAINT TRIGGER commit_test AFTER INSERT ON commit_test
                     DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
                     EXECUTE FUNCTION pg_temp.commit_test();"
                ))
                .unwrap();
            let mut tx = client.transaction().unwrap();
            tx.execute("INSERT INTO commit_test VALUES (1)", &[])
                .unwrap();
            let err = commit_error(tx.commit().unwrap_err());
            assert_eq!(err.code, code, "{action}: {}", err.message);
        }
    }

    #[test]
    fn session_limits_default_and_allow_off() {
        assert_eq!(parse_ms(None, 60_000), 60_000);
        assert_eq!(parse_ms(Some("garbage"), 60_000), 60_000);
        assert_eq!(parse_ms(Some(" 5000 "), 60_000), 5_000);
        assert_eq!(parse_ms(Some("0"), 60_000), 0);
        assert_eq!(
            session_limits_sql(30_000, 0),
            "SET statement_timeout = 30000; SET idle_in_transaction_session_timeout = 0;"
        );
    }

    #[test]
    fn parse_pool_size_defaults_when_absent_or_garbage() {
        assert_eq!(parse_pool_size(None), DEFAULT_POOL_SIZE);
        assert_eq!(parse_pool_size(Some("")), DEFAULT_POOL_SIZE);
        assert_eq!(parse_pool_size(Some("not-a-number")), DEFAULT_POOL_SIZE);
        assert_eq!(parse_pool_size(Some("-3")), DEFAULT_POOL_SIZE);
    }

    #[test]
    fn parse_pool_size_honors_valid_values() {
        assert_eq!(parse_pool_size(Some("1")), 1);
        assert_eq!(parse_pool_size(Some("16")), 16);
        assert_eq!(parse_pool_size(Some("  4  ")), 4);
    }

    #[test]
    fn parse_pool_size_clamps_zero_to_one() {
        // 0 would panic ConnectionPool::new("max_size must be at least 1").
        assert_eq!(parse_pool_size(Some("0")), 1);
    }

    #[test]
    fn parse_checkout_timeout_defaults_and_parses() {
        assert_eq!(
            parse_checkout_timeout(None),
            Duration::from_millis(DEFAULT_CHECKOUT_TIMEOUT_MS)
        );
        assert_eq!(
            parse_checkout_timeout(Some("garbage")),
            Duration::from_millis(DEFAULT_CHECKOUT_TIMEOUT_MS)
        );
        // A misconfigured 0 must NOT become a zero-duration (instant-timeout)
        // checkout — fall back to the default instead.
        assert_eq!(
            parse_checkout_timeout(Some("0")),
            Duration::from_millis(DEFAULT_CHECKOUT_TIMEOUT_MS)
        );
        assert_eq!(
            parse_checkout_timeout(Some("250")),
            Duration::from_millis(250)
        );
    }

    #[test]
    fn format_pg_local_timeout_sql_clamps_and_formats() {
        assert_eq!(
            format_pg_local_timeout_sql("lock_timeout", Duration::from_secs(5)),
            "SET LOCAL lock_timeout = '5000ms'"
        );
        assert_eq!(
            format_pg_local_timeout_sql("idle_in_transaction_session_timeout", Duration::ZERO),
            "SET LOCAL idle_in_transaction_session_timeout = '1ms'"
        );
    }
}
