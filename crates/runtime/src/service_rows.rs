//! Deletes the instance of a deleted row.
//!
//! A service with `per: "Film"` has one instance per Film row, with the
//! row's id as its key. When a Film row is deleted, the afterEdit
//! dispatcher (see `after_edit.rs`) puts `(service, row id)` in the table
//! `_pylon_service_destroy`, in the step that takes the row's outbox
//! entry. The worker here calls `destroy` for each queued row and removes
//! it when the call succeeds. A failed call is tried again later, with a
//! longer wait each time, and survives a restart.
//!
//! A row whose id cannot be an instance key never had an instance and is
//! not queued. Destroying a key that has no instance is not an error.

use std::sync::Arc;

use rusqlite::params;

use crate::services::Services;

/// Queue one destroy (Postgres). `$3` is now. A pair already queued stays
/// as it is.
const QUEUE_PG: &str = "INSERT INTO _pylon_service_destroy (service, key, next_at) \
     VALUES ($1, $2, $3) ON CONFLICT (service, key) DO NOTHING";

/// Rows taken per pass.
const BATCH: i64 = 20;
/// How long a taken row is left alone by other machines and later passes.
/// Longer than the longest `destroy` call.
const LEASE_SECS: i64 = 300;
const MAX_RETRY_SECS: i64 = 3600;

/// The services whose instance for this row must go if the row is gone.
pub(crate) fn services_of_deleted_row(
    manifest: &pylon_kernel::AppManifest,
    entity: &str,
    row_id: &str,
) -> Vec<String> {
    if !pylon_kernel::is_service_instance_key(row_id) {
        return Vec::new();
    }
    manifest
        .services_per(entity)
        .map(|s| s.name.clone())
        .collect()
}

/// Queue the destroys when the row is gone (Postgres). The afterEdit
/// dispatcher calls it inside the transaction that takes the outbox row.
pub(crate) fn queue_if_deleted_pg<C: postgres::GenericClient>(
    client: &mut C,
    entity: &str,
    row_id: &str,
    services: &[String],
    now: i64,
) -> Result<(), pylon_http::DataError> {
    let table = pylon_storage::postgres::quote_ident_pub(entity);
    let exists = client
        .query_opt(&format!("SELECT 1 FROM {table} WHERE id = $1"), &[&row_id])
        .map_err(pylon_storage::pg_tx_store::pg_err_to_data)?
        .is_some();
    if exists {
        return Ok(());
    }
    for service in services {
        client
            .execute(QUEUE_PG, &[service, &row_id, &now])
            .map_err(pylon_storage::pg_tx_store::pg_err_to_data)?;
    }
    Ok(())
}

/// The other path of the dispatcher: queue the destroys when the row is gone.
pub(crate) fn queue_if_deleted(
    runtime: &crate::Runtime,
    entity: &str,
    row_id: &str,
    now: i64,
) -> Result<(), String> {
    let services = services_of_deleted_row(runtime.manifest(), entity, row_id);
    if services.is_empty() {
        return Ok(());
    }
    if let Some(pg) = runtime.pg_data_store_pub() {
        // Postgres data with a queue that is not the Postgres one
        // (PYLON_JOBS_IN_MEMORY).
        return pg
            .with_client(|c| queue_if_deleted_pg(c, entity, row_id, &services, now))
            .map_err(|e| e.message);
    }
    let conn = runtime.lock_conn_pub().map_err(|e| e.message)?;
    let table = entity.replace('"', "\"\"");
    let exists: bool = conn
        .query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM \"{table}\" WHERE id = ?1)"),
            params![row_id],
            |r| r.get(0),
        )
        .map_err(|e| format!("look for the {entity} row: {e}"))?;
    if exists {
        return Ok(());
    }
    for service in &services {
        conn.execute(
            "INSERT OR IGNORE INTO _pylon_service_destroy (service, key, next_at) VALUES (?1, ?2, ?3)",
            params![service, row_id, now],
        )
        .map_err(|e| format!("queue the instance for deletion: {e}"))?;
    }
    Ok(())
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

    #[test]
    fn only_a_row_whose_id_can_be_a_key_is_queued() {
        let manifest = pylon_kernel::AppManifest {
            services: serde_json::from_value(serde_json::json!([
                { "name": "editor", "dir": "s/e", "start": "run", "per": "Film", "maxInstances": 5 },
                { "name": "render", "dir": "s/r", "start": "run", "per": "Film", "maxInstances": 5 },
                { "name": "worker", "dir": "s/w", "start": "run", "urlEnv": "W" }
            ]))
            .unwrap(),
            ..Default::default()
        };
        assert_eq!(
            services_of_deleted_row(&manifest, "Film", "film_1"),
            vec!["editor", "render"]
        );
        assert!(services_of_deleted_row(&manifest, "Note", "n1").is_empty());
        assert!(services_of_deleted_row(&manifest, "Film", "a/b").is_empty());
        assert!(services_of_deleted_row(&manifest, "Film", &"a".repeat(65)).is_empty());
    }
}
