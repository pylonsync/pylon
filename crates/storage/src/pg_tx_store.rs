//! [`PgTxStore`] — a `DataStore` impl backed by a single in-progress
//! Postgres transaction. Powers TS-function `Mutation` handlers on
//! Postgres-backed deploys: every `ctx.db.X` call routes through the
//! same transaction, reads see the handler's own pending writes, and
//! a thrown error rolls everything back atomically.
//!
//! All the heavy lifting lives in PgConn-generic free functions
//! (`tx_insert`, `tx_update`, `tx_delete`, etc.) so the runtime layer
//! can call the same primitives inside its own held transaction —
//! that's how CRDT projection + entity write + FTS maintenance all
//! land in one BEGIN/COMMIT.
//!
//! Lifetime contract: the inner `postgres::Transaction<'_>` borrows
//! the `&mut Client` that the caller (`PostgresDataStore::with_transaction`)
//! locked via the inner mutex. The store cannot outlive that lock —
//! see `PostgresDataStore::with_transaction` for the closure pattern
//! that enforces this.

#![cfg(feature = "postgres-live")]

use std::sync::Mutex;

use pylon_http::{DataError, DataStore, RowUpdate, UpdatedRow};
use pylon_kernel::AppManifest;

use crate::pg_exec::{CachedTransaction, PgConn};
use crate::pg_search;
use crate::postgres::{
    aggregate_rows_to_json_pub, build_aggregate_sql_pub, build_count_matching_sql_pub,
    build_exists_matching_sql_pub, build_insert_sql, build_query_filtered_sql_pub,
    build_update_sql, quote_ident_pub, JsonParam,
};

// ---------------------------------------------------------------------------
// PgConn-generic primitives — used by PgTxStore AND by the runtime
// layer's CRDT-augmented closures so both compose into one tx.
// ---------------------------------------------------------------------------

/// `as_pg_params` lifts `&[JsonParam]` into the slice-of-refs the
/// postgres driver wants. Free function so it's reachable from any
/// caller (PgTxStore, runtime-side helpers).
pub fn as_pg_params(values: &[JsonParam]) -> Vec<&(dyn postgres::types::ToSql + Sync)> {
    values
        .iter()
        .map(|v| v as &(dyn postgres::types::ToSql + Sync))
        .collect()
}

/// Insert one entity row + maintain its FTS shadow (if any) through
/// the supplied connection (Client or Transaction). Returns the
/// generated id (or the caller-supplied id from `data["id"]`).
pub fn tx_insert<C: PgConn>(
    conn: &mut C,
    manifest: &AppManifest,
    entity: &str,
    data: &serde_json::Value,
) -> Result<String, DataError> {
    insert_row(conn, manifest, entity, data, false).map(|(id, _)| id)
}

/// [`tx_insert`], also returning the row as stored (`RETURNING *`), so a
/// caller that needs the row does not read it back.
pub fn tx_insert_returning<C: PgConn>(
    conn: &mut C,
    manifest: &AppManifest,
    entity: &str,
    data: &serde_json::Value,
) -> Result<(String, Option<serde_json::Value>), DataError> {
    insert_row(conn, manifest, entity, data, true)
}

fn insert_row<C: PgConn>(
    conn: &mut C,
    manifest: &AppManifest,
    entity: &str,
    data: &serde_json::Value,
    returning: bool,
) -> Result<(String, Option<serde_json::Value>), DataError> {
    let (mut sql, values) = build_insert_sql(entity, data).map_err(|e| DataError {
        code: e.code,
        message: e.message,
    })?;
    let id = match &values[0] {
        JsonParam::Text(s) => s.clone(),
        _ => {
            return Err(DataError {
                code: "PG_INTERNAL".into(),
                message: "build_insert_sql produced non-text id param".into(),
            });
        }
    };
    let params = as_pg_params(&values);
    let row = if returning {
        sql.push_str(" RETURNING *");
        conn.query_opt(&sql, &params)
            .map_err(pg_err_to_data)?
            .map(|row| crate::postgres::row_to_json_pub(&row))
    } else {
        conn.execute(&sql, &params).map_err(pg_err_to_data)?;
        None
    };
    if let Some(cfg) = search_config_for(manifest, entity) {
        // Build the FTS payload from the data the caller passed +
        // the resolved id, so text-field projection sees the
        // landed row's shape.
        let mut row_with_id = data.clone();
        if let Some(obj) = row_with_id.as_object_mut() {
            obj.insert("id".into(), serde_json::Value::String(id.clone()));
        }
        pg_search::apply_insert(conn, entity, &id, &row_with_id, &cfg)
            .map_err(search_err_to_data)?;
    }
    record_after_edit(conn, manifest, entity, &id)?;
    Ok((id, row))
}

/// Update one entity row + maintain its FTS shadow.
///
/// FTS maintenance needs the post-update row state to rebuild the
/// tsvector correctly. To avoid a lost-update race between concurrent
/// `tx_update` calls (codex-flagged: two replicas read the same
/// pre-update row, both compute their own merge, last write wins on
/// the FTS shadow but might not match the row's actual final state)
/// we lock the row via `SELECT ... FOR UPDATE` BEFORE the UPDATE.
/// Then any concurrent `tx_update` blocks until we commit, after
/// which it reads the new post-update state for its own merge.
///
/// Returns false when the row doesn't exist: there is nothing to lock
/// and nothing is written.
pub fn tx_update<C: PgConn>(
    conn: &mut C,
    manifest: &AppManifest,
    entity: &str,
    id: &str,
    data: &serde_json::Value,
) -> Result<bool, DataError> {
    let Some(before) = tx_lock_row(conn, entity, id)? else {
        return Ok(false);
    };
    Ok(tx_update_locked(conn, manifest, entity, id, data, &before)?.is_some())
}

/// Lock a row for the rest of the transaction and read it (`SELECT * ...
/// FOR UPDATE`). `None` when no row has `id`.
pub fn tx_lock_row<C: PgConn>(
    conn: &mut C,
    entity: &str,
    id: &str,
) -> Result<Option<serde_json::Value>, DataError> {
    let sql = format!(
        "SELECT * FROM {} WHERE id = $1 FOR UPDATE",
        quote_ident_pub(entity)
    );
    let row = conn.query_opt(&sql, &[&id]).map_err(pg_err_to_data)?;
    Ok(row.map(|r| crate::postgres::row_to_json_pub(&r)))
}

/// Update a row this transaction locked with [`tx_lock_row`]; `before` is
/// the row it read. Maintains the FTS shadow and the afterEdit outbox, and
/// returns the row as stored after the write (`RETURNING *`).
pub fn tx_update_locked<C: PgConn>(
    conn: &mut C,
    manifest: &AppManifest,
    entity: &str,
    id: &str,
    data: &serde_json::Value,
    before: &serde_json::Value,
) -> Result<Option<serde_json::Value>, DataError> {
    let (mut sql, values) = build_update_sql(entity, id, data).map_err(|e| DataError {
        code: e.code,
        message: e.message,
    })?;
    sql.push_str(" RETURNING *");
    let params = as_pg_params(&values);
    let Some(row) = conn.query_opt(&sql, &params).map_err(pg_err_to_data)? else {
        return Ok(None);
    };
    if let Some(cfg) = search_config_for(manifest, entity) {
        pg_search::apply_update(conn, entity, id, before, data, &cfg)
            .map_err(search_err_to_data)?;
    }
    record_after_edit(conn, manifest, entity, id)?;
    Ok(Some(crate::postgres::row_to_json_pub(&row)))
}

/// Whether an id appears twice.
fn has_repeated_ids<'i>(ids: impl Iterator<Item = &'i str>) -> bool {
    let mut seen = std::collections::HashSet::new();
    ids.into_iter().any(|id| !seen.insert(id))
}

/// Take a row's CRDT advisory lock for the rest of the transaction.
/// Every CRDT write, and a delete, takes it before any row lock, so they
/// queue on it instead of locking the snapshot, side, and entity rows in
/// different orders.
pub fn lock_crdt_row<C: PgConn>(
    conn: &mut C,
    entity: &str,
    row_id: &str,
) -> Result<(), postgres::Error> {
    conn.execute(
        "SELECT pg_advisory_xact_lock($1::int, $2::int)",
        &[&crdt_lock_key(entity), &crdt_lock_key(row_id)],
    )
    .map(|_| ())
}

