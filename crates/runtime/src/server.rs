use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use crate::http_transport::{Header, Response};
use pylon_plugin::PluginRegistry;
use pylon_policy::PolicyEngine;

use crate::datastore::{LocalFileOps, WsSseNotifier};
use crate::jobs::{JobQueue, JobResult, Worker};
use crate::log_targets::STARTUP;
use crate::metrics::Metrics;
use crate::pubsub::PubSubBroker;
use crate::rate_limit::RateLimiter;
use crate::rooms::RoomManager;
use crate::scheduler::Scheduler;
use crate::sse::SseHub;
use crate::workflows::WorkflowEngine;
use crate::ws::WsHub;
use crate::Runtime;
use pylon_plugin::builtin::cache::CachePlugin;

mod admin_auth;
mod auth_stores;
mod client_ip;
mod cloud_gate;
mod cluster_wiring;
mod context;
mod http_security;
mod limits;
mod routes;
mod shutdown;
mod studio;

pub use shutdown::request_shutdown;

pub(crate) use auth_stores::create_pg_auth_tables;
pub(crate) use client_ip::{client_ip_from, client_ip_headers, trust_proxy_hops_from_env};
pub(crate) use cluster_wiring::build_persistent_change_log;
pub(crate) use http_security::upload_max_bytes;
#[cfg(test)]
pub(crate) use limits::SseBody;
pub(crate) use limits::StreamingBody;
pub(crate) use studio::{
    drop_operator_identity, is_studio_request, lift_operator, studio_access, studio_cookie_name,
};

use admin_auth::*;
use auth_stores::*;
use client_ip::*;
use cluster_wiring::*;
use http_security::*;
use limits::*;
use shutdown::*;
use studio::*;

/// Start the dev server on the given port. Blocks until shutdown.
pub fn start(runtime: Arc<Runtime>, port: u16) -> Result<(), String> {
    start_with_plugins(runtime, port, None)
}

/// Start the dev server with optional plugins. Blocks until shutdown.
pub fn start_with_plugins(
    runtime: Arc<Runtime>,
    port: u16,
    plugins: Option<Arc<PluginRegistry>>,
) -> Result<(), String> {
    start_server(runtime, port, plugins, None, None, None)
}

/// Start the dev server with plugins and a shard registry for real-time
/// simulations (games, MMO zones, etc.). Blocks until shutdown.
pub fn start_with_shards(
    runtime: Arc<Runtime>,
    port: u16,
    plugins: Option<Arc<PluginRegistry>>,
    shard_registry: Arc<dyn pylon_realtime::DynShardRegistry>,
) -> Result<(), String> {
    start_server(runtime, port, plugins, Some(shard_registry), None, None)
}

/// Test-only entrypoint: start the server with a caller-supplied `FnOps`
/// wired into the frontend dispatcher (SSR pages + `route.ts` form handlers),
/// skipping the Bun runner spawn. Lets integration tests drive the real HTTP
/// request loop — routing, the CSRF gate, and form dispatch — against a stub
/// runtime instead of a live Bun process. Blocks until shutdown.
#[doc(hidden)]
pub fn start_server_for_test_with_fn_ops(
    runtime: Arc<Runtime>,
    port: u16,
    fn_ops: Arc<dyn pylon_router::FnOps>,
) -> Result<(), String> {
    start_server(runtime, port, None, None, Some(fn_ops), None)
}

/// Test-only entrypoint: [`start_server_for_test_with_fn_ops`] with the
/// org-only access gate on, configured by `cloud_access` instead of the
/// process env. `fn_ops` and `shard_registry` are optional. Blocks until
/// shutdown.
#[doc(hidden)]
pub fn start_server_for_test_with_cloud_access(
    runtime: Arc<Runtime>,
    port: u16,
    fn_ops: Option<Arc<dyn pylon_router::FnOps>>,
    shard_registry: Option<Arc<dyn pylon_realtime::DynShardRegistry>>,
    cloud_access: crate::cloud_access::CloudAccessConfig,
) -> Result<(), String> {
    start_server(
        runtime,
        port,
        None,
        shard_registry,
        fn_ops,
        Some(cloud_access),
    )
}

/// Lift `is_admin` on a resolved auth context via the two admin-designation
/// paths, persisting an env-allowlisted promotion to the User row when an
/// `adminField` is configured. Shared by the main HTTP request handler AND
/// `crate::frontend::resolve_request_auth` (the SSR/frontend path) so both
/// resolve `is_admin` identically for a given cookie + admin config.
///
/// Two independent paths feed `is_admin`; either one is enough to lift it:
///
/// 1. `auth.user.admin_field` (manifest config) — load the User row, check the
///    configured boolean/string/role-array field, lift `is_admin` when truthy.
///    Apps with a `User.isAdmin` column (or `"admin"` role) configure this so
///    platform admins sign in with their regular account and Studio respects
///    the role.
///
/// 2. `PYLON_ADMIN_EMAILS` env var — comma-separated allowlist of verified
///    emails. A matched user gets `is_admin` lifted AND (when `admin_field` is
///    configured) the User row's flag flipped to true so the promotion
///    survives env-var removal. Operator-friendly: every Pylon app gets
///    "designate admins by email" without writing app code.
///
/// SECURITY: API-key contexts are excluded from admin promotion. A leaked /
/// scoped `pk.*` token for an admin-allowlisted user must NOT escalate to
/// `is_admin` — the API-key issuer minted that token with a specific scope,
/// not "act as this user across every privileged route" (2026-05-09 codex
/// audit). No-op for anonymous, API-key, or already-admin contexts.
pub(crate) fn lift_admin(runtime: &Runtime, auth_ctx: &mut pylon_auth::AuthContext) {
    if auth_ctx.is_admin || auth_ctx.is_api_key_auth() {
        return;
    }
    let Some(uid) = auth_ctx.user_id.clone() else {
        return;
    };
    let user_entity = runtime.manifest().auth.user.entity.clone();
    let admin_field = runtime
        .manifest()
        .auth
        .user
        .admin_field
        .clone()
        .filter(|f| !f.is_empty());
    let row = runtime.get_by_id(&user_entity, &uid).ok().flatten();

    // Path 1: admin_field on the User row.
    if let (Some(field), Some(row)) = (&admin_field, &row) {
        let truthy = match row.get(field.as_str()) {
            Some(v) if v.is_boolean() => v.as_bool().unwrap_or(false),
            Some(v) if v.is_string() => {
                let s = v.as_str().unwrap_or("").to_ascii_lowercase();
                s == "true" || s == "1" || s == "admin"
            }
            Some(v) if v.is_number() => v.as_i64().map(|n| n != 0).unwrap_or(false),
            Some(v) if v.is_array() => v
                .as_array()
                .map(|items| items.iter().any(|x| x.as_str() == Some("admin")))
                .unwrap_or(false),
            _ => false,
        };
        if truthy {
            auth_ctx.is_admin = true;
        }
    }

    // Path 2: PYLON_ADMIN_EMAILS allowlist. Only fires when the User row
    // carries a verified email — we never promote on an unverified claim.
    // Match is case-insensitive and tolerates whitespace around entries.
    if auth_ctx.is_admin {
        return;
    }
    let allow: Vec<String> = std::env::var("PYLON_ADMIN_EMAILS")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if allow.is_empty() {
        return;
    }
    let Some(row) = &row else {
        return;
    };
    let email = row
        .get("email")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let verified = row
        .get("emailVerified")
        .or_else(|| row.get("email_verified"))
        .map(|v| match v {
            serde_json::Value::Bool(b) => *b,
            // Treat any non-empty timestamp / "true" / "1" string as verified
            // (consistent with how the rest of the framework reads "verified"
            // timestamps).
            serde_json::Value::String(s) => !s.is_empty() && !s.eq_ignore_ascii_case("false"),
            serde_json::Value::Number(n) => n.as_i64().map(|n| n != 0).unwrap_or(false),
            serde_json::Value::Null => false,
            _ => false,
        })
        .unwrap_or(false);
    if !verified {
        return;
    }
    let Some(email) = email else {
        return;
    };
    if !allow.iter().any(|a| a == &email) {
        return;
    }
    auth_ctx.is_admin = true;
    // Persist when an admin_field is configured. Best-effort — a write failure
    // shouldn't fail the request, we already lifted in-memory. The spec says
    // "removing an email from the env doesn't demote", and the persisted flag
    // is what makes that true.
    if let Some(field) = &admin_field {
        let already_truthy = row
            .get(field.as_str())
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !already_truthy {
            let payload = serde_json::json!({ field: true });
            let _ = runtime.update(&user_entity, &uid, &payload);
            tracing::info!(
                target: "pylon::auth",
                "[admin-emails] promoted {email} via PYLON_ADMIN_EMAILS"
            );
        }
    }
}

