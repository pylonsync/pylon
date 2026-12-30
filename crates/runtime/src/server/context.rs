//! Shared booted server state ([`ServerContext`]) and per-request metadata
//! passed across route handlers under `server::routes`.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Instant;

use crate::http_transport::Method;
use pylon_auth::SessionStore;
use pylon_plugin::builtin::cache::CachePlugin;
use pylon_plugin::PluginRegistry;
use pylon_policy::PolicyEngine;
use pylon_sync::ChangeLog;

use crate::datastore::LocalFileOps;
use crate::jobs::JobQueue;
use crate::metrics::Metrics;
use crate::pubsub::PubSubBroker;
use crate::rate_limit::RateLimiter;
use crate::rooms::RoomManager;
use crate::scheduler::Scheduler;
use crate::sse::SseHub;
use crate::workflows::WorkflowEngine;
use crate::ws::WsHub;
use crate::Runtime;

use super::limits::StreamLimiter;

/// Shared immutable handles to every booted runtime subsystem.
///
/// Built once at the end of `start_server` boot and wrapped in a single `Arc`
/// so the HTTP accept loop performs one atomic refcount increment per request
/// instead of cloning dozens of individual subsystem handles.
pub(super) struct ServerContext {
    pub(super) runtime: Arc<Runtime>,
    pub(super) file_ops: Arc<LocalFileOps>,
    pub(super) session_store: Arc<SessionStore>,
    pub(super) policy_engine: Arc<PolicyEngine>,
    pub(super) change_log: Arc<ChangeLog>,
    /// Delivers change events to WebSocket and SSE subscribers, reactive
    /// queries and other machines. Routes and the runtime's captured
    /// writes use it; the runtime holds only a weak reference.
    pub(super) change_notifier: Arc<dyn pylon_router::ChangeNotifier>,
    pub(super) ws_hub: Arc<WsHub>,
    pub(super) sse_hub: Arc<SseHub>,
    pub(super) reactive_registry: Arc<crate::reactive::ReactiveRegistry>,
    pub(super) shared_manifest: Arc<pylon_kernel::AppManifest>,
    pub(super) magic_codes: Arc<pylon_auth::MagicCodeStore>,
    pub(super) plugin_reg: Arc<PluginRegistry>,
    pub(super) room_mgr: Arc<RoomManager>,
    pub(super) rooms_bridge: Arc<dyn crate::ws::RoomBridge>,
    pub(super) metrics: Arc<Metrics>,
    pub(super) oauth_state: Arc<pylon_auth::OAuthStateStore>,
    pub(super) session_handoff: Arc<pylon_auth::session_handoff::SessionHandoffStore>,
    pub(super) account_store: Arc<pylon_auth::AccountStore>,
    pub(super) api_keys: Arc<pylon_auth::api_key::ApiKeyStore>,
    pub(super) orgs: Arc<pylon_auth::org::OrgStore>,
    pub(super) org_resync: pylon_router::OrgResync,
    pub(super) siwe: Arc<pylon_auth::siwe::NonceStore>,
    pub(super) phone_codes: Arc<pylon_auth::phone::PhoneCodeStore>,
    pub(super) passkeys: Arc<pylon_auth::webauthn::PasskeyStore>,
    pub(super) verification: Arc<pylon_auth::verification::VerificationStore>,
    pub(super) audit: Arc<pylon_auth::audit::AuditStore>,
    pub(super) retention: Option<
        Arc<(
            crate::entity_writer::EntityWriter,
            Vec<crate::retention::RetentionRule>,
        )>,
    >,
    pub(super) trusted_devices: Arc<dyn pylon_auth::trusted_device::TrustedDeviceStore>,
    pub(super) org_sso: Arc<dyn pylon_auth::org_sso::OrgSsoStore>,
    pub(super) saml: Arc<dyn pylon_auth::saml::SamlStore>,
    pub(super) trusted_origins: Arc<Vec<String>>,
    pub(super) cache: Arc<CachePlugin>,
    pub(super) pubsub_broker: Arc<PubSubBroker>,
    pub(super) job_queue: Arc<JobQueue>,
    pub(super) scheduler: Arc<Scheduler>,
    pub(super) workflow_engine: Arc<WorkflowEngine>,
    pub(super) fn_ops_maybe: Option<Arc<crate::datastore::FnOpsImpl>>,
    pub(super) fn_ops_dyn: Option<Arc<dyn pylon_router::FnOps>>,
    pub(super) shard_registry: Option<Arc<dyn pylon_realtime::DynShardRegistry>>,
    pub(super) wasm_shards: Option<Arc<crate::shard_wasm::WasmShardHost>>,
    pub(super) cors_allowlist: Arc<Vec<String>>,
    pub(super) cookie_config: Arc<pylon_auth::CookieConfig>,
    pub(super) ws_auth: Arc<crate::request_auth::AuthResolver>,
    pub(super) snapshot_fetcher: crate::ws::SnapshotFetcher,
    pub(super) admin_token: Option<String>,
    pub(super) rate_limiter: Arc<RateLimiter>,
    pub(super) csrf: Arc<pylon_plugin::builtin::csrf::CsrfPlugin>,
    pub(super) ai_rate_limiter: Arc<RateLimiter>,
    pub(super) llm_client_route: Option<crate::llm::LlmClient>,
    pub(super) stream_limiter: Arc<StreamLimiter>,
    /// The streaming calls that run, with or without a reader, under the same
    /// caps as the readers.
    pub(super) call_limiter: Arc<StreamLimiter>,
    pub(super) stream_readers: Arc<super::limits::StreamReaders>,
    pub(super) running_calls: Arc<super::fn_calls::RunningCalls>,
    pub(super) stream_hub: Arc<crate::stream_hub::StreamHub>,
    pub(super) frontend_config: Arc<crate::frontend::FrontendConfig>,
    pub(super) base_allow_credentials: bool,
    pub(super) is_dev: bool,
    pub(super) start_time: Instant,
    pub(super) deep_health: super::deep_health::DeepHealth,
    pub(super) port: u16,
}

/// Pre-auth per-request metadata computed once on worker entry.
pub(super) struct RequestMeta {
    pub(super) method: Method,
    pub(super) url: String,
    pub(super) req_origin_header: Option<String>,
    pub(super) cors_origin: String,
    pub(super) allow_credentials: bool,
    pub(super) dev_shortcuts: bool,
    pub(super) dev_admin_open: bool,
    pub(super) dispatch_peer_ip: IpAddr,
    pub(super) dispatch_peer_ip_str: String,
    pub(super) shard_forwarded_ip: Option<String>,
}

/// Post-middleware per-request identity and client IP resolved before API/file/Studio handlers.
pub(super) struct AuthedRequest {
    /// Whether the request may act as a Studio operator.
    pub(super) surface: crate::request_auth::Surface,
    pub(super) peer_ip: String,
    pub(super) auth_token: Option<String>,
    pub(super) bearer_rejected: bool,
    pub(super) auth_ctx: pylon_auth::AuthContext,
}