/// Hash a string into an i32 suitable for `pg_advisory_xact_lock`.
/// PG's two-key advisory lock form takes int4 args; we use SipHash
/// (the std hasher) and truncate to 32 bits. Collisions are
/// possible but the worst outcome is two unrelated rows blocking
/// each other briefly — never correctness loss.
fn crdt_lock_key(s: &str) -> i32 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut hasher);
    let h = hasher.finish();
    // Take the low 32 bits and reinterpret as i32 — PG accepts the
    // full int4 range. Using `as i32` would panic-truncate; `as u32
    // as i32` round-trips through the bit pattern.
    (h as u32) as i32
}

/// Delete one entity row + clear its FTS shadow. The FK CASCADE on
/// `_fts_<entity>.entity_id` already covers shadow cleanup when the
/// entity row is dropped, but we call the explicit helper too so the
/// maintenance contract matches the SQLite path.
pub fn tx_delete<C: PgConn>(
    conn: &mut C,
    manifest: &AppManifest,
    entity: &str,
    id: &str,
) -> Result<bool, DataError> {
    let sql = format!("DELETE FROM {} WHERE id = $1", quote_ident_pub(entity));
    if let Some(cfg) = search_config_for(manifest, entity) {
        pg_search::apply_delete(conn, entity, id, &cfg).map_err(search_err_to_data)?;
    }
    let n = conn.execute(&sql, &[&id]).map_err(pg_err_to_data)?;
    if n > 0 {
        record_after_edit(conn, manifest, entity, id)?;
        queue_service_destroys(conn, manifest, entity, id)?;
    }
    Ok(n > 0)
}

/// Queue the deletion of the deleted row's service instances, in the
/// delete's own transaction. A new row with the same id does not take the
/// entry back. The SQLite twin is pylon-runtime's
/// `service_rows::queue_sqlite`.
pub fn queue_service_destroys<C: PgConn>(
    conn: &mut C,
    manifest: &AppManifest,
    entity: &str,
    id: &str,
) -> Result<(), DataError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    for service in manifest.services_of_row(entity, id) {
        conn.execute(
            &format!(
                "INSERT INTO {} (service, key, next_at) VALUES ($1, $2, $3) \
                 ON CONFLICT (service, key) DO NOTHING",
                pylon_kernel::SERVICE_DESTROY_TABLE
            ),
            &[&service, &id, &now],
        )
        .map_err(pg_err_to_data)?;
    }
    Ok(())
}

/// Note the row in the outbox in the write's own transaction, so a
/// committed write always gets its `afterEdit` run (the runtime's
/// dispatcher turns due rows into jobs). Writes in one window share the
/// row.
pub fn record_after_edit<C: PgConn>(
    conn: &mut C,
    manifest: &AppManifest,
    entity: &str,
    id: &str,
) -> Result<(), DataError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let Some(due) = manifest.outbox_due_at(entity, now).map(|at| at as i64) else {
        return Ok(());
    };
    conn.execute(
        &format!(
            // DO UPDATE, not DO NOTHING: it locks a row an earlier write
            // already made, so the dispatcher (FOR UPDATE SKIP LOCKED)
            // cannot take it until this transaction ends, and the run sees
            // this write.
            // `gen` is random per inserted row and kept on conflict; the
            // job id carries it (see pylon-runtime's after_edit.rs).
            "INSERT INTO {} (entity, row_id, due_at, gen, deletes_queued) VALUES ($1, $2, $3, $4, true) \
             ON CONFLICT (entity, row_id, due_at) DO UPDATE SET due_at = EXCLUDED.due_at",
            pylon_kernel::AFTER_EDIT_TABLE
        ),
        &[&entity, &id, &due, &rand::random::<i64>()],
    )
    .map(|_| ())
    .map_err(pg_err_to_data)
}

/// [`record_after_edit`] for many rows of one entity, in one statement.
pub fn record_after_edits<C: PgConn>(
    conn: &mut C,
    manifest: &AppManifest,
    entity: &str,
    ids: &[&str],
) -> Result<(), DataError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let Some(due) = manifest.outbox_due_at(entity, now).map(|at| at as i64) else {
        return Ok(());
    };
    // ON CONFLICT cannot touch one row twice in a statement.
    let mut unique: Vec<&str> = ids.to_vec();
    unique.sort_unstable();
    unique.dedup();
    if unique.is_empty() {
        return Ok(());
    }
    let gens: Vec<i64> = unique.iter().map(|_| rand::random::<i64>()).collect();
    conn.execute(
        &format!(
            // Same row shape and conflict rule as `record_after_edit`.
            "INSERT INTO {} (entity, row_id, due_at, gen, deletes_queued) \
             SELECT $1, u.row_id, $2, u.gen, true FROM unnest($3::text[], $4::bigint[]) AS u(row_id, gen) \
             ON CONFLICT (entity, row_id, due_at) DO UPDATE SET due_at = EXCLUDED.due_at",
            pylon_kernel::AFTER_EDIT_TABLE
        ),
        &[&entity, &due, &unique, &gens],
    )
    .map(|_| ())
    .map_err(pg_err_to_data)
}

/// Rows per batched statement. Also kept under Postgres' 65,535
/// parameters by [`rows_per_statement`].
const BATCH_ROWS: usize = 500;

/// Rows of `params_per_row` parameters each that fit one statement.
fn rows_per_statement(params_per_row: usize) -> usize {
    (u16::MAX as usize / params_per_row.max(1)).clamp(1, BATCH_ROWS)
}

/// Take the CRDT advisory locks of many rows (see [`lock_crdt_row`]) in
/// one statement. The keys are taken in sorted order, the same in every
/// batch, so two batches over the same rows wait instead of deadlocking.
pub fn lock_crdt_rows<C: PgConn>(
    conn: &mut C,
    entity: &str,
    ids: &[&str],
) -> Result<(), postgres::Error> {
    let entity_key = crdt_lock_key(entity);
    let mut keys: Vec<i32> = ids.iter().map(|id| crdt_lock_key(id)).collect();
    keys.sort_unstable();
    keys.dedup();
    // unnest keeps the array's order, and the locks are taken row by row
    // in it.
    conn.query(
        "SELECT count(pg_advisory_xact_lock($1::int, k)) FROM unnest($2::int[]) AS u(k)",
        &[&entity_key, &keys],
    )
    .map(|_| ())
}

/// Lock rows for the rest of the transaction and read them, in id order
/// (two batches over the same rows wait instead of deadlocking). A row
/// that does not exist is not in the map.
pub fn tx_lock_rows<C: PgConn>(
    conn: &mut C,
    entity: &str,
    ids: &[&str],
) -> Result<std::collections::HashMap<String, serde_json::Value>, DataError> {
    let sql = format!(
        "SELECT * FROM {} WHERE id = ANY($1) ORDER BY id FOR UPDATE",
        quote_ident_pub(entity)
    );
    let mut sorted = ids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut rows = std::collections::HashMap::with_capacity(ids.len());
    for chunk in sorted.chunks(BATCH_ROWS) {
        conn.query_each(&sql, &[&chunk], &mut |row| {
            let row = crate::postgres::row_to_json_pub(&row);
            if let Some(id) = row.get("id").and_then(|v| v.as_str()) {
                rows.insert(id.to_string(), row.clone());
            }
        })
        .map_err(pg_err_to_data)?;
    }
    Ok(rows)
}