fn start_server(
    runtime: Arc<Runtime>,
    port: u16,
    plugins: Option<Arc<PluginRegistry>>,
    shard_registry: Option<Arc<dyn pylon_realtime::DynShardRegistry>>,
    // Test-only: when set, this `FnOps` backs the frontend dispatcher (SSR +
    // form handlers) and the Bun runner pool spawn is skipped. `None` in prod.
    fn_ops_override: Option<Arc<dyn pylon_router::FnOps>>,
    // Test-only: the org-only access gate's configuration in place of the
    // process env. `None` in prod.
    cloud_access_override: Option<crate::cloud_access::CloudAccessConfig>,
) -> Result<(), String> {
    // Run the tracing-exporter hook BEFORE anything else emits spans. The
    // operator registers it via `pylon_observability::set_tracing_hook`
    // at process init; here we invoke it exactly once on startup. No-op
    // if nothing was registered.
    pylon_observability::run_tracing_hook();

    // Tell the auth layer which port we're serving on. Without an explicit
    // redirect URI or PYLON_PUBLIC_URL, the OAuth registry has to synthesize a
    // localhost callback, and it can only name the right port if somebody
    // tells it — `pylon dev --port 4399` reaches it no other way, and a
    // callback on the wrong port fails at the IdP with `redirect_uri_mismatch`,
    // which says nothing about ports.
    //
    // An atomic and NOT `std::env::set_var`: a test binary starts several
    // servers on several threads, and mutating the process environment while
    // another thread reads it is a data race (which is why set_var is unsafe
    // now). It showed up as a server that never came up.
    pylon_auth::set_serving_port(port);

    // Optional Tinybird request-log shipper. No-op unless the env is
    // set (PYLON_TINYBIRD_TOKEN + PYLON_PROJECT_ID); on Pylon Cloud
    // these are set per-machine at provision time so every customer
    // app ships request rows to the central workspace.
    crate::metrics::init_tinybird_logger();

    // Dynamic trusted-host set for platform (tenant) domains. Refreshes the
    // app's per-customer custom hostnames from the control plane so the CORS /
    // WS-CSWSH / redirect / SSR-origin gates trust them without a restart per
    // domain. No-op on self-host (PYLON_CLOUD_URL / PYLON_DOMAINS_TOKEN unset).
    crate::tenant_hosts::init();

    // The org-only access gate (`PYLON_CLOUD_ACCESS=org`, set by Stack0
    // Cloud). An incomplete configuration stops the boot: the server never
    // runs without the gate when the setting asks for it.
    let cloud_access_cfg = match cloud_access_override {
        Some(cfg) => Some(cfg),
        None => crate::cloud_access::CloudAccessConfig::from_env()?,
    };
    let cloud_access = cloud_access_cfg
        .map(crate::cloud_access::CloudAccess::start)
        .transpose()?;
    if cloud_access.is_some() {
        pylon_auth::relay_blob::set_max_ttl_secs(crate::cloud_access::RELAY_TOKEN_MAX_TTL_SECS);
        tracing::info!(
            "[cloud-access] org-only access is on: only members of the project's org can open this app"
        );
    }

    // In-process request-log ring buffer. Backs the
    // /admin/logs/tail endpoint, which the Pylon Cloud dashboard
    // polls for live log tail instead of hitting Tinybird on every
    // refresh. Always-on (memory cost is ~200 KB), gated only by
    // the route's admin-auth check.
    crate::log_ring::init_log_ring();
    // The log file sits next to the SQLite database, or where
    // PYLON_REQUEST_LOG_FILE says. A Postgres app with neither keeps the log
    // in memory only.
    let request_log_file = std::env::var("PYLON_REQUEST_LOG_FILE")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| runtime.db_path().map(|p| format!("{p}.requests.jsonl")));
    if let Some(path) = request_log_file {
        crate::log_ring::persist_to(std::path::PathBuf::from(path));
    }

    // Shard kinds the app declares in app.ts, compiled before the listener
    // binds so a missing or invalid module fails the boot.
    let app_root =
        std::env::current_dir().map_err(|e| format!("cannot read the app directory: {e}"))?;
    let wasm_shards =
        crate::shard_wasm::load_manifest_shards(&runtime.manifest().shards, &app_root)?;
    let shard_registry = match (shard_registry, &wasm_shards) {
        (Some(_), Some(_)) => {
            return Err(
                "app.ts declares shards, and the embedding program passed its own shard registry; use one or the other"
                    .into(),
            )
        }
        (Some(reg), None) => Some(reg),
        (None, Some(host)) => Some(Arc::clone(host) as Arc<dyn pylon_realtime::DynShardRegistry>),
        (None, None) => None,
    };

    // Bind the HTTP listener (dual-stack `[::]`, v4-only fallback). `mut`
    // because the recv loop below rebuilds it in place if tiny_http gives up
    // its accept loop under a connection-reset storm (see `rebuild_with_retry`).
    //
    // `PYLON_HOST` narrows the interfaces for every port (HTTP, WS, SSE,
    // shard WS). `pylon dev` sets it to loopback; unset means all.
    let listen_scope = crate::listen::ListenScope::from_env()?;
    let mut server = build_http_server(port, &listen_scope)?;

    // Stash a handle so `request_shutdown()` can unblock the loop.
    set_server_handle(&server);
    install_shutdown_signals();

    let session_lifetime = runtime.manifest().auth.session.expires_in;
    // Boot-time warning: at-rest encryption (per-org SSO + SAML
    // secrets, etc.) falls back to a `plain:` envelope when
    // PYLON_SECRET is unset. Loud here so production deployments
    // running with SSO enabled but without the key set don't silently
    // persist OAuth client secrets in plaintext.
    //
    // PYLON_SSO_ENCRYPTION_KEY is the legacy name — still honoured by
    // sso_encryption_key() in org_sso.rs but no longer the
    // recommended env to set.
    let in_prod = !crate::dev_access::dev_mode_enabled();
    // Validate PYLON_SECRET (or its legacy PYLON_SSO_ENCRYPTION_KEY alias)
    // up front. Three outcomes:
    //   * Unset → at-rest encryption is disabled. Loud warning in prod so
    //     deployments running with SSO enabled don't silently persist
    //     OAuth client secrets in plaintext.
    //   * Set but unparseable → fail loud. Previously the resolver returned
    //     `None` for malformed values, silently downgrading to `plain:`
    //     while the operator believed encryption was on. Refuse to start.
    //   * Set and valid → no-op.
    match pylon_auth::org_sso::resolve_sso_encryption_key() {
        Ok(None) => {
            if in_prod {
                tracing::warn!(
                    "[pylon] PYLON_SECRET is unset — at-rest encryption (per-org \
                     SSO + SAML secrets, etc.) is disabled and values are persisted \
                     in plaintext (`plain:` envelope). Set PYLON_SECRET to a \
                     32-byte hex/base64 value (e.g. `openssl rand -hex 32`)."
                );
            }
        }
        Ok(Some(_)) => {}
        Err(msg) => {
            tracing::error!(
                "[pylon] PYLON_SECRET parse failed at startup: {msg}. Refusing to \
                 boot — a misconfigured secret would cause `seal_secret` to silently \
                 emit `plain:` envelopes."
            );
            panic!("PYLON_SECRET is set but invalid: {msg}");
        }
    }
    let auth_stores = build_auth_stores(
        runtime.db_path().as_deref(),
        session_lifetime,
        runtime.pg_shared_pool(),
    )?;
    let session_store = auth_stores.session_store;
    let magic_codes = auth_stores.magic_codes;
    let oauth_state = auth_stores.oauth_state;
    let session_handoff = auth_stores.session_handoff;
    let account_store = auth_stores.account_store;
    let api_keys = auth_stores.api_keys;
    // OrgStore reads + writes through the manifest's entity layer
    // (Org / OrgMember / OrgInvite by default). The runtime itself is
    // the DataStore — wire it now that we have it.
    let orgs = Arc::new(pylon_auth::org::OrgStore::new(
        runtime.clone() as Arc<dyn pylon_http::DataStore>,
        runtime.manifest().auth.org.clone(),
    ));
    // A session's active org is checked against the membership table on
    // every lookup, so removing a member ends their access to the org at
    // once (on every machine), not when their session expires.
    if orgs.enabled() {
        let orgs_for_check = Arc::clone(&orgs);
        session_store.set_tenant_membership_check(Arc::new(move |tenant: &str, user: &str| {
            orgs_for_check.role_of(tenant, user).is_some()
        }));
    }
    // A limited sign-up (`auth.signup`) has no guests: a guest token
    // resolves to signed out, so it cannot pass `auth.userId != null`.
    session_store.set_refuse_guests(runtime.manifest().auth.signup.is_some());
    // Re-runs the federated org mirror while users stay signed in.
    let org_resync = pylon_router::OrgResync::new(Arc::clone(&orgs), Arc::clone(&account_store));
    let siwe = auth_stores.siwe;
    let phone_codes = auth_stores.phone_codes;
    let passkeys = auth_stores.passkeys;
    let verification = auth_stores.verification;
    let audit = auth_stores.audit;
    let trusted_devices = auth_stores.trusted_devices;
    // Before the first request: the OIDC provider singleton picks its token
    // store up on first use.
    if !pylon_auth::oidc_provider::install_token_store(auth_stores.oidc_tokens) {
        tracing::warn!("[oidc] a token store was already installed in this process; keeping it");
    }
    let org_sso = auth_stores.org_sso;
    let saml = auth_stores.saml;
    let policy_engine = Arc::new(PolicyEngine::from_manifest(runtime.manifest()));
    // Wire the row-store-backed `PolicyDataResolver` so `exists(...)`
    // predicates in app policies can hit the database. Without this
    // call, any `exists(Entity where ...)` policy expression
    // unconditionally denies — useful as a fail-closed default but
    // useless for the actual use case (membership checks). The
    // resolver wraps the same `Runtime` we're already using as the
    // app-facing `DataStore`.
    policy_engine.set_resolver(Arc::new(crate::datastore::DataStoreResolver::new(
        Arc::clone(&runtime) as Arc<dyn pylon_http::DataStore>,
    )));
    // Build the change log: durable head and log tables, the in-memory
    // ring filled from them, and the per-entity seed. Extracted so the
    // lifecycle test harness exercises the exact wiring a real boot does.
    // See `build_persistent_change_log`.
    let change_log = build_persistent_change_log(&runtime)?;

    // Snapshot the manifest once for every component that needs to
    // read it on the broadcast hot path. The hubs use it at the
    // wire-serialization step to project `serverOnly` fields — after
    // the per-client policy check has evaluated the raw row.
    let shared_manifest: Arc<pylon_kernel::AppManifest> = Arc::new(runtime.manifest().clone());
    let ws_hub = WsHub::new(
        Arc::clone(&policy_engine),
        Arc::clone(&shared_manifest),
        runtime.manifest().auth.user.clone(),
    );
    let privacy_runtime = Arc::downgrade(&runtime);
    {
        let rt = Arc::clone(&runtime);
        let pe = Arc::clone(&policy_engine);
        ws_hub.set_room_access(Arc::new(move |auth, room| {
            pylon_router::check_room_access(rt.as_ref(), &pe, auth, room).is_ok()
        }));
    }
    ws_hub.set_crdt_private_history(Arc::new(move |entity| {
        privacy_runtime.upgrade().is_none_or(|runtime| {
            pylon_http::DataStore::has_private_crdt_history(runtime.as_ref(), entity)
        })
    }));
    let sse_hub = SseHub::new(
        Arc::clone(&policy_engine),
        Arc::clone(&shared_manifest),
        runtime.manifest().auth.user.clone(),
    );
    // Default-register the rate-limit plugin when no custom registry was
    // supplied. Without this, self-hosted deployments would launch with
    // auth endpoints (/api/auth/magic/send, /api/auth/magic/verify,
    // /api/auth/session) wide open to brute force and enumeration.
    //
    // Tiered limits:
    //   - Authenticated (per-user bucket): 1000/min default. Polling
    //     dashboards + tab fanout + ctx.* lookups easily exceed 100/min
    //     for a single legit user; the old single-cap default locked
    //     real apps out the moment a user opened more than one page of
    //     a richer dashboard. Override via PYLON_RATE_LIMIT_MAX_AUTHED.
    //   - Anonymous (per-IP bucket): 100/min default. Kept tight on
    //     purpose — anon traffic against /api/auth/* is the brute-force
    //     surface and the population that historically warranted a
    //     conservative cap. Override via PYLON_RATE_LIMIT_MAX.
    //   - Dev (PYLON_DEV_MODE truthy): both effectively off (100k/min).
    //
    // Probe dev mode NOW — defined for real at line ~300 but plugin
    // registration below needs it. Same env-var, same logic.
    let is_dev_early = crate::dev_access::dev_mode_enabled();
    let plugin_rl_max_authed: u32 = if is_dev_early {
        100_000
    } else {
        std::env::var("PYLON_RATE_LIMIT_MAX_AUTHED")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1_000)
    };
    let plugin_rl_max_anon: u32 = if is_dev_early {
        100_000
    } else {
        std::env::var("PYLON_RATE_LIMIT_MAX")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(100)
    };
    let plugin_reg: Arc<PluginRegistry> = plugins.unwrap_or_else(|| {
        let mut reg = PluginRegistry::new(runtime.manifest().clone());
        reg.register(Arc::new(
            pylon_plugin::builtin::rate_limit::RateLimitPlugin::tiered(
                plugin_rl_max_authed,
                plugin_rl_max_anon,
                std::time::Duration::from_secs(60),
            ),
        ));
        // Auto-scope any entity that declares a `tenantId` field. This is
        // how multi-tenant isolation becomes a default posture rather than
        // an opt-in: drop the field on the entity and the plugin takes it
        // from there (stamps inserts, rejects cross-tenant writes).
        reg.register(Arc::new(
            pylon_plugin::builtin::tenant_scope::TenantScopePlugin::from_manifest(
                runtime.manifest(),
            ),
        ));
        // Auto-stamp any field declared `field.X().owner()`. This is what
        // makes optimistic, local-first writes the DEFAULT for owned data:
        // the client `db.insert`s with its own id (instant local paint)
        // and the server overwrites/validates the owner from the session,
        // so a forged owner id is rejected. Same posture as tenant_scope —
        // drop the annotation on the field and isolation is automatic.
        reg.register(Arc::new(
            pylon_plugin::builtin::owner_stamp::OwnerStampPlugin::from_manifest(runtime.manifest()),
        ));
        // Record writes to entities declared `audit: true`. Registered
        // last so it sees each write as the plugins above left it.
        if let Some(entity_audit) = crate::app_audit::EntityAuditPlugin::from_manifest(
            runtime.manifest(),
            Arc::clone(&audit),
        ) {
            reg.register(Arc::new(entity_audit));
        }
        Arc::new(reg)
    });
    let room_mgr = Arc::new(RoomManager::new(ROOMS_IDLE_TIMEOUT_SECS));
    let ws_port = port + 1;
    let sse_port = port + 2;

    // Record server start time for the health endpoint.
    let start_time = Instant::now();

    let metrics = Arc::new(Metrics::new());

    // Cache and pub/sub shared instances.
    let cache = Arc::new(CachePlugin::new(100_000));
    let pubsub_broker = Arc::new(PubSubBroker::new(100));

    // Job queue, scheduler, and background workers.
    let job_queue = Arc::new(JobQueue::new(1000));

    // Persistent job store. Colocate with the app DB so `./app.db` gets
    // `./app.db.jobs.db` automatically — otherwise jobs land in CWD, which
    // is wherever the server was launched from (confusing and fragile).
    // In-memory runtimes and the `PYLON_JOBS_IN_MEMORY=1` opt-out both
    // skip persistence.
    let jobs_in_memory = std::env::var("PYLON_JOBS_IN_MEMORY")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);
    let cluster_required = std::env::var("PYLON_CLUSTER_REQUIRED")
        .map(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    validate_cluster_background_storage(
        runtime.pg_data_store_pub().is_some(),
        jobs_in_memory,
        cluster_required,
    )?;
    // The WebAssembly shard host joins the shard directory (see
    // shard_cluster): on Postgres, shared by every machine; on a SQLite
    // file, this process's own, so shard state survives a restart. An
    // in-memory database keeps nothing across a restart, shards included,
    // and has no directory. PYLON_SHARD_DIRECTORY=off runs shards with no
    // directory.
    if let Some(host) = &wasm_shards {
        let off = std::env::var("PYLON_SHARD_DIRECTORY").is_ok_and(|v| v.trim() == "off");
        let dir = if off {
            None
        } else if let Some(pg) = runtime.pg_data_store_pub() {
            Some(crate::shard_cluster::ShardDirectory::open_pg(
                pg.shared_pool(),
            ))
        } else {
            runtime
                .db_path()
                .map(|path| crate::shard_cluster::ShardDirectory::open_sqlite(&path))
        };
        if let Some(dir) = dir {
            let dir = dir.map_err(|e| format!("Failed to open the shard directory: {e}"))?;
            host.attach_cluster(dir, crate::shard_cluster::MachineConfig::from_env(port));
        }
    }
    // CRDT docs brought in line with their rows once per SQLite database,
    // in the background: on a large database it reads every CRDT row, and
    // the server serves meanwhile (a push to a row seeds its doc itself).
    if !runtime.is_postgres() && !runtime.is_in_memory() {
        let rt = Arc::clone(&runtime);
        let _ = std::thread::Builder::new()
            .name("pylon-crdt-reconcile".into())
            .spawn(move || {
                if let Err(e) = rt.reconcile_crdt_docs() {
                    tracing::warn!(
                        "[crdt] could not bring CRDT docs in line with their rows: {e}; \
                         the next start tries again"
                    );
                }
            });
    }
    if !jobs_in_memory {
        if let Some(pg) = runtime.pg_data_store_pub() {
            let owner = pylon_cluster::new_instance_id();
            let store = crate::pg_job_store::PgJobStore::open(pg.shared_pool(), owner)
                .map_err(|e| format!("Failed to initialize shared Postgres job store: {e}"))?;
            job_queue.attach_pg_store(Arc::new(store));
            tracing::info!("[jobs] Shared Postgres queue enabled");
        } else {
            let jobs_db_path = std::env::var("PYLON_JOBS_DB").ok().unwrap_or_else(|| {
                runtime
                    .db_path()
                    .map(|p| format!("{p}.jobs.db"))
                    .unwrap_or_else(|| "pylon.jobs.db".into())
            });
            match crate::job_store::JobStore::open(&jobs_db_path) {
                Ok(store) => {
                    let store = Arc::new(store);
                    let restored = job_queue.restore_from(&store);
                    if restored > 0 {
                        tracing::info!(
                            "[jobs] Restored {restored} pending job(s) from {jobs_db_path}"
                        );
                    }
                    job_queue.attach_store(store);
                }
                Err(e) => {
                    tracing::warn!(
                        "[jobs] Could not open job store at {jobs_db_path}: {e} — running without persistence"
                    );
                }
            }
        }
    }
    // `afterEdit`: due outbox rows become jobs on this queue. Started only
    // now that the queue's store is attached, so a row is never deleted for
    // a job that is held only in memory.
    if job_queue.is_persistent() || jobs_in_memory {
        crate::after_edit::start_dispatcher(&runtime, &job_queue);
    } else if runtime
        .manifest()
        .entities
        .iter()
        .any(|e| e.after_edit.is_some())
    {
        // The job store did not open: keep the outbox rows until a start
        // where it does, rather than turn them into jobs a restart loses.
        tracing::error!("[afterEdit] the job store is not open; afterEdit runs wait in the outbox");
    }

    // Cron leadership: multi-machine Postgres deploys elect ONE cron
    // firer via an advisory lock; SQLite is single-machine by
    // definition and skips the machinery entirely.
    let scheduler_leadership: Arc<dyn crate::leader::Leadership> =
        match std::env::var("DATABASE_URL")
            .ok()
            .filter(|u| u.starts_with("postgres://") || u.starts_with("postgresql://"))
        {
            Some(url) => {
                tracing::info!(
                    "[scheduler] postgres mode — contending for cluster cron leadership"
                );
                Arc::new(crate::leader::PgAdvisoryLeader::spawn(&url))
            }
            None => Arc::new(crate::leader::AlwaysLeader),
        };
    let scheduler = Arc::new(Scheduler::with_leadership(
        Arc::clone(&job_queue),
        scheduler_leadership,
    ));
    // Resumable fn-stream buffers. Every SSE function stream is
    // buffered + sequence-numbered here so a disconnected client can
    // catch up via GET /api/fn-streams/<id>.
    let stream_hub = Arc::new(crate::stream_hub::StreamHub::from_env());

    // Schedule built-in cleanup tasks. Pass the REAL handler to `schedule()`,
    // which registers it with the job queue itself — a separate
    // `job_queue.register(name, real)` BEFORE the schedule call is silently
    // OVERWRITTEN by schedule()'s own registration (last-write-wins HashMap),
    // so the prior pattern (register real handler, then schedule a no-op) made
    // the cache cleanup never actually run → unbounded growth.
    {
        let cache_ref = Arc::clone(&cache);
        let _ = scheduler.schedule(
            "pylon.cache.cleanup",
            "*/10 * * * *",
            Arc::new(move |_job| {
                cache_ref.cleanup_expired();
                JobResult::Success
            }),
        );
        // Reap resumable-stream buffers: completed streams past their
        // retention window (default 1h) and abandoned live ones.
        let hub_ref = Arc::clone(&stream_hub);
        let _ = scheduler.schedule(
            "pylon.streams.cleanup",
            "*/10 * * * *",
            Arc::new(move |_job| {
                hub_ref.cleanup_expired();
                JobResult::Success
            }),
        );
        // Re-encrypt values sealed with a previous field-encryption key.
        // Runs only while PYLON_ENCRYPTION_PREVIOUS_KEYS is set; once a pass
        // reports nothing rotated and nothing failed, the previous keys can
        // be removed.
        if runtime
            .encryption_key_for_test()
            .is_some_and(|k| !k.previous_key_ids().is_empty())
        {
            let rt_rotate = Arc::clone(&runtime);
            let _ = scheduler.schedule(
                "pylon.encryption.rotate",
                "*/10 * * * *",
                Arc::new(move |_job| match rt_rotate.rotate_encrypted_fields(500) {
                    Ok(report) => {
                        tracing::info!(
                            "[encryption] rotation pass: {} rows scanned, {} logged events scanned, {} rotated, {} changed concurrently, {} failed",
                            report.rows_scanned,
                            report.log_events_scanned,
                            report.rotated,
                            report.skipped_changed,
                            report.failed
                        );
                        JobResult::Success
                    }
                    Err(e) => JobResult::Failure(format!("{}: {}", e.code, e.message)),
                }),
            );
        }
        // Prune the jobs table itself. The cleanups above each leave a
        // `completed` row every run; unpruned they accumulate into thousands of
        // rows + a multi-MB WAL that slows boot. Keep ~1h of history.
        let jq_ref = Arc::clone(&job_queue);
        let _ = scheduler.schedule(
            "pylon.jobs.cleanup",
            "*/15 * * * *",
            Arc::new(move |_job| {
                jq_ref.cleanup_completed_jobs(3600);
                JobResult::Success
            }),
        );
    }

    // NOTE: background workers + the scheduler are intentionally NOT started
    // here. They start AFTER every job handler is registered (built-in cleanup
    // crons above, function handlers in `try_spawn_functions`, and app crons in
    // `register_app_crons` below). Starting them now would let a worker dequeue
    // a RESTORED function job before its handler exists; `fail()` re-enqueues
    // with no delay, so the job can burn all its retries in a few hundred ms
    // and dead-letter before the Bun runner finishes spawning (~1-2s). See the
    // start site after `register_app_crons`.

    // Workflow engine. Workflows normally execute IN-PROCESS through the
    // Bun function pool (the runner hook installed after
    // try_spawn_functions); PYLON_WORKFLOW_RUNNER_URL remains as an
    // explicit external-runner escape hatch. No more phantom default —
    // the old 127.0.0.1:9876 fallback pointed at a port nothing has
    // ever served, so TS workflows silently never executed.
    let wf_runner_url = std::env::var("PYLON_WORKFLOW_RUNNER_URL").unwrap_or_default();
    let workflow_engine = Arc::new(WorkflowEngine::new(&wf_runner_url, 10_000));

    // Workflow persistence: colocated with the app DB like the job store.
    if !jobs_in_memory {
        if let Some(pg) = runtime.pg_data_store_pub() {
            let owner = pylon_cluster::new_instance_id();
            let store = crate::pg_workflow_store::PgWorkflowStore::open(pg.shared_pool(), owner)
                .map_err(|e| format!("Failed to initialize shared Postgres workflow store: {e}"))?;
            workflow_engine.attach_pg_store(Arc::new(store));
            tracing::info!("[workflows] Shared Postgres persistence enabled");
        } else {
            let wf_db_path = std::env::var("PYLON_WORKFLOWS_DB").ok().unwrap_or_else(|| {
                runtime
                    .db_path()
                    .map(|p| format!("{p}.workflows.db"))
                    .unwrap_or_else(|| "pylon.workflows.db".into())
            });
            match crate::workflow_store::WorkflowStore::open(&wf_db_path) {
                Ok(store) => {
                    let store = Arc::new(store);
                    let restored = workflow_engine.restore_from(&store);
                    if restored > 0 {
                        tracing::info!(
                            "[workflows] Restored {restored} active workflow(s) from {wf_db_path}"
                        );
                    }
                    workflow_engine.attach_store(store);
                }
                Err(e) => {
                    tracing::warn!(
                        "[workflows] Could not open workflow store at {wf_db_path}: {e} — running without persistence"
                    );
                }
            }
        }
    }

    // Driver plumbing, part 1: kicks enqueue an advance job; the handler
    // (registered below, before workers start) drives the instance to its
    // next pause. Restored instances get kicked once workers are up via
    // the wake tick.
    {
        let jq = Arc::clone(&job_queue);
        workflow_engine.set_kick_hook(Box::new(move |workflow_id: &str, delay_secs: u64| {
            let id = jq.enqueue_with_options(
                "pylon.workflow.advance",
                serde_json::json!({ "workflow_id": workflow_id }),
                crate::jobs::Priority::Normal,
                delay_secs,
                // Step-level retries are the ENGINE's job (max_retries per
                // instance); the advance job itself retries only transport
                // hiccups.
                2,
                "default",
            );
            if id.is_empty() {
                tracing::warn!(
                    "[workflows] failed to enqueue advance for {workflow_id} — it will wait for the next wake tick"
                );
            }
        }));
        let we = Arc::clone(&workflow_engine);
        job_queue.register(
            "pylon.workflow.advance",
            Arc::new(move |job: &crate::jobs::Job| {
                let Some(id) = job.payload.get("workflow_id").and_then(|v| v.as_str()) else {
                    return JobResult::Failure("advance job missing workflow_id".into());
                };
                // 50 steps per job keeps one long workflow from
                // monopolizing a worker; run_to_pause re-kicks when it
                // stops on budget rather than at a pause. Transport
                // failures are absorbed into the ENGINE's per-step retry
                // accounting inside advance(), so an Err here means the
                // instance doesn't exist — retrying can't fix that.
                match we.run_to_pause(id, 50) {
                    Ok(_) => JobResult::Success,
                    Err(e) => JobResult::Failure(e),
                }
            }),
        );
        // Driver plumbing, part 2: wake expired sleepers (wake_sleeping
        // kicks each woken instance) and sweep up instances that missed a
        // kick (enqueue failure, crash between persist and kick) —
        // Running/Pending instances with no queued advance job would
        // otherwise strand. Cheap: in-memory scan.
        let we_tick = Arc::clone(&workflow_engine);
        let _ = scheduler.schedule(
            "pylon.workflows.tick",
            "* * * * *",
            Arc::new(move |_job| {
                let _ = we_tick.wake_sleeping();
                // Keep 24h of terminal history for the dashboard, then GC —
                // the instance map + workflows DB grow without bound
                // otherwise.
                let _ = we_tick.prune_terminal(crate::workflows::TERMINAL_HISTORY_SECS);
                for workflow_id in we_tick.runnable_ids() {
                    we_tick.kick(&workflow_id);
                }
                JobResult::Success
            }),
        );
    }

    // Rate limiter: per-IP outer cap on total requests.
    //
    // Defaults:
    //   - Dev mode: effectively off (100k/min) so a React app's initial
    //     bundle load + sync pulls + user clicks don't immediately 429.
    //     100/min blew through during a single login + first sync pull.
    //   - Prod: 600/min (10 req/sec average). Still tight, but a real app
    //     should override with PYLON_RATE_LIMIT_MAX anyway.
    //
    // Override with PYLON_RATE_LIMIT_MAX + PYLON_RATE_LIMIT_WINDOW.
    let default_rl_max = if is_dev_early { 100_000 } else { 600 };
    let rl_max: u32 = std::env::var("PYLON_RATE_LIMIT_MAX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_rl_max);
    let rl_window: u64 = std::env::var("PYLON_RATE_LIMIT_WINDOW")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let rate_limiter = Arc::new(RateLimiter::new(rl_max, rl_window));

    // Per-function rate limiter: separate bucket per (caller, function) pair.
    // Defaults to a stricter cap because functions are heavier than reads.
    // Override via PYLON_FN_RATE_LIMIT_MAX / PYLON_FN_RATE_LIMIT_WINDOW.
    let fn_rl_max: u32 = std::env::var("PYLON_FN_RATE_LIMIT_MAX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(120);
    let fn_rl_window: u64 = std::env::var("PYLON_FN_RATE_LIMIT_WINDOW")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let fn_rate_limiter = Arc::new(RateLimiter::new(fn_rl_max, fn_rl_window));

    // /api/ai/stream rate limiter: per-user (or per-IP for unauth — but
    // we now require auth, so effectively per-user). AI endpoints spend
    // real money per call; default 30/hour caps cost at ~$5/user/day on
    // typical pricing. Operators tune via PYLON_AI_RATE_LIMIT_MAX +
    // PYLON_AI_RATE_LIMIT_WINDOW. Caught in the 2026-05-10 codex pass-3
    // audit (P2 NEW: any logged-in user could burn shared spend).
    let ai_rl_max: u32 = std::env::var("PYLON_AI_RATE_LIMIT_MAX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    let ai_rl_window: u64 = std::env::var("PYLON_AI_RATE_LIMIT_WINDOW")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3600);
    let ai_rate_limiter = Arc::new(RateLimiter::new(ai_rl_max, ai_rl_window));

    // Periodically drop idle per-IP buckets from the rate limiters. `check()`
    // prunes timestamps within each bucket, but only `cleanup()` removes the
    // now-empty IP keys — without this the bucket map grows one entry per
    // distinct client IP forever. The scheduler reads its task list each tick,
    // so registering after `start()` (the limiters are built post-start) works.
    {
        let rl = Arc::clone(&rate_limiter);
        let frl = Arc::clone(&fn_rate_limiter);
        let arl = Arc::clone(&ai_rate_limiter);
        let _ = scheduler.schedule(
            "pylon.ratelimit.cleanup",
            "*/10 * * * *",
            Arc::new(move |_job| {
                rl.cleanup();
                frl.cleanup();
                arl.cleanup();
                JobResult::Success
            }),
        );
    }

    // LlmClient built once at boot — env reads + ureq agent
    // construction (with connection pooling) happen here. The route
    // below reuses the same Arc per request. Codex P1-2.
    let llm_client_route: Option<crate::llm::LlmClient> =
        crate::llm::LlmClient::from_env_with_manifest(Some(&runtime.manifest().llm));

    // Cluster bus: enables horizontal scaling. When PYLON_CLUSTER_BUS
    // points at a Redis URL, every change event / presence relay /
    // CRDT frame from this machine gets published; peer pylon
    // machines' subscriber threads receive + re-broadcast to their
    // own WS/SSE clients. Default = Noop (zero-overhead single-
    // machine).
    //
    // Operators on Fly autoscale, K8s replicas, blue/green rollouts —
    // any deploy where >1 pylon process serves the same app — MUST
    // configure this. Without it, a mutation on machine A is
    // invisible to clients connected to machine B, and the client's
    // reconcile() backstop is the only mechanism that eventually
    // closes the gap (on next reconnect / tab-refocus). Live UX
    // requires the bus.
    let (cluster_bus, pg_cluster_bus): (
        Arc<dyn pylon_cluster::ClusterBus>,
        Option<Arc<crate::pg_bus::PgBus>>,
    ) = build_cluster_bus(&runtime.manifest().name);
    let cluster_bus = crate::sealing_bus::SealingBus::wrap(cluster_bus, &runtime);
    // Messages between shards on different machines travel on the bus too.
    if let Some(host) = &wasm_shards {
        host.attach_bus(Arc::clone(&cluster_bus));
    }
    // Reactive query registry — backs useReactiveQuery hooks. Created
    // before the notifier so the notifier can hold a strong ref and
    // forward every change event into the registry's `on_change`.
    let reactive_registry = crate::reactive::ReactiveRegistry::new(Arc::clone(&ws_hub));
    let fn_notifier: Arc<dyn pylon_router::ChangeNotifier> = Arc::new(
        crate::datastore::WsSseNotifier::with_cluster_bus(
            Arc::clone(&ws_hub),
            Arc::clone(&sse_hub),
            runtime.manifest().auth.user.clone(),
            Arc::clone(&cluster_bus),
        )
        .with_reactive(Arc::clone(&reactive_registry))
        // Per-CRDT-broadcast re-auth needs the policy engine on the
        // notifier so a subscriber whose entity-read permission is
        // revoked mid-session stops receiving frames immediately.
        .with_policy(Arc::clone(&policy_engine)),
    );
    // Writes made on the runtime itself (auth routes, the org store) are
    // logged and broadcast like entity API writes.
    let change_notifier = Arc::clone(&fn_notifier);
    runtime.capture_changes(&change_log, &change_notifier);
    // Room events that start outside an HTTP request (a WS close, the
    // idle sweep) go through this notifier, so they reach the same room
    // subscribers, on every machine, as the /api/rooms routes.
    let rooms_notifier: Arc<dyn pylon_router::ChangeNotifier> =
        Arc::new(crate::datastore::WsSseNotifier::with_cluster_bus(
            Arc::clone(&ws_hub),
            Arc::clone(&sse_hub),
            runtime.manifest().auth.user.clone(),
            Arc::clone(&cluster_bus),
        ));
    let rooms_bridge: Arc<dyn crate::ws::RoomBridge> = Arc::new(
        crate::datastore::WsRoomBridge::new(Arc::clone(&room_mgr), Arc::clone(&rooms_notifier)),
    );
    // Idle room sweep, once a minute on every machine. Room membership
    // lives in this process's RoomManager, so the sweep is a thread here
    // and not a scheduler job: cron runs only on the cluster leader and
    // its jobs run on whichever machine takes them from the shared
    // queue. Each removed member's leave goes to the room's subscribers.
    // Weak references, so the thread ends with the server.
    {
        let rooms = Arc::downgrade(&room_mgr);
        let notifier = Arc::downgrade(&rooms_notifier);
        let _ = std::thread::Builder::new()
            .name("pylon-rooms-sweep".into())
            .spawn(move || loop {
                std::thread::sleep(ROOMS_SWEEP_INTERVAL);
                let (Some(rooms), Some(notifier)) = (rooms.upgrade(), notifier.upgrade()) else {
                    break;
                };
                crate::datastore::sweep_idle_room_members(&rooms, &*notifier);
            });
    }
    // Revoked-access sweep for rooms tied to a row, every few seconds on
    // every machine (room membership and WebSocket subscriptions are per
    // machine). See `sweep_revoked_room_members`.
    // Weak references, so the thread ends with the server.
    {
        let rooms = Arc::downgrade(&room_mgr);
        let notifier = Arc::downgrade(&rooms_notifier);
        let hub = Arc::downgrade(&ws_hub);
        let _ = std::thread::Builder::new()
            .name("pylon-rooms-revoke-sweep".into())
            .spawn(move || loop {
                std::thread::sleep(crate::datastore::ROOM_REVOKE_SWEEP_INTERVAL);
                let (Some(rooms), Some(notifier), Some(hub)) =
                    (rooms.upgrade(), notifier.upgrade(), hub.upgrade())
                else {
                    break;
                };
                crate::datastore::sweep_revoked_room_members(&rooms, &hub, &*notifier);
            });
    }
    // Subscriber: inbound peer events → local hubs. Idempotent —
    // calling subscribe registers a handler; Noop never delivers, so
    // single-machine builds pay nothing for the call.
    crate::datastore::install_cluster_bus_subscriber(
        &cluster_bus,
        Arc::clone(&ws_hub),
        Arc::clone(&sse_hub),
        Arc::clone(&change_log),
        runtime.manifest().auth.user.clone(),
        Arc::clone(&shared_manifest),
        Some(Arc::clone(&reactive_registry)),
        Some(Arc::clone(&policy_engine)),
    );
    // Live delivery: one dispatcher hands numbered changes, local and from
    // peers, to the hubs in number order. Started before the WS and SSE
    // listeners open, so every client's catch-up pull starts at or after
    // its starting head. See `crate::live_dispatch`.
    let runtime_user_entity = runtime.manifest().auth.user.entity.clone();
    let live_dispatcher = crate::live_dispatch::LiveDispatcher::start(
        &change_log,
        Arc::new(crate::live_dispatch::Hubs {
            ws: Arc::downgrade(&ws_hub),
            sse: Arc::downgrade(&sse_hub),
            sessions: Arc::downgrade(&session_store),
            user_entity: runtime.manifest().auth.user.entity.clone(),
            on_gap: Some({
                let runtime = Arc::downgrade(&runtime);
                let sessions = Arc::downgrade(&session_store);
                let user_entity = runtime_user_entity.clone();
                Arc::new(move || {
                    if let (Some(runtime), Some(sessions)) = (runtime.upgrade(), sessions.upgrade())
                    {
                        crate::live_dispatch::revoke_sessions_of_deleted_users(
                            &runtime,
                            &sessions,
                            &user_entity,
                        );
                    }
                })
            }),
        }),
    )
    .map_err(|e| format!("could not start live delivery: {e}"))?;
    // A User row deleted while this server was down, or whose delete was
    // never delivered here, still has sessions loaded from the store. The
    // scan runs after delivery starts, so a delete committed during the
    // scan is delivered and one committed before it is found.
    crate::live_dispatch::revoke_sessions_of_deleted_users(
        &runtime,
        &session_store,
        &runtime_user_entity,
    );
    // All startup subscribers (shard host + datastore fanout) are now wired;
    // release any startup peer notifications buffered by PgBus in FIFO order.
    if let Some(pg) = &pg_cluster_bus {
        pg.start_draining();
    }
    // App-facing email: backs the function runner's ctx.email.send hook,
    // reading PYLON_EMAIL_* only (arbitrary recipient + body → must be the
    // customer's own provider). One identity across the FFI boundary into
    // the runner for cleaner logs + future request batching. Auth-flow
    // email (codes/reset/invites) is a SEPARATE channel built per-request
    // via EmailAdapter::for_auth() so a shared platform auth key never
    // backs app code's ctx.email.
    let fn_email_adapter = Arc::new(crate::datastore::EmailAdapter::from_env());
    // A test override (see `start_server_for_test_with_fn_ops`) supplies the
    // frontend dispatcher's FnOps directly, so skip spawning the Bun runner
    // pool — the integration test drives the real request loop (routing, CSRF
    // gate, form dispatch) without a live Bun process.
    let t_runner = std::time::Instant::now();
    // The machines of services declared with `per`, and the queue that
    // deletes the machine of a deleted row.
    runtime.manifest().validate_per_services()?;
    let services = crate::services::Services::from_env(runtime.manifest(), port);
    crate::service_rows::start_worker(&runtime, services.clone());
    let fn_ops_maybe = if fn_ops_override.is_some() {
        None
    } else {
        crate::datastore::try_spawn_functions(
            Arc::clone(&runtime),
            Arc::clone(&job_queue),
            Arc::clone(&fn_rate_limiter),
            Arc::clone(&change_log),
            fn_notifier,
            Arc::clone(&fn_email_adapter),
            Arc::clone(&plugin_reg),
            // Wire the caller-aware policy gate. Off-by-default
            // (gated by PYLON_STRICT_FN_POLICIES=1 inside the runner);
            // passing the engine here so the gate is reachable when
            // operators flip the env.
            Arc::clone(&policy_engine),
            // Backs ctx.rooms.broadcast — the same RoomManager the
            // /api/rooms routes and the WS push path use, so a
            // server-originated event reaches the identical subscribers.
            Arc::clone(&room_mgr),
            // Backs ctx.shards.create/stop/get/list.
            wasm_shards.clone(),
            // Backs ctx.services.
            services,
        )
    };
    if std::env::var("PYLON_DEV_TIMING").is_ok() {
        eprintln!(
            "[dev-timing] server runner_pool_ready {:.1}ms",
            t_runner.elapsed().as_secs_f64() * 1000.0
        );
    }

    // Trait-typed view of FnOps for request-loop paths that only need the
    // trait (the `/api/fn/:name` SSE fast path). Merges the test override —
    // which skips the Bun pool entirely — so integration tests can drive
    // those paths through the real request loop without a live Bun process.
    // Paths needing concrete `FnOpsImpl` members (pool health probes, cron
    // registration) keep using `fn_ops_maybe` directly.
    let fn_ops_dyn: Option<Arc<dyn pylon_router::FnOps>> = fn_ops_override.clone().or_else(|| {
        fn_ops_maybe
            .as_ref()
            .map(|f| Arc::clone(f) as Arc<dyn pylon_router::FnOps>)
    });

    // Data retention: an hourly sweep deletes rows past their entity's
    // `retention` period through the entity pipeline and records each
    // deletion in the audit log. Rules were validated at boot.
    let retention: Option<
        Arc<(
            crate::entity_writer::EntityWriter,
            Vec<crate::retention::RetentionRule>,
        )>,
    > = match crate::retention::rules_from_manifest(runtime.manifest()) {
        Ok(rules) if !rules.is_empty() => {
            let notifier: Arc<dyn pylon_router::ChangeNotifier> = Arc::new(
                WsSseNotifier::with_cluster_bus(
                    Arc::clone(&ws_hub),
                    Arc::clone(&sse_hub),
                    runtime.manifest().auth.user.clone(),
                    Arc::clone(&cluster_bus),
                )
                .with_reactive(Arc::clone(&reactive_registry))
                .with_policy(Arc::clone(&policy_engine)),
            );
            let writer = crate::entity_writer::EntityWriter::new(
                Arc::clone(&runtime),
                Arc::clone(&change_log),
                notifier,
                Arc::clone(&policy_engine),
                Arc::clone(&plugin_reg),
            );
            Some(Arc::new((writer, rules)))
        }
        Ok(_) => None,
        Err(e) => {
            tracing::error!("[retention] {}: {}", e.code, e.message);
            None
        }
    };
    if let Some(ret) = &retention {
        let ret = Arc::clone(ret);
        let audit_for_retention = Arc::clone(&audit);
        let _ = scheduler.schedule(
            "pylon.retention.sweep",
            "7 * * * *",
            Arc::new(move |_job| {
                let (writer, rules) = ret.as_ref();
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                match crate::retention::sweep(writer, &audit_for_retention, rules, now) {
                    Ok(report) => {
                        if report.deleted + report.failed > 0 {
                            tracing::info!(
                                "[retention] sweep: {} deleted, {} held, {} failed",
                                report.deleted,
                                report.held,
                                report.failed
                            );
                        }
                        JobResult::Success
                    }
                    Err(e) => JobResult::Failure(format!("{}: {}", e.code, e.message)),
                }
            }),
        );
    }

    // Shards call functions and write entity fields (issue #33). The host
    // holds the functions weakly: they hold the host for ctx.shards. Writes
    // take the entity API's pipeline, with the request loop's notifier.
    if let Some(host) = &wasm_shards {
        let notifier: Arc<dyn pylon_router::ChangeNotifier> = Arc::new(
            WsSseNotifier::with_cluster_bus(
                Arc::clone(&ws_hub),
                Arc::clone(&sse_hub),
                runtime.manifest().auth.user.clone(),
                Arc::clone(&cluster_bus),
            )
            .with_reactive(Arc::clone(&reactive_registry))
            .with_policy(Arc::clone(&policy_engine)),
        );
        host.attach_data(
            fn_ops_dyn.as_ref().map(Arc::downgrade),
            Arc::new(crate::entity_writer::EntityWriter::new(
                Arc::clone(&runtime),
                Arc::clone(&change_log),
                notifier,
                Arc::clone(&policy_engine),
                Arc::clone(&plugin_reg),
            )),
        );
    }

    // Reactive registry needs FnOps to invoke handlers for initial
    // run + re-run. Wire it now that fn_ops is built, then spawn the
    // re-runner thread. If functions aren't available (no functions/
    // dir, no Bun), reactive subscribes will fail at the FnOps lookup
    // — that's the correct behavior. The registry itself still works
    // for the rest of the codebase that holds an Arc.
    // `fn_ops_dyn` includes a test override, so reactive subscriptions run
    // through the same FnOps as `/api/fn`.
    if let Some(ref ops) = fn_ops_dyn {
        reactive_registry.set_fn_ops(Arc::clone(ops));
    }
    if let Some(ref ops) = fn_ops_maybe {
        // Register app-declared cron jobs (manifest.crons) now that functions
        // are loaded. The scheduler is already running (started above); adding
        // tasks to it is picked up on the next tick.
        crate::datastore::register_app_crons(&scheduler, ops, &runtime.manifest().crons);

        // Workflows declared in the app's workflows/ dir (reported in the
        // Bun runner's ready handshake): register each with the engine and
        // install the in-process executor — every slice dispatches through
        // the pool as the internal `__pylon_workflow_run` action, so step
        // code runs with a full ActionCtx. Before this the engine POSTed
        // to a default URL nothing served and TS workflows never executed.
        // `ctx.audit.*` and the post-commit flush of events a mutation
        // buffered write to the same store as auth events.
        ops.set_audit_store(Arc::clone(&audit));
        for runner in ops.pool.runners() {
            let store = Arc::clone(&audit);
            runner.set_audit_op_hook(Box::new(move |req, auth| {
                crate::app_audit::handle_op(&store, req, auth)
            }));
        }
        // `ctx.apiKeys.*`: keys for the app's own users, from server code,
        // in the same store the HTTP routes use.
        for runner in ops.pool.runners() {
            let store = Arc::clone(&api_keys);
            runner.set_api_key_op_hook(Box::new(move |req| {
                crate::app_api_keys::handle_op(&store, req)
            }));
        }
        // `ctx.auth.providerToken` / `ctx.auth.verifyOidcToken`: the
        // linked-account store the OAuth routes write, and this app's OIDC
        // provider (when it is one).
        for runner in ops.pool.runners() {
            let accounts = Arc::clone(&account_store);
            runner.set_auth_op_hook(Box::new(move |req, user_id| {
                crate::app_auth_ops::handle_op(&accounts, req, user_id)
            }));
        }

        let wf_infos = ops.workflow_infos();
        if !wf_infos.is_empty() {
            for info in &wf_infos {
                workflow_engine.register(crate::workflows::WorkflowDef {
                    name: info.name.clone(),
                    description: info.description.clone(),
                    file: "workflows/".to_string(),
                    max_retries: info.max_retries.unwrap_or(3),
                    step_timeout_secs: 600,
                });
            }
            tracing::info!(
                "[workflows] Registered {} workflow(s): {}",
                wf_infos.len(),
                wf_infos
                    .iter()
                    .map(|w| w.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            // ctx.workflows.start / sendEvent from app code. Installed on
            // EVERY pool runner (calls land on any of them). start()'s
            // kick enqueues the advance job, so the caller returns
            // immediately with the instance id.
            for runner in ops.pool.runners() {
                let we = Arc::clone(&workflow_engine);
                runner.set_workflow_op_hook(Box::new(move |req| {
                    crate::datastore::handle_workflow_op(&we, req)
                }));
            }

            let ops_for_wf: Arc<dyn pylon_router::FnOps> =
                Arc::clone(ops) as Arc<dyn pylon_router::FnOps>;
            workflow_engine.set_runner_hook(std::sync::Arc::new(move |request| {
                // System identity: __pylon_workflow_run is internal +
                // auth:"admin"; the workflow author's step code decides its
                // own data access (same trust model as scheduled jobs
                // enqueued by internal callers).
                let auth = pylon_functions::protocol::AuthInfo {
                    user_id: None,
                    is_admin: true,
                    tenant_id: None,
                    roles: Vec::new(),
                    is_guest: false,
                };
                ops_for_wf
                    .call(
                        "__pylon_workflow_run",
                        request.clone(),
                        auth,
                        None,
                        None,
                        None,
                    )
                    .map(|(value, _trace)| value)
                    .map_err(|e| format!("{}: {}", e.code, e.message))
            }));
        }
    }

    // Now that EVERY job handler is registered (built-in cleanup crons,
    // function handlers from `try_spawn_functions`, and app crons), start the
    // background workers and the scheduler. Doing this here — not at queue
    // construction — closes the boot race where a restored function job could
    // dead-letter against a not-yet-registered handler.
    //
    // PYLON_JOB_WORKERS sizes the pool (min 1, default 2). Two suits the
    // common app; a queue-heavy workload (agent runs fanning out LLM jobs)
    // raises it without recompiling.
    let job_workers = std::env::var("PYLON_JOB_WORKERS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, 64))
        .unwrap_or(2);
    let _worker_handles: Vec<_> = (0..job_workers)
        .map(|i| {
            let w = Worker::new(Arc::clone(&job_queue), &format!("worker-{i}"));
            w.start()
        })
        .collect();
    let _scheduler_handle = Arc::clone(&scheduler).start();

    reactive_registry.start_runner();

    // Dev mode flag. Gates a *lot* of permissive behavior: magic codes
    // appear in JSON responses, /studio is open without admin auth,
    // POST /api/auth/session can mint sessions for arbitrary user_ids,
    // OAuth callback accepts a caller-supplied email, CORS defaults to
    // `*`, etc. Defaulting to `true` meant a prod deploy that simply
    // forgot the env var was trivially compromisable — flip to safe-
    // by-default and let the CLI's `pylon dev` opt in explicitly.
    let is_dev = crate::dev_access::dev_mode_enabled();

    // CORS origin. Resolution order:
    //   1. PYLON_CORS_ORIGIN (comma-separated) — operator override.
    //   2. manifest.auth.trustedOrigins — unified declarative source
    //      that also feeds the CSRF + OAuth-redirect gates.
    //   3. Dev-mode default: empty. Loopback origins (`is_localhost_origin`)
    //      are trusted by every gate without being listed, and nothing
    //      else is. curl/Postman send no Origin and are unaffected.
    //   4. Prod with no manifest entries and no env: hard error.
    //
    // An explicit `*` (dev only) answers with a literal `*` and no
    // credentials. The request's Origin is never echoed for `*`: echoing
    // it with credentials would let any website read a signed-in
    // developer's data from their dev server.
    //
    // Wildcard + credentials is a spec violation some browsers
    // tolerate; we refuse it in prod because the server also accepts
    // `Authorization: Bearer …` so `*` would let any origin drive
    // bearer-auth APIs.
    let manifest_trusted_origins: Vec<String> = runtime.manifest().auth.trusted_origins.clone();
    let cors_origin_env = match std::env::var("PYLON_CORS_ORIGIN") {
        Ok(v) => Some(v),
        Err(_) => None,
    };
    let cors_allowlist: Vec<String> = if let Some(v) = cors_origin_env.as_deref() {
        v.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    } else if !manifest_trusted_origins.is_empty() {
        manifest_trusted_origins.clone()
    } else if is_dev {
        Vec::new()
    } else {
        return Err(
            "CORS gate has no trusted origins. Declare them in your manifest \
             (auth({trustedOrigins: [...]})) or set PYLON_CORS_ORIGIN. \
             PYLON_DEV_MODE=true relaxes this for local development."
                .into(),
        );
    };
    if !is_dev && cors_allowlist.iter().any(|o| o == "*") {
        return Err("CORS gate refuses wildcard `*` in production. \
            Declare explicit origins in manifest.auth.trustedOrigins, or \
            set PYLON_CORS_ORIGIN to a comma-separated list."
            .into());
    }
    if cors_allowlist.is_empty() && cors_origin_env.is_some() {
        return Err("CORS gate parsed an empty allowlist from PYLON_CORS_ORIGIN".into());
    }

    // File-storage env validation. Fail fast at boot if PYLON_FILES_PROVIDER
    // names a backend without its required companion vars — see
    // pylon_storage::files::validate_provider_env for the full contract.
    // Catching this here keeps deploys from booting with file uploads
    // that will silently 400 on every request.
    if let Err(msg) = pylon_storage::files::validate_provider_env() {
        return Err(msg);
    }
    // Validate each entry is a valid HTTP header value so per-request
    // header construction never panics on bad bytes.
    for origin in &cors_allowlist {
        if Header::from_bytes("Access-Control-Allow-Origin", origin.as_bytes().to_vec()).is_err() {
            return Err(format!(
                "PYLON_CORS_ORIGIN entry {origin:?} contains bytes that are not a valid HTTP header value"
            ));
        }
    }
    // Browsers forbid combining `Access-Control-Allow-Origin: *` with
    // `Access-Control-Allow-Credentials: true`. Cookie-based auth needs
    // credentials, so we only emit credentials when the allowlist
    // doesn't include `*` (which would force the wildcard-no-credentials
    // path).
    let allow_credentials = !cors_allowlist.iter().any(|o| o == "*");
    let cors_allowlist = Arc::new(cors_allowlist);

    // Admin token: read once at startup, not per-request.
    let admin_token: Option<String> = std::env::var("PYLON_ADMIN_TOKEN").ok();

    // Trusted proxy hops for resolving the real client IP behind a
    // reverse proxy (Fly LB, nginx, CloudFront, etc.). Default 0 =
    // ignore X-Forwarded-For and use the socket peer (safe-by-default;
    // an unconfigured prod deploy can't be tricked into trusting
    // attacker-supplied XFF). Set to N when there are exactly N
    // trusted proxies in front of Pylon — the resolver takes the
    // Nth-from-the-right address in XFF, which is the IP the closest
    // trusted proxy actually saw the request from. Without this, every
    // unauth caller behind the proxy shares one rate-limit bucket.
    let trust_proxy_hops: usize = trust_proxy_hops_from_env();
    if let Some(warning) = client_ip_source_warning(is_dev, trust_proxy_hops, client_ip_headers()) {
        tracing::warn!("{warning}");
    }

    // Session cookie config — built once. Cookie name defaults to
    // `${app_name}_session` so multiple Pylon apps on the same parent
    // domain don't clobber each other's cookies. Browsers receive an
    // HttpOnly+Secure+SameSite=Lax cookie by default; the same opaque
    // session token continues to work via `Authorization: Bearer …`
    // for CLI / mobile / server-to-server callers.
    let cookie_config = Arc::new({
        let app_name = runtime.manifest().name.as_str();
        pylon_auth::CookieConfig::from_env(&pylon_auth::CookieConfig::default_name_for(app_name))
    });

    // CSRF protection. Enforced inline at the HTTP layer because the
    // plugin trait's `on_request` hook doesn't see request headers.
    // For state-changing methods (POST/PATCH/PUT/DELETE) we check
    // Origin, then Referer, against the allowlist.
    //
    // Allowlist resolution (same shape as CORS / OAuth redirect — the
    // three gates share a single declarative source):
    //   1. PYLON_CSRF_ORIGINS (comma-separated) — per-gate override.
    //   2. manifest.auth.trustedOrigins ∪ CORS allowlist (every
    //      origin allowed for fetch is also allowed to drive a
    //      cross-origin POST).
    //   3. Dev uses the same list. Loopback origins are trusted by the
    //      plugin regardless of the list (see CsrfPlugin::is_allowed_origin),
    //      and dev also accepts same-origin requests (Origin matches Host),
    //      so a page opened by LAN address can post to its own server.
    let csrf_origins: Vec<String> = match std::env::var("PYLON_CSRF_ORIGINS") {
        Ok(v) => v
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        Err(_) => {
            let mut merged: Vec<String> = cors_allowlist
                .iter()
                .filter(|o| o.as_str() != "*")
                .cloned()
                .collect();
            for m in &manifest_trusted_origins {
                if !m.is_empty() && !merged.contains(m) {
                    merged.push(m.clone());
                }
            }
            merged
        }
    };
    let csrf = Arc::new(pylon_plugin::builtin::csrf::CsrfPlugin::new(csrf_origins));

    // Trusted origins for OAuth `?callback=` / `?error_callback=`
    // redirect URLs. Required if any OAuth provider is configured —
    // an unconfigured list with a configured provider means every
    // sign-in attempt 403s with UNTRUSTED_REDIRECT, which is
    // operator-visible and recoverable. We don't auto-derive from
    // PYLON_CORS_ORIGIN: the CORS origin is the API caller's origin,
    // which may differ from the dashboard's (e.g. dashboard at
    // /dashboard, API at api.example.com). Better-auth's `trustedOrigins`
    // is the model here — explicit allowlist, no implicit trust.
    // Manifest-declared trusted origins (from auth({trustedOrigins:
    // [...]}) in app.ts) get merged with the env list. Manifest is
    // the type-safe declarative source; env is the operator override
    // for ops-only deploys. Loopback origins are always auto-trusted
    // by `validate_trusted_redirect` regardless of this list, so a
    // fresh `pylon dev` completes OAuth without any config.
    let trusted_origins_env: Vec<String> = std::env::var("PYLON_TRUSTED_ORIGINS")
        .map(|v| {
            v.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut combined: Vec<String> = trusted_origins_env;
    for m in &manifest_trusted_origins {
        if !m.is_empty() && !combined.contains(m) {
            combined.push(m.clone());
        }
    }
    // The app's own public origin (PYLON_PUBLIC_URL) is always trusted:
    // it's the origin this server advertises for its OAuth callbacks and
    // email links, so redirecting the user back to it can't be an open
    // redirect. Without this, a deploy that gains a custom domain (Pylon
    // Cloud rewrites PYLON_PUBLIC_URL when one goes ready) 403s
    // UNTRUSTED_REDIRECT on absolute callbacks to its own site unless the
    // operator also hand-maintains PYLON_TRUSTED_ORIGINS.
    if let Ok(public) = std::env::var("PYLON_PUBLIC_URL") {
        if let Some(origin) = pylon_auth::http_origin_of(&public) {
            if !combined.contains(&origin) {
                combined.push(origin);
            }
        }
    }
    // A scheme-less entry ("app.example.com") never matches anything —
    // the matcher requires a parseable scheme://host[:port]. Warn at boot
    // instead of letting the operator debug a gate that silently rejects
    // every sign-in.
    for o in &combined {
        if !pylon_auth::is_valid_trusted_origin(o) {
            tracing::warn!(
                "[auth] trusted origin {o:?} is not a valid scheme://host[:port] origin \
                 and will never match — did you mean \"https://{o}\"?"
            );
        }
    }
    let trusted_origins = Arc::new(combined);

    // Start WebSocket server on port+1.
    //
    // The snapshot fetcher gives the WS reader a way to ship the current
    // CRDT snapshot to a client the instant it subscribes — without it
    // the new tab would have to wait for the next write before catching
    // up to the converged state. Encodes into the same length-prefixed
    // wire frame as the broadcast path so the client decoder is shared.
    //
    // Authz is enforced HERE, not at the WS layer: the closure runs the
    // row through `check_entity_read` against the caller's auth ctx and
    // returns None on deny. The caller (handle_crdt_control) treats
    // None as "don't subscribe" — so a denied client can't sit on a
    // subscription waiting for a future write to leak state.
    // Build the CRDT snapshot-fetcher closure once and share it with
    // both WebSocket entry points: the dedicated `:4322` listener AND
    // the HTTP-multiplexed `/api/sync/ws` route on the main port. The
    // closure does the policy + storage round-trip when a client sends
    // `crdt-subscribe` so a denied client can't sit on a subscription
    // waiting for a future write to leak state.
    let snapshot_fetcher: crate::ws::SnapshotFetcher = {
        let runtime_for_fetcher = Arc::clone(&runtime);
        let pe_for_fetcher = Arc::clone(&policy_engine);
        let auth_user_for_fetcher = runtime.manifest().auth.user.clone();
        Arc::new(move |auth_ctx, entity, row_id| {
            use pylon_http::DataStore;
            // Framework entities have no policies of their own; the entity
            // routes refuse them to everyone but admins, and so does this.
            if entity.starts_with('_') && !auth_ctx.is_admin {
                return None;
            }
            // Raw snapshots include document history. Entity-level denial
            // also protects documents stored before a field became private.
            if runtime_for_fetcher.has_private_crdt_history(entity)
                || !pylon_router::supports_crdt_replication(
                    runtime_for_fetcher.manifest(),
                    &auth_user_for_fetcher,
                    entity,
                )
            {
                return None;
            }
            // Fetch the row first so the policy engine can evaluate
            // row-level predicates (`data.authorId == auth.userId`
            // etc). Missing row → deny silently; the client just
            // never gets a frame and can't probe existence.
            let row = match runtime_for_fetcher.get_by_id(entity, row_id) {
                Ok(Some(v)) => v,
                _ => return None,
            };
            if !matches!(
                pe_for_fetcher.check_entity_read(entity, auth_ctx, Some(&row)),
                pylon_policy::PolicyResult::Allowed
            ) {
                return None;
            }
            let snap = match runtime_for_fetcher.crdt_snapshot(entity, row_id) {
                Ok(Some(bytes)) => bytes,
                _ => return None,
            };
            pylon_router::encode_crdt_frame(
                pylon_router::CRDT_FRAME_SNAPSHOT,
                entity,
                row_id,
                &snap,
            )
            .ok()
        })
    };
    // Build a shared WS auth bundle so the WS handshake resolves
    // bearer tokens the same way HTTP does — admin token, API key,
    // JWT, session. Pre-v0.3.72 the WS path only validated session
    // tokens, leaving admin/API-key/JWT bearers silently broken on
    // WS. Caught in the 2026-05-10 codex pass-3 audit (P3).
    // Second half of WS identity resolution, mirroring what the HTTP
    // handler does right after `resolve_bearer_token` (see the
    // `lift_admin` / `enrich_active_org_role` block in the request
    // path). The WS handshake resolved the bearer but stopped there, so
    // sockets carried an EMPTY `roles` vec and any read policy calling
    // `auth.hasAnyRole(...)` denied every broadcast to that client —
    // invisible in practice, because unfiltered presence frames kept
    // flowing on the same socket. Same closure is reused when a client's
    // active org changes (`hub.set_auth_enricher`), since roles are
    // per-active-org.
    let ws_enrich: crate::ws::AuthEnricher = {
        let rt = Arc::clone(&runtime);
        let accounts = Arc::clone(&account_store);
        let orgs_for_ws = Arc::clone(&orgs);
        Arc::new(move |ctx: &mut pylon_auth::AuthContext| {
            // The resolver already made an operator session no one on the
            // app's surface; this keeps a re-enriched identity the same.
            drop_operator_identity(&accounts, ctx);
            lift_admin(&rt, ctx);
            pylon_auth::org::enrich_active_org_role(&orgs_for_ws, ctx);
        })
    };
    ws_hub.set_auth_enricher(Arc::clone(&ws_enrich));
    // The one resolver every transport uses: HTTP, both sync WebSockets, the
    // SSE port, and shard connections (see `crate::request_auth`).
    let ws_auth = Arc::new(crate::request_auth::AuthResolver {
        enrich: Some(Arc::clone(&ws_enrich)),
        sessions: Arc::clone(&session_store),
        api_keys: Arc::clone(&api_keys),
        admin_token: admin_token.clone(),
        jwt_secret: jwt_secret().cloned(),
        jwt_issuer: jwt_issuer().cloned(),
        accounts: Some(Arc::clone(&account_store)),
    });
    // A WebSocket keeps the identity it authenticated with. When a session
    // ends (sign-out, revocation, password change, refresh, expiry), the
    // connections that used it are ended and their reactive subscriptions
    // dropped; the client reconnects with the token it holds now. The
    // periodic pass also catches credentials no session event reports: an
    // expired JWT, a revoked API key.
    ws_hub.set_auth_resolver(Arc::clone(&ws_auth));
    {
        let hub = Arc::downgrade(&ws_hub);
        let reactive = Arc::downgrade(&reactive_registry);
        session_store.on_session_end(Arc::new(move |user_ids: &[String]| {
            let Some(hub) = hub.upgrade() else {
                return;
            };
            let ended = hub.revalidate_users(user_ids);
            if let Some(reactive) = reactive.upgrade() {
                for id in ended {
                    reactive.disconnect_client(id);
                }
            }
        }));
    }
    {
        let hub = Arc::downgrade(&ws_hub);
        let reactive = Arc::downgrade(&reactive_registry);
        let sessions = Arc::downgrade(&session_store);
        let _ = std::thread::Builder::new()
            .name("pylon-ws-revalidate".into())
            .stack_size(128 * 1024)
            .spawn(move || loop {
                std::thread::sleep(WS_REVALIDATE_INTERVAL);
                // Expired sessions end here; the listener above ends
                // their connections.
                match sessions.upgrade() {
                    Some(sessions) => {
                        sessions.sweep_expired();
                    }
                    None => return,
                }
                let Some(hub) = hub.upgrade() else {
                    return;
                };
                let ended = hub.revalidate_all_clients();
                if let Some(reactive) = reactive.upgrade() {
                    for id in ended {
                        reactive.disconnect_client(id);
                    }
                }
            });
    }
    // The org-only access gate runs on the main port only. With it on, the
    // side listeners (WebSocket port+1, SSE port+2, shard WebSocket port+3,
    // WebTransport) do not start: clients use /api/sync/ws and the other
    // routes on the main port, where the gate runs first.
    if cloud_access.is_some() {
        tracing::info!(
            "[cloud-access] side listeners not started (WebSocket :{ws_port}, SSE :{sse_port}, shard WebSocket :{}, WebTransport)",
            port + 3
        );
    } else {
        let hub = Arc::clone(&ws_hub);
        let auth = Arc::clone(&ws_auth);
        let fetcher = snapshot_fetcher.clone();
        let reactive = Arc::clone(&reactive_registry);
        let rooms_bridge = Arc::clone(&rooms_bridge);
        let scope = listen_scope.clone();
        std::thread::spawn(move || {
            crate::ws::start_ws_server(
                hub,
                auth,
                ws_port,
                Some(fetcher),
                Some(reactive),
                Some(rooms_bridge),
                &scope,
            );
        });
    }

    // Start SSE server on port+2 unless explicitly disabled.
    //
    // SECURITY NOTE: the dedicated SSE port currently has NO
    // authentication and NO per-client tenant filtering — every
    // connected client receives every change event from every
    // tenant, including row data. The 2026-05-10 codex pass-3
    // audit flagged this as P0 for any operator who exposes the
    // port to untrusted networks. Pylon Cloud does NOT expose it
    // (only port+1 for WS is bound externally), so the cloud
    // surface is unaffected. Per-client filter + auth gate is
    // landing in v0.3.72.
    //
    // Stop-gap mitigations shipped today:
    // - PYLON_SSE_PORT_DISABLE=1 — disables the listener entirely.
    //   Use this if you don't need the SSE fallback transport
    //   (Pylon Cloud, deployments behind a private network, etc.).
    // - Loud boot-time warning when the port is bound in
    //   non-dev mode without an explicit "I-accept-the-leak" opt-in.
    let sse_disabled = std::env::var("PYLON_SSE_PORT_DISABLE")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if cloud_access.is_some() {
        // Not started; see the side-listener note above.
    } else if !sse_disabled {
        let in_prod_for_sse = !crate::dev_access::dev_mode_enabled();
        let acknowledged = std::env::var("PYLON_SSE_PORT_ACKNOWLEDGE_UNAUTH")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        // The dedicated SSE port authenticates every connection (401 for
        // anonymous callers in prod) and per-client policy-filters every change
        // event — see `sse::handle_sse_connection`. The ONLY way it serves
        // anonymous clients is when the operator sets
        // PYLON_SSE_PORT_ACKNOWLEDGE_UNAUTH=1, which DISABLES the auth gate. So
        // warn loudly in THAT (and only that) case.
        if sse_unauth_warning_warranted(in_prod_for_sse, acknowledged) {
            tracing::warn!(
                "[sse] PYLON_SSE_PORT_ACKNOWLEDGE_UNAUTH=1 — the dedicated SSE port \
                 :{sse_port} accepts UNAUTHENTICATED clients (the per-connection auth gate \
                 is disabled). Authenticated clients are still per-client policy-filtered, \
                 but anonymous clients receive every change event your read policies expose \
                 to anonymous callers. Unset the flag to require auth, or set \
                 PYLON_SSE_PORT_DISABLE=1 if you don't use this port (most deploys don't)."
            );
        }
        let hub = Arc::clone(&sse_hub);
        let auth = Arc::clone(&ws_auth);
        let cookie_name = cookie_config.name.clone();
        let cookie_trust = sse_cookie_trust(Arc::clone(&cors_allowlist));
        let scope = listen_scope.clone();
        std::thread::spawn(move || {
            crate::sse::start_sse_server(hub, auth, cookie_name, cookie_trust, sse_port, &scope);
        });
    } else {
        tracing::info!("[sse] Dedicated SSE port :{sse_port} disabled by PYLON_SSE_PORT_DISABLE=1");
    }

    // Start shard WebSocket server on port+3 when a registry is provided.
    let shard_ws_port = port + 3;
    if let Some(reg) = shard_registry.clone().filter(|_| cloud_access.is_none()) {
        let auth = Arc::clone(&ws_auth);
        let scope = listen_scope.clone();
        std::thread::spawn(move || {
            crate::shard_ws::start_shard_ws_server(reg, auth, shard_ws_port, &scope);
        });
    }
    // Shard connections over WebTransport (UDP), when configured.
    if let (Some(reg), Some(wt), true) = (
        shard_registry.clone(),
        crate::shard_wt::WebTransportConfig::from_env(),
        cloud_access.is_none(),
    ) {
        if let Err(e) = crate::shard_wt::start(wt, reg, Arc::clone(&ws_auth)) {
            tracing::warn!("[shard-wt] WebTransport did not start: {e}");
        }
    }

    // Every backend that bootstraps tables has run by now — release the
    // cluster boot-DDL lock so a peer machine's boot can proceed.
    // No-op on SQLite (never acquired).
    crate::pg_boot_guard::release();

    // Remove CRDT snapshots nothing reads (see Runtime::prune_crdt_snapshots).
    // Once per boot, off the request path, after boot settles. Opt out with
    // PYLON_CRDT_PRUNE=0.
    let prune_enabled = std::env::var("PYLON_CRDT_PRUNE")
        .map(|v| v.trim() != "0")
        .unwrap_or(true);
    if prune_enabled && !runtime.is_in_memory() {
        let rt = Arc::clone(&runtime);
        let _ = std::thread::Builder::new()
            .name("pylon-crdt-prune".into())
            .spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(30));
                match rt.prune_crdt_snapshots(5_000, std::time::Duration::from_millis(50)) {
                    Ok(report) if report.deleted > 0 => tracing::info!(
                        deleted = report.deleted,
                        by_entity = ?report.by_entity,
                        "[crdt] pruned unused CRDT snapshots"
                    ),
                    Ok(_) => {}
                    Err(e) => tracing::warn!("[crdt] snapshot prune failed: {}", e.message),
                }
            });
    }

    // Stored results of idempotent calls (see crate::fn_calls) older than
    // fn_calls::KEEP_MS: deleted once an hour.
    {
        let rt = Arc::clone(&runtime);
        let _ = std::thread::Builder::new()
            .name("pylon-fn-calls-prune".into())
            .spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
                if let Err(e) = crate::fn_calls::prune(&rt) {
                    tracing::warn!("[fn-calls] prune failed: {e}");
                }
            });
    }

    // `pylon dev` prints its own URL lines, so these are startup detail.
    tracing::info!(target: STARTUP, "pylon server listening on http://localhost:{port}");
    tracing::info!(target: STARTUP, "  WebSocket: ws://localhost:{ws_port}");
    tracing::info!(target: STARTUP, "  Studio: http://localhost:{port}/studio");
    tracing::info!(target: STARTUP, "  API:    http://localhost:{port}/api/entities/<entity>");
    tracing::info!(target: STARTUP, "  Auth:   http://localhost:{port}/api/auth/session");

    // Per-request bounded concurrency. Each request now runs on its own
    // worker thread (commit follow-up of refactor 326064ff) so a slow fn
    // call can't starve /health, /metrics, or other in-flight requests.
    // The limiter caps total in-flight + per-IP so a flood of slow
    // requests can't OOM the box.
    let dispatch_limiter = DispatchLimiter::new();
    let stream_limiter = StreamLimiter::new(dispatch_limiter.global_cap);
    tracing::info!(
        target: STARTUP,
        "  HTTP cap: dispatch={} per_ip={}, stream={} per_ip={}",
        dispatch_limiter.global_cap,
        std::env::var("PYLON_HTTP_PER_IP_MAX")
            .ok()
            .unwrap_or_else(|| "64".to_string()),
        stream_limiter.global_cap,
        std::env::var("PYLON_STREAM_PER_IP_MAX")
            .ok()
            .unwrap_or_else(|| "16".to_string()),
    );

    // Resolve the unified full-stack server's frontend config. When the
    // project has a built `web/dist/` (or `PYLON_FRONTEND_DEV_PROXY` is
    // set for dev), non-API GETs serve the SPA on the same port. When
    // neither is configured the runtime stays API-only — backwards
    // compatible with deployments that haven't added a frontend yet.
    let frontend_config = {
        let app_dir = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        // Collect SSR routes (mode == "ssr") into a shared list so the
        // frontend dispatcher can match them on every GET. Wire fn_ops
        // through too — the SSR branch calls render_route on it.
        // Empty list + None fn_ops are both no-ops in try_handle, so
        // projects without SSR routes pay nothing.
        let ssr_routes: Vec<pylon_kernel::ManifestRoute> = shared_manifest
            .routes
            .iter()
            .filter(|r| r.mode == "ssr")
            .cloned()
            .collect();
        let fn_ops_arc: Option<Arc<dyn pylon_router::FnOps>> =
            fn_ops_override.clone().or_else(|| {
                fn_ops_maybe
                    .as_ref()
                    .map(|f| Arc::clone(f) as Arc<dyn pylon_router::FnOps>)
            });
        Arc::new(
            crate::frontend::FrontendConfig::from_env(&app_dir)
                .with_ssr(Arc::new(ssr_routes), fn_ops_arc)
                .with_session(Arc::clone(&session_store), Arc::clone(&cookie_config))
                .with_orgs(Arc::clone(&orgs))
                .with_runtime(Arc::clone(&runtime))
                .with_accounts(Arc::clone(&account_store))
                .with_offline(shared_manifest.offline.clone().map(Arc::new)),
        )
    };
    if frontend_config.is_active() {
        if let Some(dir) = frontend_config.dir.as_deref() {
            tracing::info!(target: STARTUP, "  Frontend: serving from {}", dir.display());
        }
        if let Some(proxy) = frontend_config.dev_proxy.as_deref() {
            tracing::info!(target: STARTUP, "  Frontend: proxying to {proxy}");
        }
    }

    // Warm the SSR client (hydration) bundle off the request path. It is
    // otherwise built lazily on the first request that needs it — a cold
    // `Bun.build` that, on a fresh artifact deploy, runs against an empty
    // `.pylon/client-build/`. That cold build racing the request timeout was a
    // contributing factor in a production first-paint outage. Building it now,
    // during boot, means the first real user request finds a ready manifest.
    // Fire-and-forget on a dedicated thread so boot isn't blocked; a failure is
    // logged and harmless because the lazy first-request path is still the
    // fallback. Only when the project actually has SSR routes + a functions
    // backend wired — API-only and legacy `web/dist` apps skip it.
    // Dev only: register the in-place reload context so a source edit can
    // respawn the function runners (and, for an SSR app, rebuild the client
    // bundle) instead of re-exec'ing `pylon dev`. Registered for every app
    // with a functions backend, not only SSR apps — an API-only app reloads
    // its functions the same way; it just has no client bundle to rebuild.
    if is_dev {
        if let Some(fn_ops_dev) = frontend_config.fn_ops.clone() {
            let app_dir = if frontend_config.ssr_routes.is_empty() {
                None
            } else {
                Some(crate::frontend::derive_app_dir(&frontend_config.ssr_routes))
            };
            crate::frontend::set_dev_rebuild_ctx(fn_ops_dev, app_dir);
        }
    }

    if !frontend_config.ssr_routes.is_empty() {
        // #277 Stage 2: drop on-disk ISR entries from previous deploys so a new
        // build never serves a prior build's HTML (cache is build-id-namespaced;
        // this reclaims the stale namespaces' disk). Cheap, synchronous, safe.
        crate::ssr_cache::wipe_stale_namespaces();
        if let Some(fn_ops_warm) = frontend_config.fn_ops.clone() {
            // The route dir the manifest was built with (`app`, or a
            // subdir like `web/app` for a namespaced full-stack app). The
            // client bundler must walk the SAME dir or it finds no routes
            // and ships no hydration bundle.
            let warm_app_dir = crate::frontend::derive_app_dir(&frontend_config.ssr_routes);
            // Render a page on every runner before `/health/ready` says yes,
            // so a deploy sends no traffic to a cold renderer. Set before the
            // listener takes a request.
            let warm_budget = crate::frontend::ssr_warm_budget();
            let warm_pages = !warm_budget.is_zero();
            if warm_pages {
                crate::frontend::begin_ssr_warm(warm_budget);
            }
            let warm_routes = frontend_config.ssr_routes.clone();
            let _ = std::thread::Builder::new()
                .name("ssr-bundle-warm".into())
                .spawn(move || {
                    let started = std::time::Instant::now();
                    // Populates the asset route's outdir cache + writes the
                    // manifest, so neither the first asset request nor the
                    // first render re-triggers the build (see warm_client_bundle).
                    match crate::frontend::warm_client_bundle(&fn_ops_warm, &warm_app_dir) {
                        Ok(()) => tracing::info!(
                            target: STARTUP,
                            "  SSR client bundle warmed in {:?}",
                            started.elapsed()
                        ),
                        Err(e) => tracing::warn!(
                            "SSR client bundle warm failed (will build lazily on first request): {e}"
                        ),
                    }
                    if warm_pages {
                        crate::frontend::warm_ssr(&fn_ops_warm, &warm_routes);
                    }
                });
        }
    }

    let file_ops = Arc::new(LocalFileOps::new_default());

    let server_ctx = Arc::new(context::ServerContext {
        runtime,
        file_ops,
        session_store,
        policy_engine,
        change_log,
        change_notifier,
        ws_hub,
        sse_hub,
        reactive_registry,
        shared_manifest,
        magic_codes,
        plugin_reg,
        room_mgr,
        rooms_bridge,
        metrics,
        oauth_state,
        session_handoff,
        account_store,
        api_keys,
        orgs,
        org_resync,
        siwe,
        phone_codes,
        passkeys,
        verification,
        audit,
        retention,
        trusted_devices,
        org_sso,
        saml,
        trusted_origins,
        cache,
        pubsub_broker,
        job_queue,
        scheduler,
        workflow_engine,
        fn_ops_maybe,
        fn_ops_dyn,
        shard_registry,
        wasm_shards,
        cors_allowlist,
        cookie_config,
        ws_auth,
        snapshot_fetcher,
        admin_token,
        rate_limiter,
        csrf,
        ai_rate_limiter,
        llm_client_route,
        stream_limiter,
        stream_hub,
        frontend_config,
        cloud_access,
        base_allow_credentials: allow_credentials,
        is_dev,
        trust_proxy_hops,
        start_time,
        port,
    });
    // Use recv() in a loop instead of incoming_requests() so we can share
    // the Arc<Server> with the shutdown path (incoming_requests borrows &self
    // which prevents moving the Arc into another thread).
    //
    // When a shutdown starts, the listener closes: new connections are
    // refused, so a proxy sends them to another instance or retries. The loop
    // still serves requests already accepted and requests on open keep-alive
    // connections, until none arrives for CLOSING_QUIET or PYLON_DRAIN_SECS
    // passes.
    const CLOSING_QUIET: std::time::Duration = std::time::Duration::from_millis(500);
    let mut closing_since: Option<Instant> = None;
    loop {
        if closing_since.is_none() && SHUTDOWN.load(Ordering::Relaxed) {
            server.close_listeners();
            closing_since = Some(Instant::now());
        }

        let request = if let Some(since) = closing_since {
            // One PYLON_DRAIN_SECS deadline covers this phase and the drain
            // below, which counts from the same start.
            let left = drain_timeout().saturating_sub(since.elapsed());
            if left.is_zero() {
                break;
            }
            let wait = left.min(CLOSING_QUIET);
            let waiting = Instant::now();
            match server.recv_timeout(wait) {
                Ok(Some(rq)) => rq,
                // recv_timeout also returns None at once for a wake-up marker
                // that request_shutdown queued; requests may sit behind it.
                Ok(None) if waiting.elapsed() < wait => continue,
                _ => break,
            }
        } else {
            match server.recv() {
                Ok(rq) => rq,
                Err(_) => {
                    // recv() errors on either an intentional `unblock()`
                    // (shutdown) or tiny_http giving up its accept loop and
                    // dropping the listener after ~64 consecutive accept
                    // errors (an EINVAL / connection-reset storm on the `[::]`
                    // dual-stack socket). The former: start closing. The
                    // latter: rebuild the listener so the server keeps serving
                    // instead of silently going dark.
                    if SHUTDOWN.load(Ordering::Relaxed) {
                        continue;
                    }
                    // None: a shutdown was requested mid-rebuild.
                    if let Some(new_server) = rebuild_with_retry(port, &listen_scope) {
                        set_server_handle(&new_server);
                        server = new_server;
                    }
                    continue;
                }
            }
        };

        // Acquire a dispatch slot BEFORE spawning the worker. If the global
        // cap or per-IP cap is hit, respond 503 with Retry-After: 1
        // immediately on the dispatch thread — spawning would have
        // produced the same response after thread setup overhead.
        // Pre-acquisition: read client IP once so it can flow into BOTH the
        // dispatch-limiter (here) and the stream-limiter (later, inside the
        // closure). Bound name `dispatch_peer_ip` avoids conflict with the
        // body's per-request `peer_ip` String AND the access-log
        // `request_peer_ip` String — both pre-existing — we just need the
        // parsed IpAddr for the limiters.
        // A request another machine forwarded for a shard it does not run
        // carries the client's IP, signed (see shard_route).
        let shard_forwarded_ip = crate::shard_route::forwarded_client_ip(
            &request,
            server_ctx.wasm_shards.as_ref().and_then(|h| h.machine_id()),
        );
        let dispatch_peer_ip_str = shard_forwarded_ip
            .clone()
            .unwrap_or_else(|| resolve_client_ip(&request, trust_proxy_hops));
        let dispatch_peer_ip: std::net::IpAddr = dispatch_peer_ip_str
            .parse()
            .unwrap_or_else(|_| std::net::IpAddr::V4(std::net::Ipv4Addr::new(0, 0, 0, 0)));
        let limiter_guards = match dispatch_limiter.acquire(dispatch_peer_ip) {
            Some(g) => g,
            None => {
                let body = json_error(
                    "OVERLOADED",
                    "Server is at its per-IP or global concurrency cap. Retry shortly.",
                );
                let response = with_security_headers(
                    Response::from_string(&body)
                        .with_status_code(503u16)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        )
                        .with_header(Header::from_bytes("Retry-After", "1").unwrap()),
                );
                let method_str = request.method().as_str().to_string();
                let _ = request.respond(response);
                server_ctx.metrics.record_request(&method_str, 503);
                continue;
            }
        };

        // Per-request handler thread. Each request runs on its own worker with
        // a single `Arc::clone(&server_ctx)` instead of cloning individual
        // subsystem handles; `limiter_guards` holds the global + per-IP slots
        // for the worker's lifetime.
        let ctx = Arc::clone(&server_ctx);
        let _ = std::thread::Builder::new()
            .name("pylon-http-worker".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                let _limiter_guards = limiter_guards;
                routes::handle_request(
                    ctx,
                    request,
                    dispatch_peer_ip,
                    dispatch_peer_ip_str,
                    shard_forwarded_ip,
                );
            });
    }

    tracing::warn!("Shutting down gracefully...");

    // --- Drain phase ---
    // Stop accepting new work, let in-flight finish, close subsystems cleanly.
    let drain_timeout = drain_timeout();
    // Counted from when the listener closed, so serving the requests already
    // accepted and this wait share one PYLON_DRAIN_SECS.
    let start = closing_since.unwrap_or_else(Instant::now);

    // Stop any running shards so their tick loops exit.
    if let Some(host) = &server_ctx.wasm_shards {
        host.stop_all();
    }
    if let Some(reg) = &server_ctx.shard_registry {
        for id in reg.ids() {
            if let Some(shard) = reg.get(&id) {
                shard.stop();
            }
        }
    }

    // Let the scheduler finish its current cycle.
    let _ = &server_ctx.scheduler; // drop Arc at end of scope

    // Wait for in-flight HTTP workers AND background jobs to drain. The
    // HTTP workers are the new piece: pre-refactor the dispatch loop
    // was single-threaded so shutdown blocked recv() implicitly; now
    // each request runs on its own worker thread and we need to wait
    // for the active set to clear before we close the server_ctx.runtime. Stream
    // workers are intentionally not waited on — they're long-lived by
    // design and would always hit the drain_timeout. If they outlive
    // the cap, they get killed alongside the process; that's
    // acceptable for a graceful-shutdown signal vs. SIGKILL.
    // Jobs in the shared Postgres queue outlive this process (another
    // machine, or this one after the restart, runs them), and a job
    // scheduled for later is pending for good: only the in-memory queue's
    // jobs are waited for.
    let pending_here = || {
        if server_ctx.job_queue.is_distributed() {
            0
        } else {
            server_ctx.job_queue.stats().pending
        }
    };
    while start.elapsed() < drain_timeout {
        let pending_jobs = pending_here();
        let in_flight_http = dispatch_limiter.in_flight();
        if pending_jobs == 0 && in_flight_http == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    let elapsed = start.elapsed();
    let final_in_flight = dispatch_limiter.in_flight();
    let final_pending = pending_here();
    let final_streams = server_ctx.stream_limiter.in_flight();
    tracing::warn!(
        "Drain complete in {:.1}s (timeout {}s, in-flight http={}, pending jobs={}, streams={})",
        elapsed.as_secs_f32(),
        drain_timeout.as_secs(),
        final_in_flight,
        final_pending,
        final_streams,
    );

    // The requests that finished during the drain are in the request log;
    // write them, so the next process has them.
    crate::log_ring::flush();

    // Stop the sync relay threads. Function runners can hold the change
    // log after this server stops, and its relay state must not outlive it.
    server_ctx.change_log.close_sinks();
    live_dispatcher.stop();

    // Force-checkpoint the WAL so the next boot doesn't have to recover
    // any uncommitted journal pages. The wedge we hit on dev.db.jobs.db
    // came from skipping this step on abrupt termination — for graceful
    // shutdown we leave the DB in a clean state. Logged-not-fatal: if
    // checkpoint fails (e.g., another conn still holds a lock) we want
    // to exit anyway. busy_timeout=5000 means the operator-visible cap
    // is bounded.
    match server_ctx.runtime.checkpoint_wal() {
        Ok(()) => tracing::info!("WAL checkpoint (TRUNCATE) complete"),
        Err(e) => tracing::warn!(
            "WAL checkpoint failed (next boot will recover): {} {}",
            e.code,
            e.message
        ),
    }
    Ok(())
}

// The route() function has been extracted to the `pylon-router` crate.
// See `pylon_router::route()` for the platform-agnostic routing logic.
// The server now delegates to it via a `RouterContext`.
