//! Deletes the instances of deleted rows.
//!
//! A service with `per: "Film"` has one instance per Film row, with the
//! row's id as its key. The transaction that deletes a Film row puts
//! `(service, row id)` in the table `_pylon_service_destroy`. The worker
//! here calls `destroy` for each queued row and removes it when the call
//! succeeds. A failed call is tried again later, with a longer wait each
//! time, and survives a restart.
//!
//! While a key is in the queue, `ctx.services` gives out no instance for
//! it. A new row that takes the id of a deleted one starts with a new
//! instance, not with the files of the old row.
//!
//! A row whose id cannot be an instance key never had an instance and is
//! not queued. Destroying a key that has no instance is not an error.

use std::sync::Arc;

use rusqlite::params;

use crate::services::Services;

/// Rows taken per pass.
const BATCH: i64 = 20;
/// How long a taken row is left alone by other machines and later passes.
/// Longer than the longest `destroy` call.
const LEASE_SECS: i64 = 300;
const MAX_RETRY_SECS: i64 = 3600;

/// Queue the deletion of the deleted row's service instances, in the
/// delete's own transaction (SQLite). The Postgres twin is
/// `queue_service_destroys` in `pylon_storage::pg_tx_store`.
pub(crate) fn queue_sqlite(
    conn: &rusqlite::Connection,
    manifest: &pylon_kernel::AppManifest,
    entity: &str,
    row_id: &str,
) -> Result<(), crate::RuntimeError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    for service in manifest.services_of_row(entity, row_id) {
        conn.execute(
            "INSERT OR IGNORE INTO _pylon_service_destroy (service, key, next_at) VALUES (?1, ?2, ?3)",
            params![service, row_id, now],
        )
        .map_err(|e| crate::RuntimeError {
            code: "SERVICE_DESTROY_QUEUE_FAILED".into(),
            message: format!("queue the instance of {entity}/{row_id} for deletion: {e}"),
        })?;
    }
    Ok(())
}

/// Queue the row's instances for deletion when the row is gone (Postgres).
pub(crate) fn queue_if_gone_pg<C: pylon_storage::pg_exec::PgConn>(
    client: &mut C,
    manifest: &pylon_kernel::AppManifest,
    entity: &str,
    row_id: &str,
) -> Result<(), pylon_http::DataError> {
    if manifest.services_of_row(entity, row_id).is_empty() {
        return Ok(());
    }
    let table = pylon_storage::postgres::quote_ident_pub(entity);
    let row = client
        .query_opt(&format!("SELECT 1 FROM {table} WHERE id = $1"), &[&row_id])
        .map_err(pylon_storage::pg_tx_store::pg_err_to_data)?;
    if row.is_some() {
        return Ok(());
    }
    pylon_storage::pg_tx_store::queue_service_destroys(client, manifest, entity, row_id)
}

/// [`queue_if_gone_pg`] for the store the runtime uses.
pub(crate) fn queue_if_gone(
    runtime: &crate::Runtime,
    entity: &str,
    row_id: &str,
) -> Result<(), String> {
    let manifest = runtime.manifest();
    if manifest.services_of_row(entity, row_id).is_empty() {
        return Ok(());
    }
    if let Some(pg) = runtime.pg_data_store_pub() {
        return pg
            .with_client(|c| queue_if_gone_pg(c, manifest, entity, row_id))
            .map_err(|e| e.message);
    }
    let conn = runtime.lock_conn_pub().map_err(|e| e.message)?;
    let exists: bool = conn
        .query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM \"{}\" WHERE id = ?1)",
                entity.replace('"', "\"\"")
            ),
            params![row_id],
            |r| r.get(0),
        )
        .map_err(|e| format!("look for the {entity} row: {e}"))?;
    if exists {
        return Ok(());
    }
    queue_sqlite(&conn, manifest, entity, row_id).map_err(|e| e.message)
}

/// Whether the instance for `key` is queued for deletion.
pub(crate) fn is_queued(
    runtime: &crate::Runtime,
    service: &str,
    key: &str,
) -> Result<bool, String> {
    if let Some(pg) = runtime.pg_data_store_pub() {
        return pg
            .with_client(|c| -> Result<bool, pylon_http::DataError> {
                Ok(c.query_opt(
                    "SELECT 1 FROM _pylon_service_destroy WHERE service = $1 AND key = $2",
                    &[&service, &key],
                )
                .map_err(pylon_storage::pg_tx_store::pg_err_to_data)?
                .is_some())
            })
            .map_err(|e| e.message);
    }
    let conn = runtime.lock_read_conn().map_err(|e| e.message)?;
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM _pylon_service_destroy WHERE service = ?1 AND key = ?2)",
        params![service, key],
        |r| r.get(0),
    )
    .map_err(|e| e.to_string())
}

type Queued = (String, String, i64);