/// [`tx_insert_returning`] for many rows of one entity: one multi-row
/// INSERT per set of columns. Returns `(id, row)` in the order of `rows`.
pub fn tx_insert_many_returning<C: PgConn>(
    conn: &mut C,
    manifest: &AppManifest,
    entity: &str,
    rows: &[serde_json::Value],
) -> Result<Vec<(String, Option<serde_json::Value>)>, DataError> {
    let mut prepared = Vec::with_capacity(rows.len());
    for data in rows {
        prepared.push(
            crate::postgres::insert_columns(data).map_err(|e| DataError {
                code: e.code,
                message: e.message,
            })?,
        );
    }
    let id_of = |values: &[JsonParam]| match &values[0] {
        JsonParam::Text(id) => id.clone(),
        _ => unreachable!("insert_columns puts the id first, as text"),
    };
    // Rows with the same columns share a statement.
    let mut groups: Vec<(&[String], Vec<usize>)> = Vec::new();
    for (i, (columns, _)) in prepared.iter().enumerate() {
        match groups.iter_mut().find(|(c, _)| *c == columns.as_slice()) {
            Some((_, members)) => members.push(i),
            None => groups.push((columns, vec![i])),
        }
    }
    let mut stored: std::collections::HashMap<String, serde_json::Value> =
        std::collections::HashMap::with_capacity(rows.len());
    for (columns, members) in groups {
        for chunk in members.chunks(rows_per_statement(columns.len())) {
            let mut tuples = Vec::with_capacity(chunk.len());
            let mut params: Vec<&(dyn postgres::types::ToSql + Sync)> =
                Vec::with_capacity(chunk.len() * columns.len());
            for &i in chunk {
                let base = params.len();
                let placeholders: Vec<String> = (1..=columns.len())
                    .map(|n| format!("${}", base + n))
                    .collect();
                tuples.push(format!("({})", placeholders.join(", ")));
                params.extend(as_pg_params(&prepared[i].1));
            }
            let sql = format!(
                "INSERT INTO {} ({}) VALUES {} RETURNING *",
                quote_ident_pub(entity),
                columns.join(", "),
                tuples.join(", ")
            );
            conn.query_each(&sql, &params, &mut |row| {
                let row = crate::postgres::row_to_json_pub(&row);
                if let Some(id) = row.get("id").and_then(|v| v.as_str()) {
                    stored.insert(id.to_string(), row.clone());
                }
            })
            .map_err(pg_err_to_data)?;
        }
    }
    let ids: Vec<String> = prepared.iter().map(|(_, values)| id_of(values)).collect();
    if let Some(cfg) = search_config_for(manifest, entity) {
        let texts: Vec<(String, String)> = rows
            .iter()
            .zip(&ids)
            .filter_map(|(data, id)| {
                // The payload with the resolved id, as `tx_insert` builds it.
                let mut row_with_id = data.clone();
                if let Some(obj) = row_with_id.as_object_mut() {
                    obj.insert("id".into(), serde_json::Value::String(id.clone()));
                }
                pg_search::insert_text(&row_with_id, &cfg).map(|text| (id.clone(), text))
            })
            .collect();
        pg_search::upsert_texts(conn, entity, &texts, &cfg).map_err(search_err_to_data)?;
    }
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    record_after_edits(conn, manifest, entity, &id_refs)?;
    Ok(ids
        .into_iter()
        .map(|id| {
            let row = stored.remove(&id);
            (id, row)
        })
        .collect())
}

/// Column types as Postgres spells them (`format_type`), for the casts
/// a batched UPDATE needs: a value in a VALUES list has no column to
/// take its type from.
fn column_types<C: PgConn>(
    conn: &mut C,
    entity: &str,
) -> Result<std::collections::HashMap<String, String>, DataError> {
    let rows = conn
        .query(
            "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod) FROM pg_attribute a \
             WHERE a.attrelid = $1::text::regclass AND a.attnum > 0 AND NOT a.attisdropped",
            &[&quote_ident_pub(entity)],
        )
        .map_err(pg_err_to_data)?;
    Ok(rows
        .iter()
        .map(|row| (row.get::<_, String>(0), row.get::<_, String>(1)))
        .collect())
}

/// One row of [`tx_update_many_locked`]: its id, the patch, and the row
/// as read under its lock.
pub struct LockedUpdate<'r> {
    pub id: &'r str,
    pub data: &'r serde_json::Value,
    pub before: &'r serde_json::Value,
}

/// [`tx_update_locked`] for many rows of one entity this transaction
/// locked with [`tx_lock_rows`]; ids must be distinct. One `UPDATE ...
/// FROM (VALUES ...) RETURNING *` per set of patched fields. Returns the
/// rows after, in the order of `rows`.
pub fn tx_update_many_locked<C: PgConn>(
    conn: &mut C,
    manifest: &AppManifest,
    entity: &str,
    rows: &[LockedUpdate<'_>],
) -> Result<Vec<Option<serde_json::Value>>, DataError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let mut patches = Vec::with_capacity(rows.len());
    for row in rows {
        let mut columns = crate::postgres::update_columns(row.data).map_err(|e| DataError {
            code: e.code,
            message: e.message,
        })?;
        columns.sort_by(|a, b| a.0.cmp(&b.0));
        patches.push(columns);
    }
    let types = column_types(conn, entity)?;
    // Rows that set the same fields share a statement.
    let mut groups: Vec<(Vec<&str>, Vec<usize>)> = Vec::new();
    for (i, columns) in patches.iter().enumerate() {
        let keys: Vec<&str> = columns.iter().map(|(key, _)| key.as_str()).collect();
        match groups.iter_mut().find(|(k, _)| *k == keys) {
            Some((_, members)) => members.push(i),
            None => groups.push((keys, vec![i])),
        }
    }
    let table = quote_ident_pub(entity);
    let mut stored: std::collections::HashMap<String, serde_json::Value> =
        std::collections::HashMap::with_capacity(rows.len());
    for (keys, members) in groups {
        let mut casts = Vec::with_capacity(keys.len());
        for key in &keys {
            let ty = types.get(*key).ok_or_else(|| DataError {
                code: "PG_REJECTED".into(),
                message: format!("column \"{key}\" of relation \"{entity}\" does not exist"),
            })?;
            casts.push(ty.as_str());
        }
        let set: Vec<String> = keys
            .iter()
            .map(|key| format!("{0} = v.{0}", quote_ident_pub(key)))
            .collect();
        let value_columns: Vec<String> = keys.iter().map(|key| quote_ident_pub(key)).collect();
        for chunk in members.chunks(rows_per_statement(keys.len() + 1)) {
            let mut tuples = Vec::with_capacity(chunk.len());
            let mut ids: Vec<JsonParam> = Vec::with_capacity(chunk.len());
            for &i in chunk {
                ids.push(JsonParam::Text(rows[i].id.to_string()));
            }
            let mut params: Vec<&(dyn postgres::types::ToSql + Sync)> =
                Vec::with_capacity(chunk.len() * (keys.len() + 1));
            for (n, &i) in chunk.iter().enumerate() {
                let base = params.len();
                let mut placeholders = vec![format!("${}::text", base + 1)];
                placeholders.extend(
                    casts
                        .iter()
                        .enumerate()
                        .map(|(c, ty)| format!("${}::{ty}", base + c + 2)),
                );
                tuples.push(format!("({})", placeholders.join(", ")));
                params.push(&ids[n]);
                params.extend(
                    patches[i]
                        .iter()
                        .map(|(_, value)| value as &(dyn postgres::types::ToSql + Sync)),
                );
            }
            let sql = format!(
                "UPDATE {table} AS t SET {} FROM (VALUES {}) AS v(id, {}) \
                 WHERE t.id = v.id RETURNING t.*",
                set.join(", "),
                tuples.join(", "),
                value_columns.join(", ")
            );
            conn.query_each(&sql, &params, &mut |row| {
                let row = crate::postgres::row_to_json_pub(&row);
                if let Some(id) = row.get("id").and_then(|v| v.as_str()) {
                    stored.insert(id.to_string(), row.clone());
                }
            })
            .map_err(pg_err_to_data)?;
        }
    }
    let written: Vec<&LockedUpdate<'_>> = rows
        .iter()
        .filter(|row| stored.contains_key(row.id))
        .collect();
    if let Some(cfg) = search_config_for(manifest, entity) {
        let texts: Vec<(String, String)> = written
            .iter()
            .filter_map(|row| {
                pg_search::update_text(row.before, row.data, &cfg)
                    .map(|text| (row.id.to_string(), text))
            })
            .collect();
        pg_search::upsert_texts(conn, entity, &texts, &cfg).map_err(search_err_to_data)?;
    }
    let ids: Vec<&str> = written.iter().map(|row| row.id).collect();
    record_after_edits(conn, manifest, entity, &ids)?;
    Ok(rows.iter().map(|row| stored.remove(row.id)).collect())
}

/// Read one row by id. Free function so the runtime layer can read
/// pre-update state from inside its own held tx.
pub fn tx_get_by_id<C: PgConn>(
    conn: &mut C,
    entity: &str,
    id: &str,
) -> Result<Option<serde_json::Value>, DataError> {
    let sql = format!("SELECT * FROM {} WHERE id = $1", quote_ident_pub(entity));
    let row = conn.query_opt(&sql, &[&id]).map_err(pg_err_to_data)?;
    Ok(row.map(|r| crate::postgres::row_to_json_pub(&r)))
}

