//! Persistent ChangeLog wiring, cluster bus construction, and cluster background storage checks.

use std::sync::Arc;

use pylon_policy::PolicyEngine;
use pylon_sync::{ChangeKind, ChangeLog};

use crate::Runtime;

/// Build the boot-time change log: seq provider + persistent on-disk
/// store + per-entity seed. This is the exact wiring `start_server`
/// uses; it's a standalone function so the lifecycle test harness
/// (`crate::lifecycle_scenario`) drives the real code path rather than
/// a reimplementation. Every restart/reload correctness P0 (the
/// reentrant-write_conn deadlock, the per-database seed gate that hid
/// new entities, the hydrate-from-disk path) lives somewhere in here,
/// so a test that reimplemented the wiring would test the wrong thing.
///
/// Returns an `Arc<ChangeLog>` ready to hand to the WS hub + routes.
pub(crate) fn build_persistent_change_log(runtime: &Arc<Runtime>) -> Arc<ChangeLog> {
    // Postgres backends: wire a global SEQUENCE-backed seq provider so
    // every instance writing to the same database shares one
    // monotonically-increasing seq space. Without this, instance A and
    // instance B can independently mint seq=N for different events;
    // a client connected to one and pulling from the other drops
    // events as "duplicate seq" (codex P1).
    //
    // SQLite backends: wire a _pylon_change_seq-row-backed provider so
    // seqs persist across process restarts. Without this, every deploy
    // resets the in-memory seq counter to 0 + seeds to ~entity_count;
    // any cached client cursor ahead of the new seed range fires a
    // permanent 410 RESYNC_REQUIRED → reset → re-pull (visible churn
    // on every deploy). Persisted seqs are strictly monotonic across
    // boots so the 410 path only ever fires under genuine retention
    // eviction.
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
    if runtime.is_postgres() {
        if let Err(e) = runtime.bootstrap_global_change_seq() {
            tracing::warn!(
                "[change_log] failed to bootstrap PG SEQUENCE; falling back to per-instance seq: {}",
                e.message
            );
        } else {
            let rt_for_provider = Arc::clone(runtime);
            let initial = runtime.current_global_change_seq().unwrap_or(0);
            let local_fallback = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(initial));
            let local_for_provider = std::sync::Arc::clone(&local_fallback);
            let provider: pylon_sync::SeqProvider = std::sync::Arc::new(move |n| {
                // Try Postgres first; on transient failure fall back
                // to a local atomic incremented from the last known PG
                // value. Single-instance behavior under outage; the
                // next successful PG call resyncs via the max() guard
                // inside ChangeLog::append.
                rt_for_provider
                    .next_global_change_seqs(n)
                    .unwrap_or_else(|| {
                        let first = local_for_provider
                            .fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed)
                            + 1;
                        (first..first + n as u64).collect()
                    })
            });
            change_log_builder = change_log_builder
                .with_seq(provider)
                .with_initial_seq(initial);
            tracing::info!(
                "[change_log] using PG SEQUENCE pylon_change_seq (initial seq = {initial})"
            );
        }
    } else if !runtime.is_in_memory() {
        // File-backed SQLite: persist a high-water mark on disk via a
        // background thread so seqs stay monotonic across process
        // restarts (no 410 RESYNC_REQUIRED storm on redeploy).
        //
        // Persistence MUST stay off the hot path: persisting INLINE inside
        // the SeqProvider closure — which the mutation pipeline calls while
        // holding write_conn — recursively acquires write_conn and deadlocks
        // every mutation. So an in-memory atomic issues seqs from a reserved
        // chunk, and a bg thread writes the next chunk's high-water
        // mark to disk before that chunk gets used. The bg thread has
        // its own write_conn lock acquisition, queued behind any
        // active mutation tx — no recursive lock, no deadlock.
        // See crates/runtime/src/seq_allocator.rs for the full design.
        if let Err(e) = runtime.bootstrap_sqlite_change_seq() {
            tracing::warn!(
                "[change_log] failed to bootstrap SQLite _pylon_change_seq; falling back to per-instance seq: {}",
                e.message
            );
        } else {
            match crate::seq_allocator::SqliteSeqAllocator::new(Arc::clone(runtime)) {
                Some(allocator) => {
                    let allocator = std::sync::Arc::new(allocator);
                    // Seed the change-log snapshot cursor to the allocator's
                    // FLOOR (the value its first `next()` issues one above),
                    // NOT the persisted `_pylon_change_seq` value — that was
                    // already bumped by `+chunk_size` when the allocator
                    // reserved its first chunk inside `new()`. Using the
                    // post-reservation value seeds the cursor a full chunk
                    // (1000) above the seqs we actually issue (1, 2, 3, …), so
                    // every delta in the first chunk lands below the client's
                    // cursor and gets dropped as "already seen" — live queries
                    // silently never update on SQLite (`pylon dev`) until 1000+
                    // writes. (Postgres reads `initial` before wiring, so it's
                    // unaffected.)
                    let initial = allocator.floor_seq();
                    let alloc_for_provider = std::sync::Arc::clone(&allocator);
                    let provider: pylon_sync::SeqProvider = std::sync::Arc::new(move |n| {
                        (0..n).map(|_| alloc_for_provider.next()).collect()
                    });
                    change_log_builder = change_log_builder
                        .with_seq(provider)
                        .with_initial_seq(initial);
                    // Hold the allocator past this scope so the bg
                    // thread isn't dropped immediately. The closure
                    // holds its own Arc to the allocator; this binding
                    // keeps the bg thread alive for the runtime's
                    // lifetime by escaping into the ChangeLog's seq
                    // provider field.
                    std::mem::forget(allocator);
                    tracing::info!(
                        "[change_log] using SQLite _pylon_change_seq (initial reservation past = {initial})"
                    );
                }
                None => {
                    tracing::warn!(
                        "[change_log] failed to initialize SqliteSeqAllocator; falling back to per-instance seq"
                    );
                }
            }
        }
    }

    // Attach the SQLite-backed persistent change log so deltas
    // survive restarts. Without this, the in-memory ring buffer
    // resets on every process boot; clients with a persisted
    // cursor get a `ResyncRequired` and lose any events that
    // landed post-restart but pre-reconnect.
    //
    // Bootstrap is idempotent (CREATE TABLE IF NOT EXISTS). The
    // hydrate-from-disk inside `with_store` seeds the in-memory
    // ring with the most recent `capacity` events ordered ASC, so
    // post-boot pulls cover the same window the previous process
    // was serving.
    let mut change_log_persistent = false;
    enum PersistedBackend {
        None,
        Sqlite,
        Postgres,
    }
    let mut persisted_backend = PersistedBackend::None;
    if runtime.is_postgres() {
        // Pg deployment: persistence lives in `pylon_change_log`.
        // Without this, every rolling deploy silently desyncs every
        // connected client (the cluster-path equivalent of the SQLite
        // high-water-mark persistence above).
        if let Err(e) = runtime.bootstrap_pg_change_log() {
            tracing::warn!(
                "[change_log] failed to bootstrap pylon_change_log; PG persistent log disabled: {}",
                e.message
            );
        } else {
            use pylon_sync::ChangeLogStore as _;
            let store = std::sync::Arc::new(crate::change_log_store::PgChangeLogStore::new(
                Arc::clone(runtime),
            ));
            let hydrated_any = !store.load_recent(1, usize::MAX).is_empty();
            change_log_builder = change_log_builder.with_store(store);
            change_log_persistent = true;
            persisted_backend = PersistedBackend::Postgres;
            if hydrated_any {
                tracing::info!("[change_log] hydrated in-memory ring from pylon_change_log (PG)");
            } else {
                tracing::info!("[change_log] using PG pylon_change_log (empty on first boot)");
            }
        }
    } else if !runtime.is_in_memory() {
        if let Err(e) = runtime.bootstrap_sqlite_change_log() {
            tracing::warn!(
                "[change_log] failed to bootstrap _pylon_change_log; persistent log disabled: {}",
                e.message
            );
        } else {
            use pylon_sync::ChangeLogStore as _;
            let store = std::sync::Arc::new(crate::change_log_store::SqliteChangeLogStore::new(
                Arc::clone(runtime),
            ));
            let hydrated_any = !store.load_recent(1, usize::MAX).is_empty();
            change_log_builder = change_log_builder.with_store(store);
            change_log_persistent = true;
            persisted_backend = PersistedBackend::Sqlite;
            if hydrated_any {
                tracing::info!("[change_log] hydrated in-memory ring from _pylon_change_log");
            } else {
                tracing::info!("[change_log] using SQLite _pylon_change_log (empty on first boot)");
            }
        }
    }

    // Durable Object sync relay (docs.pylonsync.com/operations/sync-relay):
    // when PYLON_SYNC_RELAY_URL + _SECRET are set, every
    // locally-committed event also ships to the relay. Dual-write —
    // the machine's own WS/SSE fan-out is untouched.
    {
        let manifest = runtime.manifest();
        if let Some(cfg) = crate::sync_relay::RelayConfig::from_env(&manifest.name) {
            // `app` inside the signed manifest binds this policy payload
            // to its target app so a captured manifest push can't be
            // replayed to another app's DO to swap its policies.
            let manifest_json = serde_json::json!({
                "app": &cfg.app,
                "manifest": &*manifest,
                "auth_user": &manifest.auth.user,
            })
            .to_string();
            let sink = crate::sync_relay::SyncRelaySink::start(cfg, manifest_json);
            change_log_builder = change_log_builder.with_sink(sink);
        }
    }

    let change_log = Arc::new(change_log_builder);

    // Seed the change log with one synthetic insert per extant row so that
    // a pull from seq=0 after a restart reconstructs current state. The
    // change log is in-memory — restarting the process without this would
    // leave SQLite rows unreachable via /api/sync/pull (clients would
    // pull nothing and see an empty replica). Seqs here are fresh; clients
    // whose cursors are ahead of `self.seq` get a 410 and full resync,
    // which then hits this seeded log and gets every current row back.
    //
    // PER-ENTITY gating when persistence is on: skip seeding for
    // entities whose rows are already covered by events in
    // `_pylon_change_log`, but DO seed entities that are absent from
    // the persisted log (e.g. a new entity added to the manifest
    // after the previous boot, a table restored from a snapshot,
    // an entity migrated in via out-of-band SQL). A binary
    // had-any-persisted-event gate would silently make new
    // entities invisible to /api/sync/pull until the next write.
    for entity in runtime.manifest().entities.iter() {
        let already_seeded = match persisted_backend {
            PersistedBackend::Sqlite => runtime.sqlite_change_log_has_entity(&entity.name),
            PersistedBackend::Postgres => runtime.pg_change_log_has_entity(&entity.name),
            PersistedBackend::None => false,
        };
        let _ = change_log_persistent;
        if already_seeded {
            continue;
        }
        match runtime.list(&entity.name) {
            Ok(rows) => {
                for row in rows {
                    if let Some(id) = row.get("id").and_then(|v| v.as_str()) {
                        change_log.append(&entity.name, id, ChangeKind::Insert, Some(row.clone()));
                    }
                }
            }
            Err(_) => {
                // Entity table may not exist yet on first boot — skip.
            }
        }
    }

    change_log
}

