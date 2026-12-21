//! Persistent ChangeLog wiring, cluster bus construction, and cluster background storage checks.

use std::sync::Arc;

use pylon_policy::PolicyEngine;
use pylon_sync::{ChangeEvent, ChangeKind, ChangeLog};

use crate::log_targets::STARTUP;
use crate::Runtime;

/// Build the boot-time change log: the durable head and log tables, the
/// in-memory ring filled from them, and one insert event for every row of
/// an entity the log has never seen. This is the exact wiring
/// `start_server` uses; it's a standalone function so the lifecycle test
/// harness (`crate::lifecycle_scenario`) drives the real code path rather
/// than a reimplementation.
///
/// Fails when the change-log tables cannot be created: every write logs
/// its changes in its own transaction and would fail too.
pub(crate) fn build_persistent_change_log(
    runtime: &Arc<Runtime>,
) -> Result<Arc<ChangeLog>, String> {
    // PYLON_CHANGE_LOG_MEMORY_MB: the byte budget for change events held
    // in memory (pylon_sync::DEFAULT_MAX_BYTES when unset). Set before the
    // store attaches, so the events loaded at start fit it too.
    let mut change_log_builder = match std::env::var("PYLON_CHANGE_LOG_MEMORY_MB")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|mb| *mb > 0)
    {
        Some(mb) => ChangeLog::new().with_max_bytes(mb * 1024 * 1024),
        None => ChangeLog::new(),
    };
    // An update keeps its pre-update row only when a reader needs it. The
    // sync paths need it when the change can hide the row from someone
    // (they send that reader a Delete). The hubs' dependency hints need it
    // on every update of an entity another entity's read rules check
    // through exists(): an update without it counts as one that may
    // change access, as for a peer's event. See
    // ChangeLog::with_prev_data_filter.
    let visibility = PolicyEngine::from_manifest(runtime.manifest());
    let dependency_sources: std::collections::HashSet<String> =
        pylon_policy::sync_dependencies(runtime.manifest())
            .into_keys()
            .collect();
    change_log_builder =
        change_log_builder.with_prev_data_filter(Arc::new(move |entity, pre, post| {
            dependency_sources.contains(entity)
                || visibility.update_can_change_visibility(entity, pre, post)
        }));

    // Write transactions number their events from the head row and insert
    // the log rows before COMMIT (see `pylon_storage::change_log`). The
    // ring starts at the head, so the first event after boot is above any
    // cursor a client holds.
    let head = runtime
        .bootstrap_change_log()
        .map_err(|e| format!("cannot create the change log: {}", e.message))?;
    change_log_builder = change_log_builder
        .with_initial_seq(head.seq)
        .with_gap_floor(head.gap_floor);
    tracing::info!(
        target: STARTUP,
        seq = head.seq,
        gap_floor = head.gap_floor,
        "[change_log] durable head ready"
    );

    // Fill the ring from the durable log and read from it when a client is
    // behind the ring. An in-memory database restarts empty, so it keeps
    // the ring only and its per-boot epoch.
    let persisted = !runtime.is_in_memory();
    if persisted {
        let store: Arc<dyn pylon_sync::ChangeLogStore> = if runtime.is_postgres() {
            Arc::new(crate::change_log_store::PgChangeLogStore::new(Arc::clone(
                runtime,
            )))
        } else {
            Arc::new(crate::change_log_store::SqliteChangeLogStore::new(
                Arc::clone(runtime),
            ))
        };
        change_log_builder = change_log_builder.with_store(store);
    }

    // Durable Object sync relay (docs.pylonsync.com/operations/sync-relay):
    // when PYLON_SYNC_RELAY_URL + _SECRET are set, every
    // locally-committed event also ships to the relay. Dual-write —
    // the machine's own WS/SSE fan-out is untouched.
    let mut shipping = None;
    if let Some(cfg) = crate::sync_relay::RelayConfig::from_env(&runtime.manifest().name) {
        let sink: Arc<dyn pylon_sync::ChangeLogSink> = match start_relay(runtime, cfg) {
            RelayStart::Shipping(sink) => {
                shipping = Some(Arc::clone(&sink));
                sink
            }
            RelayStart::Disabled(disabler) => disabler,
        };
        change_log_builder = change_log_builder.with_sink(sink);
    }

    let change_log = Arc::new(change_log_builder);
    if let Some(sink) = shipping {
        sink.attach_log(change_log.log_epoch(), change_log.current_seq());
    }

    // One insert event per row of every entity the log has never seen, so
    // a pull from 0 reconstructs current state: a new entity in the
    // manifest, a table restored from a snapshot, rows added by
    // out-of-band SQL, or an in-memory database. Each entity is listed and
    // logged in one transaction.
    for entity in runtime.manifest().entities.iter() {
        if !runtime.logs_entity(&entity.name) {
            continue;
        }
        let seen = persisted
            && if runtime.is_postgres() {
                runtime.pg_change_log_has_entity(&entity.name)
            } else {
                runtime.sqlite_change_log_has_entity(&entity.name)
            };
        if seen {
            continue;
        }
        if let Err(e) = seed_entity(runtime.as_ref(), &change_log, &entity.name) {
            // The table may not exist yet on first boot.
            tracing::debug!(entity = %entity.name, "[change_log] no seed: {}", e.message);
        }
    }

    Ok(change_log)
}