/// Resolve the entity's `search:` config from the manifest. `None`
/// means the entity isn't searchable — maintenance helpers
/// short-circuit on `None`.
pub fn search_config_for(
    manifest: &AppManifest,
    entity: &str,
) -> Option<crate::search::SearchConfig> {
    manifest
        .entities
        .iter()
        .find(|e| e.name == entity)
        .and_then(|e| e.search.clone())
        .filter(|c| !c.is_empty())
}

/// Convert a `postgres::Error` into a `DataError` while walking the
/// source chain so callers see the underlying SQLSTATE message instead
/// of `postgres::Error`'s deliberately short Display impl.
pub fn pg_err_to_data(e: postgres::Error) -> DataError {
    use std::error::Error;
    let mut detail = format!("{e}");
    let mut src: Option<&dyn Error> = e.source();
    while let Some(s) = src {
        detail.push_str(": ");
        detail.push_str(&format!("{s}"));
        src = s.source();
    }
    DataError {
        code: pg_error_code(&e).into(),
        message: format!("Postgres query in transaction failed: {detail}"),
    }
}

/// `PG_TX_QUERY_FAILED` when the statement can pass if tried again, else
/// `PG_REJECTED` (see [`classify_pg_error`]).
pub fn pg_error_code(e: &postgres::Error) -> &'static str {
    classify_pg_error(e.code().map(|c| c.code()), e.is_closed(), &e.to_string())
}

/// The rule behind [`pg_error_code`], from an error's SQLSTATE, whether its
/// connection closed, and its text.
///
/// With a SQLSTATE: transient for class 08 (connection), 40 (serialization
/// failure, deadlock), 53 (resources), 57 (operator intervention), 58
/// (system error), XX (internal error; poolers such as Supavisor send it
/// when their pool runs out), 55P03 (lock not available), and 25P03 (idle
/// in transaction timeout); every other answer (a constraint, a data
/// error, an exception a trigger raised) is refused.
///
/// With none: transient when the connection closed, or the client failed
/// talking to the server (I/O, TLS, a response it could not parse, an
/// unexpected message, connecting, a timeout); refused when the statement
/// itself could not be sent (encoding) or a value did not convert. The
/// kinds are read from tokio-postgres's error text, which the tests pin.
pub fn classify_pg_error(sqlstate: Option<&str>, closed: bool, text: &str) -> &'static str {
    const TRANSIENT_KINDS: [&str; 6] = [
        "error communicating with the server",
        "error performing TLS handshake",
        "error parsing response from server",
        "unexpected message from server",
        "error connecting to server",
        "timeout waiting for server",
    ];
    let transient = match sqlstate {
        Some(code) => {
            matches!(code, "55P03" | "25P03")
                || matches!(code.get(..2), Some("08" | "40" | "53" | "57" | "58" | "XX"))
        }
        None => closed || TRANSIENT_KINDS.iter().any(|k| text.starts_with(k)),
    };
    if transient {
        "PG_TX_QUERY_FAILED"
    } else {
        "PG_REJECTED"
    }
}

/// Lift a search-maintenance `StorageError` into a `DataError` so the
/// closure boundary sees a uniform error type.
pub fn search_err_to_data(e: crate::StorageError) -> DataError {
    DataError {
        code: e.code,
        message: e.message,
    }
}

// ---------------------------------------------------------------------------
// CRDT hook — runtime-layer injection point so PgTxStore can project
// CRDT writes through PgLoroStore without depending on pylon-runtime.
// ---------------------------------------------------------------------------