#[cfg(test)]
mod change_log_wiring_tests {
    use super::build_persistent_change_log;
    use crate::Runtime;
    use pylon_sync::ChangeKind;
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

    /// The end-to-end regression the SQLite seq-floor bug needed and didn't
    /// have. It exercises the REAL `serve()` wiring — `build_persistent_change_log`
    /// — not a hand-rolled copy, so reverting `server.rs` back to seeding the
    /// snapshot cursor from the post-reservation `_pylon_change_seq` value trips
    /// it. Invariant: a freshly-connecting client adopts `current_seq()` as its
    /// cursor on the first pull; the next write MUST land ABOVE that cursor, or
    /// every live-query delta in the first reservation chunk (1000 writes) is
    /// silently dropped as "already seen" — the bug that made realtime never
    /// update on `pylon dev` and on SQLite-backed Pylon Cloud apps.
    #[test]
    fn sqlite_change_log_first_delta_lands_above_the_client_snapshot_cursor() {
        let tmp = std::env::temp_dir().join("pylon-changelog-wiring.sqlite");
        let _ = std::fs::remove_file(&tmp);
        let rt = Arc::new(Runtime::open(tmp.to_str().unwrap(), minimal_manifest()).unwrap());

        // Wire the change log exactly as the server does at boot.
        let change_log = build_persistent_change_log(&rt);

        // The cursor a client adopts from its initial snapshot pull.
        let snapshot_cursor = change_log.current_seq();
        let first_seq = change_log.append(
            "T",
            "row-1",
            ChangeKind::Insert,
            Some(serde_json::json!({ "x": 1 })),
        );

        assert!(
            first_seq > snapshot_cursor,
            "first SQLite change-log delta seq ({first_seq}) must be ABOVE the client \
             snapshot cursor ({snapshot_cursor}); below it, live-query deltas in the \
             first reservation chunk are dropped and realtime silently never updates"
        );
        let _ = std::fs::remove_file(&tmp);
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