enum RelayStart {
    Shipping(Arc<crate::sync_relay::SyncRelaySink>),
    Disabled(Arc<crate::sync_relay::RelayDisabler>),
}

/// Start shipping committed events to the sync relay. `Disabled` when the
/// relay cannot filter this app's changes as the server does (it would
/// deliver a different set of changes, or grant access through a negated
/// rule it cannot resolve): no event goes to the relay, the relay is told
/// to close its client sockets, `/api/sync/relay-token` answers 404, and
/// clients sync over the server's own WebSocket.
fn start_relay(runtime: &Arc<Runtime>, cfg: crate::sync_relay::RelayConfig) -> RelayStart {
    let manifest = runtime.manifest();
    let limits = pylon_router::relay_limits(manifest, &PolicyEngine::from_manifest(manifest));
    if !limits.is_empty() {
        tracing::warn!(
            "[sync-relay] not used: the relay cannot filter this app's changes as the \
             server does: {}. Clients sync over this server's WebSocket. See \
             https://docs.pylonsync.com/operations/sync-relay",
            limits.join("; ")
        );
        return RelayStart::Disabled(Arc::new(crate::sync_relay::RelayDisabler::start(
            cfg, limits,
        )));
    }
    // `app` inside the signed manifest binds this policy payload to its
    // target app so a captured manifest push can't be replayed to another
    // app's DO to swap its policies.
    let manifest_json = serde_json::json!({
        "app": &cfg.app,
        "manifest": manifest,
        "auth_user": &manifest.auth.user,
    })
    .to_string();
    // The relay stores the events it receives: encrypted fields go
    // sealed. They are server-only, so no subscriber gets them.
    let sealer = Arc::clone(runtime);
    RelayStart::Shipping(crate::sync_relay::SyncRelaySink::start(
        cfg,
        manifest_json,
        move |event| sealer.seal_event(event),
    ))
}

/// Log an insert event for every row of `entity` and publish them.
fn seed_entity(
    runtime: &Runtime,
    change_log: &ChangeLog,
    entity: &str,
) -> Result<(), pylon_http::DataError> {
    use pylon_http::DataStore as _;
    let mut events = Vec::new();
    runtime.in_transaction(&mut |tx| {
        events = tx
            .list(entity)?
            .into_iter()
            .filter_map(|row| {
                let id = row.get("id")?.as_str()?.to_string();
                Some(ChangeEvent {
                    seq: 0,
                    entity: entity.to_string(),
                    row_id: id,
                    kind: ChangeKind::Insert,
                    data: Some(row),
                    prev_data: None,
                    timestamp: String::new(),
                })
            })
            .collect();
        change_log.prepare(&mut events);
        tx.log_changes(&mut events)
    })?;
    change_log.publish(events);
    Ok(())
}

#[cfg(test)]
mod change_log_wiring_tests {
    use super::build_persistent_change_log;
    use crate::Runtime;
    use std::sync::Arc;