/// Implemented by the runtime layer's PgLoroStore wrapper. Called by
/// PgTxStore inside its insert/update/delete (when running through
/// the `with_crdt` constructor) so a TS mutation handler's
/// `ctx.db.X` calls maintain the CRDT sidecar in the same tx.
///
/// `before_insert` may return a new `id` to use (when the runtime
/// generated one for the CRDT snapshot key) — tx_insert respects
/// `data["id"]` if present, so the hook injects there.
pub trait PgCrdtHook: Send + Sync {
    fn before_insert(
        &self,
        tx: &mut CachedTransaction<'_>,
        entity: &str,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, DataError>;

    /// Called with the row's CRDT lock ([`lock_crdt_row`]) and its row
    /// lock held; `row` is the row as stored, read under that lock.
    ///
    /// Returns the column values to write after the update: the CRDT
    /// doc's values for fields whose stored form is not the patch (a
    /// counter's patch is an increment; the row stores the total).
    fn before_update(
        &self,
        tx: &mut CachedTransaction<'_>,
        entity: &str,
        id: &str,
        row: &serde_json::Value,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, DataError>;

    /// [`Self::before_insert`] for many rows of one entity, with their
    /// docs read and stored in a few statements. Returns each row with
    /// its id set, to insert.
    fn before_insert_many(
        &self,
        tx: &mut CachedTransaction<'_>,
        entity: &str,
        rows: &[serde_json::Value],
    ) -> Result<Vec<serde_json::Value>, DataError>;

    /// [`Self::before_update`] for many rows of one entity, with their
    /// docs read and stored in a few statements. Called with every row's
    /// CRDT lock and row lock held; ids are distinct. Returns each row's
    /// corrections, in order.
    fn before_update_many(
        &self,
        tx: &mut CachedTransaction<'_>,
        entity: &str,
        rows: &[LockedUpdate<'_>],
    ) -> Result<Vec<Option<serde_json::Value>>, DataError>;

    fn before_delete(
        &self,
        tx: &mut CachedTransaction<'_>,
        entity: &str,
        id: &str,
    ) -> Result<(), DataError>;

    /// The row as the SQL columns store it, or `None` when that is
    /// `row` itself. The runtime stores a `json` field's value as its
    /// JSON text, so a JSON string `"42"` does not read back as the
    /// number 42. [`PgTxStore`] passes every row it writes through this,
    /// for CRDT and plain entities, after the other hooks have seen the
    /// values as given.
    fn storage_row(&self, _entity: &str, _row: &serde_json::Value) -> Option<serde_json::Value> {
        None
    }

    /// Called after the surrounding tx commits successfully — runtime
    /// uses this to refresh its in-memory cache.
    fn after_commit(&self, entity: &str, id: &str);

    /// Called when the surrounding tx rolls back — runtime uses this
    /// to evict any cache entries it touched in apply_patch.
    fn on_rollback(&self, entity: &str, id: &str);
}

// ---------------------------------------------------------------------------
// PgTxStore — DataStore impl wrapping a held postgres Transaction
// ---------------------------------------------------------------------------

pub struct PgTxStore<'a> {
    /// The active transaction. Wrapped in `Mutex` because the
    /// `DataStore` trait is `Send + Sync` (the trait can't ask for
    /// `&mut self` without breaking other backends), while postgres
    /// `Transaction::execute`/`query` need `&mut self`. Contention is
    /// nil — `PostgresDataStore::with_transaction` already holds the
    /// outer connection mutex for the closure's lifetime, so this
    /// inner lock is uncontended every call.
    tx: Mutex<Option<CachedTransaction<'a>>>,
    manifest: &'a AppManifest,
    /// Optional runtime-supplied CRDT hook. When present, insert/
    /// update/delete on entities with `crdt: true` route through it
    /// FIRST so the CRDT sidecar + materialized row land in the same
    /// tx. Plain (non-CRDT) entities skip the hook.
    crdt_hook: Option<std::sync::Arc<dyn PgCrdtHook>>,
    /// Rows touched via the CRDT hook. After commit/rollback the
    /// `commit()`/drop runs `after_commit`/`on_rollback` for each so
    /// the runtime layer can keep its cache in sync.
    crdt_touched: Mutex<Vec<(String, String)>>,
}

/// Reject fields that are not declared on `entity` in `manifest` BEFORE issuing
/// SQL to Postgres. A failed SQL `INSERT`/`UPDATE` puts a Postgres transaction
/// into an aborted state (`25P02`) where every subsequent statement (including
/// change-log commit) fails with an opaque error.
fn validate_pg_columns(
    manifest: &AppManifest,
    entity: &str,
    data: &serde_json::Value,
) -> Result<(), DataError> {
    let Some(ent) = manifest.entities.iter().find(|e| e.name == entity) else {
        return Ok(());
    };
    let Some(obj) = data.as_object() else {
        return Ok(());
    };
    for key in obj.keys() {
        if key == "id" {
            continue;
        }
        if !ent.fields.iter().any(|f| f.name == *key) {
            let valid = ent
                .fields
                .iter()
                .map(|f| f.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(DataError {
                code: "INVALID_COLUMN".into(),
                message: format!(
                    "Unknown column \"{key}\" on entity \"{entity}\" -- valid columns: id, {valid}"
                ),
            });
        }
    }
    Ok(())
}

impl<'a> PgTxStore<'a> {
    pub fn new(tx: postgres::Transaction<'a>, manifest: &'a AppManifest) -> Self {
        Self {
            tx: Mutex::new(Some(CachedTransaction::new(tx))),
            manifest,
            crdt_hook: None,
            crdt_touched: Mutex::new(Vec::new()),
        }
    }

    /// Construct a PgTxStore with a runtime-supplied CRDT hook.
    /// Used by FnOpsImpl::call's PG mutation path so a TS handler's
    /// `ctx.db.insert/update/delete` on `crdt: true` entities
    /// projects through the LoroDoc + persists the snapshot in the
    /// same transaction as the materialized row.
    pub fn with_crdt(
        tx: postgres::Transaction<'a>,
        manifest: &'a AppManifest,
        crdt_hook: std::sync::Arc<dyn PgCrdtHook>,
    ) -> Self {
        Self {
            tx: Mutex::new(Some(CachedTransaction::new(tx))),
            manifest,
            crdt_hook: Some(crdt_hook),
            crdt_touched: Mutex::new(Vec::new()),
        }
    }

    /// Returns true iff this store has a CRDT hook installed and the
    /// entity has `crdt: true` in the manifest.
    fn entity_is_crdt(&self, entity: &str) -> bool {
        self.crdt_hook.is_some()
            && self
                .manifest
                .entities
                .iter()
                .any(|e| e.name == entity && e.crdt)
    }

    fn record_crdt_touched(&self, entity: &str, id: &str) {
        if let Ok(mut g) = self.crdt_touched.lock() {
            g.push((entity.to_string(), id.to_string()));
        }
    }

    /// Commit the underlying transaction. Caller is `with_transaction`
    /// after the body returns `Ok`. After commit the inner transaction
    /// is consumed; subsequent `DataStore` calls will return an
    /// internal error (which shouldn't happen — the closure's
    /// dropped immediately).
    ///
    /// Fires `after_commit` on the CRDT hook for every (entity, id)
    /// that flowed through the hook so the runtime can refresh its
    /// in-memory cache. On commit failure (or if anyone calls
    /// `Drop` without `commit`), `on_rollback` runs from the Drop
    /// impl below.
    pub fn commit(self) -> Result<(), postgres::Error> {
        let touched: Vec<(String, String)> = self
            .crdt_touched
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default();
        let hook = self.crdt_hook.clone();
        let result = {
            let mut guard = self.tx.lock().expect("PgTxStore mutex poisoned");
            if let Some(tx) = guard.take() {
                tx.commit()
            } else {
                Ok(())
            }
        };
        match (&result, hook) {
            (Ok(_), Some(h)) => {
                for (entity, id) in &touched {
                    h.after_commit(entity, id);
                }
            }
            (Err(_), Some(h)) => {
                for (entity, id) in &touched {
                    h.on_rollback(entity, id);
                }
            }
            _ => {}
        }
        result
    }
}

impl<'a> Drop for PgTxStore<'a> {
    fn drop(&mut self) {
        // If we still hold a tx (caller didn't commit), the
        // postgres::Transaction's own Drop runs ROLLBACK. We need to
        // mirror that on the CRDT cache so any apply_patch'd docs
        // get re-hydrated next time.
        let still_held = self.tx.lock().map(|g| g.is_some()).unwrap_or(false);
        if !still_held {
            return;
        }
        if let Some(hook) = &self.crdt_hook {
            if let Ok(mut touched) = self.crdt_touched.lock() {
                for (entity, id) in touched.drain(..) {
                    hook.on_rollback(&entity, &id);
                }
            }
        }
    }
}

impl<'a> PgTxStore<'a> {
    /// `row` as the SQL columns store it (see [`PgCrdtHook::storage_row`]).
    fn storage_row<'v>(
        &self,
        entity: &str,
        row: &'v serde_json::Value,
    ) -> std::borrow::Cow<'v, serde_json::Value> {
        match self
            .crdt_hook
            .as_ref()
            .and_then(|hook| hook.storage_row(entity, row))
        {
            Some(stored) => std::borrow::Cow::Owned(stored),
            None => std::borrow::Cow::Borrowed(row),
        }
    }

    /// Insert through the CRDT hook for a CRDT entity; `returning` also
    /// returns the row as stored.
    fn insert_row(
        &self,
        entity: &str,
        data: &serde_json::Value,
        returning: bool,
    ) -> Result<(String, Option<serde_json::Value>), DataError> {
        let manifest = self.manifest;
        validate_pg_columns(manifest, entity, data)?;
        if !self.entity_is_crdt(entity) {
            let stored = self.storage_row(entity, data);
            return self.with_tx(|tx| insert_row(tx, manifest, entity, &stored, returning));
        }
        let hook = self
            .crdt_hook
            .as_ref()
            .expect("entity_is_crdt implies hook present")
            .clone();
        let inserted = self.with_tx(|tx| {
            let projected_data = hook.before_insert(tx, entity, data)?;
            let row = projected_data.as_ref().unwrap_or(data);
            let stored = hook.storage_row(entity, row);
            insert_row(
                tx,
                manifest,
                entity,
                stored.as_ref().unwrap_or(row),
                returning,
            )
        })?;
        self.record_crdt_touched(entity, &inserted.0);
        Ok(inserted)
    }

    /// Run `body` against the held transaction. Centralizes the
    /// "lock the mutex, check we still hold a tx" preamble.
    fn with_tx<F, T>(&self, body: F) -> Result<T, DataError>
    where
        F: FnOnce(&mut CachedTransaction<'a>) -> Result<T, DataError>,
    {
        let mut guard = self.tx.lock().map_err(|_| DataError {
            code: "TX_LOCK_POISONED".into(),
            message: "PgTxStore mutex poisoned".into(),
        })?;
        let tx = guard.as_mut().ok_or_else(|| DataError {
            code: "TX_CONSUMED".into(),
            message: "PgTxStore used after commit/rollback".into(),
        })?;
        body(tx)
    }
}

impl<'a> DataStore for PgTxStore<'a> {
    fn manifest(&self) -> &AppManifest {
        self.manifest
    }

    fn has_private_crdt_history(&self, entity: &str) -> Result<bool, DataError> {
        self.with_tx(|tx| {
            tx.query_one(
                "SELECT EXISTS(SELECT 1 FROM _pylon_crdt_private_entities WHERE entity = $1)",
                &[&entity],
            )
            .map(|row| row.get::<_, bool>(0))
            .map_err(pg_err_to_data)
        })
    }

    fn insert(&self, entity: &str, data: &serde_json::Value) -> Result<String, DataError> {
        self.insert_row(entity, data, false).map(|(id, _)| id)
    }

    fn insert_returning(
        &self,
        entity: &str,
        data: &serde_json::Value,
    ) -> Result<(String, Option<serde_json::Value>), DataError> {
        self.insert_row(entity, data, true)
    }

    fn get_by_id(&self, entity: &str, id: &str) -> Result<Option<serde_json::Value>, DataError> {
        self.with_tx(|tx| tx_get_by_id(tx, entity, id))
    }

    /// In-transaction exact k-NN. Unlike `search` (whose PG path needs
    /// a separate pooled connection and keeps its NOT_SUPPORTED
    /// default here), the vector scan is generic over `PgConn`, so it
    /// runs safely on the held transaction — a mutation handler can
    /// embed-and-search in one atomic scope.
    fn vector_search(
        &self,
        entity: &str,
        query: &serde_json::Value,
    ) -> Result<serde_json::Value, DataError> {
        let t0 = std::time::Instant::now();
        let ent = self
            .manifest
            .entities
            .iter()
            .find(|e| e.name == entity)
            .ok_or_else(|| DataError {
                code: "ENTITY_NOT_FOUND".into(),
                message: format!("Unknown entity: {entity}"),
            })?;
        let prepared = crate::vector::prepare_query(ent, query).map_err(|e| DataError {
            code: e.code,
            message: e.message,
        })?;
        let scored = self.with_tx(|tx| {
            crate::pg_vector::scan_topk(
                tx,
                entity,
                &prepared.field,
                &prepared.vector,
                prepared.metric,
                prepared.limit,
                &prepared.filter,
            )
            .map_err(|e| DataError {
                code: e.code,
                message: e.message,
            })
        })?;
        let ids: Vec<String> = scored.iter().map(|(id, _)| id.clone()).collect();
        let documents = self.with_tx(|tx| {
            crate::pg_vector::fetch_documents(tx, ent, &ids).map_err(|e| DataError {
                code: e.code,
                message: e.message,
            })
        })?;
        let hits = crate::vector::ranked_hits(scored, documents);
        Ok(serde_json::json!({
            "hits": hits,
            "tookMs": t0.elapsed().as_millis() as u64,
        }))
    }

    fn list(&self, entity: &str) -> Result<Vec<serde_json::Value>, DataError> {
        let sql = format!("SELECT * FROM {} ORDER BY id", quote_ident_pub(entity));
        self.with_tx(|tx| {
            let rows = tx.query(sql.as_str(), &[]).map_err(pg_err_to_data)?;
            Ok(rows.iter().map(crate::postgres::row_to_json_pub).collect())
        })
    }

    fn list_after(
        &self,
        entity: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        let capped: i64 = limit.min(10_000) as i64;
        let qi = quote_ident_pub(entity);
        match after {
            Some(cursor) => self.with_tx(|tx| {
                let rows = tx
                    .query(
                        &format!("SELECT * FROM {qi} WHERE id > $1 ORDER BY id ASC LIMIT $2"),
                        &[&cursor, &capped],
                    )
                    .map_err(pg_err_to_data)?;
                Ok(rows.iter().map(crate::postgres::row_to_json_pub).collect())
            }),
            None => self.with_tx(|tx| {
                let rows = tx
                    .query(
                        &format!("SELECT * FROM {qi} ORDER BY id ASC LIMIT $1"),
                        &[&capped],
                    )
                    .map_err(pg_err_to_data)?;
                Ok(rows.iter().map(crate::postgres::row_to_json_pub).collect())
            }),
        }
    }

    fn update(&self, entity: &str, id: &str, data: &serde_json::Value) -> Result<bool, DataError> {
        self.update_returning(entity, id, data)
            .map(|updated| updated.is_some())
    }

    /// Locks and reads the row once, and takes the row after the write
    /// from the UPDATE itself (`RETURNING *`).
    fn update_returning(
        &self,
        entity: &str,
        id: &str,
        data: &serde_json::Value,
    ) -> Result<Option<UpdatedRow>, DataError> {
        let manifest = self.manifest;
        validate_pg_columns(manifest, entity, data)?;
        let stored = self.storage_row(entity, data);
        if !self.entity_is_crdt(entity) {
            return self.with_tx(|tx| {
                let Some(before) = tx_lock_row(tx, entity, id)? else {
                    return Ok(None);
                };
                let after = tx_update_locked(tx, manifest, entity, id, &stored, &before)?;
                Ok(Some(UpdatedRow {
                    before: Some(before),
                    after,
                }))
            });
        }
        let hook = self
            .crdt_hook
            .as_ref()
            .expect("entity_is_crdt implies hook present")
            .clone();
        let updated = self.with_tx(|tx| -> Result<Option<UpdatedRow>, DataError> {
            // The doc's lock before the row's, as every CRDT write takes them.
            lock_crdt_row(tx, entity, id).map_err(pg_err_to_data)?;
            // No row: nothing is written, and no document is created for
            // a row that does not exist. As on SQLite, the update reports
            // that no row matched.
            let Some(before) = tx_lock_row(tx, entity, id)? else {
                return Ok(None);
            };
            let corrections = hook.before_update(tx, entity, id, &before, data)?;
            let mut after = tx_update_locked(tx, manifest, entity, id, &stored, &before)?;
            if let (Some(corrections), Some(written)) = (&corrections, &after) {
                after = tx_update_locked(tx, manifest, entity, id, corrections, written)?;
            }
            Ok(Some(UpdatedRow {
                before: Some(before),
                after,
            }))
        })?;
        if updated.is_some() {
            self.record_crdt_touched(entity, id);
        }
        Ok(updated)
    }

    fn insert_many(
        &self,
        entity: &str,
        rows: &[serde_json::Value],
    ) -> Result<Vec<String>, DataError> {
        Ok(self
            .insert_many_returning(entity, rows)?
            .into_iter()
            .map(|(id, _)| id)
            .collect())
    }

    /// One multi-row INSERT per set of columns; for a CRDT entity the
    /// rows' docs are written in a few statements too.
    fn insert_many_returning(
        &self,
        entity: &str,
        rows: &[serde_json::Value],
    ) -> Result<Vec<(String, Option<serde_json::Value>)>, DataError> {
        for row in rows {
            validate_pg_columns(self.manifest, entity, row)?;
        }
        if rows.len() < 2 || has_repeated_ids(rows.iter().filter_map(|r| r.get("id")?.as_str())) {
            // One at a time: a repeated id fails as it would alone.
            return rows
                .iter()
                .map(|row| self.insert_returning(entity, row))
                .collect();
        }
        let manifest = self.manifest;
        let Some(hook) = self
            .crdt_hook
            .clone()
            .filter(|_| self.entity_is_crdt(entity))
        else {
            let stored: Vec<serde_json::Value> = rows
                .iter()
                .map(|row| self.storage_row(entity, row).into_owned())
                .collect();
            return self.with_tx(|tx| tx_insert_many_returning(tx, manifest, entity, &stored));
        };
        let inserted = self.with_tx(|tx| {
            let projected = hook.before_insert_many(tx, entity, rows)?;
            let stored: Vec<serde_json::Value> = projected
                .into_iter()
                .map(|row| hook.storage_row(entity, &row).unwrap_or(row))
                .collect();
            tx_insert_many_returning(tx, manifest, entity, &stored)
        })?;
        for (id, _) in &inserted {
            self.record_crdt_touched(entity, id);
        }
        Ok(inserted)
    }

    fn update_many(&self, entity: &str, rows: &[RowUpdate]) -> Result<Vec<bool>, DataError> {
        Ok(self
            .update_many_returning(entity, rows)?
            .iter()
            .map(Option::is_some)
            .collect())
    }

    /// Locks and reads the rows in one statement and writes them with one
    /// UPDATE per set of patched fields; for a CRDT entity the rows' docs
    /// are locked, read and written in a few statements too.
    fn update_many_returning(
        &self,
        entity: &str,
        rows: &[RowUpdate],
    ) -> Result<Vec<Option<UpdatedRow>>, DataError> {
        for row in rows {
            validate_pg_columns(self.manifest, entity, &row.data)?;
        }
        if rows.len() < 2 || has_repeated_ids(rows.iter().map(|row| row.id.as_str())) {
            // One at a time: a later patch of the same row sees the
            // earlier one.
            return rows
                .iter()
                .map(|row| self.update_returning(entity, &row.id, &row.data))
                .collect();
        }
        let manifest = self.manifest;
        let crdt = self
            .crdt_hook
            .clone()
            .filter(|_| self.entity_is_crdt(entity));
        let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
        let stored: Vec<std::borrow::Cow<'_, serde_json::Value>> = rows
            .iter()
            .map(|row| self.storage_row(entity, &row.data))
            .collect();
        let written = self.with_tx(|tx| -> Result<Vec<Option<UpdatedRow>>, DataError> {
            if crdt.is_some() {
                // The docs' locks before the rows', as every CRDT write
                // takes them.
                lock_crdt_rows(tx, entity, &ids).map_err(pg_err_to_data)?;
            }
            let before = tx_lock_rows(tx, entity, &ids)?;
            let found: Vec<LockedUpdate<'_>> = rows
                .iter()
                .filter_map(|row| {
                    Some(LockedUpdate {
                        id: &row.id,
                        data: &row.data,
                        before: before.get(&row.id)?,
                    })
                })
                .collect();
            // A missing row is not written, and no doc is written for it:
            // its result is `None`, as for one update.
            let corrections = match &crdt {
                Some(hook) => hook.before_update_many(tx, entity, &found)?,
                None => vec![None; found.len()],
            };
            // The hook saw the values as given; SQL takes them as stored.
            let found_stored: Vec<LockedUpdate<'_>> = rows
                .iter()
                .zip(&stored)
                .filter_map(|(row, stored)| {
                    Some(LockedUpdate {
                        id: &row.id,
                        data: stored.as_ref(),
                        before: before.get(&row.id)?,
                    })
                })
                .collect();
            let after = tx_update_many_locked(tx, manifest, entity, &found_stored)?;
            let mut by_id: std::collections::HashMap<&str, UpdatedRow> =
                std::collections::HashMap::with_capacity(found.len());
            for ((row, after), corrections) in found.iter().zip(after).zip(corrections) {
                let after = match (corrections, after) {
                    (Some(corrections), Some(written)) => {
                        tx_update_locked(tx, manifest, entity, row.id, &corrections, &written)?
                    }
                    (_, after) => after,
                };
                by_id.insert(
                    row.id,
                    UpdatedRow {
                        before: Some(row.before.clone()),
                        after,
                    },
                );
            }
            Ok(rows
                .iter()
                .map(|row| by_id.remove(row.id.as_str()))
                .collect())
        })?;
        if crdt.is_some() {
            for (row, written) in rows.iter().zip(&written) {
                if written.is_some() {
                    self.record_crdt_touched(entity, &row.id);
                }
            }
        }
        Ok(written)
    }

    fn delete(&self, entity: &str, id: &str) -> Result<bool, DataError> {
        self.delete_returning(entity, id)
            .map(|(deleted, _)| deleted)
    }

    /// Takes the locks an update takes, in its order: the row's CRDT doc,
    /// then the row.
    fn lock_row(&self, entity: &str, id: &str) -> Result<Option<serde_json::Value>, DataError> {
        let crdt = self.entity_is_crdt(entity);
        self.with_tx(|tx| {
            if crdt {
                lock_crdt_row(tx, entity, id).map_err(pg_err_to_data)?;
            }
            tx_lock_row(tx, entity, id)
        })
    }

    /// Locks as an update does (the row's CRDT doc, then the row) before
    /// reading the row and deleting it with its search and CRDT records.
    /// When the lock finds no row, nothing is deleted: under READ
    /// COMMITTED a later statement could see a row another transaction
    /// inserted with the same id after deleting the old one, and that
    /// row (and its CRDT doc) is not this delete's to remove.
    fn delete_returning(
        &self,
        entity: &str,
        id: &str,
    ) -> Result<(bool, Option<serde_json::Value>), DataError> {
        let manifest = self.manifest;
        let crdt = self
            .crdt_hook
            .clone()
            .filter(|_| self.entity_is_crdt(entity));
        let result = self.with_tx(|tx| {
            if crdt.is_some() {
                lock_crdt_row(tx, entity, id).map_err(pg_err_to_data)?;
            }
            let Some(before) = tx_lock_row(tx, entity, id)? else {
                return Ok((false, None));
            };
            if let Some(hook) = &crdt {
                hook.before_delete(tx, entity, id)?;
            }
            Ok((tx_delete(tx, manifest, entity, id)?, Some(before)))
        })?;
        if crdt.is_some() {
            self.record_crdt_touched(entity, id);
        }
        Ok(result)
    }

    fn lookup(
        &self,
        entity: &str,
        field: &str,
        value: &str,
    ) -> Result<Option<serde_json::Value>, DataError> {
        // Validate the field against the manifest BEFORE quoting — same
        // gate the non-tx path uses (PostgresDataStore::lookup).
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
        let sql = format!(
            "SELECT * FROM {} WHERE {} = $1 LIMIT 1",
            quote_ident_pub(entity),
            quote_ident_pub(field),
        );
        self.with_tx(|tx| {
            let row = tx
                .query_opt(sql.as_str(), &[&value])
                .map_err(pg_err_to_data)?;
            Ok(row.map(|r| crate::postgres::row_to_json_pub(&r)))
        })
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

    fn query_filtered(
        &self,
        entity: &str,
        filter: &serde_json::Value,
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
        let (sql, values) =
            build_query_filtered_sql_pub(entity, filter, &columns).map_err(|e| DataError {
                code: e.code,
                message: e.message,
            })?;
        self.with_tx(|tx| {
            let params = as_pg_params(&values);
            let rows = tx.query(sql.as_str(), &params).map_err(pg_err_to_data)?;
            Ok(rows.iter().map(crate::postgres::row_to_json_pub).collect())
        })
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
        let (sql, values) =
            build_count_matching_sql_pub(entity, filter, &columns).map_err(|e| DataError {
                code: e.code,
                message: e.message,
            })?;
        self.with_tx(|tx| {
            let params = as_pg_params(&values);
            let row = tx
                .query_one(sql.as_str(), &params)
                .map_err(pg_err_to_data)?;
            Ok(row.get::<_, i64>(0).max(0) as u64)
        })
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
        let (sql, values) =
            build_exists_matching_sql_pub(entity, filter, &columns).map_err(|e| DataError {
                code: e.code,
                message: e.message,
            })?;
        self.with_tx(|tx| {
            let params = as_pg_params(&values);
            let row = tx
                .query_one(sql.as_str(), &params)
                .map_err(pg_err_to_data)?;
            Ok(row.get::<_, bool>(0))
        })
    }

    fn query_graph(&self, query: &serde_json::Value) -> Result<serde_json::Value, DataError> {
        let obj = query.as_object().ok_or_else(|| DataError {
            code: "INVALID_QUERY".into(),
            message: "Graph query must be a JSON object".into(),
        })?;
        let mut results = serde_json::Map::new();
        let mut budget = crate::graph::GraphBudget::from_env();
        for (entity_name, opts) in obj {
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
            let rows = if let Some(include) = opts.get("include").and_then(|v| v.as_object()) {
                crate::pg_graph::expand_includes(
                    rows,
                    ent,
                    include,
                    &mut budget,
                    |relation, keys, limit| {
                        self.with_tx(|tx| {
                            crate::pg_graph::fetch_relation(
                                tx,
                                self.manifest,
                                relation,
                                keys,
                                limit,
                            )
                        })
                    },
                )?
            } else {
                rows
            };
            results.insert(entity_name.clone(), serde_json::Value::Array(rows));
        }
        Ok(serde_json::Value::Object(results))
    }

    fn aggregate(
        &self,
        entity: &str,
        spec: &serde_json::Value,
    ) -> Result<serde_json::Value, DataError> {
        // Aggregations inside a mutation handler run through the same
        // builder the non-tx path uses, executed via the held tx so
        // they see the handler's own pending writes (a count of just-
        // inserted rows, a sum that includes the new row, etc.) —
        // matches what users intuit from "the handler IS the tx".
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
        let (sql, values, column_names) =
            build_aggregate_sql_pub(entity, spec, &columns).map_err(|e| DataError {
                code: e.code,
                message: e.message,
            })?;
        self.with_tx(|tx| {
            let params = as_pg_params(&values);
            let rows = tx.query(sql.as_str(), &params).map_err(pg_err_to_data)?;
            aggregate_rows_to_json_pub(&rows, &column_names).map_err(|e| DataError {
                code: e.code,
                message: e.message,
            })
        })
    }

    fn transact(
        &self,
        _ops: &[serde_json::Value],
    ) -> Result<(bool, Vec<serde_json::Value>), DataError> {
        // Nested transactions aren't supported — the mutation handler
        // already IS the transaction. Same shape as the SQLite TxStore.
        Err(DataError {
            code: "NESTED_TRANSACTION".into(),
            message: "ctx.db.transact() is not allowed inside a mutation handler on any backend"
                .into(),
        })
    }

    fn advisory_lock(&self, key: &str) -> Result<(), DataError> {
        // pg_advisory_xact_lock holds the lock for the duration of the
        // current transaction and releases on commit/rollback. The two-
        // i32 form gives us a 64-bit key space without truncation;
        // hashing the same string twice with different seeds keeps the
        // odds of accidental collision between distinct application
        // keys vanishingly small.
        let (a, b) = pg_advisory_key_pair(key);
        self.with_tx(|tx| {
            tx.execute(
                "SELECT pg_advisory_xact_lock($1::int4, $2::int4)",
                &[&a, &b],
            )
            .map_err(pg_err_to_data)?;
            Ok(())
        })
    }

    fn check_shard_fence(&self, shard: &str, machine: &str, epoch: i64) -> Result<bool, DataError> {
        self.with_tx(|tx| {
            tx.query_opt(
                "SELECT 1 FROM _pylon_shard_placements
                 WHERE shard_id = $1 AND machine_id = $2 AND epoch = $3
                 FOR SHARE",
                &[&shard, &machine, &epoch],
            )
            .map(|row| row.is_some())
            .map_err(pg_err_to_data)
        })
    }

    fn log_changes(&self, events: &mut [pylon_sync::ChangeEvent]) -> Result<(), DataError> {
        self.with_tx(|tx| crate::change_log::pg_append(tx, events))
    }

    fn fn_call_result(
        &self,
        fn_name: &str,
        key: &str,
    ) -> Result<Option<pylon_http::StoredCall>, DataError> {
        self.with_tx(|tx| {
            let row = tx
                .query_opt(
                    "SELECT result, args_hash FROM _pylon_fn_calls WHERE fn = $1 AND key = $2",
                    &[&fn_name, &key],
                )
                .map_err(pg_err_to_data)?;
            row.map(|r| {
                let text: String = r.get(0);
                let result = serde_json::from_str(&text).map_err(|e| DataError {
                    code: "FN_CALL_RESULT_CORRUPT".into(),
                    message: format!("stored result of {fn_name} call {key}: {e}"),
                })?;
                Ok(pylon_http::StoredCall {
                    result,
                    args_hash: r.get(1),
                })
            })
            .transpose()
        })
    }

    fn record_fn_call(
        &self,
        fn_name: &str,
        key: &str,
        call: &pylon_http::StoredCall,
    ) -> Result<(), DataError> {
        let text = call.result.to_string();
        self.with_tx(|tx| {
            tx.execute(
                "INSERT INTO _pylon_fn_calls (fn, key, args_hash, result, created_at)
                 VALUES ($1, $2, $3, $4, (extract(epoch from clock_timestamp()) * 1000)::bigint)",
                &[&fn_name, &key, &call.args_hash, &text],
            )
            .map_err(pg_err_to_data)?;
            Ok(())
        })
    }

    fn cancel_internal_job(&self, id: &str) -> Result<bool, DataError> {
        self.with_tx(|tx| {
            tx.execute(
                "UPDATE _pylon_jobs
                 SET status = 'cancelled',
                     completed_at = EXTRACT(EPOCH FROM clock_timestamp())::BIGINT
                 WHERE id = $1 AND status IN ('pending', 'retrying')",
                &[&id],
            )
            .map(|n| n == 1)
            .map_err(pg_err_to_data)
        })
    }

    fn enqueue_internal_job(&self, job: &serde_json::Value) -> Result<(), DataError> {
        let required_str = |name: &str| {
            job.get(name)
                .and_then(|value| value.as_str())
                .map(str::to_string)
                .ok_or_else(|| DataError {
                    code: "INVALID_INTERNAL_JOB".into(),
                    message: format!("durable job is missing string field {name}"),
                })
        };
        let id = required_str("id")?;
        let name = required_str("name")?;
        let queue = required_str("queue")?;
        let payload = job
            .get("payload")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let priority = job
            .get("priority")
            .and_then(|value| value.as_str())
            .map(|value| match value {
                "low" => 0i16,
                "high" => 2i16,
                "critical" => 3i16,
                _ => 1i16,
            })
            .unwrap_or(1);
        let max_retries = job
            .get("max_retries")
            .and_then(|value| value.as_u64())
            .unwrap_or(3)
            .min(i32::MAX as u64) as i32;
        let delay_secs = job
            .get("delay_secs")
            .and_then(|value| value.as_u64())
            .unwrap_or(0)
            .min(i64::MAX as u64) as i64;
        let created_at = job
            .get("created_at")
            .and_then(|value| value.as_str())
            .and_then(|value| value.trim_end_matches('Z').parse::<u64>().ok())
            .unwrap_or(0)
            .min(i64::MAX as u64) as i64;
        let ready_at = job
            .get("ready_at")
            .and_then(|value| value.as_u64())
            .filter(|value| *value > 0)
            .unwrap_or_else(|| (created_at.max(0) as u64).saturating_add(delay_secs.max(0) as u64))
            .min(i64::MAX as u64) as i64;
        let auth = job.get("auth").cloned().filter(|value| !value.is_null());
        self.with_tx(|tx| {
            tx.execute(
                "INSERT INTO _pylon_jobs
                 (id,name,payload,priority,status,max_retries,retry_count,queue,
                  delay_secs,ready_at,created_at,auth)
                 VALUES ($1,$2,$3,$4,'pending',$5,0,$6,$7,$8,$9,$10)
                 ON CONFLICT (id) DO NOTHING",
                &[
                    &id,
                    &name,
                    &payload,
                    &priority,
                    &max_retries,
                    &queue,
                    &delay_secs,
                    &ready_at,
                    &created_at,
                    &auth,
                ],
            )
            .map_err(pg_err_to_data)?;
            Ok(())
        })
    }
}

/// Hash an arbitrary string into a stable `(i32, i32)` pair for
/// `pg_advisory_xact_lock(key1, key2)`. Two distinct seeds reduce the
/// chance of a same-value collision between different application
/// keys to ~1 in 2^64.
fn pg_advisory_key_pair(s: &str) -> (i32, i32) {
    fn hash_with_seed(s: &str, seed: u64) -> i32 {
        // Standard FNV-1a 64-bit, then truncate to i32. FNV is fine
        // here — we don't need cryptographic strength, just stable
        // distribution across distinct inputs.
        let mut h: u64 = seed;
        for b in s.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        (h as u32) as i32
    }
    let a = hash_with_seed(s, 0xcbf29ce484222325);
    let b = hash_with_seed(s, 0x84222325cbf29ce4);
    (a, b)
}

#[cfg(test)]
mod advisory_lock_tests {
    use super::*;

    #[test]
    fn key_pairs_remain_compatible_across_versions() {
        // A changed hash would let old and new processes take different locks.
        for (key, expected) in [
            ("", (-2078137563, -873292572)),
            ("org_count:user_alice", (-1616306931, 252366960)),
            ("project_count:org_acme", (721971121, -2039628656)),
            ("tenant:λ", (-1118324218, 1088213909)),
        ] {
            assert_eq!(pg_advisory_key_pair(key), expected, "{key}");
        }
    }

    #[test]
    fn different_keys_hash_differently() {
        // Different logical keys must produce different `(i32, i32)`
        // pairs almost always — otherwise distinct application gates
        // would deadlock against each other through false sharing.
        let a = pg_advisory_key_pair("org_count:user_alice");
        let b = pg_advisory_key_pair("org_count:user_bob");
        let c = pg_advisory_key_pair("project_count:org_acme");
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_ne!(b, c);
    }
}

#[cfg(test)]
mod pg_error_tests {
    use super::classify_pg_error;
    /// The texts tokio-postgres 0.7 gives each kind of error (its
    /// src/error/mod.rs); a version that changes them fails here.
    #[test]
    fn pg_errors_classify_by_state_and_kind() {
        let t =
            |state: Option<&str>, closed: bool, text: &str| classify_pg_error(state, closed, text);
        assert_eq!(t(Some("23505"), false, "db error"), "PG_REJECTED");
        assert_eq!(t(Some("P0001"), false, "db error"), "PG_REJECTED");
        assert_eq!(t(Some("40001"), false, "db error"), "PG_TX_QUERY_FAILED");
        assert_eq!(t(Some("25P03"), false, "db error"), "PG_TX_QUERY_FAILED");
        assert_eq!(t(Some("XX000"), false, "db error"), "PG_TX_QUERY_FAILED");
        assert_eq!(t(None, true, "connection closed"), "PG_TX_QUERY_FAILED");
        for text in [
            "error communicating with the server: invalid message length",
            "error performing TLS handshake: bad record",
            "error parsing response from server: unknown tag",
            "unexpected message from server",
            "error connecting to server: refused",
            "timeout waiting for server",
        ] {
            assert_eq!(t(None, false, text), "PG_TX_QUERY_FAILED", "{text}");
        }
        for text in [
            "error encoding message to server: nul byte",
            "error serializing parameter 0: cannot convert",
            "invalid column `x`",
        ] {
            assert_eq!(t(None, false, text), "PG_REJECTED", "{text}");
        }
    }
}