/// Take the due rows and push their next try out by the lease, so no
/// other machine or pass takes them while the call runs.
fn take_due(runtime: &crate::Runtime, now: i64) -> Result<Vec<Queued>, String> {
    if let Some(pg) = runtime.pg_data_store_pub() {
        return pg
            .with_client(|c| -> Result<Vec<Queued>, pylon_http::DataError> {
                Ok(c.query(
                    "UPDATE _pylon_service_destroy SET next_at = $1 \
                     WHERE (service, key) IN (SELECT service, key FROM _pylon_service_destroy \
                        WHERE next_at <= $2 ORDER BY next_at LIMIT $3 FOR UPDATE SKIP LOCKED) \
                     RETURNING service, key, attempts",
                    &[&(now + LEASE_SECS), &now, &BATCH],
                )
                .map_err(pylon_storage::pg_tx_store::pg_err_to_data)?
                .iter()
                .map(|r| (r.get(0), r.get(1), r.get::<_, i32>(2) as i64))
                .collect())
            })
            .map_err(|e| e.message);
    }
    let conn = runtime.lock_conn_pub().map_err(|e| e.message)?;
    let rows: Vec<Queued> = {
        let mut stmt = conn
            .prepare(
                "SELECT service, key, attempts FROM _pylon_service_destroy \
                 WHERE next_at <= ?1 ORDER BY next_at LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![now, BATCH], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        rows
    };
    for (service, key, _) in &rows {
        conn.execute(
            "UPDATE _pylon_service_destroy SET next_at = ?1 WHERE service = ?2 AND key = ?3",
            params![now + LEASE_SECS, service, key],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(rows)
}

/// Remove a row (`retry_at` is `None`) or set its next try.
fn settle(
    runtime: &crate::Runtime,
    service: &str,
    key: &str,
    retry_at: Option<i64>,
) -> Result<(), String> {
    if let Some(pg) = runtime.pg_data_store_pub() {
        return pg
            .with_client(|c| -> Result<(), pylon_http::DataError> {
                match retry_at {
                    None => c.execute(
                        "DELETE FROM _pylon_service_destroy WHERE service = $1 AND key = $2",
                        &[&service, &key],
                    ),
                    Some(at) => c.execute(
                        "UPDATE _pylon_service_destroy SET attempts = attempts + 1, next_at = $3 \
                         WHERE service = $1 AND key = $2",
                        &[&service, &key, &at],
                    ),
                }
                .map(|_| ())
                .map_err(pylon_storage::pg_tx_store::pg_err_to_data)
            })
            .map_err(|e| e.message);
    }
    let conn = runtime.lock_conn_pub().map_err(|e| e.message)?;
    match retry_at {
        None => conn.execute(
            "DELETE FROM _pylon_service_destroy WHERE service = ?1 AND key = ?2",
            params![service, key],
        ),
        Some(at) => conn.execute(
            "UPDATE _pylon_service_destroy SET attempts = attempts + 1, next_at = ?3 \
             WHERE service = ?1 AND key = ?2",
            params![service, key, at],
        ),
    }
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// Seconds until the next try after `attempts` failed ones: 10, 20, 40,
/// up to an hour.
fn retry_secs(attempts: i64) -> i64 {
    (10i64 << attempts.clamp(0, 12)).min(MAX_RETRY_SECS)
}

/// One pass: destroy the instance of each due row. Returns how many rows
/// left the queue.
pub fn run_due(runtime: &crate::Runtime, services: &Services, now: i64) -> Result<usize, String> {
    let mut done = 0;
    for (service, key, attempts) in take_due(runtime, now)? {
        match services.destroy(&service, &key) {
            Ok(destroyed) => {
                if destroyed {
                    tracing::info!(
                        "[services] {service} {key}: its row was deleted; the instance is deleted"
                    );
                }
                settle(runtime, &service, &key, None)?;
                done += 1;
            }
            // Nothing a later try can change: the service or the backend
            // is no longer there, so neither is the instance.
            Err((code, _))
                if code == "SERVICES_NOT_CONFIGURED"
                    || code == "SERVICE_NOT_FOUND"
                    || code == "INVALID_KEY" =>
            {
                settle(runtime, &service, &key, None)?;
                done += 1;
            }
            Err((code, message)) => {
                let wait = retry_secs(attempts);
                tracing::warn!(
                    "[services] {service} {key}: the instance was not deleted ({code}: {message}); next try in {wait}s"
                );
                settle(runtime, &service, &key, Some(now + wait))?;
            }
        }
    }
    Ok(done)
}

/// Start the worker: one pass every two seconds. Does nothing when the app
/// has no service with `per`.
pub fn start_worker(runtime: &Arc<crate::Runtime>, services: Option<Arc<Services>>) {
    let Some(services) = services else { return };
    services.refuse_queued_keys(runtime);
    let runtime = Arc::downgrade(runtime);
    let services = Arc::downgrade(&services);
    let _ = std::thread::Builder::new()
        .name("pylon-service-rows".into())
        .spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let (Some(runtime), Some(services)) = (runtime.upgrade(), services.upgrade()) else {
                break;
            };
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            if let Err(e) = run_due(&runtime, &services, now) {
                tracing::warn!("[services] the deleted-row queue: {e}");
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_doubles_up_to_an_hour() {
        assert_eq!(retry_secs(0), 10);
        assert_eq!(retry_secs(1), 20);
        assert_eq!(retry_secs(5), 320);
        assert_eq!(retry_secs(9), 3600);
        assert_eq!(retry_secs(500), 3600);
    }
}