    fn minimal_manifest() -> pylon_kernel::AppManifest {
        use pylon_kernel::*;
        AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: 1,
            name: "t".into(),
            version: "0.1.0".into(),
            entities: vec![ManifestEntity {
                name: "T".into(),
                fields: vec![ManifestField {
                    name: "x".into(),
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
                    nullable: false,
                }],
                indexes: vec![],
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

    /// Through the real boot wiring (`build_persistent_change_log`), a
    /// write after boot gets a number above `current_seq()`, the cursor a
    /// client adopts from its first snapshot pull. At or below it, the
    /// client drops the delta as already seen and its live queries never
    /// update.
    #[test]
    fn sqlite_change_log_first_delta_lands_above_the_client_snapshot_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("changelog-wiring.sqlite");
        let rt = Arc::new(Runtime::open(path.to_str().unwrap(), minimal_manifest()).unwrap());
        let change_log = build_persistent_change_log(&rt).unwrap();

        let snapshot_cursor = change_log.current_seq();
        let (_, events) = pylon_router::write_logged(
            rt.as_ref(),
            &change_log,
            |tx| -> Result<_, pylon_http::DataError> {
                tx.insert("T", &serde_json::json!({ "x": "1" }))
            },
        )
        .unwrap();

        assert!(
            events[0].seq > snapshot_cursor,
            "the first delta ({}) must be above the snapshot cursor ({snapshot_cursor})",
            events[0].seq
        );
    }
}

pub(super) fn validate_cluster_background_storage(
    has_postgres: bool,
    jobs_in_memory: bool,
    cluster_required: bool,
) -> Result<(), String> {
    if cluster_required && !has_postgres {
        return Err(
            "PYLON_CLUSTER_REQUIRED needs a Postgres DATABASE_URL. Horizontal scaling cannot use local SQLite job and workflow stores."
                .into(),
        );
    }
    if cluster_required && jobs_in_memory {
        return Err(
            "PYLON_JOBS_IN_MEMORY cannot be enabled when PYLON_CLUSTER_REQUIRED is set. Horizontal scaling requires the shared Postgres job and workflow stores."
                .into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod cluster_background_storage_tests {
    use super::validate_cluster_background_storage;

    #[test]
    fn cluster_mode_requires_postgres() {
        assert!(validate_cluster_background_storage(false, false, true).is_err());
    }

    #[test]
    fn cluster_mode_rejects_in_memory_stores() {
        assert!(validate_cluster_background_storage(true, true, true).is_err());
    }

    #[test]
    fn cluster_mode_accepts_shared_postgres_stores() {
        assert!(validate_cluster_background_storage(true, false, true).is_ok());
    }

    #[test]
    fn single_machine_mode_keeps_existing_storage_choices() {
        assert!(validate_cluster_background_storage(false, true, false).is_ok());
    }
}

/// Construct the cluster bus from env.
///
/// Resolution order:
///  - `PYLON_CLUSTER_BUS=relay` / `durable-object` → [`pylon_cluster::RelayBus`]
///    using the existing PylonSync Durable Object.
///  - `PYLON_CLUSTER_BUS=postgres` / `pg` (reusing `DATABASE_URL`) or
///    `postgres://...` / `postgresql://...` → [`crate::pg_bus::PgBus`]
///    (Postgres `LISTEN`/`NOTIFY` + `_pylon_cluster_outbox`). Requires a
///    **session-affine** Postgres endpoint (direct Postgres or session-mode
///    pooler); transaction-mode poolers (e.g. PgBouncer transaction pooling)
///    cannot maintain `LISTEN` subscriptions — point `PYLON_CLUSTER_BUS` at a
///    separate direct/session-pooled URL in those deployments.
///  - `PYLON_CLUSTER_BUS=redis://...` → [`pylon_cluster::RedisBus`].
///  - unset or empty → [`pylon_cluster::NoopBus`].
///
/// `PYLON_CLUSTER_NAMESPACE` optionally prefixes the Redis channel —
/// set this when multiple unrelated pylon deploys share a Redis
/// instance (otherwise their mutations cross-talk and every machine
/// rebroadcasts every other deploy's events).
///
/// Connection failures are fatal at boot — pylon refuses to start if
/// you ask for cluster fanout but Redis is unreachable. Better to
/// surface the misconfiguration loudly than to silently degrade to
/// single-machine mode where peer machines stay deaf.
pub(super) fn build_cluster_bus(
    manifest_name: &str,
) -> (
    Arc<dyn pylon_cluster::ClusterBus>,
    Option<Arc<crate::pg_bus::PgBus>>,
) {
    let url = std::env::var("PYLON_CLUSTER_BUS").unwrap_or_default();
    if url.is_empty() {
        let required = std::env::var("PYLON_CLUSTER_REQUIRED")
            .map(|value| matches!(value.as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        if required {
            tracing::error!(
                "[cluster] PYLON_CLUSTER_REQUIRED is set but PYLON_CLUSTER_BUS is empty. Refusing to boot."
            );
            std::process::exit(1);
        }
        tracing::info!(
            target: STARTUP,
            "[cluster] PYLON_CLUSTER_BUS unset — running with single-machine fanout (NoopBus)"
        );
        return (Arc::new(pylon_cluster::NoopBus::new()), None);
    }
    let namespace = std::env::var("PYLON_CLUSTER_NAMESPACE").ok();
    if url == "relay" || url == "durable-object" {
        let relay_url = std::env::var("PYLON_SYNC_RELAY_URL").unwrap_or_default();
        let relay_secret = std::env::var("PYLON_SYNC_RELAY_SECRET").unwrap_or_default();
        let relay_app = std::env::var("PYLON_SYNC_RELAY_APP")
            .ok()
            .filter(|value| !value.is_empty())
            .or_else(|| {
                std::env::var("PYLON_PROJECT_ID")
                    .ok()
                    .filter(|value| !value.is_empty())
            })
            .unwrap_or_else(|| manifest_name.to_string());
        match pylon_cluster::RelayBus::connect(&relay_url, &relay_secret, &relay_app) {
            Ok(bus) => (Arc::new(bus), None),
            Err(error) => {
                tracing::error!(
                    "[cluster] durable relay failed to connect: {error}. Refusing to boot."
                );
                std::process::exit(1);
            }
        }
    } else if url == "postgres"
        || url == "pg"
        || url.starts_with("postgres://")
        || url.starts_with("postgresql://")
    {
        let pg_url =
            match resolve_pg_cluster_bus_url(&url, std::env::var("DATABASE_URL").ok().as_deref()) {
                Ok(u) => u,
                Err(e) => {
                    tracing::error!("[cluster] {e}. Refusing to boot.");
                    std::process::exit(1);
                }
            };
        let pg_namespace = namespace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let m = manifest_name.trim();
                (!m.is_empty()).then_some(m)
            });
        match crate::pg_bus::PgBus::connect_deferred(&pg_url, pg_namespace) {
            Ok(bus) => {
                let pg = Arc::new(bus);
                let dyn_bus: Arc<dyn pylon_cluster::ClusterBus> = pg.clone();
                (dyn_bus, Some(pg))
            }
            Err(e) => {
                tracing::error!(
                    "[cluster] PYLON_CLUSTER_BUS (postgres {}) failed to connect: {e}. \
                     Refusing to boot — multi-machine deploys MUST have a working bus, \
                     and falling back to NoopBus would silently break cross-machine sync. \
                     Either fix the URL or unset PYLON_CLUSTER_BUS to run single-machine.",
                    crate::pg_bus::redact_url_credentials(&pg_url)
                );
                std::process::exit(1);
            }
        }
    } else if url.starts_with("redis://") || url.starts_with("rediss://") {
        match pylon_cluster::RedisBus::connect(&url, namespace.as_deref()) {
            Ok(bus) => (Arc::new(bus), None),
            Err(e) => {
                tracing::error!(
                    "[cluster] PYLON_CLUSTER_BUS=\"{}\" failed to connect: {e}. \
                     Refusing to boot — multi-machine deploys MUST have a working bus, \
                     and falling back to NoopBus would silently break cross-machine sync. \
                     Either fix the URL or unset PYLON_CLUSTER_BUS to run single-machine.",
                    crate::pg_bus::redact_url_credentials(&url)
                );
                std::process::exit(1);
            }
        }
    } else {
        tracing::error!(
            "[cluster] PYLON_CLUSTER_BUS=\"{}\" — use postgres, postgres://, postgresql://, relay, redis://, or rediss://. \
             Refusing to boot.",
            crate::pg_bus::redact_url_credentials(&url)
        );
        std::process::exit(1);
    }
}

/// Resolve `PYLON_CLUSTER_BUS` when configured for Postgres `LISTEN`/`NOTIFY`.
/// Accepts `"postgres"` / `"pg"` (reusing `DATABASE_URL`) or a direct
/// `postgres://` / `postgresql://` connection URL.
///
/// Note: Postgres `LISTEN` requires a session-affine endpoint (direct Postgres
/// or session-mode pooler). When `DATABASE_URL` uses transaction pooling,
/// configure `PYLON_CLUSTER_BUS` with a separate direct/session-pooled URL.
fn resolve_pg_cluster_bus_url(bus_env: &str, database_url: Option<&str>) -> Result<String, String> {
    if bus_env == "postgres" || bus_env == "pg" {
        let Some(db_url) = database_url.map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(format!(
                "PYLON_CLUSTER_BUS=\"{bus_env}\" requires DATABASE_URL to be set to a postgres:// or postgresql:// URL"
            ));
        };
        if db_url.starts_with("postgres://") || db_url.starts_with("postgresql://") {
            return Ok(db_url.to_string());
        }
        return Err(format!(
            "PYLON_CLUSTER_BUS=\"{bus_env}\" requires a Postgres DATABASE_URL, got \"{}\"",
            crate::pg_bus::redact_url_credentials(db_url)
        ));
    }
    if bus_env.starts_with("postgres://") || bus_env.starts_with("postgresql://") {
        return Ok(bus_env.to_string());
    }
    Err(format!(
        "unsupported Postgres cluster bus value \"{}\"",
        crate::pg_bus::redact_url_credentials(bus_env)
    ))
}

#[cfg(test)]
mod pg_cluster_bus_url_tests {
    use super::resolve_pg_cluster_bus_url;

    #[test]
    fn resolve_pg_cluster_bus_url_handles_shorthand_direct_and_errors() {
        assert_eq!(
            resolve_pg_cluster_bus_url("postgres", Some("postgres://u:p@db/app")).unwrap(),
            "postgres://u:p@db/app"
        );
        assert_eq!(
            resolve_pg_cluster_bus_url("pg", Some("postgresql://u:p@db/app")).unwrap(),
            "postgresql://u:p@db/app"
        );
        assert_eq!(
            resolve_pg_cluster_bus_url("postgres://u:p@other/bus", None).unwrap(),
            "postgres://u:p@other/bus"
        );
        assert!(resolve_pg_cluster_bus_url("postgres", None).is_err());
        let err =
            resolve_pg_cluster_bus_url("postgres", Some("sqlite://secret@local.db")).unwrap_err();
        assert!(
            !err.contains("secret"),
            "error must redact credentials: {err}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A relay for an app whose read rule reads an encrypted field does
    /// not start: the relay would compare ciphertext.
    #[test]
    fn a_relay_that_cannot_filter_the_app_is_not_used() {
        let manifest: pylon_kernel::AppManifest = serde_json::from_value(serde_json::json!({
            "manifest_version": 1, "name": "relay-refused", "version": "1",
            "entities": [{
                "name": "Note",
                "fields": [{ "name": "ownerId", "type": "string", "optional": false,
                             "unique": false, "encrypted": true, "serverOnly": true }],
                "indexes": []
            }],
            "routes": [], "queries": [], "actions": [],
            "policies": [{ "name": "own", "entity": "Note", "allow": "data.ownerId == auth.userId" }]
        }))
        .unwrap();
        let runtime = Arc::new(Runtime::in_memory(manifest).unwrap());
        let cfg = crate::sync_relay::RelayConfig {
            base_url: "http://127.0.0.1:9".into(),
            secret: "s".into(),
            app: "relay-refused".into(),
        };
        assert!(matches!(
            start_relay(&runtime, cfg),
            RelayStart::Disabled(_)
        ));
    }
}
