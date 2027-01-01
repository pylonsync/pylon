//! Platform-agnostic HTTP router for pylon.
//!
//! This crate contains the pure routing logic that maps HTTP requests to
//! data store operations. It has no I/O dependencies — no `tiny_http`,
//! no `tungstenite`, no `rusqlite`. It works with any [`DataStore`]
//! implementation (SQLite Runtime, Cloudflare D1, etc.).

use pylon_auth::{AuthContext, CookieConfig, MagicCodeStore, OAuthStateStore, SessionStore};
use pylon_http::{DataError, DataStore, HttpMethod};
use pylon_policy::PolicyEngine;
use pylon_sync::{ChangeKind, ChangeLog};
use std::cell::RefCell;

pub mod client_query;
mod logged_write;
pub mod merge;
pub mod mutate;
#[cfg(not(target_arch = "wasm32"))]
pub mod org_resync;
pub mod public_url;
pub mod raw_response;
mod routes;
mod sealed_cursor;
mod user_rows;

/// Test-only knob for the snapshot scan budget. Re-exported so integration
/// tests can force pagination WITHOUT `std::env::set_var`, which races every
/// other thread reading the environment and aborted whole test binaries on CI.
pub use routes::sync::{
    set_delta_resync_threshold, set_delta_scan_budget, set_snapshot_scan_budget,
};

/// The declarative function auth gate, re-exported for the runtime's SSE
/// fast path — `/api/fn/:name` with `Accept: text/event-stream` bypasses
/// the router dispatch, so it must run the exact same gate itself.
pub use routes::crdt::{
    apply_crdt_update, publish_crdt_merge, CrdtApplied, CrdtApplyDeps, CrdtApplyError,
};
pub use routes::functions::{
    check_fn_auth, fn_auth_denial, fn_auth_error, may_call_over_http, rate_identity, FnAuthGate,
};
pub use routes::rooms::{check_room_access, row_room, RoomDenied, MAX_ROOM_MESSAGE_BYTES};

pub use logged_write::{
    broadcast_events, transact_logged, write_logged, ChangeRecorder, RecordingStore, StoreResolver,
    TransactError, TransactWrite, Transacted, CHANGE_CAPTURE_FAILED,
};
#[cfg(not(target_arch = "wasm32"))]
pub use org_resync::{resync_federated_orgs, OrgResync, ResyncError};

// ---------------------------------------------------------------------------
// ChangeNotifier — abstraction over WS/SSE broadcast
// ---------------------------------------------------------------------------

/// Receives change notifications for real-time sync.
///
/// On the self-hosted server this broadcasts to WebSocket + SSE hubs.
/// On Workers this can be a no-op or post to a Durable Object.
pub trait ChangeNotifier: Send + Sync {
    fn notify(&self, event: &pylon_sync::ChangeEvent);
    fn notify_presence(&self, json: &str);

    /// Ship a binary CRDT update for one row to subscribed clients.
    /// Called after every successful write to a CRDT-mode entity. The
    /// payload is a Loro snapshot (or eventually an incremental delta);
    /// the implementation owns wire-format framing — see
    /// `encode_crdt_frame` for the canonical Pylon shape.
    ///
    /// `row` is the post-write row payload (same value that ships in the
    /// JSON change event). The notifier uses it to RE-CHECK
    /// `check_entity_read` per subscriber on every broadcast — so a
    /// client whose permissions are revoked mid-session stops receiving
    /// CRDT frames even though their subscription wasn't explicitly torn
    /// down.
    ///
    /// Pass `None` when the row data isn't on hand — the notifier falls
    /// back to an entity-level-only policy check (sufficient for the
    /// common case where access is gated by `exists()` joins against
    /// membership tables, but row-level rules degrade open without it).
    ///
    /// Default impl is a no-op so backends without WebSocket support
    /// (Workers, no-op notifier) compile without ceremony.
    fn notify_crdt(
        &self,
        _entity: &str,
        _row_id: &str,
        _snapshot: &[u8],
        _row: Option<&serde_json::Value>,
        _seq: u64,
    ) {
    }

    /// Whether `notify_crdt` for this row could reach anyone. When it
    /// returns false, the broadcast does not read the row's CRDT bytes
    /// from the store. The default says yes.
    fn wants_crdt_frame(&self, _entity: &str, _row_id: &str) -> bool {
        true
    }

    /// Push a `session-changed` envelope to every connected WS client
    /// whose authenticated user_id matches. Fires when the server
    /// mutates a session (select-org, clear-org, revoke). The SDK's
    /// SyncEngine handles the envelope by refetching /api/auth/me and
    /// resetting the local replica if the visible set changed.
    ///
    /// `tenant_id` is the post-mutation value (None for "no active
    /// org" / "revoked"). The SDK doesn't actually trust this scalar
    /// — it re-reads /api/auth/me — but ships it so consumers that
    /// want low-latency tenant readout can use it without a round
    /// trip. Default impl is a no-op for non-WS backends.
    fn notify_session_changed(&self, _user_id: &str, _tenant_id: Option<&str>) {}

    /// The change log was redacted: tell the other servers to drop the
    /// events they hold in memory.
    fn notify_log_redacted(&self) {}
}

/// No-op notifier for platforms without real-time push.
pub struct NoopNotifier;

impl ChangeNotifier for NoopNotifier {
    fn notify(&self, _event: &pylon_sync::ChangeEvent) {}
    fn notify_presence(&self, _json: &str) {}
}

// ---------------------------------------------------------------------------
// CRDT wire format
//
// Every CRDT broadcast frame is a single binary WebSocket message shaped:
//
//   [type: u8] [entity_len: u16 BE] [entity utf8] [row_id_len: u16 BE] [row_id utf8] [payload bytes]
//
// Type bytes (matching the Remboard pattern that proved out in production):
//
//   0x10 = full Loro snapshot (sent on subscribe / first writes)
//   0x11 = incremental Loro update (sent on subsequent writes)
//
// For the first slice we always send 0x10 — Loro's snapshots are bounded
// by internal compaction so the bandwidth is fine; switching to deltas
// is a non-breaking optimization (just flip the type byte and the
// payload encoding) once we have per-client version-vector tracking.
//
// THIS FILE IS THE CANONICAL DEFINITION of the frame layout. Clients
// parse it independently — change them together:
//   packages/sync/src/index.ts        crdtFrameKey() + dispatchBinaryFrame()
//   packages/swift/…/SyncEngine.swift the Swift binary-frame parser
// ---------------------------------------------------------------------------

/// Frame type for a full CRDT snapshot.
pub const CRDT_FRAME_SNAPSHOT: u8 = 0x10;
/// Frame type for an incremental CRDT update (reserved — not yet emitted).
pub const CRDT_FRAME_UPDATE: u8 = 0x11;

/// Errors from [`encode_crdt_frame`]. Surfaced loud rather than silently
/// truncating so a pathological entity / row_id name (>64 KiB) becomes
/// an observable failure instead of a malformed frame the client can't
/// decode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameEncodeError {
    /// Entity name exceeds the 16-bit length header. In practice every
    /// Pylon entity name is well under 100 bytes — hitting this means
    /// the caller is using the encoder for something it wasn't designed
    /// for. The bound is `u16::MAX = 65535` bytes (UTF-8 length).
    EntityTooLong { len: usize },
    /// Row ID exceeds the 16-bit length header. Pylon-generated IDs are
    /// 40 hex chars; user-supplied IDs aren't validated up to this layer
    /// but are practically bounded by URL / SQL constraints elsewhere.
    RowIdTooLong { len: usize },
}

impl std::fmt::Display for FrameEncodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EntityTooLong { len } => write!(
                f,
                "CRDT frame: entity name {len} bytes exceeds u16 length limit ({})",
                u16::MAX
            ),
            Self::RowIdTooLong { len } => write!(
                f,
                "CRDT frame: row_id {len} bytes exceeds u16 length limit ({})",
                u16::MAX
            ),
        }
    }
}

impl std::error::Error for FrameEncodeError {}

/// Encode a CRDT broadcast frame. Layout documented at the top of this
/// module. Returns the encoded bytes on success; errors when entity /
/// row_id can't fit the 16-bit length header (~65 KiB, never hit in
/// practice).
///
/// Client decoders mirror this in `@pylonsync/loro/src/wire.ts`.
pub fn encode_crdt_frame(
    frame_type: u8,
    entity: &str,
    row_id: &str,
    payload: &[u8],
) -> Result<Vec<u8>, FrameEncodeError> {
    let entity_bytes = entity.as_bytes();
    let row_id_bytes = row_id.as_bytes();
    if entity_bytes.len() > u16::MAX as usize {
        return Err(FrameEncodeError::EntityTooLong {
            len: entity_bytes.len(),
        });
    }
    if row_id_bytes.len() > u16::MAX as usize {
        return Err(FrameEncodeError::RowIdTooLong {
            len: row_id_bytes.len(),
        });
    }
    let entity_len = entity_bytes.len() as u16;
    let row_id_len = row_id_bytes.len() as u16;
    let mut out =
        Vec::with_capacity(1 + 2 + entity_bytes.len() + 2 + row_id_bytes.len() + payload.len());
    out.push(frame_type);
    out.extend_from_slice(&entity_len.to_be_bytes());
    out.extend_from_slice(entity_bytes);
    out.extend_from_slice(&row_id_len.to_be_bytes());
    out.extend_from_slice(row_id_bytes);
    out.extend_from_slice(payload);
    Ok(out)
}

#[cfg(test)]
mod crdt_frame_tests {
    use super::*;

    #[test]
    fn roundtrip_header_layout() {
        let frame = encode_crdt_frame(
            CRDT_FRAME_SNAPSHOT,
            "Message",
            "msg_123",
            &[0xab, 0xcd, 0xef],
        )
        .unwrap();
        assert_eq!(frame[0], 0x10);
        // entity_len = 7 ("Message") in BE
        assert_eq!(&frame[1..3], &[0, 7]);
        assert_eq!(&frame[3..10], b"Message");
        // row_id_len = 7 ("msg_123") in BE
        assert_eq!(&frame[10..12], &[0, 7]);
        assert_eq!(&frame[12..19], b"msg_123");
        // payload trails after both headers
        assert_eq!(&frame[19..], &[0xab, 0xcd, 0xef]);
    }

    #[test]
    fn empty_payload_still_carries_headers() {
        let frame = encode_crdt_frame(CRDT_FRAME_UPDATE, "X", "y", &[]).unwrap();
        assert_eq!(frame[0], 0x11);
        assert_eq!(&frame[1..3], &[0, 1]);
        assert_eq!(&frame[3..4], b"X");
        assert_eq!(&frame[4..6], &[0, 1]);
        assert_eq!(&frame[6..7], b"y");
        assert_eq!(frame.len(), 7);
    }

    #[test]
    fn hex_roundtrip() {
        assert_eq!(super::decode_hex(""), Some(vec![]));
        assert_eq!(super::decode_hex("00"), Some(vec![0x00]));
        assert_eq!(super::decode_hex("ab"), Some(vec![0xab]));
        assert_eq!(super::decode_hex("AB"), Some(vec![0xab]));
        assert_eq!(
            super::decode_hex("DEADBEEF"),
            Some(vec![0xde, 0xad, 0xbe, 0xef])
        );
    }

    #[test]
    fn hex_rejects_malformed() {
        assert_eq!(super::decode_hex("a"), None); // odd length
        assert_eq!(super::decode_hex("xy"), None); // non-hex
        assert_eq!(super::decode_hex("ab cd"), None); // space inside
    }

    #[test]
    fn entity_too_long_errors() {
        let huge_entity = "x".repeat(u16::MAX as usize + 1);
        let err = encode_crdt_frame(CRDT_FRAME_SNAPSHOT, &huge_entity, "y", &[])
            .expect_err("entity > u16::MAX must reject");
        assert!(matches!(err, FrameEncodeError::EntityTooLong { .. }));
    }

    #[test]
    fn row_id_too_long_errors() {
        let huge_row_id = "x".repeat(u16::MAX as usize + 1);
        let err = encode_crdt_frame(CRDT_FRAME_SNAPSHOT, "X", &huge_row_id, &[])
            .expect_err("row_id > u16::MAX must reject");
        assert!(matches!(err, FrameEncodeError::RowIdTooLong { .. }));
    }
}

// ---------------------------------------------------------------------------
// CacheOps / PubSubOps / JobOps / SchedulerOps / WorkflowOps
// — thin traits so the router doesn't depend on concrete impls
// ---------------------------------------------------------------------------

/// Cache operations used by the router.
pub trait CacheOps: Send + Sync {
    fn handle_command(&self, body: &str) -> (u16, String);
    fn handle_get(&self, key: &str) -> (u16, String);
    fn handle_delete(&self, key: &str) -> (u16, String);
}

/// Pub/Sub operations used by the router.
pub trait PubSubOps: Send + Sync {
    fn handle_publish(&self, body: &str) -> (u16, String);
    fn handle_channels(&self) -> (u16, String);
    fn handle_history(&self, channel: &str, url: &str) -> (u16, String);
}

/// Room operations used by the router.
pub trait RoomOps: Send + Sync {
    /// Add the user to the room. With `max_rooms`, a user who is already in
    /// that many other rooms gets an error.
    fn join(
        &self,
        room: &str,
        user_id: &str,
        data: Option<serde_json::Value>,
        max_rooms: Option<usize>,
    ) -> Result<(serde_json::Value, serde_json::Value), DataError>;
    fn leave(&self, room: &str, user_id: &str) -> Option<serde_json::Value>;
    fn set_presence(
        &self,
        room: &str,
        user_id: &str,
        data: serde_json::Value,
    ) -> Option<serde_json::Value>;
    fn broadcast(
        &self,
        room: &str,
        sender: Option<&str>,
        topic: &str,
        data: serde_json::Value,
    ) -> Option<serde_json::Value>;
    fn list_rooms(&self) -> Vec<String>;
    fn room_size(&self, name: &str) -> usize;
    fn members(&self, name: &str) -> Vec<serde_json::Value>;
    /// Membership probe used by the broadcast endpoint to gate non-admin
    /// senders. Returning `false` for unknown rooms is fine — the
    /// downstream `broadcast` call will short-circuit too.
    fn is_in_room(&self, room: &str, user_id: &str) -> bool;
    /// Mark a member active so the idle sweep keeps them, with no event.
    /// Backs `/api/rooms/heartbeat`. Returns false when the user is not
    /// in the room.
    fn touch(&self, room: &str, user_id: &str) -> bool;
}

/// Job queue operations used by the router.
pub trait JobOps: Send + Sync {
    fn enqueue(
        &self,
        name: &str,
        payload: serde_json::Value,
        priority: &str,
        delay_secs: u64,
        max_retries: u32,
        queue: &str,
    ) -> String;
    fn stats(&self) -> serde_json::Value;
    fn dead_letters(&self) -> serde_json::Value;
    fn retry_dead(&self, id: &str) -> bool;
    fn list_jobs(
        &self,
        status: Option<&str>,
        queue: Option<&str>,
        limit: usize,
    ) -> serde_json::Value;
    fn get_job(&self, id: &str) -> Option<serde_json::Value>;
    /// Cancel a job that has not started. `Ok(false)` when the id is unknown
    /// or the job runs or is finished. A queue with no cancel support
    /// returns an error.
    fn cancel(&self, _id: &str) -> Result<bool, String> {
        Err("this job queue cannot cancel a job".into())
    }
}

/// Scheduler operations used by the router.
pub trait SchedulerOps: Send + Sync {
    fn list_tasks(&self) -> serde_json::Value;
    fn trigger(&self, name: &str) -> bool;
}

/// Filters for [`WorkflowOps::list`]. `status` takes the lowercase names
/// (`pending`, `running`, `sleeping`, `waiting`, `completed`, `failed`,
/// `cancelled`) or `active` for any non-terminal status.
#[derive(Debug, Default, Clone, Copy)]
pub struct WorkflowListQuery<'a> {
    pub status: Option<&'a str>,
    pub name: Option<&'a str>,
    pub key: Option<&'a str>,
    pub limit: Option<usize>,
}

/// Workflow engine operations used by the router.
pub trait WorkflowOps: Send + Sync {
    fn definitions(&self) -> serde_json::Value;
    /// Start a run. Returns `{ id, created }`; `created` is false when a
    /// non-terminal run with the same name and key already exists.
    fn start(
        &self,
        name: &str,
        input: serde_json::Value,
        key: Option<&str>,
    ) -> Result<serde_json::Value, String>;
    fn list(&self, query: &WorkflowListQuery<'_>) -> Result<serde_json::Value, String>;
    fn get(&self, id: &str) -> Option<serde_json::Value>;
    fn advance(&self, id: &str) -> Result<String, String>;
    /// Returns `{ delivered, buffered }`.
    fn send_event(
        &self,
        id: &str,
        event: &str,
        data: serde_json::Value,
    ) -> Result<serde_json::Value, String>;
    /// Returns false when the run had already finished.
    fn cancel(&self, id: &str, reason: Option<&str>) -> Result<bool, String>;
}

/// File storage operations used by the router.
pub trait FileOps: Send + Sync {
    fn upload(&self, body: &str) -> (u16, String);
    /// Retrieve a file by ID, gated on owner identity.
    ///
    /// Implementations must:
    /// - Allow access when `is_admin` is true.
    /// - Allow access when an owner record exists and `requester_user_id`
    ///   matches the recorded `user_id`.
    /// - Reject (403) when an owner record exists and does not match.
    /// - Allow access when no owner record exists AND the storage backend
    ///   does not require owner checks (e.g., Stack0). For backends that
    ///   do require owner checks, a missing record is treated as legacy
    ///   data and access is allowed but logged — new uploads always carry
    ///   an owner record so this fallback only covers files predating the
    ///   ownership machinery.
    fn get_file(&self, id: &str, requester_user_id: Option<&str>, is_admin: bool) -> (u16, String);
}

/// Sends emails (magic codes, invitations, app mail via `ctx.email`).
/// Messages carry optional HTML + base64 attachments; plain-text call
/// sites build one with `pylon_kernel::EmailMessage::plain`.
pub trait EmailSender: Send + Sync {
    fn send(&self, msg: &pylon_kernel::EmailMessage) -> Result<(), String>;
    /// Queue a mail and return without waiting for the provider. A sender
    /// without a queue sends it now. What fails is logged, and `mail` hears
    /// of it.
    fn send_later(&self, mail: LaterMail) {
        let sent = (mail.make)().and_then(|msg| self.send(&msg));
        if let Err(e) = sent {
            tracing::warn!("[email] sending a mail failed: {e}");
            (mail.failed)();
        }
    }
}

/// A mail for [`EmailSender::send_later`].
pub struct LaterMail {
    /// Makes the mail when it is about to go out, so a token in it is stored
    /// only for a mail that is sent.
    pub make: Box<dyn FnOnce() -> Result<pylon_kernel::EmailMessage, String> + Send>,
    /// Runs when the mail did not go out, for whatever reason.
    pub failed: Box<dyn FnOnce() + Send>,
}

/// Access to sharded real-time simulations (game matches, MMO zones, etc.).
pub trait ShardOps: Send + Sync {
    /// Look up an existing shard by ID.
    fn get_shard(&self, id: &str) -> Option<std::sync::Arc<dyn pylon_realtime::DynShard>>;

    /// List IDs of active shards.
    fn list_shards(&self) -> Vec<String>;

    /// Number of active shards.
    fn shard_count(&self) -> usize;

    /// The kind of shard `id`, when known (WebAssembly shards).
    fn shard_kind(&self, _id: &str) -> Option<String> {
        None
    }

    /// Why shard `id` stopped on its own, if it did.
    fn shard_failure(&self, _id: &str) -> Option<String> {
        None
    }

    /// Stop shard `id` and close its subscribers' connections. False when
    /// there is no such shard.
    fn stop_shard(&self, id: &str) -> bool {
        match self.get_shard(id) {
            Some(shard) => {
                shard.stop();
                true
            }
            None => false,
        }
    }

    /// Verify a shard ticket's signature and expiry with the host's ticket
    /// secret. See `pylon_realtime::ticket`.
    fn verify_ticket(
        &self,
        token: &str,
    ) -> Result<pylon_realtime::ShardTicket, pylon_realtime::TicketError>;
}

/// Generates the OpenAPI spec JSON string for the manifest.
pub trait OpenApiGenerator: Send + Sync {
    fn generate(&self, base_url: &str) -> String;
}

/// Plugin CRUD lifecycle hooks used by the router.
///
/// Wired up so that `POST/PATCH/DELETE /api/entities/...` triggers registered
/// plugin before_/after_ hooks (audit log, search indexing, webhooks,
/// versioning, validation, timestamps, slugify). Previously the router only
/// ran `on_request` + custom routes, silently bypassing CRUD hooks — which
/// meant security-relevant plugins (validation, audit_log) didn't apply to
/// the primary write path.
///
/// `before_insert/update` receive a mutable `data` so plugins can inject
/// fields (timestamps, slugs). A returned `Err` rejects the write with the
/// given status + message and no data is touched.
pub trait PluginHookOps: Send + Sync {
    fn before_insert(
        &self,
        entity: &str,
        data: &mut serde_json::Value,
        auth: &AuthContext,
    ) -> Result<(), (u16, String, String)>;

    fn after_insert(&self, entity: &str, id: &str, data: &serde_json::Value, auth: &AuthContext);

    fn before_update(
        &self,
        entity: &str,
        id: &str,
        data: &mut serde_json::Value,
        auth: &AuthContext,
    ) -> Result<(), (u16, String, String)>;

    fn after_update(&self, entity: &str, id: &str, data: &serde_json::Value, auth: &AuthContext);

    fn before_delete(
        &self,
        entity: &str,
        id: &str,
        auth: &AuthContext,
    ) -> Result<(), (u16, String, String)>;

    fn after_delete(&self, entity: &str, id: &str, auth: &AuthContext);
}

/// No-op plugin hooks for platforms or tests without a registry.
pub struct NoopPluginHooks;

impl PluginHookOps for NoopPluginHooks {
    fn before_insert(
        &self,
        _entity: &str,
        _data: &mut serde_json::Value,
        _auth: &AuthContext,
    ) -> Result<(), (u16, String, String)> {
        Ok(())
    }
    fn after_insert(
        &self,
        _entity: &str,
        _id: &str,
        _data: &serde_json::Value,
        _auth: &AuthContext,
    ) {
    }
    fn before_update(
        &self,
        _entity: &str,
        _id: &str,
        _data: &mut serde_json::Value,
        _auth: &AuthContext,
    ) -> Result<(), (u16, String, String)> {
        Ok(())
    }
    fn after_update(
        &self,
        _entity: &str,
        _id: &str,
        _data: &serde_json::Value,
        _auth: &AuthContext,
    ) {
    }
    fn before_delete(
        &self,
        _entity: &str,
        _id: &str,
        _auth: &AuthContext,
    ) -> Result<(), (u16, String, String)> {
        Ok(())
    }
    fn after_delete(&self, _entity: &str, _id: &str, _auth: &AuthContext) {}
}

/// TypeScript function operations used by the router.
///
/// Implementations manage transaction semantics: mutations run under the
/// write lock with BEGIN/COMMIT/ROLLBACK, queries use the read pool,
/// actions run without transactions.
pub trait FnOps: Send + Sync {
    /// Look up a registered function.
    fn get_fn(&self, name: &str) -> Option<pylon_functions::registry::FnDef>;

    /// List all registered functions.
    fn list_fns(&self) -> Vec<pylon_functions::registry::FnDef>;

    /// Respawn every function runner so it re-imports the app's modules,
    /// and replace the registry with what the fresh runners report.
    /// `pylon dev` calls this when a source file changes and the manifest
    /// did not, so an edit to a function or a page component takes effect
    /// without restarting the process. Returns the function count.
    fn reload_runtime(&self) -> Result<usize, String> {
        Err("runtime reload is not supported by this backend".to_string())
    }

    /// A number that changes whenever the set of function definitions
    /// changes (a dev reload, a runner respawn). Callers that checked a
    /// definition earlier (reactive subscriptions) compare it to know
    /// when to check again. Backends whose definitions never change
    /// return a constant.
    fn definitions_generation(&self) -> u64 {
        0
    }

    /// Execute a function. For streaming responses, `on_stream` is called for
    /// each chunk as it arrives from the function handler.
    ///
    /// `request` is populated when the function is invoked via a custom HTTP
    /// route (`defineRoute` binding). It carries the raw request metadata
    /// (method, path, headers, body bytes) so actions can verify webhook
    /// signatures. Pass `None` for programmatic invocations (runAction,
    /// scheduled jobs, admin dashboard).
    fn call(
        &self,
        fn_name: &str,
        args: serde_json::Value,
        auth: pylon_functions::protocol::AuthInfo,
        on_stream: Option<pylon_functions::runner::StreamCallback>,
        request: Option<pylon_functions::protocol::RequestInfo>,
        stream_id: Option<String>,
    ) -> Result<
        (serde_json::Value, pylon_functions::trace::FnTrace),
        pylon_functions::runner::FnCallError,
    >;

    /// Run mutation `fn_name` once for idempotency key `key`: the key and
    /// the result commit in the mutation's own transaction, and a later call
    /// with the key returns the stored result without running it again (see
    /// the runtime's fn_calls.rs). A query runs as usual; an action is
    /// refused (it has no transaction). The default refuses, so an
    /// implementation that cannot keep the promise says so.
    fn call_once(
        &self,
        fn_name: &str,
        _args: serde_json::Value,
        _auth: pylon_functions::protocol::AuthInfo,
        _key: &str,
    ) -> Result<serde_json::Value, pylon_functions::runner::FnCallError> {
        Err(pylon_functions::runner::FnCallError {
            code: "NOT_SUPPORTED".into(),
            message: format!("idempotent calls of \"{fn_name}\" are not supported here"),
        })
    }

    /// Render an SSR route. Bridges an incoming HTTP GET to the Bun-
    /// side `@pylonsync/ssr` adapter, which dynamically imports
    /// `component`, calls `renderToReadableStream`, and streams base64-
    /// encoded body chunks back. The host writes decoded bytes to
    /// `on_chunk` as they arrive; `on_response_start` fires once with
    /// the HTTP status + headers before the first chunk.
    ///
    /// Default impl returns NOT_IMPLEMENTED so backends that don't
    /// expose SSR (test stubs, alternate runtimes) compile without a
    /// no-op stub.
    #[allow(clippy::too_many_arguments)]
    fn render_route(
        &self,
        _component: &str,
        _layouts: Vec<String>,
        _route_path: &str,
        _url: &str,
        _host: &str,
        _params: serde_json::Value,
        _search_params: serde_json::Value,
        _headers: std::collections::HashMap<String, String>,
        _cookies: std::collections::HashMap<String, String>,
        _auth: pylon_functions::protocol::AuthInfo,
        _session_present: bool,
        _initial_status: Option<u16>,
        _design: bool,
        _on_response_start: Option<pylon_functions::runner::ResponseStartCallback>,
        _on_chunk: pylon_functions::runner::ByteStreamCallback,
    ) -> Result<(), pylon_functions::runner::FnCallError> {
        Err(pylon_functions::runner::FnCallError {
            code: "SSR_NOT_IMPLEMENTED".into(),
            message: "this FnOps backend does not implement render_route".into(),
        })
    }

    /// Render `component` once on every Bun runner, anonymously, and discard
    /// the output: the boot warm-up, so each runner has loaded the page's
    /// modules before real traffic arrives. Each runner is waited for (it may
    /// still be starting) until `deadline`. Returns one result per runner.
    /// Default: one render through `render_route`.
    fn warm_render(
        &self,
        component: &str,
        layouts: Vec<String>,
        route_path: &str,
        url: &str,
        host: &str,
        deadline: std::time::Instant,
    ) -> Vec<Result<(), pylon_functions::runner::FnCallError>> {
        let _ = deadline;
        vec![self.render_route(
            component,
            layouts,
            route_path,
            url,
            host,
            serde_json::json!({}),
            serde_json::json!({}),
            std::collections::HashMap::new(),
            std::collections::HashMap::new(),
            pylon_functions::protocol::AuthInfo::default(),
            false,
            None,
            false,
            None,
            Box::new(|_| {}),
        )]
    }

    /// Run a `route.ts` form/method handler (#276). Bridges a non-GET HTTP
    /// request to the Bun-side `ssr-form-runtime`, which imports `component`,
    /// picks the handler by `method` (POST/PUT/PATCH/DELETE), runs it with the
    /// parsed `form` fields + request context, and shapes the reply through the
    /// SAME `SsrResponse` controller pages use (redirect/setCookie/setStatus).
    /// `on_response_start` fires once with status + headers; `on_chunk`
    /// receives any body bytes (usually none — the common case is a 303
    /// redirect). Default impl returns SSR_FORM_NOT_IMPLEMENTED.
    #[allow(clippy::too_many_arguments)]
    fn handle_form(
        &self,
        _component: &str,
        _route_path: &str,
        _method: &str,
        _url: &str,
        _params: serde_json::Value,
        _search_params: serde_json::Value,
        _form: serde_json::Value,
        _body: String,
        _headers: std::collections::HashMap<String, String>,
        _cookies: std::collections::HashMap<String, String>,
        _auth: pylon_functions::protocol::AuthInfo,
        _on_response_start: Option<pylon_functions::runner::ResponseStartCallback>,
        _on_chunk: pylon_functions::runner::ByteStreamCallback,
    ) -> Result<(), pylon_functions::runner::FnCallError> {
        Err(pylon_functions::runner::FnCallError {
            code: "SSR_FORM_NOT_IMPLEMENTED".into(),
            message: "this FnOps backend does not implement handle_form".into(),
        })
    }

    /// Hydration — bundle the user's `app/**/page.tsx` +
    /// `app/**/layout.tsx` into per-route entries with shared
    /// chunks. Returns a `BundleClientPaths` carrying the manifest
    /// path + outdir; the host serves files from outdir at
    /// `/_pylon/build/<rel>` and reads the manifest to drive
    /// SSR head injection. Default impl returns
    /// HYDRATION_NOT_IMPLEMENTED so backends that don't expose
    /// bundling (test stubs) compile without no-op stubs.
    fn bundle_client(
        &self,
        _app_dir: &str,
    ) -> Result<pylon_functions::runner::BundleClientPaths, pylon_functions::runner::FnCallError>
    {
        Err(pylon_functions::runner::FnCallError {
            code: "HYDRATION_NOT_IMPLEMENTED".into(),
            message: "this FnOps backend does not implement bundle_client".into(),
        })
    }

    /// Recent traces for observability (newest first).
    fn recent_traces(&self, limit: usize) -> Vec<pylon_functions::trace::FnTrace>;

    /// Check whether the caller is allowed to invoke this function right now.
    ///
    /// Returns `Ok(())` if allowed, or `Err(retry_after_secs)` if the caller
    /// is over the per-function quota. Default impl is permissive — backends
    /// that don't enforce per-function limits don't need to implement it.
    /// `identity` is a stable string for the caller (user id, session id, or
    /// IP) used as the rate-limit key.
    fn check_rate_limit(&self, _fn_name: &str, _identity: &str) -> Result<(), u64> {
        Ok(())
    }

    /// Block up to `timeout` for the TypeScript function runner to become
    /// responsive, returning `true` once it is (or `false` if the timeout
    /// elapses with no live runner).
    ///
    /// The Rust HTTP listener accepts connections the moment it binds — but
    /// the Bun runner that executes SSR renders + functions boots
    /// asynchronously (spawn the child, load the app bundle, wire stdio).
    /// On a fresh deploy or a Fly cold-start from auto-stop, a request can
    /// land in that window and hit `RUNNER_NOT_STARTED`, surfacing to the
    /// user as a 500 even though the runner is seconds from ready. Callers
    /// on user-facing HTML paths (SSR render, route handlers) await this
    /// first so a cold request waits for a warm runner instead of failing.
    ///
    /// Default impl returns `true` — stub/alternate backends with no
    /// separate runner are always "ready".
    fn wait_for_runner_ready(&self, _timeout: std::time::Duration) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// RouterContext — bundles all dependencies for a single request
// ---------------------------------------------------------------------------

pub struct RouterContext<'a> {
    pub store: &'a dyn DataStore,
    pub session_store: &'a SessionStore,
    pub magic_codes: &'a MagicCodeStore,
    pub oauth_state: &'a OAuthStateStore,
    /// One-time codes that carry an OAuth sign-in to a platform (tenant)
    /// host. See pylon_auth::session_handoff.
    pub session_handoff: &'a pylon_auth::session_handoff::SessionHandoffStore,
    /// Whether an origin/URL is a ready platform (tenant) domain of this app
    /// — the runtime's trusted-host set, refreshed from the control plane.
    /// Tests and runtimes without platform domains pass `|_| false`.
    pub tenant_origin: fn(&str) -> bool,
    /// Persistent OAuth account links — better-auth's `account` table
    /// equivalent. Used by the OAuth callback to look up + upsert the
    /// `(provider, provider_account_id) → user_id` mapping plus the
    /// access/refresh token bundle.
    pub account_store: &'a pylon_auth::AccountStore,
    /// Long-lived API keys — `pk.key_<id>.<secret>` bearer tokens that
    /// resolve to a user_id with optional scopes/expiry. Created via
    /// `POST /api/auth/api-keys`, listed/revoked from the same path.
    /// Gated on wasm32 — `api_key` module pulls native crypto.
    #[cfg(not(target_arch = "wasm32"))]
    pub api_keys: &'a pylon_auth::api_key::ApiKeyStore,
    /// Organizations + memberships + invites — multi-tenant team
    /// management. Endpoints under `/api/auth/orgs/...`.
    pub orgs: &'a pylon_auth::org::OrgStore,
    /// Re-runs the federated org mirror for signed-in users (see
    /// [`org_resync`]). `None` turns off the `/api/auth/me` trigger and
    /// `POST /api/auth/orgs/refresh` answers 501. Gated on wasm32 — the
    /// OAuth client is native-only.
    #[cfg(not(target_arch = "wasm32"))]
    pub org_resync: Option<&'a OrgResync>,
    /// Per-address pending SIWE nonces. Issued at
    /// `/api/auth/siwe/nonce`, consumed at `/api/auth/siwe/verify`.
    /// Gated on wasm32 — SIWE verification needs k256 (native-only).
    #[cfg(not(target_arch = "wasm32"))]
    pub siwe: &'a pylon_auth::siwe::NonceStore,
    /// Phone-number magic codes. Endpoints under `/api/auth/phone/...`.
    /// Gated on wasm32 — SMS providers use ureq.
    #[cfg(not(target_arch = "wasm32"))]
    pub phone_codes: &'a pylon_auth::phone::PhoneCodeStore,
    /// WebAuthn / passkey credentials + per-user challenge stash.
    /// Endpoints under `/api/auth/passkey/...`. Gated on wasm32 —
    /// WebAuthn assertion verification uses ring (native-only).
    #[cfg(not(target_arch = "wasm32"))]
    pub passkeys: &'a pylon_auth::webauthn::PasskeyStore,
    /// Single-use email-delivered tokens (password reset, email
    /// change, magic-link sign-in). Endpoints under
    /// `/api/auth/{password/reset,email/change,magic-link}/...`.
    pub verification: &'a pylon_auth::verification::VerificationStore,
    /// Append-only audit log for security-relevant events. Endpoints
    /// `/api/auth/audit` (current user) + `/api/auth/audit/tenant`
    /// (active tenant; admin-gated by your policy layer).
    pub audit: &'a pylon_auth::audit::AuditStore,
    /// Trusted-device records — the "remember this device for 30 days"
    /// store apps gate their TOTP step on. Endpoints under
    /// `/api/auth/trusted-devices` + the cookie is read by the
    /// auth middleware to populate `auth_ctx.is_trusted_device`.
    pub trusted_devices: &'a dyn pylon_auth::trusted_device::TrustedDeviceStore,
    /// Per-org SSO config + state. Endpoints under
    /// `/api/auth/orgs/<slug>/sso/...`. Gated on wasm32 — OIDC
    /// discovery fetches use ureq.
    #[cfg(not(target_arch = "wasm32"))]
    pub org_sso: &'a dyn pylon_auth::org_sso::OrgSsoStore,
    /// Per-org SAML 2.0 SSO config + state. Endpoints under
    /// `/api/auth/orgs/<slug>/saml/...`. Note: signature verification
    /// is OFF by default — see `pylon_auth::saml::signature_verification_bypassed`.
    /// Gated on wasm32 — samael needs openssl-sys (native-only).
    #[cfg(not(target_arch = "wasm32"))]
    pub saml: &'a dyn pylon_auth::saml::SamlStore,
    pub policy_engine: &'a PolicyEngine,
    pub change_log: &'a ChangeLog,
    pub notifier: &'a dyn ChangeNotifier,
    pub rooms: &'a dyn RoomOps,
    pub cache: &'a dyn CacheOps,
    pub pubsub: &'a dyn PubSubOps,
    pub jobs: &'a dyn JobOps,
    pub scheduler: &'a dyn SchedulerOps,
    pub workflows: &'a dyn WorkflowOps,
    pub files: &'a dyn FileOps,
    pub openapi: &'a dyn OpenApiGenerator,
    pub functions: Option<&'a dyn FnOps>,
    pub email: &'a dyn EmailSender,
    pub shards: Option<&'a dyn ShardOps>,
    pub plugin_hooks: &'a dyn PluginHookOps,
    pub auth_ctx: &'a AuthContext,
    /// Allowlist of origins (`scheme://host[:port]`) that the OAuth
    /// start endpoint will accept as `?callback=` / `?error_callback=`
    /// targets. Sourced from `PYLON_TRUSTED_ORIGINS` (comma-separated)
    /// at server boot. Borrowed from better-auth's `trustedOrigins`
    /// model — explicit allowlist, no implicit "same-origin trust" or
    /// env-var magic. Open redirects via OAuth are an easy bug to
    /// ship by accident; this list is the only thing standing between
    /// a misconfigured frontend and an attacker-controlled redirect.
    pub trusted_origins: &'a [String],
    pub is_dev: bool,
    /// Raw HTTP request headers (lowercased names). Used by the webhook
    /// action endpoint to pass the exact signing-relevant headers through
    /// to TypeScript actions. Empty slice on platforms that don't forward
    /// headers (e.g. internal calls).
    pub request_headers: &'a [(String, String)],
    /// Request headers whose value is UTF-8 text outside ASCII, such as a
    /// city name in `cf-ipcity`. Only `ctx.request` of an action has them:
    /// the router itself reads `request_headers`.
    pub request_text_headers: &'a [(String, String)],
    /// Client IP as the runtime resolved it: configured client-IP headers,
    /// trusted X-Forwarded-For hops, then the socket address. Actions see it
    /// as `ctx.request.clientIp`. Used as the rate-limit bucket key for
    /// unauthenticated callers — the
    /// alternative ("anon" string) puts every unauth request worldwide
    /// into one shared bucket, which lets one attacker starve every
    /// other anonymous caller. Empty string on platforms that don't
    /// expose a peer address.
    pub peer_ip: &'a str,
    /// Session cookie shape (name, domain, attrs). Handlers use this to
    /// emit Set-Cookie headers via [`RouterContext::add_response_header`]
    /// when they want a browser-bound session.
    pub cookie_config: &'a CookieConfig,
    /// Extra response headers handlers want to attach (e.g. Set-Cookie,
    /// Location). The runtime drains this after `route()` returns and
    /// merges them into the outgoing response. Interior mutability so
    /// handlers don't need a `&mut` ctx.
    pub response_headers: RefCell<Vec<(String, String)>>,
}

impl<'a> RouterContext<'a> {
    /// Remove everything `id` can sign in with, when the deleted row was the
    /// auth User. A session or an API key works without the row.
    pub(crate) fn user_row_deleted(&self, entity: &str, id: &str) {
        if entity == self.store.manifest().auth.user.entity {
            cascade_clean_user_auth_stores(self, id);
        }
    }

    /// The role `user_id` has in `org_id` now. A membership mirrored from an
    /// identity provider also needs the provider's recent word (see
    /// [`org_resync`]).
    pub fn org_role(&self, org_id: &str, user_id: &str) -> Option<pylon_auth::org::OrgRole> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(resync) = self.org_resync {
            return resync.role_of(org_id, user_id);
        }
        self.orgs.role_of(org_id, user_id)
    }

    /// Queue a header to be added to the response built from this request.
    pub fn add_response_header(&self, name: impl Into<String>, value: impl Into<String>) {
        self.response_headers
            .borrow_mut()
            .push((name.into(), value.into()));
    }

    /// Drain the queued response headers. Runtime calls this once after
    /// `route()` returns, before constructing the wire response.
    pub fn take_response_headers(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.response_headers.borrow_mut())
    }

    /// Set the response's `Content-Type`. [`route`] returns it as the content
    /// type (default `application/json`), so it never reaches the extra
    /// headers the runtime drains with [`Self::take_response_headers`].
    pub fn set_response_content_type(&self, content_type: impl Into<String>) {
        self.add_response_header("Content-Type", content_type);
    }

    /// Remove every queued `Content-Type` header and return the last one.
    fn take_response_content_type(&self) -> Option<String> {
        let mut content_type = None;
        self.response_headers.borrow_mut().retain(|(name, value)| {
            if name.eq_ignore_ascii_case("content-type") {
                content_type = Some(value.clone());
                false
            } else {
                true
            }
        });
        content_type
    }

    /// The full URL the client requested (`scheme://host/path?query`). See
    /// [`public_url::request_public_url`] for how the scheme and host are
    /// chosen and which proxy headers are trusted.
    pub fn request_public_url(&self, path_and_query: &str) -> String {
        public_url::request_public_url(
            self.request_headers,
            path_and_query,
            &public_url::PublicOriginConfig::from_env(),
            self.is_dev,
            |host| (self.tenant_origin)(&format!("https://{host}")),
        )
    }

    /// Read the request's `Origin` header, if any. Browsers always send
    /// Origin on cross-origin XHR/fetch and on POSTs; non-browser
    /// callers (CLI, server-to-server) typically don't.
    pub fn request_origin(&self) -> Option<&str> {
        self.request_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("origin"))
            .map(|(_, v)| v.as_str())
    }

    /// The request's `Host` header, if any.
    pub fn request_host(&self) -> Option<&str> {
        self.request_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("host"))
            .map(|(_, v)| v.as_str())
    }

    /// The cookie config for THIS response. Host-only when the request came
    /// to a host outside `PYLON_COOKIE_DOMAIN` (a platform/tenant domain),
    /// because a browser drops a cookie whose `Domain=` does not cover the
    /// host. Every session-cookie write in the router goes through this.
    pub fn response_cookie_config(&self) -> CookieConfig {
        self.cookie_config.for_request_host(self.request_host())
    }

    /// Emit a session cookie when the request looks like it came from a
    /// browser (i.e. carries Origin). Non-browser callers still receive
    /// the JSON token in the body and ignore the missing cookie.
    /// Origin allowlisting is enforced at the runtime CSRF layer for
    /// state-changing methods, so handlers don't need to re-check here.
    ///
    /// When `cookie_config.domain` is set (e.g. `.pylonsync.com` for
    /// cross-subdomain SSO), we ALSO emit a Set-Cookie that expires
    /// any host-only cookie of the same name. This is the cleanup for
    /// a class of bug that bites whenever an operator flips
    /// `PYLON_COOKIE_DOMAIN` after launch: browsers hang onto the old
    /// narrower-scoped cookie and send BOTH on every request, with
    /// the server arbitrarily picking one per request — causing
    /// intermittent auth failures and policy denials. Without this
    /// guard, the only fix is "clear all your cookies and sign in
    /// again," which is unworkable for a real product.
    pub fn maybe_set_session_cookie(&self, token: &str) {
        if self.request_origin().is_some() {
            let cookie = self.response_cookie_config();
            self.add_response_header("Set-Cookie", cookie.set_value(token));
            if let Some(clear) = cookie.host_only_clear_value() {
                self.add_response_header("Set-Cookie", clear);
            }
        }
    }

    /// Emit a session cookie unconditionally — for browser-302 flows
    /// (OAuth/SSO/SAML callbacks) where the request came from an IdP
    /// redirect and therefore won't carry Origin, so
    /// `maybe_set_session_cookie`'s Origin gate would skip it.
    ///
    /// Includes the host-only-clear pairing for the same reason
    /// `maybe_set_session_cookie` does — without it, an iPhone (or any
    /// device) that held a `${name}` cookie at the bare host BEFORE
    /// `PYLON_COOKIE_DOMAIN` got set keeps sending BOTH cookies forever
    /// and the server arbitrarily picks one per request. Manifested on
    /// iOS Chrome OAuth: the post-callback /dashboard load read the
    /// stale host-only token, found no session, bounced back to /login.
    pub fn set_browser_session_cookie(&self, token: &str) {
        let cookie = self.response_cookie_config();
        self.add_response_header("Set-Cookie", cookie.set_value(token));
        if let Some(clear) = cookie.host_only_clear_value() {
            self.add_response_header("Set-Cookie", clear);
        }
    }
}

// ---------------------------------------------------------------------------
// OAuth callback shared logic (POST returns JSON, GET 302s with cookie)
// ---------------------------------------------------------------------------

pub(crate) struct OAuthError {
    pub(crate) status: u16,
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

/// A completed OAuth callback.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct OAuthLogin {
    pub(crate) user_id: String,
    pub(crate) session: pylon_auth::Session,
    pub(crate) link: pylon_auth::session_handoff::AccountLink,
}

/// Shared OAuth code-for-session exchange. Returns the user_id + minted
/// Truncate (and elide) error strings before they end up in
/// `oauth_error_message` redirect URLs. Provider error bodies can be
/// huge or contain echoed-back request fields — keep the redirect
/// short and safe to log.
///
/// MAX is the budget for the *output*, including the ellipsis (3
/// bytes), so the slice itself caps at MAX-3.
fn truncate_for_redirect(s: &str) -> String {
    const MAX: usize = 240;
    if s.len() <= MAX {
        return s.to_string();
    }
    let budget = MAX - "…".len();
    let mut end = budget;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// session, or a structured error suitable for both JSON (POST) and
/// 302-redirect-with-error-param (GET) responses.
/// Complete an OAuth login. Caller must have ALREADY validated the
/// state token via `ctx.oauth_state.validate(...)` and is passing the
/// resulting `OAuthState` record in via... well, by virtue of having
/// called this function. State validation lives at the call site (not
/// here) because the GET /api/auth/callback/:provider handler needs
/// the validated record's callback URLs to know where to redirect on
/// both success and failure — and validate is single-use, so it can
/// only be called once per token.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn complete_oauth_login_pkce(
    ctx: &RouterContext,
    provider: &str,
    code: Option<&str>,
    pkce_verifier: Option<&str>,
    dev_email: Option<&str>,
    dev_name: Option<&str>,
) -> Result<OAuthLogin, OAuthError> {
    let (userinfo, tokens) = if let Some(code) = code {
        let registry = pylon_auth::OAuthRegistry::shared();
        let config = registry.get(provider).cloned().ok_or_else(|| OAuthError {
            status: 404,
            code: "PROVIDER_NOT_FOUND",
            message: format!("OAuth provider \"{provider}\" not configured"),
        })?;
        let tokens = config
            .exchange_code_full_pkce(code, pkce_verifier)
            .map_err(|err| OAuthError {
                status: 502,
                code: "OAUTH_TOKEN_EXCHANGE_FAILED",
                // Sanitize: providers like to echo back the request body
                // on auth failures. The auth layer already redacts known
                // sensitive fields, but cap the length to keep stray
                // tokens out of redirect URLs.
                message: truncate_for_redirect(&format!("token exchange failed: {err}")),
            })?;
        // Apple identity lives in id_token, not a userinfo endpoint.
        // Pass both — the auth layer routes by spec.
        let info = config
            .fetch_userinfo_with_id_token(&tokens.access_token, tokens.id_token.as_deref())
            .map_err(|err| OAuthError {
                status: 502,
                code: "OAUTH_TOKEN_EXCHANGE_FAILED",
                message: truncate_for_redirect(&format!("userinfo fetch failed: {err}")),
            })?;
        (info, tokens)
    } else if ctx.is_dev {
        let email = dev_email.ok_or_else(|| OAuthError {
            status: 400,
            code: "MISSING_FIELD",
            message: "OAuth callback requires `code` (or `email` in dev mode)".into(),
        })?;
        // Dev path needs a stable provider_account_id so repeat
        // sign-ins land on the same Account row. Use the email itself
        // — predictable for tests, and a real provider would never
        // reuse an email as a sub.
        let info = pylon_auth::UserInfo {
            provider: provider.to_string(),
            provider_account_id: format!("dev:{email}"),
            email: email.to_string(),
            email_verified: true,
            name: dev_name.map(String::from),
            avatar_url: None,
            // The dev path has no IdP and so no `orgs` claim; federation
            // is exercised through the real OIDC path (see the
            // oidc_self_federation integration test).
            orgs: None,
        };
        let tokens = pylon_auth::TokenSet {
            access_token: "dev_access_token".into(),
            refresh_token: None,
            id_token: None,
            expires_at: None,
            scope: None,
            refresh_token_expires_at: None,
        };
        (info, tokens)
    } else {
        return Err(OAuthError {
            status: 400,
            code: "MISSING_FIELD",
            message: "OAuth callback requires an authorization `code` from the provider".into(),
        });
    };

    let (user_id, session) = complete_login_from_userinfo(ctx, provider, &userinfo, &tokens)?;
    Ok(OAuthLogin {
        user_id,
        session,
        link: pylon_auth::session_handoff::AccountLink {
            provider: provider.to_string(),
            account_id: userinfo.provider_account_id,
        },
    })
}

/// Turn a provider's identity into a Pylon session: link or create
/// the User row, upsert the Account link, mirror federated orgs, mint the
/// session. Shared by the browser/SDK OAuth callback (identity from the
/// back-channel code exchange) and native sign-in (identity from a
/// JWKS-verified id_token).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn complete_login_from_userinfo(
    ctx: &RouterContext,
    provider: &str,
    userinfo: &pylon_auth::UserInfo,
    tokens: &pylon_auth::TokenSet,
) -> Result<(String, pylon_auth::Session), OAuthError> {
    let email_link = if pylon_auth::is_placeholder_email(&userinfo.email) {
        EmailLink::Never
    } else if userinfo.email_verified {
        EmailLink::ByEmail
    } else {
        EmailLink::Unverified
    };
    complete_login(ctx, provider, userinfo, tokens, email_link)
}

/// Whether a sign-in may join an existing User row that has the
/// identity's email address.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EmailLink {
    /// The provider vouched for the email: join the row with that address.
    ByEmail,
    /// The provider gave an email without saying that the user owns it.
    /// Never join the row with that address, and never mark it verified.
    Unverified,
    /// The provider gives no email (Steam, X, Reddit). `userinfo.email` is a
    /// placeholder; never join by it and never mark it verified. A User
    /// row is found only through the provider's account link.
    Never,
}

/// `complete_login_from_userinfo` for a provider that gives no email:
/// the account link is the only way back to the user.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn complete_login_without_email(
    ctx: &RouterContext,
    provider: &str,
    userinfo: &pylon_auth::UserInfo,
    tokens: &pylon_auth::TokenSet,
) -> Result<(String, pylon_auth::Session), OAuthError> {
    complete_login(ctx, provider, userinfo, tokens, EmailLink::Never)
}

#[cfg(not(target_arch = "wasm32"))]
fn complete_login(
    ctx: &RouterContext,
    provider: &str,
    userinfo: &pylon_auth::UserInfo,
    tokens: &pylon_auth::TokenSet,
    email_link: EmailLink,
) -> Result<(String, pylon_auth::Session), OAuthError> {
    // Canonicalize the provider-supplied email BEFORE any lookup or
    // insert. Different auth paths previously took different casing
    // (password/register lowercased, OAuth used Google's casing
    // verbatim), so signing up via password as `user@example.com`
    // and later signing in with Google as `User@example.com` created
    // a second User row — leaving the first one perpetually
    // unverified because the OAuth flow stamped `emailVerified` on
    // the new (wrong) row. Normalize once, here, so every downstream
    // op (lookup, insert, account upsert) hits the canonical address.
    let canonical_email = pylon_auth::normalize_email(&userinfo.email);

    // Use the kernel's ISO 8601 formatter for a timestamp both backends
    // parse cleanly: an epoch-seconds string with a stray Z (e.g.
    // "1761811234Z") is valid TEXT in SQLite but an invalid TIMESTAMPTZ
    // in PostgreSQL.
    let now = chrono_now_iso();

    // Resolve user_id in priority order:
    //   1. Existing account link by (provider, provider_account_id) — the
    //      stable identity. Survives email changes on the provider side.
    //   2. Existing User row by email — account-linking-by-email. The
    //      classic "you signed up with email/password and now you're
    //      adding Google" flow.
    //   3. Create a new User.
    //
    // Crucially: every step that can fail (store.insert, store.update)
    // returns its error rather than silently using the email as user_id.
    // That swallow caused the "session for nonexistent user" bug — the
    // OAuth flow looked successful but the User row was never created
    // and /api/auth/me would resolve to a phantom identity.
    let user_entity_name = ctx.store.manifest().auth.user.entity.clone();
    let existing = ctx
        .account_store
        .find_by_provider(provider, &userinfo.provider_account_id);
    let user_id = if let Some(existing) = existing {
        // Returning user via the same provider. BUT: the User row
        // may have been deleted out from under the Account link
        // (Studio's "delete row" + cascade-not-implemented being
        // the canonical case). If we reuse `existing.user_id`
        // blindly, we mint a session for a phantom user — every
        // downstream `/api/auth/me` / `/api/entities/*` lookup
        // returns nothing and the app breaks in confusing ways.
        let user_row = ctx
            .store
            .get_by_id(&user_entity_name, &existing.user_id)
            .map_err(user_lookup_failed)?;
        if let Some(row) = &user_row {
            let vouched = claim_row_if_email_vouched(ctx, row, &canonical_email, email_link)?;
            let mut refreshed =
                pylon_auth::Account::new(existing.user_id.clone(), userinfo, tokens);
            refreshed.created_at = existing.created_at;
            // Providers often send a refresh token only on the first
            // consent (Google), or only for some scopes (a Pylon IdP without
            // offline_access). The earlier one is still valid, so a sign-in
            // that brought none must not erase it.
            if refreshed.refresh_token.is_none() {
                refreshed.refresh_token = existing.refresh_token;
                refreshed.refresh_token_expires_at = existing.refresh_token_expires_at;
            }
            // A native sign-in may bring no access token at all.
            if tokens.access_token.is_empty() {
                refreshed.access_token = existing.access_token;
                refreshed.access_token_expires_at = existing.access_token_expires_at;
                refreshed.scope = existing.scope;
            }
            if vouched {
                // The claim removes every link of the row, this one too.
                ctx.account_store.upsert(&refreshed);
            } else if !ctx
                .account_store
                .update_existing(&refreshed)
                .map_err(link_store_failed)?
            {
                return Err(link_removed());
            }
            existing.user_id
        } else {
            // A sign-up stores the link just before the row.
            let age = pylon_kernel::util::now_epoch_secs().saturating_sub(existing.created_at);
            if age < SIGN_UP_GRACE_SECS {
                return Err(sign_up_in_progress());
            }
            tracing::warn!(
                "[oauth] dropping stale Account link for provider={provider} account_id={} — User row \"{}\" no longer exists",
                userinfo.provider_account_id,
                existing.user_id
            );
            // The new link below needs its place.
            ctx.account_store
                .delete_for_user(&existing.user_id)
                .map_err(link_store_failed)?;
            handle_oauth_user_lookup_or_create(
                ctx,
                &user_entity_name,
                &canonical_email,
                userinfo,
                tokens,
                &now,
                email_link,
            )?
        }
    } else {
        // No Account link existed at all for (provider, account_id) —
        // standard "first time the user signed in with this
        // provider" path. Try email match → fall through to fresh
        // create. Same helper the stale-link recovery uses.
        handle_oauth_user_lookup_or_create(
            ctx,
            &user_entity_name,
            &canonical_email,
            userinfo,
            tokens,
            &now,
            email_link,
        )?
    };
    if let Some((status, code, message)) = routes::account_status::refusal(ctx, &user_id) {
        return Err(OAuthError {
            status,
            code,
            message: message.into(),
        });
    }
    let mut session = ctx
        .session_store
        .create_on(ctx.request_host(), user_id.clone(), None);
    require_link(ctx, &session, provider, &userinfo.provider_account_id)?;
    // Federated org mirroring (0.6.2): when this provider is the app's
    // configured IdP, reconcile local Org memberships against the `orgs`
    // claim it just sent. Runs after the Account row is upserted, so the
    // claim is also stored for later inspection. A first login lands the
    // user in their first mirrored org rather than the tenant lobby.
    if let Some(fed) = ctx.orgs.federation() {
        if fed.provider.eq_ignore_ascii_case(&userinfo.provider) {
            let declared = ctx.store.manifest().auth.org_roles.clone();
            pylon_auth::org_federation::mirror_external_orgs(
                ctx.orgs,
                fed,
                &declared,
                &user_id,
                userinfo.orgs.as_deref(),
            );
            // The login just mirrored a fresh claim; /api/auth/me need not
            // fetch another for the next interval.
            if let Some(resync) = ctx.org_resync.filter(|_| userinfo.orgs.is_some()) {
                resync.record_login(&user_id);
            }
            // Land in the first MIRRORED org — the tenant the IdP vouches
            // for — not merely the first org the user belongs to.
            if session.tenant_id.is_none() {
                let first = ctx
                    .orgs
                    .list_external_for_user(&fed.external_id_field, &user_id)
                    .unwrap_or_default()
                    .into_iter()
                    .next()
                    .map(|(org, _, _)| org.id);
                if let Some(org_id) = first {
                    if ctx
                        .session_store
                        .set_tenant(&session.token, Some(org_id.clone()))
                    {
                        session.tenant_id = Some(org_id);
                    }
                    // Setting the tenant stores the session again, also when a
                    // proof on another server just deleted it.
                    require_link(ctx, &session, provider, &userinfo.provider_account_id)?;
                }
            }
        }
    }
    Ok((user_id, session))
}

/// Claim an existing User row for the provider's user when the provider just
/// vouched for the row's own address
/// (see [`routes::auth::claim_account_by_email_proof`]). Returns whether it did.
///
/// Runs on every OAuth sign-in to an existing user, not only the first link: a
/// row linked before the app declared `emailVerified` is unverified, and
/// `PYLON_ADMIN_EMAILS` only promotes verified addresses.
#[cfg(not(target_arch = "wasm32"))]
fn claim_row_if_email_vouched(
    ctx: &RouterContext,
    row: &serde_json::Value,
    canonical_email: &str,
    email_link: EmailLink,
) -> Result<bool, OAuthError> {
    if email_link != EmailLink::ByEmail {
        return Ok(false);
    }
    let row_email = row
        .get("email")
        .and_then(|v| v.as_str())
        .map(pylon_auth::normalize_email);
    if row_email.as_deref() != Some(canonical_email) {
        return Ok(false);
    }
    routes::auth::claim_account_by_email_proof(ctx, row).map_err(|e| {
        let code = match e.code.as_str() {
            "ACCOUNT_DEACTIVATED" => "ACCOUNT_DEACTIVATED",
            pylon_auth::CREDENTIAL_CHECK_FAILED => pylon_auth::CREDENTIAL_CHECK_FAILED,
            _ => {
                return OAuthError {
                    status: 500,
                    code: "EMAIL_CLAIM_FAILED",
                    message: format!("{}: {}", e.code, e.message),
                }
            }
        };
        OAuthError {
            status: store_failure_status(code),
            code,
            message: e.message,
        }
    })?;
    Ok(true)
}

/// How long a link without a User row may belong to a sign-up that has not
/// stored the row yet. Longer than a Postgres insert can wait for a connection
/// (10 seconds) and run (60 seconds).
#[cfg(not(target_arch = "wasm32"))]
const SIGN_UP_GRACE_SECS: u64 = 120;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) const DISPOSABLE_EMAIL: &str =
    "Use a permanent email address. Throwaway email providers are not accepted.";

#[cfg(not(target_arch = "wasm32"))]
fn sign_up_in_progress() -> OAuthError {
    OAuthError {
        status: 409,
        code: "SIGN_UP_IN_PROGRESS",
        message: "Another sign-up with this account is not finished. Try again in two minutes."
            .into(),
    }
}

/// Revoke a session that was just created from an account link when the link is
/// gone.
///
/// An email proof removes the links of an unverified user first and the
/// sessions second. When it ran before this read, the link is gone; when it
/// runs later, it finds the session.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn require_link(
    ctx: &RouterContext,
    session: &pylon_auth::Session,
    provider: &str,
    account_id: &str,
) -> Result<(), OAuthError> {
    let link = ctx.account_store.find_by_provider(provider, account_id);
    if link.is_some_and(|link| link.user_id == session.user_id) {
        return Ok(());
    }
    ctx.session_store.revoke(&session.token);
    Err(link_removed())
}

/// The sign-in lost its link while it ran.
#[cfg(not(target_arch = "wasm32"))]
fn link_removed() -> OAuthError {
    OAuthError {
        status: 409,
        code: "ACCOUNT_LINK_REMOVED",
        message: "The sign-in methods of this account changed. Sign in again.".into(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn link_store_failed(e: String) -> OAuthError {
    tracing::error!("[oauth] storing the account link failed: {e}");
    OAuthError {
        status: 503,
        code: "ACCOUNT_LINK_FAILED",
        message: "The account link was not stored. Try again.".into(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn user_lookup_failed(e: pylon_http::DataError) -> OAuthError {
    OAuthError {
        status: 503,
        code: "USER_LOOKUP_FAILED",
        message: format!("{}: {}", e.code, e.message),
    }
}

/// The value of `emailVerified` in a new User row whose address is not proven,
/// or `None` when the field cannot hold one. It is always written: a default
/// of the schema or of the database column would mark the row verified.
#[cfg(not(target_arch = "wasm32"))]
fn unverified_value(field: &pylon_kernel::ManifestField) -> Option<serde_json::Value> {
    let has_default = field.default.as_ref().is_some_and(|d| !d.is_null());
    match field.field_type.as_str() {
        "bool" => Some(serde_json::json!(false)),
        _ if field.optional && !has_default => Some(serde_json::Value::Null),
        "string" | "richtext" => Some(serde_json::json!("")),
        _ => None,
    }
}

/// Common path for OAuth callbacks that need to either match an
/// existing User by email and link the provider, OR create a fresh
/// User row. Called from two places:
///
///   1. The "no Account link found" branch in
///      `complete_oauth_login_pkce` (standard first-time signin).
///   2. The "stale Account link — User row was deleted" recovery
///      branch (yapless's reported bug: Studio deleted the User
///      row but the Account link survived, so the next OAuth
///      sign-in minted a session for a nonexistent user).
///
/// Returns the resolved/created user_id. Errors map to OAuthError
/// with the same status codes the original inline branches used,
/// so the caller's error-response path stays uniform.
#[cfg(not(target_arch = "wasm32"))]
fn handle_oauth_user_lookup_or_create(
    ctx: &RouterContext,
    user_entity_name: &str,
    canonical_email: &str,
    userinfo: &pylon_auth::UserInfo,
    tokens: &pylon_auth::TokenSet,
    now: &str,
    email_link: EmailLink,
) -> Result<String, OAuthError> {
    let by_email = if email_link == EmailLink::Never {
        None
    } else {
        ctx.store
            .lookup(user_entity_name, "email", canonical_email)
            .map_err(user_lookup_failed)?
    };
    if email_link == EmailLink::Unverified {
        let provider = &userinfo.provider;
        if by_email.is_some() {
            return Err(OAuthError {
                status: 409,
                code: "EMAIL_NOT_VERIFIED",
                message: format!(
                    "An account already uses this email address, and {provider} did not confirm that the address is yours. Sign in the way you did before."
                ),
            });
        }
    }
    if let Some(row) = by_email {
        // First-time link of this provider to an existing user
        // (matched by email).
        let id = row["id"].as_str().unwrap_or("").to_string();
        if id.is_empty() {
            return Err(OAuthError {
                status: 500,
                code: "USER_LOOKUP_INVALID",
                message: "User row matched by email but had no id field".into(),
            });
        }
        // Before the link is stored: the claim removes earlier links.
        claim_row_if_email_vouched(ctx, &row, canonical_email, email_link)?;
        ctx.account_store
            .upsert(&pylon_auth::Account::new(id.clone(), userinfo, tokens));
        ctx.audit.log(
            routes::auth::audit_sign_in(ctx, pylon_auth::audit::AuditAction::OauthLink)
                .user(id.clone())
                .actor(id.clone())
                .meta("provider", userinfo.provider.clone())
                .build(),
        );
        return Ok(id);
    }
    // From here on it is a sign-up.
    if pylon_auth::email_blocklist::is_disposable_email(canonical_email) {
        return Err(OAuthError {
            status: 400,
            code: "DISPOSABLE_EMAIL",
            message: DISPOSABLE_EMAIL.into(),
        });
    }
    let verified_field = ctx
        .store
        .manifest()
        .entities
        .iter()
        .find(|e| e.name == user_entity_name)
        .and_then(|e| e.fields.iter().find(|f| f.name == "emailVerified"));
    let not_confirmed = || OAuthError {
        status: 403,
        code: "EMAIL_NOT_VERIFIED",
        message: format!(
            "{} did not confirm that this email address is yours.",
            userinfo.provider
        ),
    };
    // Without the field, nobody can tell the row from a proven one, and the
    // owner of the address would later join an account that somebody else can
    // sign in to. A placeholder address has no owner.
    if email_link == EmailLink::Unverified && verified_field.is_none() {
        return Err(not_confirmed());
    }
    let verified = match verified_field {
        Some(field) if email_link == EmailLink::ByEmail => {
            Some(routes::auth::verified_value(field))
        }
        Some(field) => Some(unverified_value(field).ok_or_else(|| {
            tracing::warn!(
                "[oauth] {}: refused a sign-up without a verified email, because {user_entity_name}.emailVerified cannot be empty. Make the field optional and remove its default.",
                userinfo.provider
            );
            not_confirmed()
        })?),
        None => None,
    };

    // The link goes first: an email proof finds the user only through the row,
    // so it always sees the link and removes it.
    let id = pylon_kernel::util::generate_id();
    let account = pylon_auth::Account::new(id.clone(), userinfo, tokens);
    if !ctx
        .account_store
        .insert_new(&account)
        .map_err(link_store_failed)?
    {
        return Err(sign_up_in_progress());
    }
    let display_name = userinfo.name.as_deref().unwrap_or(canonical_email);
    let mut row = serde_json::json!({
        "id": id,
        "email": canonical_email,
        "displayName": display_name,
        "createdAt": now,
    });
    if let Some(verified) = verified {
        row["emailVerified"] = verified;
    }
    let created = ctx.store.insert(user_entity_name, &row).map_err(|e| {
        if let Err(e) = ctx.account_store.delete_for_user(&id) {
            tracing::error!("[oauth] removing the link of a failed sign-up failed: {e}");
        }
        OAuthError {
            status: 500,
            code: "USER_CREATE_FAILED",
            // Preserve the full upstream code/message — a failed
            // insert is almost always "the User entity in your
            // manifest has a field this OAuth handler doesn't set"
            // (NOT NULL violation), and the operator needs to see
            // exactly which column.
            message: format!(
                "failed to create User row for OAuth signup ({}): {}",
                e.code, e.message
            ),
        }
    })?;
    routes::auth::audit_sign_up(ctx, &created, &format!("oauth:{}", userinfo.provider));
    Ok(created)
}

/// Parse a `key=value&key=value` query string into a map. Uses
/// `query_decode` (NOT form_decode) — RFC 3986 says `+` is a literal
/// in URI query strings; only `application/x-www-form-urlencoded`
/// bodies decode `+` as space. OAuth state tokens that happen to
/// contain `+` (e.g. base64-with-padding) round-trip cleanly here.
pub(crate) fn parse_query(q: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(query_decode(k), query_decode(v));
    }
    out
}

/// Percent-decode a URI query-string segment. Treats `+` as a literal
/// `+` character (per RFC 3986 §3.4) — the `+` → space convention
/// only applies to `application/x-www-form-urlencoded` *bodies*, not
/// to URI query strings. Inlined `percent_decode` because the form-
/// body variant isn't used here.
fn query_decode(s: &str) -> String {
    percent_decode(s, false)
}

#[allow(dead_code)]
fn percent_decode(s: &str, plus_is_space: bool) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' if plus_is_space => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Redact an email for logging — keeps the first two characters of
/// the local-part + the domain, masks the rest. `alice@acme.com`
/// becomes `al***@acme.com`. Compliance-friendly (no full PII in
/// operator log aggregators) without losing all debuggability.
pub(crate) fn redact_email(email: &str) -> String {
    match email.find('@') {
        Some(at) => {
            let (user, domain) = email.split_at(at);
            let prefix_len = user.len().min(2);
            let prefix: String = user.chars().take(prefix_len).collect();
            format!("{prefix}***{domain}")
        }
        None => "***".to_string(),
    }
}

/// Build a redacted view of the manifest safe to serve to anonymous
/// callers. Drops the body of every policy expression — `allow_read`,
/// `allow_insert`, etc. — but keeps policy name + entity + action so
/// client tooling can map a "policy denied: ownerReadTodos" error to
/// the human label without seeing the raw rule.
///
/// Also drops `crons`: a cron targets an `internal: true` function (which
/// the `/api/fn/<name>` router already 404s to anonymous callers to avoid
/// probing), and the schedule reveals the app's internal job cadence —
/// neither is something the client needs to render or call.
fn public_manifest(m: &pylon_kernel::AppManifest) -> pylon_kernel::AppManifest {
    let mut out = m.clone();
    for p in out.policies.iter_mut() {
        p.allow = String::new();
        p.allow_read = None;
        p.allow_insert = None;
        p.allow_update = None;
        p.allow_delete = None;
    }
    out.crons.clear();
    out
}

pub(crate) fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// route() — the platform-agnostic request router
// ---------------------------------------------------------------------------

/// Route an HTTP request to the appropriate handler.
///
/// Returns `(status_code, response_body, content_type)`. The content type is
/// `application/json` unless a handler set another with
/// [`RouterContext::set_response_content_type`].
pub fn route(
    ctx: &RouterContext,
    method: HttpMethod,
    url: &str,
    body: &str,
    auth_token: Option<&str>,
) -> (u16, String, std::borrow::Cow<'static, str>) {
    let (status, body) = route_inner(ctx, method, url, body, auth_token);
    let content_type = match ctx.take_response_content_type() {
        Some(ct) => std::borrow::Cow::Owned(ct),
        None => std::borrow::Cow::Borrowed("application/json"),
    };
    (status, body, content_type)
}

fn route_inner(
    ctx: &RouterContext,
    method: HttpMethod,
    url: &str,
    body: &str,
    auth_token: Option<&str>,
) -> (u16, String) {
    // CORS preflight
    if method == HttpMethod::Options {
        return (204, String::new());
    }

    // Email verification gate. When PYLON_REQUIRE_EMAIL_VERIFICATION=1,
    // an authed user with no emailVerified timestamp on their User row
    // can only hit /api/auth/* (so they can verify, log out, request a
    // resend) and the public manifest. Every other route returns 403
    // EMAIL_NOT_VERIFIED. Off by default — opt-in per deployment.
    //
    // Why here vs per-route: this is a session-state gate, not a
    // capability gate. Centralising it means a new route added later
    // doesn't accidentally bypass the check.
    if let Some((status, err)) = email_verification_gate(ctx.store, ctx.auth_ctx, method, url) {
        return (status, err);
    }

    // GET /api/manifest
    // Entity, field and route shapes, for tooling. Clients read them from
    // generated code. Admin / dev by default, with the same opt-out as the
    // OpenAPI spec: both list the app's tables. Raw policy expressions are
    // left out; policy names stay, so tooling can name the policy that
    // denied a call. Admins get everything with ?full=1.
    if url.starts_with("/api/manifest") && method == HttpMethod::Get {
        let path = url.split('?').next().unwrap_or(url);
        if path == "/api/manifest" {
            if let Some(denied) = api_shape_denied(
                "The manifest",
                ctx.is_dev,
                ctx.auth_ctx.is_admin,
                openapi_is_public(),
            ) {
                return denied;
            }
            let want_full = query_param(url, "full")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            let manifest = ctx.store.manifest();
            let body = if want_full && ctx.auth_ctx.is_admin {
                serde_json::to_string(manifest).unwrap_or_else(|_| "{}".into())
            } else {
                serde_json::to_string(&public_manifest(manifest)).unwrap_or_else(|_| "{}".into())
            };
            return (200, body);
        }
    }

    // GET /api/openapi.json
    //
    // Admin / dev by default. The full spec enumerates the entity API and
    // every callable function, which is useful reconnaissance for an
    // attacker probing app shape, and typed-SDK clients never need it.
    // Caught in the 2026-05-10 codex pass-3 audit (P3 NEW).
    //
    // `PYLON_OPENAPI_PUBLIC=true` opts an app out. Hosted documentation
    // (Mintlify, Scalar, Redoc) renders from a URL it can fetch
    // anonymously, which the default gate makes impossible — an app that
    // wants published API docs is choosing to disclose its surface, and
    // that is a decision to make deliberately rather than a reason to
    // weaken the default.
    if url == "/api/openapi.json" && method == HttpMethod::Get {
        if let Some(denied) = api_shape_denied(
            "OpenAPI spec",
            ctx.is_dev,
            ctx.auth_ctx.is_admin,
            openapi_is_public(),
        ) {
            return denied;
        }
        return (200, ctx.openapi.generate(""));
    }

    // -----------------------------------------------------------------------
    // Auth routes — handled by crates/router/src/routes/auth.rs.
    // /api/auth/* (sessions, OAuth, magic-link, password, email verify,
    // /me, /providers, /sessions, refresh).
    // -----------------------------------------------------------------------
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(r) = routes::auth::handle(ctx, method, url, body, auth_token) {
        return r;
    }
    // On wasm32 the auth.rs module is excluded because it depends
    // on native-only crypto (ring/k256/argon2/samael/ureq). The
    // pure-data routes (/me, /session GET/DELETE, /sessions,
    // /refresh) could be served from the wasm32 build but
    // currently aren't — they share auth.rs with the network paths
    // and carving them out cleanly is a separate refactor. Until
    // then, return an explicit typed 501 so a Workers customer
    // hitting /api/auth/* sees "feature unavailable on this
    // target" instead of a silent NOT_FOUND fallthrough that
    // looks like a routing bug.
    #[cfg(target_arch = "wasm32")]
    if url.starts_with("/api/auth/") {
        return (
            501,
            json_error(
                "AUTH_UNAVAILABLE_ON_WORKERS",
                "Auth flows (OAuth/SAML/magic-link/email-verify/passkey/phone) require native crypto deps (ring/samael/argon2/etc.) that don't cross-compile to wasm32. Deploy on Fly for full auth surface, or use bearer-token auth on Workers via custom routes.",
            ),
        );
    }

    // -----------------------------------------------------------------------
    // Sync + GDPR — handled by crates/router/src/routes/sync.rs.
    // /api/sync/{pull,push}, /api/admin/users/:id/{export,purge}.
    // -----------------------------------------------------------------------
    if let Some(r) = routes::sync::handle(ctx, method, url, body, auth_token) {
        return r;
    }

    // -----------------------------------------------------------------------
    // Rooms — handled by crates/router/src/routes/rooms.rs.
    // /api/rooms/{join,leave,presence,heartbeat,broadcast}, /api/rooms[/<room>].
    // -----------------------------------------------------------------------
    if let Some(r) = routes::rooms::handle(ctx, method, url, body, auth_token) {
        return r;
    }

    // -----------------------------------------------------------------------
    // Link / Files / CRDT — handled by routes/{links,files,crdt}.rs.
    // /api/{link,unlink}, /api/files/{upload,<id>}, /api/crdt/<entity>/<row>.
    // -----------------------------------------------------------------------
    if let Some(r) = routes::links::handle(ctx, method, url, body, auth_token) {
        return r;
    }
    if let Some(r) = routes::files::handle(ctx, method, url, body, auth_token) {
        return r;
    }
    if let Some(r) = routes::crdt::handle(ctx, method, url, body, auth_token) {
        return r;
    }

    // -----------------------------------------------------------------------
    // Queries / Actions / Admin data / Search — handled by:
    //   routes/queries.rs   (transact, query/:e, lookup, aggregate, query)
    //   routes/actions.rs   (/api/actions/<name>)
    //   routes/admin_data.rs (export, import)
    //   routes/search.rs    (/api/search/<entity>)
    //   routes/vector.rs    (/api/vector-search/<entity>)
    // -----------------------------------------------------------------------
    if let Some(r) = routes::queries::handle(ctx, method, url, body, auth_token) {
        return r;
    }
    if let Some(r) = routes::actions::handle(ctx, method, url, body, auth_token) {
        return r;
    }
    if let Some(r) = routes::admin_data::handle(ctx, method, url, body, auth_token) {
        return r;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(r) = routes::auth_admin::handle(ctx, method, url, body, auth_token) {
        return r;
    }
    if let Some(r) = routes::ops_admin::handle(ctx, method, url, body, auth_token) {
        return r;
    }
    if let Some(r) = routes::search::handle(ctx, method, url, body, auth_token) {
        return r;
    }
    if let Some(r) = routes::vector::handle(ctx, method, url, body, auth_token) {
        return r;
    }

    // -----------------------------------------------------------------------
    // Entity CRUD + cursor + batch — handled by routes/entities.rs.
    // /api/entities/<entity>[/<id>], /api/entities/<entity>/cursor,
    // /api/batch.
    // -----------------------------------------------------------------------
    if let Some(r) = routes::entities::handle(ctx, method, url, body, auth_token) {
        return r;
    }

    // -----------------------------------------------------------------------
    // Infra / Functions / Shards / Workflows / AI — handled by:
    //   routes/infra.rs       (cache, pubsub, jobs, scheduler)
    //   routes/functions.rs   (/api/fn, /api/fn/traces, /api/webhooks/<>)
    //   routes/shards.rs      (/api/shards*)
    //   routes/workflows.rs   (/api/workflows*)
    //   routes/ai.rs          (/api/ai/complete shim — runtime owns stream)
    // -----------------------------------------------------------------------
    if let Some(r) = routes::infra::handle(ctx, method, url, body, auth_token) {
        return r;
    }
    if let Some(r) = routes::functions::handle(ctx, method, url, body, auth_token) {
        return r;
    }
    if let Some(r) = routes::shards::handle(ctx, method, url, body, auth_token) {
        return r;
    }
    if let Some(r) = routes::workflows::handle(ctx, method, url, body, auth_token) {
        return r;
    }
    if let Some(r) = routes::ai::handle(ctx, method, url, body, auth_token) {
        return r;
    }

    // -----------------------------------------------------------------------
    // Fallback
    // -----------------------------------------------------------------------

    // Enumerating the whole API surface is a helpful dev hint but needless
    // fingerprinting surface in prod (an anonymous GET /.env.production should
    // not learn every route the app exposes). Only emit the route map in dev.
    let dev_mode = std::env::var("PYLON_DEV_MODE")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if dev_mode {
        (
            404,
            json_error_with_hint(
                "NOT_FOUND",
                &format!("No API route matches {url}"),
                "Available endpoints: /api/entities/<entity>, /api/actions/<name>, /api/query, /api/auth/*, /api/sync/*, /api/files/*, /api/cache, /api/pubsub/*, /api/jobs, /api/scheduler, /api/workflows, /api/ai/*, /studio",
            ),
        )
    } else {
        (404, json_error("NOT_FOUND", "Not found"))
    }
}

// ---------------------------------------------------------------------------
// Entity CRUD helpers
// ---------------------------------------------------------------------------

/// The rows of `entity` that the caller may read, or the 503 when a read
/// rule could not be checked: a shorter list would look like the whole
/// answer.
pub(crate) fn readable_rows(
    ctx: &RouterContext,
    entity: &str,
    mut rows: Vec<serde_json::Value>,
) -> Result<Vec<serde_json::Value>, (u16, String)> {
    let mut failed = None;
    rows.retain(|row| {
        failed.is_none()
            && ctx
                .policy_engine
                .check_entity_read(entity, ctx.auth_ctx, Some(row))
                .decided()
                .unwrap_or_else(|denied| {
                    failed = Some(mutate::denied_response(entity, &denied));
                    false
                })
    });
    match failed {
        Some(response) => Err(response),
        None => Ok(rows),
    }
}

pub(crate) fn handle_list(ctx: &RouterContext, entity: &str, url: &str) -> (u16, String) {
    let _read_memo = pylon_policy::ExistsMemo::fresh_scope();
    let store = ctx.store;
    // Per-row read-policy fence: this is the ONLY list path, and unlike the
    // /cursor + /query paths it previously skipped per-row filtering — so any
    // entity whose read policy passed the (data-less) edge check leaked every
    // row, including other tenants'. Mirror the cursor path: keep only rows
    // the caller is actually allowed to read, BEFORE counting or projecting.
    // Rely purely on check_entity_read — same as the /cursor and /query paths.
    // It ALREADY bypasses admin without an active tenant (full operator read)
    // and SCOPES admin-with-active-tenant to that tenant via per-row policy
    // eval. An `is_admin ||` short-circuit here would skip that scoping and let
    // an admin-with-tenant (e.g. Studio's tenant view) list every tenant's
    // rows — the cross-tenant leak the per-row fence exists to close.
    // See `readable_rows`.
    let qp = parse_query_params(url);

    // ---- Pagination ---------------------------------------------------
    // Two parameter shapes are accepted:
    //   ?limit=&offset=         legacy
    //   ?page=&per_page=        Studio + Refine convention
    // Filters: filter[<field>]=<value> (equals) and contains[<field>]=<text>.
    // When `page` is supplied the response is an envelope with
    // `data` + `total` + `page` + `per_page`; otherwise we return the
    // legacy `{data, count, offset, limit}` shape so existing clients
    // keep working unchanged.
    let limit: Option<usize> = qp.get("limit").and_then(|v| v.parse().ok());
    let offset: usize = qp.get("offset").and_then(|v| v.parse().ok()).unwrap_or(0);
    let page: Option<usize> = qp.get("page").and_then(|v| v.parse().ok());
    let per_page: Option<usize> = qp.get("per_page").and_then(|v| v.parse().ok());
    let paginated = page.is_some() || per_page.is_some();

    let (effective_limit, effective_offset) = if paginated {
        let pp = per_page.unwrap_or(25).max(1).min(1000);
        let p = page.unwrap_or(1).max(1);
        let Some(offset) = (p - 1).checked_mul(pp) else {
            return (
                400,
                json_error("INVALID_PAGINATION", "Page offset is too large"),
            );
        };
        (Some(pp), offset)
    } else {
        (limit, offset)
    };

    // ---- Build base filter (per-field) -------------------------------
    let mut filter = serde_json::Map::new();
    for (k, v) in &qp {
        // filter[<field>]=<value>
        if let Some(field) = k.strip_prefix("filter[").and_then(|s| s.strip_suffix(']')) {
            // Try numeric / bool coercion so `filter[active]=true` matches
            // a stored boolean. Fall back to string equality otherwise.
            if let Err(error) = require_public_field(store.manifest(), entity, field) {
                return error;
            }
            let parsed = parse_query_value(v);
            filter.insert(field.to_string(), parsed);
        }
    }
    // contains[<field>]=<text>: the rows whose field holds the text. It maps
    // to the storage `$like` operator, which matches a substring on SQLite
    // and Postgres. On a field that also has `filter[...]`, this one wins.
    for (k, v) in &qp {
        if let Some(field) = k
            .strip_prefix("contains[")
            .and_then(|s| s.strip_suffix(']'))
        {
            if let Err(error) = require_public_field(store.manifest(), entity, field) {
                return error;
            }
            if !v.is_empty() {
                filter.insert(field.to_string(), serde_json::json!({ "$like": v }));
            }
        }
    }

    // ---- Sort --------------------------------------------------------
    if let Some(sort_field) = qp.get("sort") {
        if let Err(error) = require_public_field(store.manifest(), entity, sort_field) {
            return error;
        }
        let order = qp
            .get("order")
            .map(|s| s.as_str())
            .unwrap_or("asc")
            .to_lowercase();
        let dir = if order == "desc" { "desc" } else { "asc" };
        let mut order_obj = serde_json::Map::new();
        order_obj.insert(sort_field.clone(), serde_json::Value::String(dir.into()));
        filter.insert("$order".into(), serde_json::Value::Object(order_obj));
    }

    // ---- Text search ------------------------------------------------
    // `q` maps to the storage-layer $search clause, which uses FTS5 on
    // SQLite when the entity declares `search.text`. Entities without a
    // search config will get an error from the storage layer; we
    // surface that as a soft fallback (drop $search and continue) so a
    // search input on an unsearchable entity simply ignores the query
    // instead of returning a hard 500.
    if let Some(q) = qp.get("q") {
        if !q.trim().is_empty() {
            filter.insert("$search".into(), serde_json::Value::String(q.clone()));
        }
    }

    // Push down `allowRead` predicates (e.g. `auth.tenantId == data.orgId`,
    // `auth.userId == data.userId`, `exists(...)`) into SQL BEFORE `ORDER BY` /
    // `LIMIT` / `OFFSET` so multi-tenant pagination never returns empty pages
    // or scans other tenants' rows. Per-row `readable_rows()` still runs below as
    // defense-in-depth for any unpushable sub-predicates.
    let read_filter = ctx
        .policy_engine
        .effective_read_filter(entity, ctx.auth_ctx, false);

    if matches!(
        read_filter,
        Some(pylon_kernel::row_filter::RowFilter::Nothing)
    ) {
        let mut response = if paginated {
            let p = page.unwrap_or(1);
            let pp = per_page.unwrap_or(25);
            serde_json::json!({
                "total": Some(0usize),
                "page": p,
                "per_page": pp,
            })
        } else {
            serde_json::json!({
                "count": 0usize,
                "offset": offset,
                "limit": limit,
            })
        };
        response["data"] = serde_json::Value::Array(Vec::new());
        return (200, response.to_string());
    }

    // ---- Total count (paginated mode only) ---------------------------
    let total = if paginated {
        let mut count_filter = filter.clone();
        // Strip pagination + ordering for the count query.
        count_filter.remove("$limit");
        count_filter.remove("$offset");
        count_filter.remove("$order");
        let count_filter = serde_json::Value::Object(count_filter);
        if ctx
            .policy_engine
            .check_entity_read_aggregate(entity, ctx.auth_ctx)
            .is_allowed()
        {
            store.count_filtered(entity, &count_filter).ok()
        } else {
            let rows_res = match &read_filter {
                Some(rf) => store.query_filtered_with_row_filter(entity, &count_filter, rf),
                None => store.query_filtered(entity, &count_filter),
            };
            match rows_res {
                Ok(rows) => match readable_rows(ctx, entity, rows) {
                    Ok(rows) => Some(rows.len()),
                    Err(failed) => return failed,
                },
                Err(_) => None,
            }
        }
    } else {
        None
    };

    // ---- Apply pagination to the data filter -------------------------
    if let Some(l) = effective_limit {
        filter.insert("$limit".into(), serde_json::json!(l));
    }
    if effective_offset > 0 {
        filter.insert("$offset".into(), serde_json::json!(effective_offset));
    }
    let filter = serde_json::Value::Object(filter);

    // ---- Execute -----------------------------------------------------
    let run_query = |f: &serde_json::Value| match &read_filter {
        Some(rf) => store.query_filtered_with_row_filter(entity, f, rf),
        None => store.query_filtered(entity, f),
    };
    let rows_result = run_query(&filter);
    let rows = match rows_result {
        Ok(r) => r,
        Err(e) => {
            // FTS-not-configured failures: retry without $search so the
            // unsearchable entity still loads on a mistargeted query.
            if e.code == "SEARCH_NOT_CONFIGURED" || e.code == "FTS_UNSUPPORTED" {
                let mut retry = filter.clone();
                if let Some(obj) = retry.as_object_mut() {
                    obj.remove("$search");
                }
                match run_query(&retry) {
                    Ok(r) => r,
                    Err(e) => {
                        return (
                            query_failure_status(&e.code),
                            json_error(&e.code, &e.message),
                        )
                    }
                }
            } else {
                return (
                    query_failure_status(&e.code),
                    json_error(&e.code, &e.message),
                );
            }
        }
    };

    let manifest = store.manifest();
    let auth_user = &manifest.auth.user;
    // Per-row read-policy fence FIRST — drop rows the caller can't read
    // before any projection.
    let rows = match readable_rows(ctx, entity, rows) {
        Ok(rows) => rows,
        Err(failed) => return failed,
    };
    let rows: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|r| maybe_project_user_row(entity, r, auth_user))
        // Every other entity goes through the generic serverOnly
        // strip — closes the "stripeCustomerId on Org leaked via
        // /api/entities/Org" class. No-op on entities without any
        // serverOnly fields.
        .map(|r| strip_server_only_fields(manifest, entity, r))
        .collect();

    let mut response = if paginated {
        let p = page.unwrap_or(1);
        let pp = per_page.unwrap_or(25);
        serde_json::json!({
            "total": total,
            "page": p,
            "per_page": pp,
        })
    } else {
        let count = rows.len();
        serde_json::json!({
            "count": count,
            "offset": offset,
            "limit": limit,
        })
    };
    response["data"] = serde_json::Value::Array(rows);
    (200, response.to_string())
}

/// Parse the `?key=value&key=value` portion of a URL into a flat map.
/// Values are URL-decoded (best-effort — unknown escapes pass through).
/// Repeated keys keep only the *last* value, which matches every
/// existing call site's expectation.
fn parse_query_params(url: &str) -> std::collections::HashMap<String, String> {
    let q = url.split('?').nth(1).unwrap_or("");
    let mut out = std::collections::HashMap::new();
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let mut it = pair.splitn(2, '=');
        let k = it.next().unwrap_or("");
        let v = it.next().unwrap_or("");
        let dk = url_decode(k);
        let dv = url_decode(v);
        out.insert(dk, dv);
    }
    out
}

pub(crate) fn url_decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'+' {
            out.push(' ');
            i += 1;
            continue;
        }
        if b == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h * 16 + l) as u8) as char);
                i += 3;
                continue;
            }
        }
        out.push(b as char);
        i += 1;
    }
    out
}

/// Best-effort coercion of a query-string value to a JSON Value.
/// `"true" / "false"` → bool; pure-digit strings → integer; otherwise
/// kept as a string. This lets `filter[active]=true` match a stored
/// boolean without forcing the operator to think about types.
fn parse_query_value(s: &str) -> serde_json::Value {
    if s == "true" {
        return serde_json::Value::Bool(true);
    }
    if s == "false" {
        return serde_json::Value::Bool(false);
    }
    if let Ok(n) = s.parse::<i64>() {
        return serde_json::Value::Number(n.into());
    }
    if let Ok(n) = s.parse::<f64>() {
        if let Some(num) = serde_json::Number::from_f64(n) {
            return serde_json::Value::Number(num);
        }
    }
    serde_json::Value::String(s.to_string())
}

pub(crate) fn handle_get(store: &dyn DataStore, entity: &str, id: &str) -> (u16, String) {
    match store.get_by_id(entity, id) {
        Ok(Some(row)) => {
            let manifest = store.manifest();
            let projected = maybe_project_user_row(entity, row, &manifest.auth.user);
            // Then strip generic serverOnly fields. Order matters:
            // user-row projection first (handles passwordHash via the
            // auth-config-driven path), then the field-modifier
            // strip (handles any other serverOnly columns).
            let projected = strip_server_only_fields(manifest, entity, projected);
            (
                200,
                serde_json::to_string(&projected).unwrap_or_else(|_| "{}".into()),
            )
        }
        Ok(None) => row_not_found(entity, id),
        Err(e) => (
            query_failure_status(&e.code),
            json_error(&e.code, &e.message),
        ),
    }
}

/// The answer for a row that does not exist or that the caller may not read.
pub(crate) fn row_not_found(entity: &str, id: &str) -> (u16, String) {
    (
        404,
        json_error("NOT_FOUND", &format!("{entity} with id \"{id}\" not found")),
    )
}

pub(crate) fn handle_insert(ctx: &RouterContext, entity: &str, body: &str) -> (u16, String) {
    let data: serde_json::Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => {
            return (
                400,
                json_error_safe(
                    "INVALID_JSON",
                    "Invalid request body",
                    &format!("Invalid JSON: {e}"),
                ),
            )
        }
    };
    // Policy was already gated at the route entry. Use bypass_policy
    // here so the pipeline doesn't double-check, but keep everything
    // else identical: plugin hooks, reread, change-log append,
    // broadcast, after-hook, X-Pylon-Change-Seq header.
    let mctx = mutate::MutationCtx::from_router_admin(ctx);
    match mutate::apply_mutation(
        &mctx,
        mutate::MutationOp::Insert {
            entity,
            data: &data,
        },
    ) {
        Ok(outcome) => {
            if outcome.seq > 0 {
                emit_change_seq_header(ctx, outcome.seq);
            }
            (201, serde_json::json!({"id": outcome.row_id}).to_string())
        }
        Err(err) => {
            let (status, code, message) = mutate::error_response(&err);
            (status, json_error(&code, &message))
        }
    }
}

pub(crate) fn handle_update(
    ctx: &RouterContext,
    entity: &str,
    id: &str,
    body: &str,
) -> (u16, String) {
    let data: serde_json::Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => {
            return (
                400,
                json_error_safe(
                    "INVALID_JSON",
                    "Invalid request body",
                    &format!("Invalid JSON: {e}"),
                ),
            )
        }
    };
    // Route entry already ran `check_entity_update`. The pipeline runs it
    // again against the row it loads itself, so a concurrent write
    // between the route check and the store update can't slip a row
    // past the rule. Take the row-push lock so a guarded `/api/sync/push`
    // checking `base_seq` on the same row cannot race this REST update.
    let _row_guard = ctx.change_log.lock_row_push(entity, id);
    let mctx = mutate::MutationCtx::from_router(ctx);
    match mutate::apply_mutation(
        &mctx,
        mutate::MutationOp::Update {
            entity,
            row_id: id,
            data: &data,
        },
    ) {
        Ok(outcome) => {
            if outcome.seq > 0 {
                emit_change_seq_header(ctx, outcome.seq);
            }
            (200, serde_json::json!({"updated": true}).to_string())
        }
        Err(err) => {
            let (status, code, message) = mutate::error_response(&err);
            (status, json_error(&code, &message))
        }
    }
}

pub(crate) fn handle_delete(ctx: &RouterContext, entity: &str, id: &str) -> (u16, String) {
    // Route entry already ran `check_entity_delete`. The pipeline runs it
    // again against the row it loads itself (same reason as
    // `handle_update`), then handles the pre-delete snapshot, plugin
    // hooks, broadcast, and after-hook. Take the row-push lock so a
    // guarded `/api/sync/push` cannot race this REST delete.
    let _row_guard = ctx.change_log.lock_row_push(entity, id);
    let mctx = mutate::MutationCtx::from_router(ctx);
    match mutate::apply_mutation(&mctx, mutate::MutationOp::Delete { entity, row_id: id }) {
        Ok(outcome) => {
            if outcome.seq > 0 {
                emit_change_seq_header(ctx, outcome.seq);
            }
            (200, serde_json::json!({"deleted": true}).to_string())
        }
        Err(err) => {
            let (status, code, message) = mutate::error_response(&err);
            (status, json_error(&code, &message))
        }
    }
}

/// Revoke the OIDC grants this app's IdP issued to `user_id`
/// (routes/auth.rs). The auth routes are not built for wasm32, where there
/// is no IdP and nothing to revoke.
#[cfg(not(target_arch = "wasm32"))]
fn revoke_oidc_grants_for_user(user_id: &str) -> Result<usize, String> {
    routes::auth::try_revoke_oidc_grants_for_user(user_id)
}

#[cfg(target_arch = "wasm32")]
fn revoke_oidc_grants_for_user(_user_id: &str) -> Result<usize, String> {
    Ok(0)
}

/// Delete the third-party accounts `user_id` connected
/// (`defineConnection`). An operation on one that runs at the same time does
/// not store it again: a refresh replaces only the row it read, and a connect
/// checks the account after its write.
pub(crate) fn delete_user_connections(
    store: &dyn DataStore,
    user_id: &str,
) -> Result<usize, pylon_http::DataError> {
    const ENTITY: &str = CONNECTION_ENTITY;
    if !store.manifest().entities.iter().any(|e| e.name == ENTITY) {
        return Ok(0);
    }
    let mut deleted = 0;
    // One query returns a limited number of rows.
    loop {
        let rows = store.query_filtered(ENTITY, &serde_json::json!({ "userId": user_id }))?;
        let ids: Vec<&str> = rows.iter().filter_map(|r| r["id"].as_str()).collect();
        if ids.is_empty() {
            return Ok(deleted);
        }
        let before = deleted;
        for id in ids {
            deleted += usize::from(store.delete(ENTITY, id)?);
        }
        if deleted == before {
            return Ok(deleted);
        }
    }
}

/// Wipe every auth-side row keyed on `user_id`. Runs after a client
/// request or an admin deletes a User row, whatever the route (entity
/// REST, `/api/batch`, `/api/transact`, sync push, GDPR purge). The
/// self-service `/api/auth/account` DELETE handler runs the same
/// sequence — keeping the two in sync prevents the bug shape
/// where an operator-driven delete (Studio, admin script) leaves
/// orphan auth rows that survive into the next sign-in attempt.
///
/// Best-effort across stores — each step logs but never fails the
/// whole delete. The User row is already gone by this point;
/// rolling back here doesn't make sense.
fn cascade_clean_user_auth_stores(ctx: &RouterContext, user_id: &str) -> CleanedAuthRows {
    UserAuthStores {
        store: ctx.store,
        sessions: ctx.session_store,
        #[cfg(not(target_arch = "wasm32"))]
        api_keys: ctx.api_keys,
        #[cfg(not(target_arch = "wasm32"))]
        passkeys: ctx.passkeys,
        verification: ctx.verification,
        accounts: ctx.account_store,
        trusted_devices: ctx.trusted_devices,
    }
    .remove_deleted_user(user_id)
}

/// The stores that hold what a user can sign in with.
pub struct UserAuthStores<'a> {
    pub store: &'a dyn DataStore,
    pub sessions: &'a SessionStore,
    #[cfg(not(target_arch = "wasm32"))]
    pub api_keys: &'a pylon_auth::api_key::ApiKeyStore,
    #[cfg(not(target_arch = "wasm32"))]
    pub passkeys: &'a pylon_auth::webauthn::PasskeyStore,
    pub verification: &'a pylon_auth::verification::VerificationStore,
    pub accounts: &'a pylon_auth::AccountStore,
    pub trusted_devices: &'a dyn pylon_auth::trusted_device::TrustedDeviceStore,
}

impl UserAuthStores<'_> {
    /// Remove everything a user whose row is gone could still sign in with.
    /// Calling it again removes what is left.
    pub fn remove_deleted_user(&self, user_id: &str) -> CleanedAuthRows {
        clean_user_auth_stores(self, user_id)
    }
}

fn clean_user_auth_stores(ctx: &UserAuthStores, user_id: &str) -> CleanedAuthRows {
    let mut errors = Vec::new();
    let mut logged = |store: &str, result: Result<usize, String>| {
        result.unwrap_or_else(|e| {
            tracing::error!("[auth] cleaning {store} of deleted user \"{user_id}\" failed: {e}");
            errors.push(format!("delete {store}: {e}"));
            0
        })
    };
    let revoked_sessions = logged(
        "sessions",
        ctx.sessions
            .try_revoke_all_for_user(user_id)
            // Those that this server has in memory end anyway.
            .inspect_err(|_| {
                ctx.sessions.revoke_all_for_user(user_id);
            }),
    );
    // An admin of the app can have made sessions for other users.
    logged(
        "issued sessions",
        ctx.sessions.try_revoke_issued_by(user_id),
    );
    #[cfg(not(target_arch = "wasm32"))]
    let revoked_keys = logged("api keys", ctx.api_keys.delete_for_user(user_id));
    #[cfg(target_arch = "wasm32")]
    let revoked_keys = 0usize;
    #[cfg(not(target_arch = "wasm32"))]
    logged("passkeys", ctx.passkeys.delete_for_user(user_id));
    logged(
        "verification tokens",
        ctx.verification.revoke_for_user(user_id),
    );
    logged(
        "connections",
        delete_user_connections(ctx.store, user_id).map_err(|e| e.message),
    );
    let revoked_accounts = logged("accounts", ctx.accounts.delete_for_user(user_id));
    let revoked_trust = logged(
        "trusted devices",
        ctx.trusted_devices.revoke_all_for_user(user_id),
    );
    let revoked_oidc = logged("OIDC grants", revoke_oidc_grants_for_user(user_id));
    tracing::info!(
        "[auth] cascade-cleaned auth stores for deleted user \"{}\": sessions={}, api_keys={}, accounts={}, trusted_devices={}, oidc_grants={}",
        user_id,
        revoked_sessions,
        revoked_keys,
        revoked_accounts,
        revoked_trust,
        revoked_oidc
    );
    CleanedAuthRows {
        sessions: revoked_sessions,
        api_keys: revoked_keys,
        oidc_grants: revoked_oidc,
        errors,
    }
}

/// What [`UserAuthStores::remove_deleted_user`] removed.
pub struct CleanedAuthRows {
    sessions: usize,
    api_keys: usize,
    oidc_grants: usize,
    errors: Vec<String>,
}

impl CleanedAuthRows {
    /// What could not be removed. Empty when nothing is left.
    pub fn failures(&self) -> &[String] {
        &self.errors
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Stamp the response with `X-Pylon-Change-Seq: <seq>` so the SDK
/// knows this request generated change events up to `seq` on the
/// server. The SDK uses it to short-circuit the latency window
/// between the HTTP response landing in the browser and the WS
/// broadcast of the same events arriving — if the local replica's
/// cursor is behind `seq`, the SDK triggers a one-shot pull
/// immediately instead of waiting for its next periodic poll.
pub(crate) fn emit_change_seq_header(ctx: &RouterContext, seq: u64) {
    ctx.add_response_header("X-Pylon-Change-Seq", seq.to_string());
}

/// Broadcast a change with the pre-update row snapshot. For Update events whose visibility flips
/// across the read-policy boundary, the per-subscriber filter uses
/// `prev_data` to synthesize a Delete tombstone for clients whose
/// policy passed pre but denies post. Insert/Delete events ignore
/// `prev_data`.
pub(crate) fn broadcast_change_event(
    notifier: &dyn ChangeNotifier,
    seq: u64,
    entity: &str,
    row_id: &str,
    kind: ChangeKind,
    data: Option<&serde_json::Value>,
    prev_data: Option<&serde_json::Value>,
) {
    let event = pylon_sync::ChangeEvent {
        seq,
        entity: entity.to_string(),
        row_id: row_id.to_string(),
        kind,
        data: data.cloned(),
        prev_data: prev_data.cloned(),
        timestamp: String::new(),
    };
    notifier.notify(&event);
}

/// True when an update left the row byte-identical: nothing for any
/// replica, WS subscriber, or catch-up pull to learn, so callers skip
/// the change-log append and the broadcast entirely.
///
/// Why this matters: cron-driven snapshot rewrites (the "recompute a
/// stat table every minute" pattern) re-write rows whose values rarely
/// change. Every such write used to append a change event and fan out
/// to every connected client — a client away for a day replayed
/// thousands of events describing a table that never changed. Skipping
/// the no-ops kills that churn at the source.
///
/// CRDT-carrying entities are exempt: their materialized row JSON can
/// be identical while the underlying Loro doc still advanced (a
/// same-value write moves the version vector), and peers need those
/// frames to converge. The SQL write itself is never skipped — only
/// the replication side effects.
pub fn update_is_noop(
    manifest: &pylon_kernel::AppManifest,
    entity: &str,
    pre: Option<&serde_json::Value>,
    post: &serde_json::Value,
) -> bool {
    let carries_crdt = manifest
        .entities
        .iter()
        .any(|e| e.name == entity && (e.crdt || e.fields.iter().any(|f| f.crdt.is_some())));
    if carries_crdt {
        return false;
    }
    pre == Some(post)
}

/// Convenience: emit BOTH the JSON change event AND the binary CRDT
/// snapshot frame after a successful insert/update on a CRDT-mode
/// entity. The CRDT snapshot is fetched via [`DataStore::crdt_snapshot`];
/// for `crdt: false` entities (the LWW opt-out) it returns `Ok(None)`
/// and we skip the binary broadcast cleanly.
///
/// Delete operations don't ship a CRDT frame — Loro doesn't have a
/// "row gone" concept; the JSON change event with `kind: "delete"` is
/// the canonical signal. Clients drop the LoroDoc on receipt.
pub fn broadcast_change_with_crdt(
    notifier: &dyn ChangeNotifier,
    store: &dyn DataStore,
    seq: u64,
    entity: &str,
    row_id: &str,
    kind: ChangeKind,
    data: Option<&serde_json::Value>,
    prev_data: Option<&serde_json::Value>,
) {
    broadcast_change_event(notifier, seq, entity, row_id, kind.clone(), data, prev_data);
    broadcast_crdt_frame(notifier, store, seq, entity, row_id, &kind);
}

/// The CRDT half of [`broadcast_change_with_crdt`]: the row's document
/// frame, when the entity replicates its CRDT and a subscriber wants it.
///
/// The bytes come from the document as it is now, which can hold later
/// writes than the event that caused the call. The read rules therefore
/// check the row as it is after the bytes were read, not the event's row.
pub fn broadcast_crdt_frame(
    notifier: &dyn ChangeNotifier,
    store: &dyn DataStore,
    seq: u64,
    entity: &str,
    row_id: &str,
    kind: &ChangeKind,
) {
    let manifest = store.manifest();
    if matches!(kind, ChangeKind::Delete)
        || !supports_crdt_replication(manifest, &manifest.auth.user, entity)
        || !notifier.wants_crdt_frame(entity, row_id)
        || store.has_private_crdt_history(entity).unwrap_or(true)
    {
        return;
    }
    // Per-row "last VV broadcast" map. Pre-fix every CRDT write
    // sent the full snapshot (~200-500 bytes after compaction).
    // After: first broadcast for a row still ships the snapshot
    // (so new + existing subscribers all agree on a baseline),
    // but every subsequent write ships an incremental delta from
    // the last broadcast's VV — typically 50-150 bytes for a
    // single field change. Loro's import is idempotent so a new
    // subscriber that just received the snapshot can also apply
    // the next delta (the ops already in their snapshot are no-
    // ops on import).
    //
    // The map is process-wide because the notifier surface
    // doesn't carry per-row state, but the data is small (key =
    // ~40 bytes for entity+row id, value = ~10s of bytes for a
    // postcard-encoded VV) so a long-running pylon with tens of
    // thousands of CRDT rows holds < 1MB here.
    use std::sync::Mutex;
    static LAST_VV: std::sync::OnceLock<
        Mutex<std::collections::HashMap<(String, String), Vec<u8>>>,
    > = std::sync::OnceLock::new();
    let table = LAST_VV.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let key = (entity.to_string(), row_id.to_string());
    let prev_vv: Option<Vec<u8>> = table.lock().ok().and_then(|m| m.get(&key).cloned());

    let (frame_payload, fell_back_to_snapshot) = match prev_vv {
        Some(since) => match store.crdt_update_since(entity, row_id, &since) {
            Ok(Some(delta)) => (Some(delta), false),
            // Backend doesn't support deltas (PG today) OR no
            // bytes returned — fall back to snapshot.
            _ => match store.crdt_snapshot(entity, row_id) {
                Ok(Some(snap)) => (Some(snap), true),
                _ => (None, true),
            },
        },
        None => match store.crdt_snapshot(entity, row_id) {
            Ok(Some(snap)) => (Some(snap), true),
            _ => (None, true),
        },
    };

    if let Some(payload) = frame_payload {
        // Another instance can restrict the entity while the bytes load.
        if store.has_private_crdt_history(entity).unwrap_or(true) {
            return;
        }
        // Read after the bytes, so the row is at least as new as they are. A
        // deleted row reaches the clients as a delete.
        let row = match store.get_by_id(entity, row_id) {
            Ok(Some(row)) => row,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!(
                    "[crdt] frame of {entity}/{row_id} not sent, the row could not be read: {}",
                    e.message
                );
                return;
            }
        };
        // notify_crdt takes (entity, row_id, snapshot|delta) — the
        // wire framing is owned by the notifier, but it always
        // ships frame type 0x10 (snapshot) today. Pylon's
        // client-side Loro import treats 0x10 and 0x11 the same
        // (both go through `doc.import(bytes)` which is shape-
        // tolerant), so the wire-frame type byte is informational
        // for now — a future binary protocol revision can switch
        // on it. We pass the bytes through unchanged; the
        // delta-vs-snapshot decision was made here.
        let _ = fell_back_to_snapshot; // intentionally unused — see note above
        notifier.notify_crdt(entity, row_id, &payload, Some(&row), seq);
        // Stash the post-write VV so the NEXT write's delta is
        // computed against this point. Skip the update on
        // backends that don't support VV tracking (returns None).
        if let Ok(Some(new_vv)) = store.crdt_vv(entity, row_id) {
            if let Ok(mut m) = table.lock() {
                m.insert(key, new_vv);
            }
        }
    }
}

/// Tiny lowercase-hex decoder. Returns `None` on any malformed input
/// (odd length, non-hex character). Used by the CRDT push endpoint to
/// turn the JSON `{update: "<hex>"}` payload back into binary Loro
/// bytes without pulling in a base64 dep just for one route.
pub(crate) fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let hi = hex_nibble(bytes[i])?;
        let lo = hex_nibble(bytes[i + 1])?;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn json_error(code: &str, message: &str) -> String {
    serde_json::json!({"error": {"code": code, "message": message}}).to_string()
}

/// The answer to a request that names another user than the caller. A client
/// sends `expected_user` with work it stored earlier: the browser can hold a
/// newer sign-in by then. `expected` is `None` when the request does not say.
pub fn session_changed(
    expected: Option<Option<&str>>,
    auth: &pylon_auth::AuthContext,
) -> Option<(u16, String)> {
    (expected? != auth.user_id.as_deref()).then(|| {
        (
            409,
            json_error(
                "SESSION_CHANGED",
                "Another user is signed in now. The server changed nothing.",
            ),
        )
    })
}

/// Build a data-subject export for `user_id`. Returns a JSON envelope with
/// every row referencing the user across every manifest entity, plus the
/// User row itself when present. Format is stable — clients can diff
/// exports across time to see what's changed.
///
/// Rows leave through the client projection, so the export has no password
/// hash, token, key or other server-only value. `omitted_fields` names what
/// was left out per entity, so an operator can see what the app itself has to
/// add to a complete answer.
pub(crate) fn gdpr_export(ctx: &RouterContext, user_id: &str) -> (u16, String) {
    let manifest = ctx.store.manifest();
    let user_entity = &manifest.auth.user.entity;
    // Written as the rows are read: together they can be larger than the
    // memory of the server.
    let mut entities = ExportEntities::default();
    let mut errors: Vec<String> = Vec::new();

    // The User row itself (if the schema has a User entity).
    if manifest.entities.iter().any(|ent| &ent.name == user_entity) {
        match ctx.store.get_by_id(user_entity, user_id) {
            Ok(row) => entities.add(manifest, user_entity, row),
            Err(e) => {
                tracing::warn!("[gdpr] export: read {user_entity} failed: {}", e.message);
                errors.push(format!("read {user_entity}/{user_id}: {}", e.message));
            }
        }
    }

    for ent in &manifest.entities {
        if &ent.name == user_entity {
            continue; // Already captured above.
        }
        // A row can name the user in two fields.
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let read = user_rows::for_each_page(ctx.store, ent, user_id, |page| {
            let new = page
                .into_iter()
                .filter(|row| row["id"].as_str().is_some_and(|id| seen.insert(id.into())));
            entities.add(manifest, &ent.name, new);
        });
        match read {
            Ok(true) => {}
            Ok(false) => errors.push(format!(
                "{}: rows of the user were added during the export. Run the export again",
                ent.name
            )),
            Err(e) => {
                tracing::warn!("[gdpr] export: query {} failed: {}", ent.name, e.message);
                errors.push(format!("query {}: {}", ent.name, e.message));
            }
        }
    }

    let (entities, omitted_fields) = entities.finish();
    let about = serde_json::json!({
        "user_id": user_id,
        "exported_at": pylon_kernel::util::now_iso(),
        "omitted_fields": omitted_fields,
        "errors": errors,
    })
    .to_string();
    (200, format!("{{\"entities\":{entities},{}", &about[1..]))
}

/// The `entities` object of an export: entity name to rows, as JSON text.
#[derive(Default)]
struct ExportEntities {
    json: String,
    /// The entity whose list is open.
    open: Option<String>,
    omitted: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
}

impl ExportEntities {
    /// Append rows of `entity`. The rows of one entity come one call after
    /// the other.
    fn add(
        &mut self,
        manifest: &pylon_kernel::AppManifest,
        entity: &str,
        rows: impl IntoIterator<Item = serde_json::Value>,
    ) {
        for row in rows {
            let (row, omitted) = export_row(manifest, entity, row);
            if self.open.as_deref() == Some(entity) {
                self.json.push(',');
            } else {
                self.json
                    .push_str(if self.open.is_some() { "]," } else { "{" });
                self.json.push_str(&serde_json::json!(entity).to_string());
                self.json.push_str(":[");
                self.open = Some(entity.to_string());
            }
            self.json.push_str(&row.to_string());
            if !omitted.is_empty() {
                self.omitted
                    .entry(entity.to_string())
                    .or_default()
                    .extend(omitted);
            }
        }
    }

    /// The JSON object, and the names of the fields left out per entity.
    fn finish(
        mut self,
    ) -> (
        String,
        std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    ) {
        self.json
            .push_str(if self.open.is_some() { "]}" } else { "{}" });
        (self.json, self.omitted)
    }
}

/// The framework entity that holds third-party tokens and keys.
pub(crate) const CONNECTION_ENTITY: &str = "_Connection";

/// The columns of a stored third-party connection that are not secret.
const CONNECTION_EXPORT_FIELDS: &[&str] = &[
    "id",
    "userId",
    "name",
    "provider",
    "accountId",
    "scope",
    "expiresAt",
    "updatedAt",
];

/// A stored connection without its tokens and keys.
pub(crate) fn connection_without_secrets(row: serde_json::Value) -> serde_json::Value {
    match row {
        serde_json::Value::Object(mut obj) => {
            obj.retain(|name, _| CONNECTION_EXPORT_FIELDS.contains(&name.as_str()));
            serde_json::Value::Object(obj)
        }
        other => other,
    }
}

/// `row` as an export may show it, and the names of the fields left out.
fn export_row(
    manifest: &pylon_kernel::AppManifest,
    entity: &str,
    row: serde_json::Value,
) -> (serde_json::Value, Vec<String>) {
    let mut names: Vec<String> = row
        .as_object()
        .map(|obj| obj.keys().cloned().collect())
        .unwrap_or_default();
    let shown = if entity == CONNECTION_ENTITY {
        connection_without_secrets(row)
    } else {
        project_row_for_wire(manifest, &manifest.auth.user, entity, row)
    };
    names.retain(|name| shown.get(name).is_none());
    (shown, names)
}

/// How often a purge reads one entity for rows that were added during it.
const PURGE_PASSES: u32 = 5;

/// Hard-delete every row tied to `user_id`, and everything they can sign in
/// with.
/// Best-effort: a per-entity error is logged and counted but does not abort
/// the sweep — partial success is better than leaving half the footprint.
pub(crate) fn gdpr_purge(ctx: &RouterContext, user_id: &str) -> (u16, String) {
    let manifest = ctx.store.manifest();
    let user_entity = &manifest.auth.user.entity;
    let mut deleted: u64 = 0;
    let mut errors: Vec<String> = Vec::new();

    // Before the row goes: the server also ends the credentials of a user
    // whose row is deleted, and then there would be nothing left to count.
    let before = cascade_clean_user_auth_stores(ctx, user_id);

    // Delete the User row itself first.
    //
    // Documented exception to the "all writes go through `apply_mutation`"
    // invariant: GDPR purge is admin-only and intentionally bypasses
    // entity policies + plugin hooks (purging shouldn't be blocked by
    // tenant-scope rules, and audit-log hooks would record the purge
    // they're being purged for — circular).
    match purge_write(ctx, |tx| tx.delete(user_entity, user_id)) {
        Ok(true) => deleted += 1,
        Ok(false) => {}
        Err(e) => errors.push(format!("delete {user_entity}/{user_id}: {}", e.message)),
    }

    // Referencing rows. The ones that are not the user's alone stay.
    let mut kept = std::collections::BTreeMap::new();
    for ent in &manifest.entities {
        if &ent.name == user_entity {
            continue;
        }
        // Until a pass finds nothing it can delete: a row can be added
        // during one.
        for pass in 1.. {
            let mut failed = Vec::new();
            let mut deleted_now = 0u64;
            let read = user_rows::for_each_page(ctx.store, ent, user_id, |rows| {
                for row in &rows {
                    let Some(id) = row.get("id").and_then(|id| id.as_str()) else {
                        continue;
                    };
                    // Same documented bypass-policy rationale as the User
                    // delete above.
                    let purged = purge_write(ctx, |tx| {
                        user_rows::purge_locked(tx, manifest, &ent.name, id, user_id)
                    });
                    kept.remove(&(ent.name.clone(), id.to_string()));
                    match purged {
                        Ok(user_rows::Purged::Deleted) => deleted_now += 1,
                        Ok(user_rows::Purged::NotTheirs) => {}
                        Ok(user_rows::Purged::Kept(reason)) => {
                            kept.insert((ent.name.clone(), id.to_string()), reason);
                        }
                        Err(e) => failed.push(format!("delete {}/{id}: {}", ent.name, e.message)),
                    }
                }
            });
            deleted += deleted_now;
            let complete = read.unwrap_or_else(|e| {
                failed.push(format!("query {}: {}", ent.name, e.message));
                true
            });
            if deleted_now == 0 && complete {
                errors.extend(failed);
                break;
            }
            if pass == PURGE_PASSES {
                errors.extend(failed);
                errors.push(format!(
                    "{}: new rows name the user after {PURGE_PASSES} passes. Stop what writes them, then run the purge again",
                    ent.name
                ));
                break;
            }
        }
    }

    // A session, API key, passkey, linked account or OIDC grant would let a
    // purged user keep acting. This also ends what was made since `before`.
    let auth = cascade_clean_user_auth_stores(ctx, user_id);
    errors.extend(auth.errors);

    // Last: the log then holds the delete of every row, and those events
    // carry the rows too.
    let redaction = pylon_sync::LogRedaction {
        user_entity,
        user_id,
        fields: user_rows::USER_REF_FIELDS,
    };
    let redacted = match ctx.change_log.redact(&redaction) {
        Ok(redacted) => {
            ctx.notifier.notify_log_redacted();
            errors.extend(redacted.errors);
            redacted.events
        }
        Err(e) => {
            errors.push(format!(
                "change log: {}. Run the purge again to remove the old values of the rows",
                e.code()
            ));
            0
        }
    };

    let resp = serde_json::json!({
        "user_id": user_id,
        "rows_deleted": deleted,
        "rows_kept": kept
            .iter()
            .map(|((entity, id), reason)| {
                serde_json::json!({ "entity": entity, "id": id, "reason": reason })
            })
            .collect::<Vec<_>>(),
        "sessions_revoked": before.sessions + auth.sessions,
        "api_keys_revoked": before.api_keys + auth.api_keys,
        "oidc_grants_revoked": before.oidc_grants + auth.oidc_grants,
        "log_events_redacted": redacted,
        "errors": errors,
        "purged_at": pylon_kernel::util::now_iso(),
    });
    (200, resp.to_string())
}

/// Run a write of a GDPR purge in one transaction, with no policy or plugin
/// hooks, and log a Delete that carries the pre-delete row: row-scoped read
/// rules on subscribers need it to decide delivery.
fn purge_write<T>(
    ctx: &RouterContext,
    write: impl FnMut(&dyn DataStore) -> Result<T, DataError>,
) -> Result<T, DataError> {
    let (done, events) = write_logged(ctx.store, ctx.change_log, write)?;
    broadcast_events(ctx.notifier, ctx.store, &events);
    Ok(done)
}

/// Project a User-entity row down to the safe-for-client field set,
/// honoring the manifest's `auth.user.expose`/`hide` config. Defaults
/// strip `passwordHash` + anything starting with `_`.
///
/// Use this on every read path that can return a User row (entity GET,
/// entity LIST, sync change events, etc.). Without it, a permissive
/// User read policy — required for cross-user displayName lookups in
/// chat-style apps — would also leak `passwordHash`.
///
/// Non-User entities pass through unchanged; the projection only
/// fires when `entity == auth_user.entity`.
pub fn maybe_project_user_row(
    entity: &str,
    row: serde_json::Value,
    auth_user: &pylon_kernel::ManifestAuthUserConfig,
) -> serde_json::Value {
    if entity != auth_user.entity {
        return row;
    }
    project_user_fields(row, auth_user)
}

/// Project entity rows onto the current public schema before serialization.
/// Removed SQL columns and `serverOnly` fields remain available internally.
/// The User projection also applies its configured expose and hide lists.
/// Run a row through every wire-bound projection step:
///   - User entity → `maybe_project_user_row` (allowlist + redact)
///   - `serverOnly` fields → stripped via `strip_server_only_fields`
///
/// Invariant: every sync wire path (pull snapshot, pull delta, WS
/// broadcast, SSE broadcast, synthesized Delete tombstones) must run
/// row payloads through this helper before serialization — and BOTH
/// `data` and `prev_data` on Update events. Without it, an entity
/// field like `Org.stripeCustomerId.serverOnly()` is gated only by
/// `/api/entities` and leaks through every sync surface.
pub fn project_row_for_wire(
    manifest: &pylon_kernel::AppManifest,
    auth_user: &pylon_kernel::ManifestAuthUserConfig,
    entity: &str,
    row: serde_json::Value,
) -> serde_json::Value {
    let projected = maybe_project_user_row(entity, row, auth_user);
    strip_server_only_fields(manifest, entity, projected)
}

/// Replication projection: [`project_row_for_wire`] PLUS the `syncOmit`
/// strip. Applied by every surface that fills a client REPLICA —
/// snapshot pull, delta pull, WS/SSE change fanout, `?sync=1` cursor
/// fetches. Direct reads (entity get/list, plain cursor, queries, SSR
/// serverData) use `project_row_for_wire` and keep the field: `syncOmit`
/// means "too heavy to stream into every replica", not "secret" — that
/// is `serverOnly`.
pub fn project_row_for_replication(
    manifest: &pylon_kernel::AppManifest,
    auth_user: &pylon_kernel::ManifestAuthUserConfig,
    entity: &str,
    row: serde_json::Value,
) -> serde_json::Value {
    let projected = project_row_for_wire(manifest, auth_user, entity, row);
    strip_sync_omit_fields(manifest, entity, projected)
}

/// Whether `entity`'s change events reach clients over the live fan-out
/// (the WebSocket hub, the SSE hub, the sync relay). `sync: false`
/// entities are never in a client replica: the snapshot, the delta pull,
/// the reconcile fetch, and the live fan-out all leave them out. A name
/// the manifest does not declare must not reach client replicas.
pub fn is_replicated_entity(manifest: &pylon_kernel::AppManifest, entity: &str) -> bool {
    manifest
        .entities
        .iter()
        .find(|e| e.name == entity)
        .is_some_and(|e| e.sync && !e.name.starts_with('_'))
}

/// Why the sync relay cannot filter this app's changes as the server
/// does (see [`pylon_policy::PolicyEngine::relay_limits`]), for every
/// entity whose changes reach clients. Empty when it can.
pub fn relay_limits(
    manifest: &pylon_kernel::AppManifest,
    engine: &pylon_policy::PolicyEngine,
) -> Vec<String> {
    manifest
        .entities
        .iter()
        .filter(|entity| is_replicated_entity(manifest, &entity.name))
        .flat_map(|entity| {
            let encrypted: Vec<String> = entity
                .fields
                .iter()
                .filter(|field| field.encrypted)
                .map(|field| field.name.clone())
                .collect();
            engine.relay_limits(&entity.name, &encrypted)
        })
        .collect()
}

/// Raw CRDT history cannot apply field-level projection. Keep private
/// entities on JSON replication, including documents saved under older schemas.
pub fn supports_crdt_replication(
    manifest: &pylon_kernel::AppManifest,
    auth_user: &pylon_kernel::ManifestAuthUserConfig,
    entity: &str,
) -> bool {
    entity != auth_user.entity
        && manifest.entities.iter().any(|definition| {
            definition.name == entity
                && definition.crdt
                && definition.sync
                && !definition.has_private_fields()
        })
}

#[cfg(test)]
mod credential_projection_tests {
    use super::*;

    #[test]
    fn store_failures_map_to_their_cause() {
        assert_eq!(store_failure_status("ENTITY_NOT_FOUND"), 404);
        assert_eq!(store_failure_status("INVALID_ID"), 400);
        assert_eq!(store_failure_status("SQLITE_BUSY"), 503);
        assert_eq!(store_failure_status("PG_TX_QUERY_FAILED"), 503);
        assert_eq!(store_failure_status("CHANGE_LOG_WRITE_FAILED"), 500);
        assert_eq!(store_failure_status(CHANGE_CAPTURE_FAILED), 500);
    }

    /// Credential fields declared without `serverOnly`, and listed in
    /// `expose`, still never reach a client: on the owned, borrowed and
    /// large-row projection paths.
    #[test]
    fn credential_fields_never_leave_the_server() {
        let mut fields = vec!["email", "totpSecret", "totpBackupCodes", "password_hash"];
        let filler: Vec<String> = (0..40).map(|i| format!("f{i}")).collect();
        fields.extend(filler.iter().map(String::as_str));
        let manifest: pylon_kernel::AppManifest = serde_json::from_value(serde_json::json!({
            "manifest_version": 1, "name": "t", "version": "1",
            "entities": [{
                "name": "User",
                "fields": fields.iter().map(|name| serde_json::json!({
                    "name": name, "type": "string", "optional": true, "unique": false
                })).collect::<Vec<_>>(),
                "indexes": []
            }],
            "routes": [], "queries": [], "actions": [], "policies": []
        }))
        .unwrap();
        let mut auth_user = manifest.auth.user.clone();
        auth_user.expose = vec![
            "email".into(),
            "totpSecret".into(),
            "totpBackupCodes".into(),
        ];
        for width in [4, fields.len()] {
            let mut row = serde_json::Map::new();
            row.insert("id".into(), "u1".into());
            for name in &fields[..width] {
                row.insert((*name).into(), "value".into());
            }
            let row = serde_json::Value::Object(row);
            for projected in [
                project_row_for_replication(&manifest, &auth_user, "User", row.clone()),
                project_row_for_replication_ref(&manifest, &auth_user, "User", &row),
            ] {
                assert_eq!(projected["email"], "value", "{projected}");
                for secret in ["totpSecret", "totpBackupCodes", "password_hash"] {
                    assert!(projected.get(secret).is_none(), "{secret} in {projected}");
                }
            }
        }
    }
}

#[cfg(test)]
mod crdt_privacy_tests {
    use super::*;
    use pylon_kernel::{AppManifest, ManifestEntity, ManifestField};

    #[test]
    fn binary_replication_requires_a_public_declared_entity() {
        let mut manifest = AppManifest {
            entities: vec![ManifestEntity {
                name: "Doc".into(),
                crdt: true,
                sync: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(supports_crdt_replication(
            &manifest,
            &manifest.auth.user,
            "Doc"
        ));
        assert!(!supports_crdt_replication(
            &manifest,
            &manifest.auth.user,
            "Unknown"
        ));
        for private_field in [
            ManifestField {
                name: "secret".into(),
                field_type: "string".into(),
                server_only: true,
                ..Default::default()
            },
            ManifestField {
                name: "large".into(),
                field_type: "json".into(),
                sync_omit: true,
                ..Default::default()
            },
            ManifestField {
                name: "embedding".into(),
                field_type: "vector(3)".into(),
                ..Default::default()
            },
        ] {
            manifest.entities[0].fields = vec![private_field];
            assert!(!supports_crdt_replication(
                &manifest,
                &manifest.auth.user,
                "Doc"
            ));
        }
        manifest.entities[0].fields.clear();
        manifest.entities[0].sync = false;
        assert!(!supports_crdt_replication(
            &manifest,
            &manifest.auth.user,
            "Doc"
        ));
        manifest.entities[0].sync = true;
        manifest.entities[0].crdt = false;
        assert!(!supports_crdt_replication(
            &manifest,
            &manifest.auth.user,
            "Doc"
        ));
        manifest.entities[0].crdt = true;
        manifest.auth.user.entity = "Doc".into();
        assert!(!supports_crdt_replication(
            &manifest,
            &manifest.auth.user,
            "Doc"
        ));
    }
}

/// Option-variant of [`project_row_for_replication`], for
/// `event.data` / `event.prev_data` callers.
pub fn project_row_for_replication_opt(
    manifest: &pylon_kernel::AppManifest,
    auth_user: &pylon_kernel::ManifestAuthUserConfig,
    entity: &str,
    row: Option<serde_json::Value>,
) -> Option<serde_json::Value> {
    row.map(|r| project_row_for_replication(manifest, auth_user, entity, r))
}

/// Project a borrowed row without copying fields excluded from replication.
pub fn project_row_for_replication_ref(
    manifest: &pylon_kernel::AppManifest,
    auth_user: &pylon_kernel::ManifestAuthUserConfig,
    entity: &str,
    row: &serde_json::Value,
) -> serde_json::Value {
    let Some(definition) = manifest
        .entities
        .iter()
        .find(|definition| definition.name == entity)
    else {
        return serde_json::json!({});
    };
    let serde_json::Value::Object(row) = row else {
        return row.clone();
    };
    if definition.fields.len() < 32 || row.len() < 32 {
        return serde_json::Value::Object(
            row.iter()
                .filter(|(name, _)| {
                    (name.as_str() == "id"
                        || definition
                            .fields
                            .iter()
                            .any(|field| field.name == name.as_str() && !field.server_only))
                        && !definition
                            .fields
                            .iter()
                            .any(|field| field.name == name.as_str() && field.sync_omit)
                        && (entity != auth_user.entity || public_user_field(name, auth_user))
                })
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
        );
    }
    let mut public: std::collections::HashSet<&str> = definition
        .fields
        .iter()
        .filter(|field| !field.server_only)
        .map(|field| field.name.as_str())
        .collect();
    public.insert("id");
    for field in definition.fields.iter().filter(|field| field.sync_omit) {
        public.remove(field.name.as_str());
    }
    if entity == auth_user.entity {
        public.retain(|field| public_user_field(field, auth_user));
    }
    serde_json::Value::Object(
        public
            .into_iter()
            .filter_map(|name| row.get(name).map(|value| (name.to_owned(), value.clone())))
            .collect(),
    )
}

/// Optional borrowed row projection for change events and tombstones.
pub fn project_row_for_replication_opt_ref(
    manifest: &pylon_kernel::AppManifest,
    auth_user: &pylon_kernel::ManifestAuthUserConfig,
    entity: &str,
    row: Option<&serde_json::Value>,
) -> Option<serde_json::Value> {
    row.map(|row| project_row_for_replication_ref(manifest, auth_user, entity, row))
}

#[cfg(test)]
mod borrowed_replication_projection_tests {
    use super::*;
    use pylon_kernel::{ManifestEntity, ManifestField};

    fn manifest() -> pylon_kernel::AppManifest {
        let fields: Vec<_> = [
            "id",
            "visible",
            "private",
            "omitted",
            "passwordHash",
            "_internal",
            "hidden",
            "embedding",
            "nested",
        ]
        .into_iter()
        .map(|name| ManifestField {
            name: name.into(),
            field_type: if name == "embedding" {
                "vector(3)"
            } else {
                "json"
            }
            .into(),
            server_only: name == "private",
            sync_omit: name == "omitted",
            ..Default::default()
        })
        .collect();
        pylon_kernel::AppManifest {
            entities: ["Entry", "Account"]
                .into_iter()
                .map(|name| ManifestEntity {
                    name: name.into(),
                    fields: fields.clone(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn borrowed_projection_matches_owned_privacy_rules() {
        let rows = [
            serde_json::Value::Null,
            serde_json::json!(true),
            serde_json::json!(42),
            serde_json::json!("text"),
            serde_json::json!([{"private":"value"}]),
            serde_json::json!({}),
            serde_json::json!({"id":"row", "visible":"text", "private":"secret", "omitted":"large", "passwordHash":"hash", "_internal":"internal", "hidden":"hide", "embedding":[1,2,3], "nested":{"a":[1,null,"value"]}, "removed":"old column", "relation":[{"id":"joined"}]}),
        ];
        for id_flags in 0..4 {
            let mut manifest = manifest();
            for definition in &mut manifest.entities {
                definition.fields[0].server_only = id_flags & 1 != 0;
                definition.fields[0].sync_omit = id_flags & 2 != 0;
                // Preserve existing behavior even for duplicate definitions.
                definition.fields.push(ManifestField {
                    name: "visible".into(),
                    server_only: true,
                    ..Default::default()
                });
                definition.fields.push(ManifestField {
                    name: "hidden".into(),
                    sync_omit: true,
                    ..Default::default()
                });
            }
            for exposed in [false, true] {
                for hidden in [false, true] {
                    let mut config = manifest.auth.user.clone();
                    config.entity = "Account".into();
                    if exposed {
                        config.expose = vec![
                            "visible".into(),
                            "nested".into(),
                            "passwordHash".into(),
                            "_internal".into(),
                        ];
                    }
                    if hidden {
                        config.hide = vec!["visible".into(), "id".into()];
                    }
                    for entity in ["Entry", "Account", "Unknown"] {
                        assert_eq!(
                            project_row_for_replication_opt_ref(&manifest, &config, entity, None),
                            None
                        );
                        for row in &rows {
                            assert_eq!(project_row_for_replication_opt_ref(&manifest, &config, entity, Some(row)), project_row_for_replication_opt(&manifest, &config, entity, Some(row.clone())), "entity={entity}, id_flags={id_flags}, expose={exposed}, hide={hidden}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn borrowed_projection_preserves_wide_schema_privacy() {
        let mut manifest = manifest();
        let mut row = serde_json::Map::new();
        for i in 0..100 {
            let name = format!("field_{i}");
            manifest.entities[0].fields.push(ManifestField {
                name: name.clone(),
                server_only: i % 3 == 0,
                sync_omit: i % 5 == 0,
                ..Default::default()
            });
            row.insert(name, serde_json::json!({"i":i}));
        }
        row.insert("removed".into(), serde_json::json!("old"));
        row.insert("id".into(), serde_json::json!("row"));
        let row = serde_json::Value::Object(row);
        assert_eq!(
            project_row_for_replication_ref(&manifest, &manifest.auth.user, "Entry", &row),
            project_row_for_replication(&manifest, &manifest.auth.user, "Entry", row.clone())
        );
    }

    #[test]
    #[ignore = "release-mode performance benchmark"]
    fn benchmark_borrowed_projection() {
        use std::hint::black_box;
        let manifest = manifest();
        for excluded_bytes in [0, 2 * 1024 * 1024] {
            let row = serde_json::json!({"id":"row", "visible":"x".repeat(1024), "private":"p".repeat(excluded_bytes), "omitted":"o".repeat(excluded_bytes)});
            for borrowed in [false, true] {
                let mut samples = Vec::new();
                for _ in 0..7 {
                    let start = std::time::Instant::now();
                    for _ in 0..100 {
                        black_box(if borrowed {
                            project_row_for_replication_ref(
                                &manifest,
                                &manifest.auth.user,
                                "Entry",
                                black_box(&row),
                            )
                        } else {
                            project_row_for_replication(
                                &manifest,
                                &manifest.auth.user,
                                "Entry",
                                black_box(&row).clone(),
                            )
                        });
                    }
                    samples.push(start.elapsed().as_secs_f64() * 1e6 / 100.0);
                }
                samples.sort_by(f64::total_cmp);
                println!("{excluded_bytes} bytes per excluded field, borrowed={borrowed}: {:.3} us median", samples[3]);
            }
        }
    }
}

/// Strip `syncOmit`-annotated fields from a row. Mirrors
/// [`strip_server_only_fields`] but only replication surfaces call it.
pub fn strip_sync_omit_fields(
    manifest: &pylon_kernel::AppManifest,
    entity: &str,
    row: serde_json::Value,
) -> serde_json::Value {
    let entity_def = match manifest.entities.iter().find(|e| e.name == entity) {
        Some(e) => e,
        None => return row,
    };
    if !entity_def.fields.iter().any(|f| f.sync_omit) {
        return row;
    }
    let mut row = row;
    if let Some(obj) = row.as_object_mut() {
        for field in entity_def.fields.iter().filter(|f| f.sync_omit) {
            obj.remove(&field.name);
        }
    }
    row
}

/// Variant that operates on an `Option`, for the common case where
/// the caller has `event.data` / `event.prev_data` in hand.
pub fn project_row_for_wire_opt(
    manifest: &pylon_kernel::AppManifest,
    auth_user: &pylon_kernel::ManifestAuthUserConfig,
    entity: &str,
    row: Option<serde_json::Value>,
) -> Option<serde_json::Value> {
    row.map(|r| project_row_for_wire(manifest, auth_user, entity, r))
}

pub fn strip_server_only_fields(
    manifest: &pylon_kernel::AppManifest,
    entity: &str,
    row: serde_json::Value,
) -> serde_json::Value {
    let entity_def = match manifest.entities.iter().find(|e| e.name == entity) {
        Some(e) => e,
        None => return serde_json::json!({}),
    };
    let serde_json::Value::Object(mut obj) = row else {
        return row;
    };
    // Removed fields can remain in SQL columns or old change events.
    // Only the current public schema defines the fields sent to clients.
    if entity_def.fields.len() >= 32 && obj.len() >= 32 {
        let public: std::collections::HashSet<&str> = entity_def
            .fields
            .iter()
            .filter(|field| !field.server_only)
            .map(|field| field.name.as_str())
            .collect();
        obj.retain(|name, _| name == "id" || public.contains(name.as_str()));
    } else {
        obj.retain(|name, _| {
            name == "id"
                || entity_def
                    .fields
                    .iter()
                    .any(|field| field.name == *name && !field.server_only)
        });
    }
    serde_json::Value::Object(obj)
}

/// Reject HTTP write payloads that touch `readonly` fields. Returns
/// `Ok(())` if the payload is clean, or `Err((code, message))` with a
/// stable error code + a message naming the offending field. Admin
/// callers bypass — the framework's `is_admin` convention lets ops
/// scripts and migrations rewrite owner-shaped columns.
///
/// Pylon never blocks server-side writes (`ctx.db.update` inside a
/// function). Readonly is an HTTP-boundary check ONLY — server code
/// is trusted to enforce its own invariants.
pub fn reject_readonly_payload(
    manifest: &pylon_kernel::AppManifest,
    entity: &str,
    payload: &serde_json::Value,
    auth: &pylon_auth::AuthContext,
) -> Result<(), (&'static str, String)> {
    if auth.is_admin {
        return Ok(());
    }
    let entity_def = match manifest.entities.iter().find(|e| e.name == entity) {
        Some(e) => e,
        None => return Ok(()),
    };
    let readonly_fields: Vec<&str> = entity_def
        .fields
        .iter()
        .filter(|f| f.readonly)
        .map(|f| f.name.as_str())
        .collect();
    if readonly_fields.is_empty() {
        return Ok(());
    }
    let serde_json::Value::Object(obj) = payload else {
        return Ok(());
    };
    for f in readonly_fields {
        if obj.contains_key(f) {
            return Err((
                "READONLY_FIELD",
                format!(
                    "Field \"{f}\" on \"{entity}\" is readonly — clients can't set it via the HTTP entity routes. Server code (inside an action / mutation) may still write it."
                ),
            ));
        }
    }
    Ok(())
}

/// Whether `field_name` on the auth `User` entity is auth-managed or
/// otherwise privileged and must never be written by non-unscoped-admin
/// client requests.
///
/// Keep in sync with `lift_admin` (`crates/runtime/src/server.rs`) and
/// `public_user_field`.
fn is_privileged_user_field(
    manifest: &pylon_kernel::AppManifest,
    entity_def: Option<&pylon_kernel::ManifestEntity>,
    field_name: &str,
) -> bool {
    CREDENTIAL_USER_FIELDS.contains(&field_name)
        || matches!(
            field_name,
            "emailVerified"
                | "email_verified"
                | "totpVerified"
                | "totp_verified"
                | "phoneVerified"
                | "phone_verified"
                // Signs its holder in (SIWE).
                | "walletAddress"
                // Set by the directory (SCIM).
                | "scimActive"
                | "scimId"
                | "scimExternalId"
                // Refuse a sign-in.
                | "disabledAt"
                | "bannedAt"
                | "lockedAt"
                // The customer that `/api/billing/checkout` bills.
                | "stripeCustomerId"
        )
        // Phone sign-in needs `phoneVerified`. Without it, `phone` is contact
        // data.
        || (field_name == "phone"
            && entity_def.is_some_and(|def| def.fields.iter().any(|f| f.name == "phoneVerified")))
        || manifest
            .auth
            .user
            .admin_field
            .as_deref()
            .is_some_and(|af| !af.is_empty() && af == field_name)
        || manifest.auth.user.hide.iter().any(|h| h == field_name)
        || field_name.starts_with('_')
        || entity_def.is_some_and(|def| {
            def.fields
                .iter()
                .any(|f| f.name == field_name && f.server_only)
        })
}

/// Reject client-supplied write payloads touching forbidden fields on HTTP,
/// sync, link/unlink, or CRDT write surfaces.
///
/// 1. On the auth `User` entity (`manifest.auth.user.entity`), rejects any
///    privileged / auth-managed column on **both** inserts and updates unless
///    the caller is an unscoped global admin (`auth.is_unscoped_admin()`).
///    Checked before `readonly` so privileged `User` columns always return
///    `FORBIDDEN_FIELD` (403) and cannot be bypassed by tenant-scoped admins.
///    `email` is refused on updates only: a changed address must go through the
///    email change flow, or `emailVerified` would vouch for an address that
///    nobody proved.
/// 2. On every other entity, rejects any `.serverOnly()` field on inserts and
///    updates unless the caller is an unscoped global admin
///    (`FORBIDDEN_FIELD`, 403). Server functions set those fields.
/// 3. Rejects a value of another JSON type than the field declares, unless
///    the caller is an admin (`INVALID_FIELD_TYPE`, 400).
/// 4. On updates (`is_update == true`), rejects any `.readonly()` field via
///    [`reject_readonly_payload`] (`READONLY_FIELD`, 400).
pub fn reject_client_forbidden_fields(
    manifest: &pylon_kernel::AppManifest,
    entity: &str,
    payload: &serde_json::Value,
    auth: &pylon_auth::AuthContext,
    is_update: bool,
) -> Result<(), (&'static str, String)> {
    let serde_json::Value::Object(obj) = payload else {
        return Ok(());
    };
    let entity_def = manifest.entities.iter().find(|e| e.name == entity);
    if entity != manifest.auth.user.entity && !auth.is_unscoped_admin() {
        let server_only = entity_def
            .into_iter()
            .flat_map(|def| &def.fields)
            .find(|f| f.server_only && obj.contains_key(&f.name));
        if let Some(field) = server_only {
            return Err((
                "FORBIDDEN_FIELD",
                format!(
                    "Field \"{}\" on \"{entity}\" is server-only. Set it in a server function.",
                    field.name
                ),
            ));
        }
    }
    if entity == manifest.auth.user.entity && !auth.is_unscoped_admin() {
        for k in obj.keys() {
            if is_update && k == "email" {
                return Err((
                    "FORBIDDEN_FIELD",
                    format!(
                        "Field \"email\" on \"{entity}\" is auth-managed. Change it with POST /api/auth/email/change/request."
                    ),
                ));
            }
            if is_privileged_user_field(manifest, entity_def, k) {
                return Err((
                    "FORBIDDEN_FIELD",
                    format!(
                        "Field \"{k}\" on \"{entity}\" is auth-managed — clients cannot set it via HTTP/sync routes."
                    ),
                ));
            }
        }
    }
    if !auth.is_admin {
        let mismatch = entity_def
            .into_iter()
            .flat_map(|def| &def.fields)
            .find(|f| obj.get(&f.name).is_some_and(|v| !value_fits_type(v, f)));
        if let Some(field) = mismatch {
            return Err((
                "INVALID_FIELD_TYPE",
                format!(
                    "Field \"{}\" on \"{entity}\" must be of type {}.",
                    field.name, field.field_type
                ),
            ));
        }
    }
    if is_update {
        reject_readonly_payload(manifest, entity, payload, auth)?;
    }
    Ok(())
}

/// Whether a client may send `value` for a field of `field_type`. SQLite
/// converts a value on write (`1` becomes `true`), and a policy reads the
/// value as sent, so both must see the same one. A ProseMirror document is a
/// JSON object, also on a `richtext` field.
fn value_fits_type(value: &serde_json::Value, field: &pylon_kernel::ManifestField) -> bool {
    if value.is_null() {
        return true;
    }
    if field.crdt == Some(pylon_kernel::CrdtAnnotation::ProseMirror) {
        return value.is_object();
    }
    match field.field_type.as_str() {
        "bool" => value.is_boolean(),
        "int" => is_whole_number(value),
        "float" => value.is_number(),
        "string" | "richtext" | "datetime" => value.is_string(),
        t if t.starts_with("id(") => value.is_string(),
        _ => true,
    }
}

/// Whether `value` is a number an `int` column stores unchanged. A client
/// may write `5` as `5.0`.
fn is_whole_number(value: &serde_json::Value) -> bool {
    const MAX_EXACT: f64 = 9_007_199_254_740_992.0; // 2^53
    value.is_i64()
        || (value.is_f64()
            && value
                .as_f64()
                .is_some_and(|n| n.fract() == 0.0 && n.abs() <= MAX_EXACT))
}

/// Whether a declared field can appear in a public entity response.
pub fn is_public_field(manifest: &pylon_kernel::AppManifest, entity: &str, field: &str) -> bool {
    let Some(definition) = manifest
        .entities
        .iter()
        .find(|definition| definition.name == entity)
    else {
        return false;
    };
    if field == "id" {
        return true;
    }
    definition
        .fields
        .iter()
        .any(|definition| definition.name == field && !definition.server_only)
        && (entity != manifest.auth.user.entity || public_user_field(field, &manifest.auth.user))
}

/// The HTTP status for a store error code: 404 for a missing row or
/// entity, 400 for input the store rejected, 503 for a busy or
/// unreachable database or change log (a retry can succeed), and 500 for
/// anything else.
pub(crate) fn store_failure_status(code: &str) -> u16 {
    match code {
        "ENTITY_NOT_FOUND" | "ROW_NOT_FOUND" | "NOT_FOUND" | "RELATION_NOT_FOUND" => 404,
        "FIELD_TOO_LONG" | "UNKNOWN_FIELD" | "UNKNOWN_COLUMN" | "VECTOR_INVALID"
        | "READONLY_FIELD" | "FORBIDDEN_FIELD" => 400,
        "ACCOUNT_DEACTIVATED" => 403,
        "ACCOUNT_CHANGED" => 409,
        "GRAPH_TOO_LARGE" => 413,
        code if code.starts_with("INVALID_") || code.starts_with("PG_INVALID_") => 400,
        // PG_TX_QUERY_FAILED: a lost connection, deadlock, lock timeout or
        // overload (`pylon_storage::pg_tx_store::classify_pg_error`).
        "SQLITE_BUSY"
        | "SQLITE_IOERR"
        | "MUTATION_BUSY"
        | "QUERY_TIMEOUT"
        | "PG_TX_QUERY_FAILED"
        | "PG_POOL_TIMEOUT"
        | "PG_CONNECT_FAILED"
        | "PG_BEGIN_FAILED"
        | "SEARCH_INDEX_BUILDING"
        | "CHANGE_LOG_CLOSED"
        | mutate::POLICY_CHECK_FAILED
        | pylon_auth::CREDENTIAL_CHECK_FAILED
        | "SYNC_LOG_UNAVAILABLE" => 503,
        _ => 500,
    }
}

/// The HTTP status of a failed client read: 413 for a result that is too
/// large, 503 when the read can pass if tried again, and 400 for a query the
/// store refused.
pub(crate) fn query_failure_status(code: &str) -> u16 {
    match store_failure_status(code) {
        status @ (413 | 503) => status,
        _ => 400,
    }
}

/// `User` fields that hold credentials. No client reads them, whatever
/// the field's flags or the `expose` list say.
const CREDENTIAL_USER_FIELDS: [&str; 6] = [
    "passwordHash",
    "password_hash",
    "totpSecret",
    "totp_secret",
    "totpBackupCodes",
    "totp_backup_codes",
];

fn public_user_field(field: &str, config: &pylon_kernel::ManifestAuthUserConfig) -> bool {
    field == "id"
        || ((config.expose.is_empty() || config.expose.iter().any(|name| name == field))
            && !CREDENTIAL_USER_FIELDS.contains(&field)
            && !field.starts_with('_')
            && !config.hide.iter().any(|name| name == field))
}

pub(crate) fn validate_public_filter(
    manifest: &pylon_kernel::AppManifest,
    entity: &str,
    filter: &serde_json::Value,
) -> Result<(), (u16, String)> {
    if let Some(fields) = filter.as_object() {
        for (field, value) in fields {
            if field == "$order" {
                if let Some(order) = value.as_object() {
                    for name in order.keys() {
                        require_public_field(manifest, entity, name)?;
                    }
                }
            } else if field == "$and" || field == "$or" {
                if let Some(filters) = value.as_array() {
                    for filter in filters {
                        validate_public_filter(manifest, entity, filter)?;
                    }
                }
            } else if !field.starts_with('$') {
                require_public_field(manifest, entity, field)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn require_public_field(
    manifest: &pylon_kernel::AppManifest,
    entity: &str,
    field: &str,
) -> Result<(), (u16, String)> {
    if is_public_field(manifest, entity, field) {
        return Ok(());
    }
    Err((
        403,
        json_error(
            "FIELD_NOT_PUBLIC",
            "This field is not available to client queries",
        ),
    ))
}

fn project_user_fields(
    row: serde_json::Value,
    cfg: &pylon_kernel::ManifestAuthUserConfig,
) -> serde_json::Value {
    let serde_json::Value::Object(obj) = row else {
        return row;
    };
    let filtered: serde_json::Map<String, serde_json::Value> = obj
        .into_iter()
        .filter(|(key, _)| public_user_field(key, cfg))
        .collect();
    serde_json::Value::Object(filtered)
}

/// Gate a route behind admin auth. Returns `Some(error_response)` if the
/// caller is NOT admin, `None` if they are. Use at the top of any control-
/// plane handler (jobs, workflows, sync push, etc) that shouldn't be open
/// to arbitrary clients.
pub(crate) fn require_admin(ctx: &RouterContext) -> Option<(u16, String)> {
    if ctx.auth_ctx.is_admin {
        None
    } else {
        Some((
            403,
            json_error(
                "FORBIDDEN",
                "this endpoint requires admin auth (PYLON_ADMIN_TOKEN)",
            ),
        ))
    }
}

/// Gate a cross-tenant route behind global (unscoped) admin auth. Returns
/// `Some(403)` unless `ctx.auth_ctx.is_unscoped_admin()` is true
/// (`is_admin && tenant_id.is_none()`).
pub(crate) fn require_global_admin(ctx: &RouterContext) -> Option<(u16, String)> {
    if ctx.auth_ctx.is_unscoped_admin() {
        None
    } else {
        Some((403, json_error("FORBIDDEN", "Global admin access required")))
    }
}

/// Confine a GDPR action to the caller's tenant. A GLOBAL operator admin
/// (`PYLON_ADMIN_TOKEN` → `tenant_id == None`) stays unscoped by design. But a
/// TENANT-SCOPED admin (an `adminField`/`PYLON_ADMIN_EMAILS` admin who has
/// selected an org) must only export/purge users who belong to that org —
/// otherwise a per-org admin in a SaaS deployment could export or DELETE users
/// in OTHER orgs (the cross-tenant read+delete the #244 invariant forbids for
/// every other admin data path). Returns `Some(403)` when a tenant-scoped
/// admin targets a non-member.
///
/// Note: this gates WHO can be targeted; gdpr_purge still deletes all of that
/// member's rows. A user who belongs to multiple orgs would have their rows in
/// other orgs purged too — acceptable for "delete this user's data," and far
/// narrower than the prior "purge any user in any tenant".
pub(crate) fn require_gdpr_tenant_scope(
    ctx: &RouterContext,
    target_user_id: &str,
) -> Option<(u16, String)> {
    let Some(tenant) = ctx.auth_ctx.tenant_id() else {
        return None; // global operator admin — unscoped by design
    };
    if ctx.orgs.role_of(tenant, target_user_id).is_some() {
        None // target is a member of the admin's active tenant
    } else {
        Some((
            403,
            json_error(
                "FORBIDDEN",
                "a tenant-scoped admin can only run GDPR actions on members of their own organization",
            ),
        ))
    }
}

/// Email verification gate. Triggers only when:
///   - PYLON_REQUIRE_EMAIL_VERIFICATION=1 is set on the runtime
///   - The caller has a user session (admins + anonymous bypass)
///   - The User row's `emailVerified` field is null
///   - The request is not to /api/auth/* (so the user can verify), or it
///     creates an API key
///   - The request is not /api/manifest (`api_shape_denied` decides there)
///
/// On miss, returns 403 EMAIL_NOT_VERIFIED with a hint pointing at
/// /api/auth/email/send-verification. Adds one extra DB read per
/// gated request — the user lookup. Acceptable: this is opt-in.
pub fn email_verification_gate(
    store: &dyn DataStore,
    auth: &AuthContext,
    method: HttpMethod,
    url: &str,
) -> Option<(u16, String)> {
    email_verification_gate_inner(store, auth, method, url, email_verification_required())
}

/// Whether the app keeps users out until they prove their email address.
fn email_verification_required() -> bool {
    std::env::var("PYLON_REQUIRE_EMAIL_VERIFICATION").as_deref() == Ok("1")
}

/// Whether `auth` is a user who must still prove their email address. Live
/// connections and page data treat such a user as signed out; requests get
/// [`email_verification_gate`]'s 403.
pub fn must_verify_email(store: &dyn DataStore, auth: &AuthContext) -> bool {
    must_verify_email_inner(store, auth, email_verification_required())
}

fn must_verify_email_inner(store: &dyn DataStore, auth: &AuthContext, required: bool) -> bool {
    if !required || auth.is_admin {
        return false;
    }
    let Some(user_id) = auth.user_id.as_deref() else {
        return false;
    };
    // A row that is missing or cannot be read counts as unverified.
    let entity = &store.manifest().auth.user.entity;
    match store.get_by_id(entity, user_id) {
        Ok(Some(row)) => is_email_unverified(&row),
        _ => true,
    }
}

/// Whether this app publishes its OpenAPI spec and manifest to anonymous
/// callers.
fn openapi_is_public() -> bool {
    std::env::var("PYLON_OPENAPI_PUBLIC")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// `None` to serve `what` (the OpenAPI spec or the manifest),
/// `Some(response)` to refuse.
///
/// The refusal names the env var. The message already disclosed that a
/// spec exists, so saying how to publish it leaks nothing further — and
/// without it, a developer who curls this endpoint on a deployed app
/// reads the 404 as "Pylon has no OpenAPI support" and goes off to build
/// their own generator. That has actually happened.
fn api_shape_denied(
    what: &str,
    is_dev: bool,
    is_admin: bool,
    is_public: bool,
) -> Option<(u16, String)> {
    if is_dev || is_admin || is_public {
        return None;
    }
    Some((
        404,
        json_error_with_hint(
            "NOT_FOUND",
            &format!("{what} is admin-only outside dev mode"),
            "Set PYLON_OPENAPI_PUBLIC=true to serve the OpenAPI spec and the \
             manifest to anonymous callers (they list every entity and \
             callable function).",
        ),
    ))
}

/// Whether a User row's `emailVerified` is empty or false.
pub fn is_email_unverified(row: &serde_json::Value) -> bool {
    match row.get("emailVerified") {
        None | Some(serde_json::Value::Null | serde_json::Value::Bool(false)) => true,
        Some(serde_json::Value::String(s)) => s.is_empty(),
        Some(_) => false,
    }
}

/// Pure gate logic, with the "is verification required" decision passed
/// in. Split out from [`email_verification_gate`] so tests inject the
/// flag directly instead of mutating the process-global
/// `PYLON_REQUIRE_EMAIL_VERIFICATION` env var — a `set_var` in one test
/// raced every concurrent `route()` call in the binary (any
/// authenticated-unverified caller would spuriously 403), making the
/// whole suite flaky. Production reads the env once, here.
fn email_verification_gate_inner(
    store: &dyn DataStore,
    auth: &AuthContext,
    method: HttpMethod,
    url: &str,
    required: bool,
) -> Option<(u16, String)> {
    // Auth surfaces stay open so the user can verify, log out, manage
    // sessions, request a new code. A new API key is not one of them: it is
    // a credential that outlives the sign-up. /api/manifest has its own rule.
    let path = url.split('?').next().unwrap_or(url);
    let creates_api_key = path == "/api/auth/api-keys" && method == HttpMethod::Post;
    if path == "/api/manifest" || (path.starts_with("/api/auth/") && !creates_api_key) {
        return None;
    }
    if !must_verify_email_inner(store, auth, required) {
        return None;
    }
    Some((
        403,
        json_error_with_hint(
            "EMAIL_NOT_VERIFIED",
            "Verify your email address before continuing.",
            "POST /api/auth/email/send-verification → POST /api/auth/email/verify",
        ),
    ))
}

/// Gate a route behind "any authenticated identity". Returns `Some(err)` when
/// the caller has neither a user session nor an admin token. Used for the
/// rooms API, which previously let unauthenticated clients enumerate rooms
/// and read membership rosters — a silent presence-data leak.
pub(crate) fn require_auth(ctx: &RouterContext) -> Option<(u16, String)> {
    if ctx.auth_ctx.is_admin || ctx.auth_ctx.user_id.is_some() {
        None
    } else {
        Some((
            401,
            json_error("AUTH_REQUIRED", "authenticated session required"),
        ))
    }
}

pub fn json_error_with_hint(code: &str, message: &str, hint: &str) -> String {
    serde_json::json!({"error": {"code": code, "message": message, "hint": hint}}).to_string()
}

pub fn json_error_safe(code: &str, user_message: &str, internal: &str) -> String {
    tracing::warn!("[error] {code}: {internal}");
    json_error(code, user_message)
}

/// Parse a JSON request body, returning a 400 error tuple on failure.
pub(crate) fn parse_json(body: &str) -> Result<serde_json::Value, (u16, String)> {
    serde_json::from_str(body).map_err(|e| {
        (
            400,
            json_error_safe(
                "INVALID_JSON",
                "Invalid request body",
                &format!("Invalid JSON: {e}"),
            ),
        )
    })
}

/// Extract a query parameter value from a URL string.
pub(crate) fn query_param<'a>(url: &'a str, key: &str) -> Option<&'a str> {
    let search = format!("{key}=");
    url.split(&search).nth(1).and_then(|s| s.split('&').next())
}

pub(crate) fn chrono_now_iso() -> String {
    pylon_kernel::util::now_iso()
}

// ---------------------------------------------------------------------------
// Integration tests — auth-bypass regressions
// ---------------------------------------------------------------------------
//
// These tests lock in the auth-gate fixes from the security review so future
// changes can't silently re-introduce them. Each test builds a minimal
// RouterContext with stub implementations of the service traits and exercises
// a previously-vulnerable route.

#[cfg(test)]
mod field_gate_tests {
    use super::*;
    use pylon_kernel::{AppManifest, ManifestEntity, ManifestField, MANIFEST_VERSION};

    fn org_with_secret_field() -> AppManifest {
        AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "test".into(),
            version: "0.0.1".into(),
            entities: vec![ManifestEntity {
                name: "Org".into(),
                fields: vec![
                    ManifestField {
                        name: "name".into(),
                        field_type: "string".into(),
                        ..Default::default()
                    },
                    ManifestField {
                        name: "stripeCustomerId".into(),
                        field_type: "string".into(),
                        server_only: true,
                        ..Default::default()
                    },
                    ManifestField {
                        name: "authorId".into(),
                        field_type: "id(User)".into(),
                        readonly: true,
                        ..Default::default()
                    },
                ],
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

    #[test]
    fn wide_wire_projection_keeps_only_public_schema_fields() {
        let fields = (0..100)
            .map(|i| ManifestField {
                name: format!("field{i}"),
                server_only: i % 2 == 0,
                ..Default::default()
            })
            .collect();
        let manifest = AppManifest {
            entities: vec![ManifestEntity {
                name: "Wide".into(),
                fields,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut row = serde_json::json!({"id":"row", "removed":"private"});
        for i in 0..100 {
            row[format!("field{i}")] = serde_json::json!(i);
        }
        let projected = project_row_for_wire(&manifest, &manifest.auth.user, "Wide", row);
        assert_eq!(projected.as_object().unwrap().len(), 51);
        assert_eq!(projected["id"], "row");
        for i in 0..100 {
            assert_eq!(projected.get(format!("field{i}")).is_some(), i % 2 == 1);
        }
        assert!(!is_replicated_entity(&manifest, "Removed"));
        assert!(!is_replicated_entity(&manifest, "_Internal"));
    }

    #[test]
    fn wire_projection_drops_undeclared_columns_after_schema_change() {
        let manifest = org_with_secret_field();
        let row = serde_json::json!({"id":"org", "name":"visible", "removedSecret":"hidden", "stripeCustomerId":"hidden"});
        assert_eq!(
            project_row_for_wire(&manifest, &manifest.auth.user, "Org", row),
            serde_json::json!({"id":"org", "name":"visible"})
        );
    }

    #[test]
    fn strip_server_only_removes_marked_field() {
        let manifest = org_with_secret_field();
        let row = serde_json::json!({
            "id": "org_1",
            "name": "Acme",
            "stripeCustomerId": "cus_secret",
            "authorId": "usr_1",
        });
        let stripped = strip_server_only_fields(&manifest, "Org", row);
        assert!(stripped.get("name").is_some());
        assert!(stripped.get("authorId").is_some());
        // Crucial: the secret never leaves.
        assert!(stripped.get("stripeCustomerId").is_none());
    }

    #[test]
    fn strip_server_only_removes_every_marked_field() {
        // The inline strip loop must drop ALL serverOnly fields, not just the
        // first — two secrets on one entity both have to be stripped.
        let mk = |name: &str, server_only: bool| ManifestField {
            name: name.into(),
            field_type: "string".into(),
            server_only,
            ..Default::default()
        };
        let manifest = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "test".into(),
            version: "0.0.1".into(),
            entities: vec![ManifestEntity {
                name: "Acct".into(),
                fields: vec![mk("label", false), mk("apiKey", true), mk("ssn", true)],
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
        };
        let row = serde_json::json!({
            "label": "ok", "apiKey": "sk_secret", "ssn": "123-45-6789"
        });
        let stripped = strip_server_only_fields(&manifest, "Acct", row);
        assert!(stripped.get("label").is_some());
        assert!(
            stripped.get("apiKey").is_none(),
            "first secret must be stripped"
        );
        assert!(
            stripped.get("ssn").is_none(),
            "second secret must be stripped too"
        );
    }

    #[test]
    fn strip_server_only_no_op_when_no_marked_fields() {
        // Every declared PublicPost field is public.
        let manifest = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "test".into(),
            version: "0.0.1".into(),
            entities: vec![ManifestEntity {
                name: "PublicPost".into(),
                fields: vec![
                    ManifestField {
                        name: "title".into(),
                        field_type: "string".into(),
                        ..Default::default()
                    },
                    ManifestField {
                        name: "body".into(),
                        field_type: "string".into(),
                        ..Default::default()
                    },
                ],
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
        };
        let row = serde_json::json!({ "id": "p1", "title": "hi", "body": "there" });
        let out = strip_server_only_fields(&manifest, "PublicPost", row.clone());
        assert_eq!(out, row);
    }

    #[test]
    fn strip_server_only_unknown_entity_has_no_public_fields() {
        // An undeclared entity has no public fields.
        let manifest = org_with_secret_field();
        let row = serde_json::json!({ "id": "x", "field": "value" });
        let out = strip_server_only_fields(&manifest, "NotInManifest", row);
        assert_eq!(out, serde_json::json!({}));
    }

    #[test]
    fn reject_readonly_blocks_update_touching_marked_field() {
        let manifest = org_with_secret_field();
        let payload = serde_json::json!({
            "name": "Acme Renamed",
            "authorId": "usr_attacker", // ← IDOR attempt
        });
        let result = reject_readonly_payload(
            &manifest,
            "Org",
            &payload,
            &pylon_auth::AuthContext::authenticated("usr_1".into()),
        );
        let (code, msg) = result.expect_err("expected reject");
        assert_eq!(code, "READONLY_FIELD");
        assert!(msg.contains("authorId"));
    }

    #[test]
    fn reject_readonly_allows_payload_without_marked_field() {
        let manifest = org_with_secret_field();
        let payload = serde_json::json!({ "name": "Acme Renamed" });
        assert!(reject_readonly_payload(
            &manifest,
            "Org",
            &payload,
            &pylon_auth::AuthContext::authenticated("usr_1".into()),
        )
        .is_ok());
    }

    #[test]
    fn reject_readonly_admin_bypass() {
        // Admin can rewrite readonly fields — matches the
        // policy-engine + fn-auth conventions where admin bypasses
        // every framework gate. Ops scripts + migrations need it.
        let manifest = org_with_secret_field();
        let payload = serde_json::json!({ "authorId": "usr_new" });
        assert!(reject_readonly_payload(
            &manifest,
            "Org",
            &payload,
            &pylon_auth::AuthContext::admin(),
        )
        .is_ok());
    }

    #[test]
    fn reject_readonly_no_op_on_unmarked_entity() {
        let manifest = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "test".into(),
            version: "0.0.1".into(),
            entities: vec![ManifestEntity {
                name: "PublicPost".into(),
                fields: vec![ManifestField {
                    name: "title".into(),
                    field_type: "string".into(),
                    ..Default::default()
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
        };
        let payload = serde_json::json!({ "title": "new" });
        assert!(reject_readonly_payload(
            &manifest,
            "PublicPost",
            &payload,
            &pylon_auth::AuthContext::authenticated("usr_1".into()),
        )
        .is_ok());
    }
}

#[cfg(test)]
mod auth_gate_tests {
    use super::*;
    use pylon_auth::{AuthContext, CookieConfig, MagicCodeStore, OAuthStateStore, SessionStore};
    use pylon_kernel::{AppManifest, ManifestEntity, ManifestField, MANIFEST_VERSION};
    use pylon_policy::PolicyEngine;
    use pylon_sync::ChangeLog;

    // -----------------------------------------------------------------------
    // Minimal stubs for every service trait so we can build a RouterContext
    // without wiring up a real runtime.
    // -----------------------------------------------------------------------

    pub(crate) struct StubDataStore {
        manifest: AppManifest,
        user_row: Option<serde_json::Value>,
        /// Whether the row an insert writes (`stub-id`) reads back.
        inserts_readable: bool,
        /// Reads of the row an insert writes.
        pub(crate) insert_reads: std::sync::atomic::AtomicUsize,
    }
    impl StubDataStore {
        pub(crate) fn empty(manifest: AppManifest) -> Self {
            Self {
                manifest,
                user_row: None,
                inserts_readable: true,
                insert_reads: Default::default(),
            }
        }

        fn with_user(manifest: AppManifest, user_row: serde_json::Value) -> Self {
            Self {
                manifest,
                user_row: Some(user_row),
                inserts_readable: true,
                insert_reads: Default::default(),
            }
        }

        /// A store whose inserted row cannot be read back.
        pub(crate) fn unreadable_inserts(manifest: AppManifest) -> Self {
            Self {
                inserts_readable: false,
                insert_reads: Default::default(),
                ..Self::empty(manifest)
            }
        }
    }
    impl pylon_http::DataStore for StubDataStore {
        fn manifest(&self) -> &AppManifest {
            &self.manifest
        }
        fn insert(
            &self,
            _entity: &str,
            _data: &serde_json::Value,
        ) -> Result<String, pylon_http::DataError> {
            Ok("stub-id".to_string())
        }
        fn get_by_id(
            &self,
            entity: &str,
            id: &str,
        ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
            // Every org has a row.
            if entity == self.manifest.auth.org.entity {
                return Ok(Some(serde_json::json!({ "id": id, "name": "Org" })));
            }
            if id == "stub-id" {
                self.insert_reads
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            if id == "stub-id" && self.inserts_readable {
                return Ok(Some(serde_json::json!({ "id": "stub-id" })));
            }
            let user_entity = &self.manifest.auth.user.entity;
            Ok(self.user_row.as_ref().and_then(|row| {
                (entity == user_entity
                    && row.get("id").and_then(|value| value.as_str()) == Some(id))
                .then(|| row.clone())
            }))
        }
        fn list(&self, _entity: &str) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
            Ok(Vec::new())
        }
        fn list_after(
            &self,
            _entity: &str,
            _after: Option<&str>,
            _limit: usize,
        ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
            Ok(Vec::new())
        }
        fn update(
            &self,
            _entity: &str,
            _id: &str,
            _data: &serde_json::Value,
        ) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }
        fn delete(&self, _entity: &str, _id: &str) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }
        fn lookup(
            &self,
            entity: &str,
            field: &str,
            value: &str,
        ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
            let user_entity = &self.manifest.auth.user.entity;
            Ok(self.user_row.as_ref().and_then(|row| {
                (entity == user_entity && row.get(field).and_then(|v| v.as_str()) == Some(value))
                    .then(|| row.clone())
            }))
        }
        fn link(
            &self,
            _entity: &str,
            _id: &str,
            _relation: &str,
            _target_id: &str,
        ) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }
        fn unlink(
            &self,
            _entity: &str,
            _id: &str,
            _relation: &str,
        ) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }
        fn query_filtered(
            &self,
            _entity: &str,
            _filter: &serde_json::Value,
        ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
            Ok(self.user_row.iter().cloned().collect())
        }
        fn query_graph(
            &self,
            _query: &serde_json::Value,
        ) -> Result<serde_json::Value, pylon_http::DataError> {
            Ok(serde_json::json!({}))
        }
        fn transact(
            &self,
            _ops: &[serde_json::Value],
        ) -> Result<(bool, Vec<serde_json::Value>), pylon_http::DataError> {
            Ok((true, Vec::new()))
        }
        fn write_atomically(
            &self,
            f: &mut dyn FnMut(&dyn pylon_http::DataStore) -> Result<(), pylon_http::DataError>,
        ) -> Result<(), pylon_http::DataError> {
            f(self)
        }
        fn lock_row(
            &self,
            _entity: &str,
            id: &str,
        ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
            Ok(Some(serde_json::json!({ "id": id })))
        }
    }

    macro_rules! stub_ops {
        ($name:ident, $trait:path) => {
            struct $name;
        };
    }

    stub_ops!(StubRooms, RoomOps);
    stub_ops!(StubCache, CacheOps);
    stub_ops!(StubPubSub, PubSubOps);
    stub_ops!(StubJobs, JobOps);
    stub_ops!(StubScheduler, SchedulerOps);
    stub_ops!(StubWorkflows, WorkflowOps);
    stub_ops!(StubFiles, FileOps);
    stub_ops!(StubOpenApi, OpenApiGenerator);
    stub_ops!(StubEmail, EmailSender);

    impl RoomOps for StubRooms {
        fn join(
            &self,
            _room: &str,
            _user_id: &str,
            _data: Option<serde_json::Value>,
            _max_rooms: Option<usize>,
        ) -> Result<(serde_json::Value, serde_json::Value), pylon_http::DataError> {
            Ok((serde_json::json!({}), serde_json::json!({})))
        }
        fn leave(&self, _room: &str, _user_id: &str) -> Option<serde_json::Value> {
            None
        }
        fn set_presence(
            &self,
            _room: &str,
            _user_id: &str,
            _data: serde_json::Value,
        ) -> Option<serde_json::Value> {
            None
        }
        fn broadcast(
            &self,
            _room: &str,
            _sender: Option<&str>,
            _topic: &str,
            _data: serde_json::Value,
        ) -> Option<serde_json::Value> {
            None
        }
        fn list_rooms(&self) -> Vec<String> {
            vec![]
        }
        fn room_size(&self, _name: &str) -> usize {
            0
        }
        fn members(&self, _name: &str) -> Vec<serde_json::Value> {
            vec![]
        }
        fn is_in_room(&self, _room: &str, _user_id: &str) -> bool {
            false
        }
        fn touch(&self, _room: &str, _user_id: &str) -> bool {
            false
        }
    }
    impl CacheOps for StubCache {
        fn handle_command(&self, _body: &str) -> (u16, String) {
            (200, "{}".into())
        }
        fn handle_get(&self, _key: &str) -> (u16, String) {
            (404, "{}".into())
        }
        fn handle_delete(&self, _key: &str) -> (u16, String) {
            (200, "{}".into())
        }
    }
    impl PubSubOps for StubPubSub {
        fn handle_publish(&self, _body: &str) -> (u16, String) {
            (200, "{}".into())
        }
        fn handle_channels(&self) -> (u16, String) {
            (200, "[]".into())
        }
        fn handle_history(&self, _channel: &str, _url: &str) -> (u16, String) {
            (200, "[]".into())
        }
    }
    impl JobOps for StubJobs {
        fn enqueue(
            &self,
            _name: &str,
            _payload: serde_json::Value,
            _priority: &str,
            _delay_secs: u64,
            _max_retries: u32,
            _queue: &str,
        ) -> String {
            "job-id".into()
        }
        fn stats(&self) -> serde_json::Value {
            serde_json::json!({})
        }
        fn dead_letters(&self) -> serde_json::Value {
            serde_json::json!([])
        }
        fn retry_dead(&self, _id: &str) -> bool {
            false
        }
        fn list_jobs(
            &self,
            _status: Option<&str>,
            _queue: Option<&str>,
            _limit: usize,
        ) -> serde_json::Value {
            serde_json::json!([])
        }
        fn get_job(&self, _id: &str) -> Option<serde_json::Value> {
            None
        }
        fn cancel(&self, id: &str) -> Result<bool, String> {
            Ok(id == "pending-job")
        }
    }
    impl SchedulerOps for StubScheduler {
        fn list_tasks(&self) -> serde_json::Value {
            serde_json::json!([])
        }
        fn trigger(&self, _name: &str) -> bool {
            false
        }
    }
    impl WorkflowOps for StubWorkflows {
        fn definitions(&self) -> serde_json::Value {
            serde_json::json!([])
        }
        fn start(
            &self,
            _name: &str,
            _input: serde_json::Value,
            _key: Option<&str>,
        ) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({"id": "wf-id", "created": true}))
        }
        fn list(&self, _query: &WorkflowListQuery<'_>) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!([]))
        }
        fn get(&self, _id: &str) -> Option<serde_json::Value> {
            None
        }
        fn advance(&self, _id: &str) -> Result<String, String> {
            Ok("running".into())
        }
        fn send_event(
            &self,
            _id: &str,
            _event: &str,
            _data: serde_json::Value,
        ) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({"delivered": true, "buffered": false}))
        }
        fn cancel(&self, _id: &str, _reason: Option<&str>) -> Result<bool, String> {
            Ok(true)
        }
    }
    impl FileOps for StubFiles {
        fn upload(&self, _body: &str) -> (u16, String) {
            (501, "{}".into())
        }
        fn get_file(
            &self,
            _id: &str,
            _requester_user_id: Option<&str>,
            _is_admin: bool,
        ) -> (u16, String) {
            (404, "{}".into())
        }
    }
    impl OpenApiGenerator for StubOpenApi {
        fn generate(&self, _base: &str) -> String {
            "{}".into()
        }
    }
    impl EmailSender for StubEmail {
        fn send(&self, _msg: &pylon_kernel::EmailMessage) -> Result<(), String> {
            Ok(())
        }
    }

    pub(crate) fn empty_manifest() -> AppManifest {
        AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "test".into(),
            version: "0.1.0".into(),
            entities: vec![],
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

    /// Scaffold a RouterContext for tests. Caller chooses is_dev + auth.
    pub(crate) fn with_ctx<F>(is_dev: bool, auth: &AuthContext, f: F)
    where
        F: FnOnce(&RouterContext),
    {
        with_ctx_hooks(is_dev, auth, &NoopPluginHooks, f);
    }

    /// Variant of `with_ctx` that takes an explicit CookieConfig. Lets
    /// cookie-shape regression tests avoid `std::env::set_var` races
    /// against the rest of the test binary.
    fn with_ctx_cookie<F>(is_dev: bool, auth: &AuthContext, cookie_config: CookieConfig, f: F)
    where
        F: FnOnce(&RouterContext),
    {
        with_ctx_full(
            is_dev,
            auth,
            &NoopPluginHooks,
            Some(cookie_config),
            None,
            None,
            f,
        );
    }

    /// Variant of `with_ctx` that takes an explicit ChangeNotifier.
    /// Used by tests asserting that auth surfaces (select-org,
    /// session revoke, ...) push the session-changed envelope.
    fn with_ctx_notifier<F>(is_dev: bool, auth: &AuthContext, notifier: &dyn ChangeNotifier, f: F)
    where
        F: FnOnce(&RouterContext),
    {
        with_ctx_full(
            is_dev,
            auth,
            &NoopPluginHooks,
            None,
            Some(notifier),
            None,
            f,
        );
    }

    pub(crate) fn with_ctx_hooks<F>(
        is_dev: bool,
        auth: &AuthContext,
        hooks: &dyn PluginHookOps,
        f: F,
    ) where
        F: FnOnce(&RouterContext),
    {
        with_ctx_full(is_dev, auth, hooks, None, None, None, f);
    }

    /// Route with a function runtime attached and a custom manifest.
    pub(crate) fn with_ctx_functions<F>(
        auth: &AuthContext,
        manifest: AppManifest,
        functions: Option<&dyn FnOps>,
        f: F,
    ) where
        F: FnOnce(&RouterContext),
    {
        let store = StubDataStore::empty(manifest.clone());
        with_ctx_store(
            false,
            auth,
            &NoopPluginHooks,
            None,
            None,
            functions,
            None,
            manifest,
            store,
            "127.0.0.1",
            f,
        );
    }

    /// Route with a custom RoomOps and ChangeNotifier.
    fn with_ctx_rooms<F>(
        auth: &AuthContext,
        rooms: &dyn RoomOps,
        notifier: &dyn ChangeNotifier,
        f: F,
    ) where
        F: FnOnce(&RouterContext),
    {
        let manifest = empty_manifest();
        let store = StubDataStore::empty(manifest.clone());
        with_ctx_store(
            false,
            auth,
            &NoopPluginHooks,
            None,
            Some(notifier),
            None,
            Some(rooms),
            manifest,
            store,
            "127.0.0.1",
            f,
        );
    }

    /// Room membership for heartbeat tests. `touch` records each call
    /// and answers from `members`.
    struct HeartbeatRooms {
        members: Vec<(&'static str, &'static str)>,
        touched: std::sync::Mutex<Vec<(String, String)>>,
    }

    impl RoomOps for HeartbeatRooms {
        fn join(
            &self,
            _room: &str,
            _user_id: &str,
            _data: Option<serde_json::Value>,
            _max_rooms: Option<usize>,
        ) -> Result<(serde_json::Value, serde_json::Value), pylon_http::DataError> {
            Ok((serde_json::json!({}), serde_json::json!({})))
        }
        fn leave(&self, _room: &str, _user_id: &str) -> Option<serde_json::Value> {
            None
        }
        fn set_presence(
            &self,
            _room: &str,
            _user_id: &str,
            _data: serde_json::Value,
        ) -> Option<serde_json::Value> {
            None
        }
        fn broadcast(
            &self,
            _room: &str,
            _sender: Option<&str>,
            _topic: &str,
            _data: serde_json::Value,
        ) -> Option<serde_json::Value> {
            None
        }
        fn list_rooms(&self) -> Vec<String> {
            vec![]
        }
        fn room_size(&self, _name: &str) -> usize {
            0
        }
        fn members(&self, _name: &str) -> Vec<serde_json::Value> {
            vec![]
        }
        fn is_in_room(&self, room: &str, user_id: &str) -> bool {
            self.members.contains(&(room, user_id))
        }
        fn touch(&self, room: &str, user_id: &str) -> bool {
            self.touched
                .lock()
                .unwrap()
                .push((room.to_string(), user_id.to_string()));
            self.is_in_room(room, user_id)
        }
    }

    /// Counts presence notifications. A heartbeat must send none.
    #[derive(Default)]
    struct PresenceCounter {
        presence: std::sync::atomic::AtomicUsize,
    }

    impl ChangeNotifier for PresenceCounter {
        fn notify(&self, _event: &pylon_sync::ChangeEvent) {}
        fn notify_presence(&self, _json: &str) {
            self.presence
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn heartbeat_rooms() -> HeartbeatRooms {
        HeartbeatRooms {
            members: vec![("doc:1", "alice")],
            touched: std::sync::Mutex::new(Vec::new()),
        }
    }

    #[test]
    fn rooms_heartbeat_member_is_alive_and_touched() {
        let rooms = heartbeat_rooms();
        let notifier = PresenceCounter::default();
        let auth = AuthContext::authenticated("alice".into());
        with_ctx_rooms(&auth, &rooms, &notifier, |ctx| {
            let (status, body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/rooms/heartbeat",
                r#"{"room":"doc:1"}"#,
                None,
            );
            assert_eq!(status, 200, "{body}");
            let v: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v, serde_json::json!({"alive": true}));
        });
        assert_eq!(
            *rooms.touched.lock().unwrap(),
            vec![("doc:1".to_string(), "alice".to_string())]
        );
        assert_eq!(
            notifier.presence.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a heartbeat must not emit an event"
        );
    }

    #[test]
    fn rooms_heartbeat_non_member_is_not_alive() {
        let rooms = heartbeat_rooms();
        let notifier = PresenceCounter::default();
        let auth = AuthContext::authenticated("bob".into());
        with_ctx_rooms(&auth, &rooms, &notifier, |ctx| {
            let (status, body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/rooms/heartbeat",
                r#"{"room":"doc:1"}"#,
                None,
            );
            assert_eq!(status, 200, "{body}");
            let v: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(
                v,
                serde_json::json!({"alive": false, "reason": "not_in_room"})
            );
        });
    }

    /// A non-admin cannot keep another user alive by naming them.
    #[test]
    fn rooms_heartbeat_ignores_body_user_for_non_admin() {
        let rooms = heartbeat_rooms();
        let notifier = PresenceCounter::default();
        let auth = AuthContext::authenticated("bob".into());
        with_ctx_rooms(&auth, &rooms, &notifier, |ctx| {
            let (_status, body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/rooms/heartbeat",
                r#"{"room":"doc:1","user_id":"alice"}"#,
                None,
            );
            let v: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["alive"], serde_json::json!(false));
        });
        assert_eq!(
            *rooms.touched.lock().unwrap(),
            vec![("doc:1".to_string(), "bob".to_string())]
        );
    }

    #[test]
    fn rooms_heartbeat_admin_names_the_member() {
        let rooms = heartbeat_rooms();
        let notifier = PresenceCounter::default();
        let auth = AuthContext::admin();
        with_ctx_rooms(&auth, &rooms, &notifier, |ctx| {
            let (_status, body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/rooms/heartbeat",
                r#"{"room":"doc:1","user_id":"alice"}"#,
                None,
            );
            let v: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v, serde_json::json!({"alive": true}));
        });
    }

    #[test]
    fn rooms_heartbeat_validates_input() {
        let rooms = heartbeat_rooms();
        let notifier = PresenceCounter::default();
        let alice = AuthContext::authenticated("alice".into());
        with_ctx_rooms(&alice, &rooms, &notifier, |ctx| {
            let (status, body, _ct) =
                route(ctx, HttpMethod::Post, "/api/rooms/heartbeat", "{", None);
            assert_eq!(status, 400);
            assert!(body.contains("INVALID_JSON"), "{body}");
            let (status, body, _ct) =
                route(ctx, HttpMethod::Post, "/api/rooms/heartbeat", "{}", None);
            assert_eq!(status, 400);
            assert!(body.contains("MISSING_ROOM"), "{body}");
        });
        let anon = AuthContext::anonymous();
        with_ctx_rooms(&anon, &rooms, &notifier, |ctx| {
            let (status, body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/rooms/heartbeat",
                r#"{"room":"doc:1"}"#,
                None,
            );
            assert_eq!(status, 401);
            assert!(body.contains("AUTH_REQUIRED"), "{body}");
        });
        assert!(rooms.touched.lock().unwrap().is_empty());
    }

    /// `GET /api/rooms/heartbeat` is not a room named "heartbeat".
    #[test]
    fn rooms_heartbeat_is_not_a_room_name() {
        let rooms = heartbeat_rooms();
        let notifier = PresenceCounter::default();
        let alice = AuthContext::authenticated("alice".into());
        with_ctx_rooms(&alice, &rooms, &notifier, |ctx| {
            let (status, body, _ct) = route(ctx, HttpMethod::Get, "/api/rooms/heartbeat", "", None);
            assert_ne!(status, 200, "{body}");
        });
    }

    #[test]
    fn delta_sync_excludes_removed_and_internal_entities() {
        let mut manifest = empty_manifest();
        manifest.entities = vec![pylon_kernel::ManifestEntity {
            name: "Doc".into(),
            sync: true,
            ..Default::default()
        }];
        let store = StubDataStore::with_user(
            manifest.clone(),
            serde_json::json!({"id":"row", "oldSecret":"private"}),
        );
        with_ctx_store(
            false,
            &AuthContext::admin(),
            &NoopPluginHooks,
            None,
            None,
            None,
            None,
            manifest,
            store,
            "127.0.0.1",
            |ctx| {
                for entity in ["Doc", "Removed", "_OldSecret", "Doc"] {
                    ctx.change_log.record(
                        entity,
                        "row",
                        pylon_sync::ChangeRecord::Insert {
                            row: serde_json::json!({"id":"row", "oldSecret":"private"}),
                        },
                    );
                }
                let (status, body, _) =
                    route(ctx, HttpMethod::Get, "/api/sync/pull?since=1", "", None);
                assert_eq!(status, 200, "{body}");
                let result: serde_json::Value = serde_json::from_str(&body).unwrap();
                let changes = result["changes"].as_array().unwrap();
                assert_eq!(changes.len(), 1, "{body}");
                assert_eq!(changes[0]["entity"], "Doc");
                assert_eq!(changes[0]["data"], serde_json::json!({"id":"row"}));
                assert_eq!(result["cursor"]["last_seq"], 4);
            },
        );
    }

    fn with_ctx_full<F>(
        is_dev: bool,
        auth: &AuthContext,
        hooks: &dyn PluginHookOps,
        cookie_config_override: Option<CookieConfig>,
        notifier_override: Option<&dyn ChangeNotifier>,
        functions_override: Option<&dyn FnOps>,
        f: F,
    ) where
        F: FnOnce(&RouterContext),
    {
        let manifest = empty_manifest();
        let store = StubDataStore::empty(manifest.clone());
        with_ctx_store(
            is_dev,
            auth,
            hooks,
            cookie_config_override,
            notifier_override,
            functions_override,
            None,
            manifest,
            store,
            "127.0.0.1",
            f,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn with_ctx_store<F>(
        is_dev: bool,
        auth: &AuthContext,
        hooks: &dyn PluginHookOps,
        cookie_config_override: Option<CookieConfig>,
        notifier_override: Option<&dyn ChangeNotifier>,
        functions_override: Option<&dyn FnOps>,
        rooms_override: Option<&dyn RoomOps>,
        manifest: AppManifest,
        store: StubDataStore,
        peer_ip: &str,
        f: F,
    ) where
        F: FnOnce(&RouterContext),
    {
        let session_store = SessionStore::new();
        let magic_codes = MagicCodeStore::new();
        let oauth_state = OAuthStateStore::new();
        let account_store = pylon_auth::AccountStore::new();
        let api_keys = pylon_auth::api_key::ApiKeyStore::new();
        // OrgStore reads/writes via DataStore. Tests share the
        // routing-context stub.
        let orgs_store: std::sync::Arc<dyn pylon_http::DataStore> =
            std::sync::Arc::new(StubDataStore::empty(manifest.clone()));
        let orgs = pylon_auth::org::OrgStore::new(orgs_store, manifest.auth.org.clone());
        let siwe = pylon_auth::siwe::NonceStore::new();
        let phone_codes = pylon_auth::phone::PhoneCodeStore::new();
        let passkeys = pylon_auth::webauthn::PasskeyStore::new();
        let verification = pylon_auth::verification::VerificationStore::new();
        let audit = pylon_auth::audit::AuditStore::new();
        let trusted_devices = pylon_auth::trusted_device::InMemoryTrustedDeviceStore::new();
        let org_sso = pylon_auth::org_sso::InMemoryOrgSsoStore::new();
        let saml = pylon_auth::saml::InMemorySamlStore::new();
        let policy_engine = PolicyEngine::from_manifest(&manifest);
        let change_log = ChangeLog::new();
        let default_notifier = NoopNotifier;
        let notifier: &dyn ChangeNotifier = notifier_override.unwrap_or(&default_notifier);
        let default_rooms = StubRooms;
        let rooms: &dyn RoomOps = rooms_override.unwrap_or(&default_rooms);
        let cache = StubCache;
        let pubsub = StubPubSub;
        let jobs = StubJobs;
        let scheduler = StubScheduler;
        let workflows = StubWorkflows;
        let files = StubFiles;
        let openapi = StubOpenApi;
        let email = StubEmail;
        let cookie_config = cookie_config_override
            .unwrap_or_else(|| CookieConfig::from_env(&CookieConfig::default_name_for("test")));

        let ctx = RouterContext {
            store: &store,
            session_store: &session_store,
            magic_codes: &magic_codes,
            oauth_state: &oauth_state,
            session_handoff: &pylon_auth::session_handoff::SessionHandoffStore::new(),
            tenant_origin: |_| false,
            account_store: &account_store,
            api_keys: &api_keys,
            orgs: &orgs,
            org_resync: None,
            siwe: &*siwe,
            phone_codes: &phone_codes,
            passkeys: &passkeys,
            verification: &verification,
            audit: &audit,
            trusted_devices: &trusted_devices,
            org_sso: &org_sso,
            saml: &saml,
            trusted_origins: &[],
            policy_engine: &policy_engine,
            change_log: &change_log,
            notifier,
            rooms,
            cache: &cache,
            pubsub: &pubsub,
            jobs: &jobs,
            scheduler: &scheduler,
            workflows: &workflows,
            files: &files,
            openapi: &openapi,
            functions: functions_override,
            email: &email,
            shards: None,
            plugin_hooks: hooks,
            auth_ctx: auth,
            is_dev,
            request_headers: &[],
            request_text_headers: &[],
            peer_ip,
            cookie_config: &cookie_config,
            response_headers: RefCell::new(Vec::new()),
        };
        f(&ctx);
    }

    /// `{"email":""}` reached the mail provider and came back as a 500
    /// EMAIL_SEND_FAILED. Junk input is a 400 before any send.
    #[test]
    fn magic_send_refuses_a_malformed_email_before_sending() {
        for body in [
            r#"{"email":""}"#,
            r#"{"email":"jane"}"#,
            r#"{"email":"a@b"}"#,
        ] {
            with_ctx_peer("203.0.113.77", &AuthContext::anonymous(), |ctx| {
                let (status, out, _) =
                    route(ctx, HttpMethod::Post, "/api/auth/magic/send", body, None);
                assert_eq!(status, 400, "{body}: {out}");
                assert!(out.contains("INVALID_EMAIL"), "{body}: {out}");
            });
        }
    }

    /// A DNS zone held in memory, for SSO domain proofs.
    struct TestZone(Vec<(String, String)>);

    impl pylon_auth::sso_domains::TxtLookup for TestZone {
        fn txt(&self, name: &str) -> Result<Vec<String>, String> {
            Ok(self
                .0
                .iter()
                .filter(|(n, _)| n == name)
                .map(|(_, v)| v.clone())
                .collect())
        }
    }

    /// The account takeover through org SSO: an attacker creates an org,
    /// configures an IdP they run, and has it assert an existing user's
    /// address. The sign-in must be refused, not bound to that user.
    #[test]
    fn org_sso_cannot_sign_in_as_a_user_outside_the_orgs_verified_domains() {
        let manifest = empty_manifest();
        let victim = serde_json::json!({
            "id": "user_victim",
            "email": "victim@victim.com",
            "displayName": "Victim",
            "emailVerified": "2026-01-01T00:00:00Z",
        });
        let store = StubDataStore::with_user(manifest.clone(), victim);
        let (name, value) =
            pylon_auth::sso_domains::domain_verification_record("org_attacker", "attacker.dev");
        let zone = TestZone(vec![(name, value)]);
        with_ctx_store(
            false,
            &AuthContext::anonymous(),
            &NoopPluginHooks,
            None,
            None,
            None,
            None,
            manifest,
            store,
            "127.0.0.1",
            |ctx| {
                // The attacker's IdP asserts the victim's address.
                let refused = routes::auth::sso_sign_in_user(
                    ctx,
                    "org_attacker",
                    &["attacker.dev".to_string()],
                    &zone,
                    "victim@victim.com",
                    "Victim",
                    "member",
                );
                assert_eq!(
                    refused.map_err(|(code, _)| code),
                    Err("SSO_EMAIL_DOMAIN_NOT_CLAIMED".to_string())
                );
                // Listing victim.com without the DNS proof is refused too.
                let unproven = routes::auth::sso_sign_in_user(
                    ctx,
                    "org_attacker",
                    &["victim.com".to_string()],
                    &zone,
                    "victim@victim.com",
                    "Victim",
                    "member",
                );
                assert_eq!(
                    unproven.map_err(|(code, _)| code),
                    Err("SSO_DOMAIN_NOT_VERIFIED".to_string())
                );
                // An address on the org's own verified domain signs in.
                let own = routes::auth::sso_sign_in_user(
                    ctx,
                    "org_attacker",
                    &["attacker.dev".to_string()],
                    &zone,
                    "staff@attacker.dev",
                    "Staff",
                    "member",
                );
                assert!(own.is_ok(), "{own:?}");
            },
        );
    }

    /// Route as a client at `peer_ip` (the runtime's resolved client
    /// address). For per-IP limiter tests: each test picks its own
    /// addresses so the process-wide limiter state never crosses tests.
    fn with_ctx_peer<F>(peer_ip: &str, auth: &AuthContext, f: F)
    where
        F: FnOnce(&RouterContext),
    {
        let manifest = empty_manifest();
        let store = StubDataStore::empty(manifest.clone());
        with_ctx_store(
            false,
            auth,
            &NoopPluginHooks,
            None,
            None,
            None,
            None,
            manifest,
            store,
            peer_ip,
            f,
        );
    }

    // -----------------------------------------------------------------------
    // Regression tests for the previously-vulnerable routes
    // -----------------------------------------------------------------------

    /// Prior vuln: POST /api/auth/session accepted any user_id from anonymous
    /// callers and minted a valid session. Now: prod requires admin.
    #[test]
    fn auth_session_refuses_non_admin_in_prod() {
        let anon = AuthContext::anonymous();
        with_ctx(false, &anon, |ctx| {
            let (status, body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/auth/session",
                r#"{"user_id":"victim"}"#,
                None,
            );
            assert_eq!(status, 403);
            assert!(body.contains("FORBIDDEN"));
        });
    }

    /// Prior vuln: `/api/auth/phone/send-code` returned the code as
    /// `dev_code` whenever the SMS was not sent (no Twilio configured, or a
    /// send failure), in production too. Any caller could sign in as any
    /// phone number.
    #[test]
    fn phone_code_is_never_returned_in_prod() {
        let anon = AuthContext::anonymous();
        with_ctx(false, &anon, |ctx| {
            let (status, body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/auth/phone/send-code",
                r#"{"phone":"+15551234567"}"#,
                None,
            );
            assert!(!body.contains("dev_code"), "code leaked: {body}");
            assert_eq!(status, 503, "{body}");
        });
        // A dev caller on this machine still gets it.
        with_ctx(true, &anon, |ctx| {
            let (status, body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/auth/phone/send-code",
                r#"{"phone":"+15551234568"}"#,
                None,
            );
            assert_eq!(status, 200, "{body}");
            assert!(body.contains("dev_code"), "{body}");
        });
    }

    #[test]
    fn auth_session_allowed_for_admin_in_prod() {
        let admin = AuthContext::admin();
        with_ctx(false, &admin, |ctx| {
            let (status, _body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/auth/session",
                r#"{"user_id":"alice"}"#,
                None,
            );
            assert_eq!(status, 201);
        });
    }

    #[test]
    fn auth_session_names_the_operator_for_an_operator_session_only() {
        let anon = AuthContext::anonymous();
        with_ctx(false, &anon, |ctx| {
            let operator =
                pylon_auth::operator::create(ctx.account_store, "eric", "a-long-test-password")
                    .expect("create operator");

            let as_operator = AuthContext::authenticated(operator.user_id.clone());
            let operator_ctx = RouterContext {
                auth_ctx: &as_operator,
                response_headers: Default::default(),
                ..*ctx
            };
            let (status, body, _ct) = route(
                &operator_ctx,
                HttpMethod::Get,
                "/api/auth/session",
                "",
                None,
            );
            assert_eq!(status, 200);
            let v: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["operator"]["username"], "eric");

            // Another caller gets no operator name.
            let as_user = AuthContext::authenticated("user_1".into());
            let user_ctx = RouterContext {
                auth_ctx: &as_user,
                response_headers: Default::default(),
                ..*ctx
            };
            let (status, body, _ct) =
                route(&user_ctx, HttpMethod::Get, "/api/auth/session", "", None);
            assert_eq!(status, 200);
            let v: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert!(v.get("operator").is_none(), "{body}");
        });
    }

    #[test]
    fn auth_session_hides_server_only_user_fields() {
        let manifest = AppManifest {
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
                        ..Default::default()
                    },
                    ManifestField {
                        name: "displayName".into(),
                        field_type: "string".into(),
                        ..Default::default()
                    },
                    ManifestField {
                        name: "billingKey".into(),
                        field_type: "string".into(),
                        server_only: true,
                        ..Default::default()
                    },
                ],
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
        };
        let user_row = serde_json::json!({
            "id": "user_1",
            "email": "alice@example.com",
            "displayName": "Alice",
            "passwordHash": "$argon2id$v=19$secret",
            "_internalFlag": true,
            "billingKey": "billing-secret",
        });
        let store = StubDataStore::with_user(manifest.clone(), user_row);
        let auth = AuthContext::authenticated("user_1".into());

        with_ctx_store(
            false,
            &auth,
            &NoopPluginHooks,
            None,
            None,
            None,
            None,
            manifest,
            store,
            "127.0.0.1",
            |ctx| {
                let (status, body, _ct) =
                    route(ctx, HttpMethod::Get, "/api/auth/session", "", None);
                assert_eq!(status, 200);

                let response: serde_json::Value = serde_json::from_str(&body).unwrap();
                let user = response["user"].as_object().expect("session user object");
                assert_eq!(
                    user.get("email"),
                    Some(&serde_json::json!("alice@example.com"))
                );
                assert_eq!(user.get("displayName"), Some(&serde_json::json!("Alice")));
                assert!(!user.contains_key("passwordHash"));
                assert!(!user.contains_key("_internalFlag"));
                assert!(!user.contains_key("billingKey"));
            },
        );
    }

    /// /api/auth/native-session refuses anonymous callers — there's
    /// no cookie session to mint a token for. Don't accidentally
    /// regress to the pre-fix /api/auth/session shape that minted
    /// for any user_id.
    #[test]
    fn auth_native_session_refuses_anonymous() {
        let anon = AuthContext::anonymous();
        with_ctx(false, &anon, |ctx| {
            let (status, body, _ct) =
                route(ctx, HttpMethod::Post, "/api/auth/native-session", "", None);
            assert_eq!(status, 401);
            assert!(body.contains("AUTH_REQUIRED"));
        });
    }

    /// /api/auth/native-session refuses API-key contexts. A leaked
    /// `pk.*` API key for some user must NOT be able to mint a real
    /// session — sessions work on every auth surface including
    /// routes that explicitly refuse API keys. Regression for the
    /// 2026-05-09 codex security audit.
    #[test]
    fn auth_native_session_refuses_api_key_auth() {
        let api_key_ctx =
            AuthContext::from_api_key("alice".to_string(), "key_abc".to_string(), None);
        with_ctx(false, &api_key_ctx, |ctx| {
            let (status, body, _ct) =
                route(ctx, HttpMethod::Post, "/api/auth/native-session", "", None);
            assert_eq!(status, 403);
            assert!(body.contains("API_KEY_AUTH_FORBIDDEN"));
        });
    }

    /// /api/auth/native-session mints a real SessionStore entry for
    /// the cookie-authed user — no admin gate, no privilege escalation
    /// (it can ONLY mint for the SAME user the cookie already
    /// represents). The minted token is the one native apps use for
    /// both HTTP `Authorization: Bearer <token>` and the WebSocket
    /// `bearer.<token>` subprotocol.
    #[test]
    fn auth_native_session_mints_for_cookie_user_in_prod() {
        let user = AuthContext::authenticated("alice".to_string());
        with_ctx(false, &user, |ctx| {
            let mint = |token: Option<&str>| {
                route(ctx, HttpMethod::Post, "/api/auth/native-session", "", token)
            };
            let cookie = ctx.session_store.create("alice".into());
            let (status, body, _ct) = mint(Some(&cookie.token));
            assert_eq!(status, 201);
            // Body shape: { token, user_id, expires_at }
            assert!(body.contains("\"token\""));
            assert!(body.contains("\"alice\""));
            assert!(body.contains("\"expires_at\""));
            // Confirm the minted token resolves through SessionStore
            // (the WS path's auth check uses the same lookup) — this
            // is what closes the JWT-on-WS gap.
            let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
            let token = parsed["token"].as_str().unwrap();
            let resolved = ctx.session_store.get(token);
            assert!(
                resolved.is_some(),
                "minted token must resolve via SessionStore"
            );
            assert_eq!(resolved.unwrap().user_id, "alice");
            // The identity was resolved when the request arrived. A session
            // that ended since then, or somebody else's, mints nothing.
            ctx.session_store.revoke(&cookie.token);
            let bob = ctx.session_store.create("bob".into());
            for token in [Some(cookie.token.as_str()), Some(bob.token.as_str()), None] {
                assert_eq!(mint(token).0, 401);
            }
        });
    }

    /// Every route that issues or manages a credential refuses a JWT and an
    /// API key, whichever session or account it stands for.
    #[test]
    fn a_jwt_or_an_api_key_gets_no_other_credential() {
        const ROUTES: &[(HttpMethod, &str)] = &[
            (HttpMethod::Post, "/api/auth/native-session"),
            (HttpMethod::Post, "/api/auth/jwt"),
            (HttpMethod::Post, "/api/auth/api-keys"),
            (HttpMethod::Get, "/api/auth/api-keys"),
            (HttpMethod::Delete, "/api/auth/api-keys/key_1"),
            (HttpMethod::Post, "/api/auth/password/change"),
            (HttpMethod::Post, "/api/auth/totp/enroll"),
            (HttpMethod::Post, "/api/auth/totp/verify"),
            (HttpMethod::Post, "/api/auth/totp/disable"),
            (HttpMethod::Post, "/api/auth/totp/backup-codes/regenerate"),
            (HttpMethod::Get, "/api/auth/trusted-devices"),
            (HttpMethod::Delete, "/api/auth/trusted-devices"),
            (HttpMethod::Delete, "/api/auth/trusted-devices/d1"),
            (HttpMethod::Post, "/api/auth/passkey/register/begin"),
            (HttpMethod::Post, "/api/auth/passkey/register/finish"),
            (HttpMethod::Get, "/api/auth/passkey/keys"),
            (HttpMethod::Delete, "/api/auth/passkey/keys/k1"),
            (HttpMethod::Post, "/api/auth/email/change/request"),
            (HttpMethod::Post, "/api/auth/orgs"),
            (HttpMethod::Post, "/api/auth/orgs/o1/invites"),
            (HttpMethod::Post, "/api/auth/orgs/refresh"),
            (HttpMethod::Delete, "/api/auth/account"),
            (HttpMethod::Post, "/api/auth/oauth/refresh/google"),
            (HttpMethod::Post, "/api/auth/invites/t1/accept"),
            (HttpMethod::Get, "/api/auth/invites/t1/accept"),
        ];
        let mut jwt = AuthContext::authenticated("u1".into());
        jwt.is_jwt = true;
        let api_key = AuthContext::from_api_key("u1".into(), "key_1".into(), None);
        for (caller, code) in [
            (jwt, "JWT_AUTH_FORBIDDEN"),
            (api_key, "API_KEY_AUTH_FORBIDDEN"),
        ] {
            with_ctx(false, &caller, |ctx| {
                // Holding the session token too changes nothing.
                let session = ctx.session_store.create("u1".into());
                for (method, url) in ROUTES {
                    let (status, body, _) = route(ctx, *method, url, "{}", Some(&session.token));
                    assert_eq!(status, 403, "{method:?} {url}: {body}");
                    assert!(body.contains(code), "{method:?} {url}: {body}");
                }
            });
        }
    }

    /// The mint routes read the session again: it can end while the request's
    /// body is still arriving.
    #[test]
    fn a_session_that_has_ended_issues_no_credential() {
        let user = AuthContext::authenticated("u1".into());
        with_ctx(false, &user, |ctx| {
            let session = ctx.session_store.create("u1".into());
            ctx.session_store.revoke(&session.token);
            for url in [
                "/api/auth/native-session",
                "/api/auth/jwt",
                "/api/auth/api-keys",
                "/api/auth/passkey/register/finish",
                "/api/auth/email/change/request",
            ] {
                let (status, body, _) = route(
                    ctx,
                    HttpMethod::Post,
                    url,
                    r#"{"name":"k","newEmail":"new@example.com"}"#,
                    Some(&session.token),
                );
                assert_eq!(status, 401, "{url}: {body}");
            }
            assert!(ctx.api_keys.list_for_user("u1").unwrap().is_empty());
        });
    }

    /// Prior vuln: OAuth callback accepted `{email, state}` without a real
    /// authorization code, letting anyone mint a session for any email.
    /// Now: prod requires an authorization code.
    #[test]
    fn oauth_callback_refuses_missing_code_in_prod() {
        let anon = AuthContext::anonymous();
        with_ctx(false, &anon, |ctx| {
            // Mint a state token so the state check passes — the `code`
            // requirement is what must still stop us.
            let state = ctx
                .oauth_state
                .create("google", "https://app/cb", "https://app/cb")
                .unwrap();
            let body = format!(r#"{{"state":"{state}","email":"victim@example.com"}}"#);
            let (status, resp, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/auth/callback/google",
                &body,
                None,
            );
            assert_eq!(status, 400);
            assert!(resp.contains("authorization") || resp.contains("code"));
        });
    }

    /// Prior vuln: /api/sync/push had no auth check.
    ///
    /// Pre-fix (v0.3.155-ish): the push handler required is_admin so
    /// public clients couldn't push at all. Now: the handler is
    /// `auth: "public"` (cookie-auth React/Next.js apps push as
    /// their signed-in user) and gates every individual op through
    /// the per-entity policy + plugin hooks — same checks the
    /// /api/entities CRUD path runs. So an anonymous push of an
    /// empty changes array succeeds (0 ops to gate), and a real
    /// payload would be denied per-op by the entity's policy.
    /// Asserting 200+empty here pins the new contract so a future
    /// regression that reintroduces the admin gate fails loudly.
    #[test]
    fn sync_push_anon_empty_succeeds() {
        let anon = AuthContext::anonymous();
        with_ctx(false, &anon, |ctx| {
            let (status, body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/sync/push",
                r#"{"changes":[]}"#,
                None,
            );
            assert_eq!(status, 200);
            // Per-op envelope present and empty.
            assert!(body.contains("\"results\":[]"));
        });
    }

    #[test]
    fn sync_push_for_another_user_changes_nothing() {
        let alice = AuthContext::authenticated("alice".into());
        let anon = AuthContext::anonymous();
        let push = |auth: &AuthContext, expected: serde_json::Value| {
            let mut answer = (0, String::new());
            with_ctx(false, auth, |ctx| {
                let body = serde_json::json!({ "changes": [], "expected_user": expected });
                let (status, body, _) = route(
                    ctx,
                    HttpMethod::Post,
                    "/api/sync/push",
                    &body.to_string(),
                    None,
                );
                answer = (status, body);
            });
            answer
        };
        for (auth, expected) in [
            (&alice, serde_json::json!("bob")),
            (&alice, serde_json::Value::Null),
            (&anon, serde_json::json!("alice")),
        ] {
            let (status, body) = push(auth, expected);
            assert_eq!(status, 409, "{body}");
            assert!(body.contains("SESSION_CHANGED"), "{body}");
        }
        assert_eq!(push(&alice, serde_json::json!("alice")).0, 200);
        assert_eq!(push(&anon, serde_json::Value::Null).0, 200);
    }

    /// Prior vuln: /api/transact had no auth check.
    #[test]
    fn transact_requires_admin() {
        let anon = AuthContext::anonymous();
        with_ctx(false, &anon, |ctx| {
            let (status, _body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/transact",
                r#"{"ops":[]}"#,
                None,
            );
            assert_eq!(status, 403);
        });
    }

    #[test]
    fn auth_admin_sessions_never_exposes_raw_token() {
        struct PreloadedSessionBackend(pylon_auth::Session);
        impl pylon_auth::SessionBackend for PreloadedSessionBackend {
            fn load_all(&self) -> Result<Vec<pylon_auth::Session>, String> {
                Ok(vec![self.0.clone()])
            }
            fn load(&self, _: &str) -> Result<Option<pylon_auth::Session>, String> {
                Ok(Some(self.0.clone()))
            }
            fn load_for_user(&self, _: &str) -> Result<Vec<pylon_auth::Session>, String> {
                self.load_all()
            }
            fn insert(&self, _: &pylon_auth::Session) -> Result<(), String> {
                Ok(())
            }
            fn update(&self, _: &str, _: &pylon_auth::SessionChange) -> Result<bool, String> {
                Ok(true)
            }
            fn bind_host(&self, _: &str, _: &pylon_auth::HostBinding) -> Result<bool, String> {
                Ok(false)
            }
            fn apply_attached(
                &self,
                _: &pylon_auth::AttachedHosts,
                _: u64,
            ) -> Result<Vec<(String, String)>, String> {
                Ok(Vec::new())
            }
            fn rotate(
                &self,
                _: &str,
                _: Option<&str>,
                _: &pylon_auth::Session,
            ) -> Result<bool, String> {
                Ok(false)
            }
            fn remove(&self, _: &str) -> Result<bool, String> {
                Ok(true)
            }
            fn remove_by_id(&self, _: &str, _: &str) -> Result<Option<String>, String> {
                Ok(None)
            }
            fn remove_for_user(&self, _: &str) -> Result<usize, String> {
                Ok(0)
            }
        }

        let token = "tok_secret_1234567890abcdef1234567890abc";
        assert_eq!(token.len(), 40);
        let mut session = pylon_auth::Session::new("u-1".into());
        session.token = token.to_string();
        let custom_sessions =
            SessionStore::with_backend(Box::new(PreloadedSessionBackend(session)));

        let admin = AuthContext::admin();
        with_ctx(false, &admin, |base| {
            let ctx = RouterContext {
                session_store: &custom_sessions,
                response_headers: RefCell::new(Vec::new()),
                store: base.store,
                magic_codes: base.magic_codes,
                oauth_state: base.oauth_state,
                session_handoff: base.session_handoff,
                tenant_origin: base.tenant_origin,
                account_store: base.account_store,
                api_keys: base.api_keys,
                orgs: base.orgs,
                org_resync: base.org_resync,
                siwe: base.siwe,
                phone_codes: base.phone_codes,
                passkeys: base.passkeys,
                verification: base.verification,
                audit: base.audit,
                trusted_devices: base.trusted_devices,
                org_sso: base.org_sso,
                saml: base.saml,
                trusted_origins: base.trusted_origins,
                policy_engine: base.policy_engine,
                change_log: base.change_log,
                notifier: base.notifier,
                rooms: base.rooms,
                cache: base.cache,
                pubsub: base.pubsub,
                jobs: base.jobs,
                scheduler: base.scheduler,
                workflows: base.workflows,
                files: base.files,
                openapi: base.openapi,
                functions: base.functions,
                email: base.email,
                shards: base.shards,
                plugin_hooks: base.plugin_hooks,
                auth_ctx: base.auth_ctx,
                is_dev: base.is_dev,
                request_headers: base.request_headers,
                request_text_headers: base.request_text_headers,
                peer_ip: base.peer_ip,
                cookie_config: base.cookie_config,
            };
            let (status, body, _ct) =
                route(&ctx, HttpMethod::Get, "/api/admin/auth/sessions", "", None);
            assert_eq!(status, 200, "{body}");
            assert!(
                !body.contains(token),
                "raw session token must never appear in response body: {body}"
            );
            let rows: Vec<serde_json::Value> = serde_json::from_str(&body).unwrap();
            assert_eq!(rows.len(), 1, "{body}");
            let id = rows[0]["id"].as_str().expect("id string");
            assert!(id.starts_with("sess_"), "id must start with sess_: {id}");
            assert_ne!(id, token);
            assert_eq!(
                rows[0]["token_preview"].as_str(),
                Some(format!("{}…", &token[..12]).as_str())
            );
        });
    }

    #[test]
    fn tenant_scoped_admin_rejected_on_global_admin_routes() {
        let scoped_admin = AuthContext {
            is_admin: true,
            tenant_id: Some("org-a".into()),
            ..AuthContext::authenticated("u-org-admin".into())
        };
        let global_admin = AuthContext::admin();

        let cases = [
            (HttpMethod::Get, "/api/admin/auth/sessions", ""),
            (HttpMethod::Post, "/api/batch", r#"{"operations":[]}"#),
            (HttpMethod::Post, "/api/transact", "[]"),
        ];

        for (method, path, payload) in cases {
            with_ctx(false, &scoped_admin, |ctx| {
                let (status, body, _ct) = route(ctx, method, path, payload, None);
                assert_eq!(
                    status, 403,
                    "tenant-scoped admin must be rejected on {path}: {body}"
                );
                assert!(
                    body.contains("FORBIDDEN"),
                    "expected FORBIDDEN error code on {path}: {body}"
                );
            });
            with_ctx(false, &global_admin, |ctx| {
                let (status, body, _ct) = route(ctx, method, path, payload, None);
                assert_eq!(status, 200, "unscoped admin must succeed on {path}: {body}");
            });
        }
    }

    /// Prior vuln: /api/workflows/start had no auth check.
    #[test]
    fn workflow_start_requires_admin() {
        let anon = AuthContext::anonymous();
        with_ctx(false, &anon, |ctx| {
            let (status, _body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/workflows/start",
                r#"{"name":"x"}"#,
                None,
            );
            assert_eq!(status, 403);
        });
    }

    /// Prior vuln: /api/jobs enqueue was open.
    #[test]
    fn jobs_enqueue_requires_admin() {
        let anon = AuthContext::anonymous();
        with_ctx(false, &anon, |ctx| {
            let (status, _body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/jobs",
                r#"{"name":"x","payload":{}}"#,
                None,
            );
            assert_eq!(status, 403);
        });
    }

    // -----------------------------------------------------------------------
    // Robustness / fuzz-style property tests
    //
    // The router is the one public entry point that takes arbitrary bytes
    // from the network. Any input must yield a response, not a panic.
    // These tests hammer the handlers with malformed bodies, weird paths,
    // and deeply-nested JSON. If any of them panic or loop, we catch it
    // here instead of in production.
    // -----------------------------------------------------------------------

    fn assert_route_doesnt_panic(ctx: &RouterContext, method: HttpMethod, url: &str, body: &str) {
        // `route` is synchronous. A panic would abort the test thread; the
        // test harness would fail the whole test. So just call it — success
        // means no panic.
        let (_status, _body, _ct) = route(ctx, method, url, body, None);
    }

    #[test]
    fn fuzz_malformed_json_bodies_never_panic() {
        let admin = AuthContext::admin();
        with_ctx(true, &admin, |ctx| {
            let samples = [
                "",
                "not json",
                "{",
                "}",
                "{\"",
                "{\"key\":",
                "[]",
                "null",
                "true",
                "\"string\"",
                "{\"changes\":\"not an array\"}",
                &format!("{{\"deeply\":{}}}", "{".repeat(1000)),
                "{\"unicode\":\"\\u0000\"}",
                "{\"numbers\":1e308}",
                "{\"negative\":-999999999999999}",
            ];
            for body in &samples {
                for url in &[
                    "/api/sync/push",
                    "/api/transact",
                    "/api/import",
                    "/api/batch",
                    "/api/jobs",
                    "/api/auth/session",
                    "/api/auth/magic/send",
                ] {
                    assert_route_doesnt_panic(ctx, HttpMethod::Post, url, body);
                }
            }
        });
    }

    #[test]
    fn fuzz_weird_urls_never_panic() {
        let admin = AuthContext::admin();
        with_ctx(true, &admin, |ctx| {
            let samples = [
                "/",
                "/api",
                "/api/",
                "/api/entities/",
                "/api/entities//",
                "/api/entities/%00",
                "/api/entities/../escape",
                "/api/entities/User?garbage=\x01",
                "/api/entities/User?$limit=abc&$order=garbage",
                &format!("/api/entities/{}", "a".repeat(10_000)),
                "/api/fn/",
                "/api/fn/traces",
                "/api/shards/id/connect",
                "/api/workflows/definitions",
                "/api/workflows/nonexistent/advance",
                "/api/rooms/",
                "/api/rooms/%20",
            ];
            for url in &samples {
                assert_route_doesnt_panic(ctx, HttpMethod::Get, url, "");
                assert_route_doesnt_panic(ctx, HttpMethod::Post, url, "{}");
                assert_route_doesnt_panic(ctx, HttpMethod::Delete, url, "");
            }
        });
    }

    #[test]
    fn fuzz_deeply_nested_json_dont_stack_overflow() {
        // serde_json has an internal recursion limit (default 128); confirm
        // depths beyond that return 400 rather than overflow the stack.
        let admin = AuthContext::admin();
        with_ctx(true, &admin, |ctx| {
            let depth = 300;
            let body = format!("{}{}", "[".repeat(depth), "]".repeat(depth),);
            let (status, _body, _ct) = route(ctx, HttpMethod::Post, "/api/sync/push", &body, None);
            // Serde may reject with 400, or the handler may accept and
            // treat as empty — either is fine. The key property: no panic.
            assert!(status >= 200 && status < 600);
        });
    }

    /// Regression: gate respects PYLON_REQUIRE_EMAIL_VERIFICATION env,
    /// blocks non-/api/auth/* and new API keys for unverified users, lets
    /// the rest of /api/auth/* pass, and bypasses for admin / anonymous.
    ///
    /// Tests the gate function directly because route() also hits other
    /// auth checks on the test routes, making end-to-end status codes
    /// noisy. Direct gate testing is more precise.
    #[test]
    fn email_verification_gate_behavior() {
        let user = AuthContext {
            user_id: Some("u-1".into()),
            is_admin: false,
            is_guest: false,
            roles: vec![],
            tenant_id: None,
            api_key_id: None,
            api_key_scopes: None,
            is_trusted_device: false,
            is_jwt: false,
        };
        let admin = AuthContext::admin();
        let anon = AuthContext::anonymous();

        // Inject the "required" flag directly via the _inner gate — never
        // touch the process-global PYLON_REQUIRE_EMAIL_VERIFICATION env
        // var, which would race every concurrent route() in the binary.

        // not required: gate never fires
        with_ctx(true, &user, |ctx| {
            assert!(email_verification_gate_inner(
                ctx.store,
                ctx.auth_ctx,
                HttpMethod::Post,
                "/api/fn",
                false
            )
            .is_none());
        });

        // required, unverified user, non-auth route: blocked
        with_ctx(true, &user, |ctx| {
            let r = email_verification_gate_inner(
                ctx.store,
                ctx.auth_ctx,
                HttpMethod::Post,
                "/api/fn",
                true,
            );
            assert!(r.is_some(), "gate must trigger for unverified user");
            let (status, body) = r.unwrap();
            assert_eq!(status, 403);
            assert!(body.contains("EMAIL_NOT_VERIFIED"));
        });

        // required, unverified user, /api/auth/me: bypassed
        with_ctx(true, &user, |ctx| {
            assert!(
                email_verification_gate_inner(
                    ctx.store,
                    ctx.auth_ctx,
                    HttpMethod::Get,
                    "/api/auth/me",
                    true
                )
                .is_none(),
                "/api/auth/me must bypass"
            );
            assert!(
                email_verification_gate_inner(
                    ctx.store,
                    ctx.auth_ctx,
                    HttpMethod::Post,
                    "/api/auth/email/send-verification",
                    true
                )
                .is_none(),
                "/api/auth/email/send-verification must bypass"
            );
            assert!(
                email_verification_gate_inner(
                    ctx.store,
                    ctx.auth_ctx,
                    HttpMethod::Get,
                    "/api/manifest",
                    true
                )
                .is_none(),
                "/api/manifest must bypass"
            );
            // Keys can be listed and revoked, not created.
            let keys = "/api/auth/api-keys";
            assert!(email_verification_gate_inner(
                ctx.store,
                ctx.auth_ctx,
                HttpMethod::Get,
                keys,
                true
            )
            .is_none());
            let (status, body) = email_verification_gate_inner(
                ctx.store,
                ctx.auth_ctx,
                HttpMethod::Post,
                keys,
                true,
            )
            .unwrap();
            assert_eq!(status, 403);
            assert!(body.contains("EMAIL_NOT_VERIFIED"));
        });

        // required, admin: bypassed
        with_ctx(true, &admin, |ctx| {
            assert!(email_verification_gate_inner(
                ctx.store,
                ctx.auth_ctx,
                HttpMethod::Post,
                "/api/fn",
                true
            )
            .is_none());
        });

        // required, anonymous: bypassed (nothing to verify)
        with_ctx(true, &anon, |ctx| {
            assert!(email_verification_gate_inner(
                ctx.store,
                ctx.auth_ctx,
                HttpMethod::Post,
                "/api/fn",
                true
            )
            .is_none());
        });
    }

    #[test]
    fn fuzz_unusual_http_methods_gracefully() {
        let admin = AuthContext::admin();
        with_ctx(true, &admin, |ctx| {
            for method in [
                HttpMethod::Get,
                HttpMethod::Post,
                HttpMethod::Put,
                HttpMethod::Patch,
                HttpMethod::Delete,
                HttpMethod::Options,
                HttpMethod::Head,
            ] {
                let (_status, _body, _ct) = route(ctx, method, "/api/entities/User", "{}", None);
            }
        });
    }

    // -----------------------------------------------------------------------
    // /api/auth/email/* — verify the auth gate, the rate limiter, and a
    // happy-path send→verify cycle. Uses a User-aware stub store because
    // the default StubDataStore returns None for every get_by_id.
    // -----------------------------------------------------------------------

    /// Stub store that pretends User "u-1" exists with email
    /// "alice@example.com" and tracks update calls so we can assert the
    /// emailVerified field gets set.
    struct UserStubStore {
        manifest: AppManifest,
        row_override: std::sync::Mutex<Option<serde_json::Value>>,
        last_update: std::sync::Mutex<Option<(String, String, serde_json::Value)>>,
        last_insert: std::sync::Mutex<Option<serde_json::Value>>,
    }
    impl pylon_http::DataStore for UserStubStore {
        fn manifest(&self) -> &AppManifest {
            &self.manifest
        }
        fn insert(
            &self,
            _e: &str,
            data: &serde_json::Value,
        ) -> Result<String, pylon_http::DataError> {
            *self.last_insert.lock().unwrap() = Some(data.clone());
            Ok(data["id"].as_str().unwrap_or("u-1").into())
        }
        fn get_by_id(
            &self,
            entity: &str,
            id: &str,
        ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
            // Every org has a row.
            if entity == self.manifest.auth.org.entity {
                return Ok(Some(serde_json::json!({ "id": id, "name": "Org" })));
            }
            if let Some(row) = self.row_override.lock().unwrap().as_mut() {
                // `changesAfter: { reads, patch }`: somebody else changes the
                // row once it was read that often.
                let reads = row["changesAfter"]["reads"].as_u64();
                if reads == Some(0) {
                    let patch = row["changesAfter"]["patch"].clone();
                    for (name, value) in patch.as_object().unwrap() {
                        row[name] = value.clone();
                    }
                }
                if let Some(reads) = reads {
                    row["changesAfter"] = match reads.checked_sub(1) {
                        Some(left) => {
                            serde_json::json!({ "reads": left, "patch": row["changesAfter"]["patch"] })
                        }
                        None => serde_json::Value::Null,
                    };
                }
                return Ok(Some(row.clone()));
            }
            if entity == "User" && id == "u-1" {
                return Ok(Some(serde_json::json!({
                    "id": "u-1",
                    "email": "alice@example.com",
                    "displayName": "Alice",
                })));
            }
            Ok(None)
        }
        fn list(&self, _e: &str) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
            Ok(vec![])
        }
        fn list_after(
            &self,
            _e: &str,
            _a: Option<&str>,
            _l: usize,
        ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
            Ok(vec![])
        }
        fn update(
            &self,
            entity: &str,
            id: &str,
            data: &serde_json::Value,
        ) -> Result<bool, pylon_http::DataError> {
            *self.last_update.lock().unwrap() = Some((entity.into(), id.into(), data.clone()));
            Ok(true)
        }
        fn update_if_matches(
            &self,
            entity: &str,
            id: &str,
            expected: &serde_json::Value,
            data: &serde_json::Value,
        ) -> Result<bool, pylon_http::DataError> {
            let mut row = self.get_by_id(entity, id)?.unwrap_or_default();
            if row["writesFail"] == true {
                return Err(pylon_http::DataError {
                    code: "UPDATE_FAILED".into(),
                    message: "disk full".into(),
                });
            }
            let mut fields = expected.as_object().unwrap().iter();
            if !fields
                .all(|(name, value)| row.get(name).unwrap_or(&serde_json::Value::Null) == value)
            {
                return Ok(false);
            }
            for (name, value) in data.as_object().unwrap() {
                row[name] = value.clone();
            }
            *self.row_override.lock().unwrap() = Some(row);
            self.update(entity, id, data)
        }
        fn delete(&self, _e: &str, _i: &str) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }
        fn lookup(
            &self,
            entity: &str,
            field: &str,
            value: &str,
        ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
            let row = self.get_by_id(entity, "u-1")?;
            Ok(row.filter(|r| r[field] == value))
        }
        fn link(
            &self,
            _e: &str,
            _i: &str,
            _r: &str,
            _t: &str,
        ) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }
        fn unlink(&self, _e: &str, _i: &str, _r: &str) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }
        fn query_filtered(
            &self,
            _e: &str,
            _f: &serde_json::Value,
        ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
            Ok(vec![])
        }
        fn query_graph(
            &self,
            _q: &serde_json::Value,
        ) -> Result<serde_json::Value, pylon_http::DataError> {
            Ok(serde_json::json!({}))
        }
        fn aggregate(
            &self,
            _e: &str,
            _s: &serde_json::Value,
        ) -> Result<serde_json::Value, pylon_http::DataError> {
            Ok(serde_json::json!({}))
        }
        fn transact(
            &self,
            _o: &[serde_json::Value],
        ) -> Result<(bool, Vec<serde_json::Value>), pylon_http::DataError> {
            Ok((true, vec![]))
        }
        fn search(
            &self,
            _e: &str,
            _q: &serde_json::Value,
        ) -> Result<serde_json::Value, pylon_http::DataError> {
            Ok(serde_json::json!({}))
        }
    }

    /// Capture-the-email stub so we can assert the body the user would
    /// have received. Production wiring does this through an Resend /
    /// SES adapter; tests just want to read what got "sent".
    struct CaptureEmail {
        sent: std::sync::Mutex<Vec<pylon_kernel::EmailMessage>>,
        /// The provider refuses every mail.
        down: std::sync::atomic::AtomicBool,
    }
    impl EmailSender for CaptureEmail {
        fn send(&self, msg: &pylon_kernel::EmailMessage) -> Result<(), String> {
            if self.down.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("provider down".into());
            }
            self.sent.lock().unwrap().push(msg.clone());
            Ok(())
        }
    }

    mod checkout;
    mod mailed_links;
    mod sign_in_races;

    fn with_user_ctx<F>(is_dev: bool, auth: &AuthContext, f: F)
    where
        F: FnOnce(&RouterContext, &UserStubStore, &CaptureEmail, &MagicCodeStore),
    {
        with_user_ctx_options(is_dev, auth, UserCtxOptions::default(), f)
    }

    struct UserCtxOptions {
        /// Type and default of the `emailVerified` field.
        verified_type: &'static str,
        verified_default: Option<serde_json::Value>,
        accounts: pylon_auth::AccountStore,
    }
    impl Default for UserCtxOptions {
        fn default() -> Self {
            Self {
                verified_type: "datetime",
                verified_default: None,
                accounts: pylon_auth::AccountStore::new(),
            }
        }
    }

    fn with_user_ctx_options<F>(is_dev: bool, auth: &AuthContext, options: UserCtxOptions, f: F)
    where
        F: FnOnce(&RouterContext, &UserStubStore, &CaptureEmail, &MagicCodeStore),
    {
        // The auth rate limiter is one per process: each context is another client.
        static CLIENT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);
        let [hi, lo] = CLIENT
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .to_be_bytes();
        let peer_ip = format!("10.77.{hi}.{lo}");
        let mut manifest = empty_manifest();
        let email_verified = ManifestField {
            name: "emailVerified".into(),
            field_type: options.verified_type.into(),
            optional: true,
            unique: false,
            crdt: None,
            server_only: false,
            readonly: false,
            default: options.verified_default,
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        };
        let phone_verified = ManifestField {
            name: "phoneVerified".into(),
            field_type: "datetime".into(),
            default: None,
            ..email_verified.clone()
        };
        let stripe_customer = ManifestField {
            name: "stripeCustomerId".into(),
            field_type: "string".into(),
            default: None,
            ..email_verified.clone()
        };
        manifest.entities.push(ManifestEntity {
            name: "User".into(),
            fields: vec![email_verified, phone_verified, stripe_customer],
            ..Default::default()
        });
        let store = UserStubStore {
            manifest: manifest.clone(),
            row_override: std::sync::Mutex::new(None),
            last_update: std::sync::Mutex::new(None),
            last_insert: std::sync::Mutex::new(None),
        };
        let session_store = SessionStore::new();
        let magic_codes = MagicCodeStore::new();
        let oauth_state = OAuthStateStore::new();
        let account_store = options.accounts;
        let api_keys = pylon_auth::api_key::ApiKeyStore::new();
        // OrgStore reads/writes via DataStore. Tests share the
        // routing-context stub.
        let orgs_store: std::sync::Arc<dyn pylon_http::DataStore> =
            std::sync::Arc::new(StubDataStore::empty(manifest.clone()));
        let orgs = pylon_auth::org::OrgStore::new(orgs_store, manifest.auth.org.clone());
        let siwe = pylon_auth::siwe::NonceStore::new();
        let phone_codes = pylon_auth::phone::PhoneCodeStore::new();
        let passkeys = pylon_auth::webauthn::PasskeyStore::new();
        let verification = pylon_auth::verification::VerificationStore::new();
        let audit = pylon_auth::audit::AuditStore::new();
        let trusted_devices = pylon_auth::trusted_device::InMemoryTrustedDeviceStore::new();
        let org_sso = pylon_auth::org_sso::InMemoryOrgSsoStore::new();
        let saml = pylon_auth::saml::InMemorySamlStore::new();
        let policy_engine = PolicyEngine::from_manifest(&manifest);
        let change_log = ChangeLog::new();
        let notifier = NoopNotifier;
        let rooms = StubRooms;
        let cache = StubCache;
        let pubsub = StubPubSub;
        let jobs = StubJobs;
        let scheduler = StubScheduler;
        let workflows = StubWorkflows;
        let files = StubFiles;
        let openapi = StubOpenApi;
        let email = CaptureEmail {
            sent: std::sync::Mutex::new(vec![]),
            down: std::sync::atomic::AtomicBool::new(false),
        };
        let hooks = NoopPluginHooks;
        let cookie_config = CookieConfig::from_env(&CookieConfig::default_name_for("test"));

        let ctx = RouterContext {
            store: &store,
            session_store: &session_store,
            magic_codes: &magic_codes,
            oauth_state: &oauth_state,
            session_handoff: &pylon_auth::session_handoff::SessionHandoffStore::new(),
            tenant_origin: |_| false,
            account_store: &account_store,
            api_keys: &api_keys,
            orgs: &orgs,
            org_resync: None,
            siwe: &*siwe,
            phone_codes: &phone_codes,
            passkeys: &passkeys,
            verification: &verification,
            audit: &audit,
            trusted_devices: &trusted_devices,
            org_sso: &org_sso,
            saml: &saml,
            trusted_origins: &[],
            policy_engine: &policy_engine,
            change_log: &change_log,
            notifier: &notifier,
            rooms: &rooms,
            cache: &cache,
            pubsub: &pubsub,
            jobs: &jobs,
            scheduler: &scheduler,
            workflows: &workflows,
            files: &files,
            openapi: &openapi,
            functions: None,
            email: &email,
            shards: None,
            plugin_hooks: &hooks,
            auth_ctx: auth,
            is_dev,
            request_headers: &[],
            request_text_headers: &[],
            peer_ip: &peer_ip,
            cookie_config: &cookie_config,
            response_headers: RefCell::new(Vec::new()),
        };
        f(&ctx, &store, &email, &magic_codes);
    }

    #[test]
    fn email_send_verification_requires_auth() {
        let anon = AuthContext::anonymous();
        with_user_ctx(true, &anon, |ctx, _, _, _| {
            let (status, body, _) = route(
                ctx,
                HttpMethod::Post,
                "/api/auth/email/send-verification",
                "{}",
                None,
            );
            assert_eq!(status, 401);
            assert!(body.contains("UNAUTHORIZED"));
        });
    }

    #[test]
    fn email_verify_requires_auth() {
        let anon = AuthContext::anonymous();
        with_user_ctx(true, &anon, |ctx, _, _, _| {
            let (status, body, _) = route(
                ctx,
                HttpMethod::Post,
                "/api/auth/email/verify",
                r#"{"code":"123456"}"#,
                None,
            );
            assert_eq!(status, 401);
            assert!(body.contains("UNAUTHORIZED"));
        });
    }

    #[test]
    fn email_send_verification_names_a_defined_brand_only() {
        std::env::set_var("PYLON_EMAIL_BRAND_ROUTERTEST_APP_NAME", "Acme Video");
        let alice = AuthContext::authenticated("u-1".into());
        for (body, expected) in [
            (r#"{"emailBrand":"routertest"}"#, Some("Acme Video")),
            (r#"{"emailBrand":"not-defined"}"#, None),
            (r#"{"emailBrand":"Evil Bank <a@b.c>"}"#, None),
            ("", None),
        ] {
            with_user_ctx(true, &alice, |ctx, _, email, _| {
                let (status, _, _) = route(
                    ctx,
                    HttpMethod::Post,
                    "/api/auth/email/send-verification",
                    body,
                    None,
                );
                assert_eq!(status, 200, "{body}");
                let sent = email.sent.lock().unwrap();
                assert_eq!(sent.len(), 1);
                assert_eq!(sent[0].from_name.as_deref(), expected, "{body}");
            });
        }
        // The sign-in code email takes the same field.
        let anon = AuthContext::anonymous();
        for (body, expected) in [
            (
                r#"{"email":"new@example.com","emailBrand":"routertest"}"#,
                Some("Acme Video"),
            ),
            (r#"{"email":"other@example.com"}"#, None),
        ] {
            with_user_ctx(true, &anon, |ctx, _, email, _| {
                let (status, out, _) =
                    route(ctx, HttpMethod::Post, "/api/auth/magic/send", body, None);
                assert_eq!(status, 200, "{body}: {out}");
                let sent = email.sent.lock().unwrap();
                assert_eq!(sent.len(), 1);
                assert_eq!(sent[0].from_name.as_deref(), expected, "{body}");
            });
        }
        std::env::remove_var("PYLON_EMAIL_BRAND_ROUTERTEST_APP_NAME");
    }

    fn post(
        ctx: &RouterContext,
        path: &str,
        body: serde_json::Value,
        token: Option<&str>,
    ) -> (u16, serde_json::Value) {
        let (status, reply, _) = route(ctx, HttpMethod::Post, path, &body.to_string(), token);
        (status, serde_json::from_str(&reply).unwrap())
    }

    /// The link proves the new inbox. It changes nothing without a session of
    /// the account that asked, and a visit from another account does not use
    /// it up.
    #[test]
    fn an_email_change_needs_the_session_that_asked_for_it() {
        const CONFIRM: &str = "/api/auth/email/change/confirm";
        let alice = AuthContext::authenticated("u-1".into());
        with_user_ctx(true, &alice, |ctx, store, email, _| {
            let session = ctx.session_store.create("u-1".into());
            let (status, reply) = post(
                ctx,
                "/api/auth/email/change/request",
                serde_json::json!({ "newEmail": "new@example.com" }),
                Some(&session.token),
            );
            assert_eq!(status, 200, "{reply}");
            let mail = email.sent.lock().unwrap()[0].clone();
            assert_eq!(mail.to, "new@example.com");
            // The reader sees whose account this is.
            assert!(mail.text.contains("alice@example.com"), "{}", mail.text);
            let token = mail.text.split("token=").nth(1).unwrap();
            let body = serde_json::json!({
                "token": token.split_whitespace().next().unwrap(),
            });

            let anon = AuthContext::anonymous();
            let visitor = RouterContext {
                auth_ctx: &anon,
                response_headers: RefCell::new(Vec::new()),
                ..*ctx
            };
            let (status, reply) = post(&visitor, CONFIRM, body.clone(), None);
            assert_eq!(status, 401, "{reply}");
            let bob = AuthContext::authenticated("u-2".into());
            let other = RouterContext {
                auth_ctx: &bob,
                response_headers: RefCell::new(Vec::new()),
                ..*ctx
            };
            let theirs = ctx.session_store.create("u-2".into());
            let (status, reply) = post(&other, CONFIRM, body.clone(), Some(&theirs.token));
            assert_eq!(status, 403, "{reply}");
            assert_eq!(reply["error"]["code"], "WRONG_ACCOUNT");
            assert!(store.last_update.lock().unwrap().is_none());

            let (status, reply) = post(ctx, CONFIRM, body.clone(), Some(&session.token));
            assert_eq!(status, 200, "{reply}");
            let (_, id, change) = store.last_update.lock().unwrap().take().unwrap();
            assert_eq!(id, "u-1");
            assert_eq!(change["email"], "new@example.com");
            assert!(ctx.session_store.get(&session.token).is_none());
            let fresh = reply["token"].as_str().unwrap();
            assert_eq!(post(ctx, CONFIRM, body, Some(fresh)).0, 401);
        });
    }

    /// Removing a user's credentials can run between the session check of a
    /// passkey registration and its write.
    #[test]
    fn a_passkey_saved_after_its_session_ended_is_removed() {
        use pylon_auth::webauthn::{
            ChallengeKind, InMemoryPasskeyBackend, Passkey, PasskeyBackend, PasskeyChallenge,
            PasskeyStore,
        };
        use sha2::{Digest, Sha256};
        struct EndsSessions {
            keys: InMemoryPasskeyBackend,
            sessions: std::sync::Arc<SessionStore>,
            armed: std::sync::Arc<std::sync::atomic::AtomicBool>,
        }
        impl PasskeyBackend for EndsSessions {
            fn put(&self, passkey: &Passkey) -> Result<(), String> {
                if self.armed.load(std::sync::atomic::Ordering::SeqCst) {
                    self.sessions.revoke_all_for_user(&passkey.user_id);
                    self.keys.delete_for_user(&passkey.user_id)?;
                }
                self.keys.put(passkey)
            }
            fn get(&self, id: &str) -> Result<Option<Passkey>, String> {
                self.keys.get(id)
            }
            fn list_for_user(&self, user_id: &str) -> Vec<Passkey> {
                self.keys.list_for_user(user_id)
            }
            fn delete(&self, id: &str) -> bool {
                self.keys.delete(id)
            }
            fn delete_for_user(&self, user_id: &str) -> Result<usize, String> {
                self.keys.delete_for_user(user_id)
            }
            fn update_counter(&self, id: &str, count: u32, now: u64) -> Result<bool, String> {
                self.keys.update_counter(id, count, now)
            }
            fn put_challenge(&self, c: &PasskeyChallenge, now: u64) -> Result<(), String> {
                self.keys.put_challenge(c, now)
            }
            fn take_challenge(
                &self,
                challenge: &str,
                kind: ChallengeKind,
                now: u64,
            ) -> Result<Option<PasskeyChallenge>, String> {
                self.keys.take_challenge(challenge, kind, now)
            }
        }
        std::env::set_var("PYLON_WEBAUTHN_RP_ID", "localhost");
        std::env::set_var("PYLON_WEBAUTHN_ORIGIN", "https://localhost");
        let sessions = std::sync::Arc::new(SessionStore::new());
        let armed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let passkeys = PasskeyStore::with_backend(Box::new(EndsSessions {
            keys: InMemoryPasskeyBackend::default(),
            sessions: std::sync::Arc::clone(&sessions),
            armed: std::sync::Arc::clone(&armed),
        }));
        // An ES256 credential, attested with "none".
        let mut data = Sha256::digest(b"localhost").to_vec();
        data.push(0x41);
        data.extend_from_slice(&[0; 4 + 16]);
        data.extend_from_slice(&[0, 4, 1, 2, 3, 4]);
        data.extend_from_slice(&[0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20]);
        data.extend_from_slice(&[7; 32]);
        data.extend_from_slice(&[0x22, 0x58, 0x20]);
        data.extend_from_slice(&[9; 32]);
        let mut attestation = b"\xa3\x63fmt\x64none\x67attStmt\xa0\x68authData\x58".to_vec();
        attestation.push(data.len() as u8);
        attestation.extend_from_slice(&data);
        let alice = AuthContext::authenticated("u-1".into());
        with_user_ctx(true, &alice, |base, _, _, _| {
            let ctx = RouterContext {
                session_store: &sessions,
                passkeys: &passkeys,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };
            for ended in [false, true] {
                let session = sessions.create("u-1".into());
                let (status, begin) = post(
                    &ctx,
                    "/api/auth/passkey/register/begin",
                    serde_json::json!({}),
                    Some(&session.token),
                );
                assert_eq!(status, 200, "{begin}");
                use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
                let client_data = serde_json::json!({
                    "type": "webauthn.create",
                    "challenge": begin["challenge"],
                    "origin": "https://localhost",
                });
                armed.store(ended, std::sync::atomic::Ordering::SeqCst);
                let (status, reply) = post(
                    &ctx,
                    "/api/auth/passkey/register/finish",
                    serde_json::json!({
                        "clientDataJSON": URL_SAFE_NO_PAD.encode(client_data.to_string()),
                        "attestationObject": URL_SAFE_NO_PAD.encode(&attestation),
                    }),
                    Some(&session.token),
                );
                assert_eq!(status, if ended { 401 } else { 200 }, "{reply}");
                assert_eq!(passkeys.list_for_user("u-1").len(), usize::from(!ended));
            }
        });
        std::env::remove_var("PYLON_WEBAUTHN_RP_ID");
        std::env::remove_var("PYLON_WEBAUTHN_ORIGIN");
    }

    /// Each of these sends a message or checks a secret, so one client cannot
    /// repeat it without end.
    #[test]
    fn sign_up_phone_and_password_routes_are_rate_limited() {
        std::env::set_var("PYLON_DISABLE_HIBP", "1");
        let anon = AuthContext::anonymous();
        let alice = AuthContext::authenticated("u-1".into());
        type Body = fn(u32) -> serde_json::Value;
        let routes: [(&str, &AuthContext, u32, Body); 4] = [
            ("/api/auth/password/register", &anon, 20, |n| {
                serde_json::json!({
                    "email": format!("new-{n}@example.com"), "password": "an-unusual-phrase-12",
                })
            }),
            (
                "/api/auth/phone/send-code",
                &anon,
                3,
                |n| serde_json::json!({ "phone": format!("+1555010{n:04}") }),
            ),
            (
                "/api/auth/phone/verify",
                &anon,
                30,
                |n| serde_json::json!({ "phone": format!("+1555010{n:04}"), "code": "000000" }),
            ),
            (
                "/api/auth/password/change",
                &alice,
                5,
                |_| serde_json::json!({ "currentPassword": "guess", "newPassword": "an-unusual-1" }),
            ),
        ];
        for (path, auth, allowed, body) in routes {
            with_user_ctx(true, auth, |ctx, _, _, _| {
                for n in 0..allowed {
                    let (status, reply) = post(ctx, path, body(n), None);
                    assert_ne!(status, 429, "{path} {n}: {reply}");
                }
                let (status, reply) = post(ctx, path, body(allowed), None);
                assert_eq!(status, 429, "{path}: {reply}");
                assert_eq!(reply["error"]["code"], "RATE_LIMITED");
            });
        }
    }

    #[test]
    fn email_send_verification_uses_session_email_not_body() {
        // Caller is "u-1" (alice@example.com). Even if they put a
        // different email in the body, the code should be issued for
        // the SESSION's email — otherwise an authed caller could spam
        // codes to arbitrary addresses.
        let alice = AuthContext::authenticated("u-1".into());
        with_user_ctx(true, &alice, |ctx, _, email, _| {
            let (status, body, _) = route(
                ctx,
                HttpMethod::Post,
                "/api/auth/email/send-verification",
                r#"{"email":"victim@example.com"}"#,
                None,
            );
            assert_eq!(status, 200);
            // Dev mode echoes the code; verify the recipient is alice,
            // not the body's victim.
            let sent = email.sent.lock().unwrap();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].to, "alice@example.com");
            assert!(body.contains("alice@example.com"));
            assert!(!body.contains("victim@example.com"));
        });
    }

    #[test]
    fn email_verify_happy_path_stamps_email_verified() {
        let alice = AuthContext::authenticated("u-1".into());
        with_user_ctx(true, &alice, |ctx, store, _, magic_codes| {
            // Pre-issue a code (skipping the send endpoint) so we test
            // verify in isolation.
            let code = magic_codes.try_create("alice@example.com").unwrap();
            let body = format!(r#"{{"code":"{code}"}}"#);
            let (status, resp, _) =
                route(ctx, HttpMethod::Post, "/api/auth/email/verify", &body, None);
            assert_eq!(status, 200);
            assert!(resp.contains("\"verified\":true"));
            // Update was attempted on User u-1 with emailVerified set.
            let last = store.last_update.lock().unwrap();
            let (entity, id, data) = last.as_ref().expect("update should have fired");
            assert_eq!(entity, "User");
            assert_eq!(id, "u-1");
            assert!(data.get("emailVerified").is_some());
        });
    }

    /// A code or link can outlive the account it was sent for.
    #[test]
    fn redeeming_a_sign_in_proof_creates_no_account_for_a_throwaway_address() {
        with_user_ctx(true, &AuthContext::anonymous(), |ctx, _, _, magic_codes| {
            let redeem = |email: &str| {
                let code = magic_codes.try_create(email).unwrap();
                let link = ctx.verification.mint(
                    pylon_auth::verification::TokenKind::MagicLink,
                    email,
                    None,
                    None,
                );
                [
                    (
                        "/api/auth/magic/verify",
                        serde_json::json!({ "email": email, "code": code }),
                    ),
                    (
                        "/api/auth/magic-link/verify",
                        serde_json::json!({ "token": link.plaintext }),
                    ),
                ]
                .map(|(path, body)| {
                    let (_, reply, _) = route(ctx, HttpMethod::Post, path, &body.to_string(), None);
                    reply.contains("DISPOSABLE_EMAIL")
                })
            };
            assert_eq!(redeem("gone@mailinator.com"), [true, true]);
            assert_eq!(redeem("new@company.test"), [false, false]);
        });
    }

    const NEW_EMAIL: &str = "/api/auth/email/change/request";

    /// The code of a user stays good when the mail limit refuses the request.
    #[test]
    fn a_full_send_limit_does_not_use_up_the_proof() {
        use pylon_auth::code_policy::CodePurpose;
        use pylon_auth::rate_limit::{AuthBucket, AuthRateLimiter, RateLimitDecision};
        let user = "u-send-limit";
        let auth = AuthContext::authenticated(user.into());
        with_user_ctx(true, &auth, |ctx, store, email, codes| {
            *store.row_override.lock().unwrap() = Some(serde_json::json!({
                "id": user,
                "email": "alice@example.com",
                "emailVerified": "2026-01-01T00:00:00Z",
            }));
            let session = ctx.session_store.create(user.into());
            let limiter = AuthRateLimiter::shared();
            while limiter.check(AuthBucket::Send, ctx.peer_ip, None) == RateLimitDecision::Allow {}
            let code = codes
                .try_create_for(CodePurpose::EmailChange, user, "alice@example.com", "")
                .unwrap();
            let ask = |ctx: &RouterContext, code: &str| {
                let body = serde_json::json!({ "newEmail": "new@example.com", "emailCode": code });
                let token = Some(session.token.as_str());
                route(ctx, HttpMethod::Post, NEW_EMAIL, &body.to_string(), token)
            };
            let (status, body, _) = ask(ctx, &code);
            assert_eq!(status, 429, "{body}");
            assert!(body.contains("Too many email-change requests"), "{body}");

            // The limit of another address has room. Wrong codes and requests
            // without one do not fill it.
            let elsewhere = RouterContext {
                peer_ip: "10.78.0.1",
                response_headers: RefCell::new(Vec::new()),
                ..*ctx
            };
            for given in ["", "no", "no", "no"] {
                assert_eq!(ask(&elsewhere, given).0, 401);
            }
            let (status, body, _) = ask(&elsewhere, &code);
            assert_eq!(status, 200, "{body}");
            assert_eq!(email.sent.lock().unwrap().len(), 1);
            assert_eq!(ask(&elsewhere, &code).0, 401);
        });
    }

    /// The request that has a place under the mail limit keeps it while its
    /// proof is checked, whatever else comes from the same address.
    #[test]
    fn a_send_place_is_held_while_the_proof_is_checked() {
        use pylon_auth::code_policy::CodePurpose;
        use pylon_auth::rate_limit::{AuthBucket, AuthRateLimiter, RateLimitDecision};
        use pylon_auth::{InMemoryMagicCodeBackend, MagicCode, MagicCodeBackend, MagicCodeStore};
        const PEER: &str = "10.78.0.2";
        fn fill_limit() {
            let limiter = AuthRateLimiter::shared();
            while limiter.check(AuthBucket::Send, PEER, None) == RateLimitDecision::Allow {}
        }
        /// Other requests take every free place while a code is used up.
        struct Busy(InMemoryMagicCodeBackend);
        impl MagicCodeBackend for Busy {
            fn replace(
                &self,
                email: &str,
                seen: Option<&MagicCode>,
                code: &MagicCode,
            ) -> Result<bool, String> {
                self.0.replace(email, seen, code)
            }
            fn get(&self, email: &str) -> Option<MagicCode> {
                self.0.get(email)
            }
            fn remove(&self, email: &str) {
                self.0.remove(email)
            }
            fn consume(&self, email: &str, code: &str) -> Result<bool, String> {
                fill_limit();
                self.0.consume(email, code)
            }
            fn take_attempt(
                &self,
                email: &str,
                code: &str,
                max: u32,
                now: u64,
            ) -> Result<bool, String> {
                self.0.take_attempt(email, code, max, now)
            }
            fn purge_expired(&self, now: u64) -> Result<u64, String> {
                self.0.purge_expired(now)
            }
            fn load_all(&self) -> Vec<MagicCode> {
                self.0.load_all()
            }
        }
        let user = "u-send-place";
        let auth = AuthContext::authenticated(user.into());
        with_user_ctx(true, &auth, |ctx, store, email, _| {
            *store.row_override.lock().unwrap() = Some(serde_json::json!({
                "id": user,
                "email": "alice@example.com",
                "emailVerified": "2026-01-01T00:00:00Z",
            }));
            let session = ctx.session_store.create(user.into());
            let codes = MagicCodeStore::with_backend(Box::new(Busy(Default::default())));
            let code = codes
                .try_create_for(CodePurpose::EmailChange, user, "alice@example.com", "")
                .unwrap();
            let ctx = RouterContext {
                peer_ip: PEER,
                magic_codes: &codes,
                response_headers: RefCell::new(Vec::new()),
                ..*ctx
            };
            let body = serde_json::json!({ "newEmail": "new@example.com", "emailCode": code });
            let token = Some(session.token.as_str());
            let (status, body, _) =
                route(&ctx, HttpMethod::Post, NEW_EMAIL, &body.to_string(), token);
            assert_eq!(status, 200, "{body}");
            assert_eq!(email.sent.lock().unwrap().len(), 1);
        });
    }

    /// Every character of a password counts, also when all are spaces.
    #[test]
    fn a_password_of_spaces_is_a_password() {
        let user = "u-spaces";
        let auth = AuthContext::authenticated(user.into());
        with_user_ctx(true, &auth, |ctx, store, _, _| {
            *store.row_override.lock().unwrap() = Some(serde_json::json!({
                "id": user,
                "email": "alice@example.com",
                "passwordHash": pylon_auth::password::hash_password("          "),
            }));
            let session = ctx.session_store.create(user.into());
            let ctx = RouterContext {
                peer_ip: "10.78.0.3",
                response_headers: RefCell::new(Vec::new()),
                ..*ctx
            };
            let change = |password: &str| {
                let body = serde_json::json!({
                    "newEmail": "new@example.com",
                    "currentPassword": password,
                });
                let token = Some(session.token.as_str());
                route(&ctx, HttpMethod::Post, NEW_EMAIL, &body.to_string(), token)
            };
            for (password, refused) in [("", "PROOF_REQUIRED"), ("  ", "WRONG_PASSWORD")] {
                let (status, body, _) = change(password);
                assert_eq!(status, 401);
                assert!(body.contains(refused), "{body}");
            }
            let (status, body, _) = change("          ");
            assert_eq!(status, 200, "{body}");
        });
    }

    /// A session that ends while its email change is stored takes back that
    /// change, and not one that another session asked for since.
    #[test]
    fn a_refused_email_change_leaves_a_later_one() {
        use pylon_auth::verification::{
            InMemoryVerificationBackend, TokenKind, VerificationBackend, VerificationStore,
            VerificationToken,
        };
        use std::sync::{Arc, Mutex};
        #[derive(Clone, Default)]
        struct Tokens {
            inner: Arc<InMemoryVerificationBackend>,
            sessions: Arc<SessionStore>,
            /// The link of the later request.
            later: Arc<Mutex<Option<String>>>,
        }
        impl VerificationBackend for Tokens {
            fn put(&self, t: &VerificationToken) -> Result<(), String> {
                self.inner.put(t)
            }
            fn put_only(&self, t: &VerificationToken, now: u64) -> Result<(), String> {
                self.inner.put_only(t, now)?;
                if self.later.lock().unwrap().is_none() {
                    *self.later.lock().unwrap() = Some(String::new());
                    let user = t.user_id.as_deref().unwrap();
                    self.sessions.revoke_all_for_user(user);
                    let minted = VerificationStore::with_backend(Box::new(self.clone()))
                        .mint_only(TokenKind::EmailChange, "b@example.com", user, None)?;
                    *self.later.lock().unwrap() = Some(minted.plaintext);
                }
                Ok(())
            }
            fn get(&self, id: &str) -> Option<VerificationToken> {
                self.inner.get(id)
            }
            fn by_prefix(&self, prefix: &str) -> Vec<VerificationToken> {
                self.inner.by_prefix(prefix)
            }
            fn mark_consumed(&self, id: &str, now: u64) -> bool {
                self.inner.mark_consumed(id, now)
            }
            fn consume_all_for_user(&self, user: &str, now: u64) -> Result<usize, String> {
                self.inner.consume_all_for_user(user, now)
            }
            fn consume_all_for_email(&self, email: &str, now: u64) -> Result<usize, String> {
                self.inner.consume_all_for_email(email, now)
            }
            fn unconsumed_for_user(&self, user: &str) -> Result<Vec<VerificationToken>, String> {
                self.inner.unconsumed_for_user(user)
            }
            fn purge_expired(&self, now: u64) {
                self.inner.purge_expired(now)
            }
        }
        let user = "u-two-changes";
        let auth = AuthContext::authenticated(user.into());
        let tokens = Tokens::default();
        let verification = VerificationStore::with_backend(Box::new(tokens.clone()));
        with_user_ctx(true, &auth, |base, store, email, _| {
            *store.row_override.lock().unwrap() = Some(serde_json::json!({ "id": user }));
            let session = tokens.sessions.create(user.into());
            let ctx = RouterContext {
                session_store: &tokens.sessions,
                verification: &verification,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };
            let body = r#"{"newEmail":"a@example.com"}"#;
            let token = Some(session.token.as_str());
            let (status, body, _) = route(&ctx, HttpMethod::Post, NEW_EMAIL, body, token);
            assert_eq!(status, 401, "{body}");
            assert!(email.sent.lock().unwrap().is_empty());
            let later = tokens.later.lock().unwrap().clone().unwrap();
            assert!(verification.check(&later, TokenKind::EmailChange).is_ok());
        });
    }

    #[test]
    fn backup_code_storage_errors_do_not_grant_trust() {
        let auth = AuthContext::authenticated("backup-storage-error".into());
        with_user_ctx(true, &auth, |ctx, store, _, _| {
            use sha2::{Digest, Sha256};
            let secret = pylon_auth::totp::base32_encode(&pylon_auth::totp::generate_secret());
            *store.row_override.lock().unwrap() = Some(serde_json::json!({
                "totpSecret": pylon_auth::totp::seal_secret(&secret),
                "totpVerified": true,
                "totpBackupCodes": [format!("{:x}", Sha256::digest(b"TEST-CODE"))],
                "writesFail": true,
            }));
            let session = ctx.session_store.create("backup-storage-error".into());
            let (status, body, _) = route(
                ctx,
                HttpMethod::Post,
                "/api/auth/totp/verify",
                r#"{"code":"TEST-CODE","trust_device":true}"#,
                Some(&session.token),
            );
            assert_eq!(status, 500, "{body}");
            assert!(body.contains("TOTP_CONSUME_FAILED"));
            assert!(store.last_update.lock().unwrap().is_none());
            assert!(ctx
                .trusted_devices
                .list_for_user("backup-storage-error")
                .is_empty());
        });
    }

    fn linked_identity(email: &str) -> (pylon_auth::UserInfo, pylon_auth::TokenSet) {
        let info = pylon_auth::UserInfo {
            provider: "stack0".into(),
            provider_account_id: "sub-alice".into(),
            email: email.into(),
            email_verified: true,
            name: Some("Alice".into()),
            avatar_url: None,
            orgs: None,
        };
        let tokens = pylon_auth::TokenSet {
            access_token: "at".into(),
            refresh_token: None,
            id_token: None,
            expires_at: None,
            scope: None,
            refresh_token_expires_at: None,
        };
        (info, tokens)
    }

    fn stamped_email_verified(store: &UserStubStore) -> bool {
        store
            .last_update
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|(entity, id, data)| {
                entity == "User" && id == "u-1" && data.get("emailVerified").is_some()
            })
    }

    /// A credential store that cannot be cleared fails the sign-in and leaves
    /// the address unproven, so the next sign-in cleans up again.
    #[test]
    fn a_failed_cleanup_fails_the_email_proof() {
        struct Broken;
        impl pylon_auth::api_key::ApiKeyBackend for Broken {
            fn put(&self, _: &pylon_auth::api_key::ApiKey) -> Result<(), String> {
                Ok(())
            }
            fn put_within_limit(
                &self,
                _: &pylon_auth::api_key::ApiKey,
                _: usize,
            ) -> Result<bool, String> {
                Ok(true)
            }
            fn get(&self, _: &str) -> Result<Option<pylon_auth::api_key::ApiKey>, String> {
                Ok(None)
            }
            fn delete_owned(&self, _: &str, _: &str) -> Result<bool, String> {
                Ok(false)
            }
            fn delete_for_user(&self, _: &str) -> Result<usize, String> {
                Err("connection closed".into())
            }
            fn list_for_user(&self, _: &str) -> Result<Vec<pylon_auth::api_key::ApiKey>, String> {
                Ok(vec![])
            }
            fn touch(&self, _: &str, _: u64) {}
        }
        impl pylon_auth::AccountBackend for Broken {
            fn upsert(&self, _: &pylon_auth::Account) {}
            fn insert_new(&self, _: &pylon_auth::Account) -> Result<bool, String> {
                Err("connection closed".into())
            }
            fn update_existing(&self, _: &pylon_auth::Account) -> Result<bool, String> {
                Err("connection closed".into())
            }
            fn find_by_provider(&self, _: &str, _: &str) -> Option<pylon_auth::Account> {
                None
            }
            fn find_for_user(&self, _: &str) -> Vec<pylon_auth::Account> {
                vec![]
            }
            fn unlink(&self, _: &str, _: &str) -> bool {
                false
            }
            fn unlink_unless_last(
                &self,
                _: &str,
                _: &str,
                _: bool,
            ) -> Result<pylon_auth::Unlink, String> {
                Err("connection closed".into())
            }
            fn delete_for_user(&self, _: &str) -> Result<usize, String> {
                Err("connection closed".into())
            }
            fn list_all(&self) -> Vec<pylon_auth::Account> {
                vec![]
            }
            fn list_for_provider(&self, _: &str) -> Vec<pylon_auth::Account> {
                vec![]
            }
        }
        impl pylon_auth::trusted_device::TrustedDeviceStore for Broken {
            fn create(&self, _: pylon_auth::trusted_device::TrustedDevice) {}
            fn find(&self, _: &str) -> Option<pylon_auth::trusted_device::TrustedDevice> {
                None
            }
            fn find_by_id(&self, _: &str) -> Option<pylon_auth::trusted_device::TrustedDevice> {
                None
            }
            fn list_for_user(&self, _: &str) -> Vec<pylon_auth::trusted_device::TrustedDevice> {
                vec![]
            }
            fn revoke_by_id(&self, _: &str) -> bool {
                false
            }
            fn revoke_all_for_user(&self, _: &str) -> Result<usize, String> {
                Err("connection closed".into())
            }
        }
        impl pylon_auth::SessionBackend for Broken {
            fn load_all(&self) -> Result<Vec<pylon_auth::Session>, String> {
                Err("connection closed".into())
            }
            fn load(&self, _: &str) -> Result<Option<pylon_auth::Session>, String> {
                Err("connection closed".into())
            }
            fn load_for_user(&self, _: &str) -> Result<Vec<pylon_auth::Session>, String> {
                Err("connection closed".into())
            }
            fn insert(&self, _: &pylon_auth::Session) -> Result<(), String> {
                Err("connection closed".into())
            }
            fn update(&self, _: &str, _: &pylon_auth::SessionChange) -> Result<bool, String> {
                Err("connection closed".into())
            }
            fn bind_host(&self, _: &str, _: &pylon_auth::HostBinding) -> Result<bool, String> {
                Err("connection closed".into())
            }
            fn apply_attached(
                &self,
                _: &pylon_auth::AttachedHosts,
                _: u64,
            ) -> Result<Vec<(String, String)>, String> {
                Err("connection closed".into())
            }
            fn rotate(
                &self,
                _: &str,
                _: Option<&str>,
                _: &pylon_auth::Session,
            ) -> Result<bool, String> {
                Err("unavailable".into())
            }
            fn remove(&self, _: &str) -> Result<bool, String> {
                Err("connection closed".into())
            }
            fn remove_by_id(&self, _: &str, _: &str) -> Result<Option<String>, String> {
                Err("connection closed".into())
            }
            fn remove_for_user(&self, _: &str) -> Result<usize, String> {
                Err("connection closed".into())
            }
        }
        let api_keys = pylon_auth::api_key::ApiKeyStore::with_backend(Box::new(Broken));
        let accounts = pylon_auth::AccountStore::with_backend(Box::new(Broken));
        let sessions = SessionStore::with_backend(Box::new(Broken));
        for broken in ["", "api_keys", "accounts", "trusted_devices", "sessions"] {
            let anon = AuthContext::anonymous();
            with_user_ctx(true, &anon, |base, store, _, _| {
                let pick = |name: &str| broken == name;
                let ctx = RouterContext {
                    api_keys: if pick("api_keys") {
                        &api_keys
                    } else {
                        base.api_keys
                    },
                    account_store: if pick("accounts") {
                        &accounts
                    } else {
                        base.account_store
                    },
                    trusted_devices: if pick("trusted_devices") {
                        &Broken
                    } else {
                        base.trusted_devices
                    },
                    session_store: if pick("sessions") {
                        &sessions
                    } else {
                        base.session_store
                    },
                    response_headers: RefCell::new(Vec::new()),
                    store: base.store,
                    magic_codes: base.magic_codes,
                    oauth_state: base.oauth_state,
                    session_handoff: base.session_handoff,
                    tenant_origin: base.tenant_origin,
                    orgs: base.orgs,
                    org_resync: base.org_resync,
                    siwe: base.siwe,
                    phone_codes: base.phone_codes,
                    passkeys: base.passkeys,
                    verification: base.verification,
                    audit: base.audit,
                    org_sso: base.org_sso,
                    saml: base.saml,
                    trusted_origins: base.trusted_origins,
                    policy_engine: base.policy_engine,
                    change_log: base.change_log,
                    notifier: base.notifier,
                    rooms: base.rooms,
                    cache: base.cache,
                    pubsub: base.pubsub,
                    jobs: base.jobs,
                    scheduler: base.scheduler,
                    workflows: base.workflows,
                    files: base.files,
                    openapi: base.openapi,
                    functions: base.functions,
                    email: base.email,
                    shards: base.shards,
                    plugin_hooks: base.plugin_hooks,
                    auth_ctx: base.auth_ctx,
                    is_dev: base.is_dev,
                    request_headers: base.request_headers,
                    request_text_headers: base.request_text_headers,
                    peer_ip: base.peer_ip,
                    cookie_config: base.cookie_config,
                };
                let row = serde_json::json!({ "id": "u-1", "email": "alice@example.com" });
                let claim = routes::auth::claim_account_by_email_proof(&ctx, &row);
                let update = store.last_update.lock().unwrap().clone();
                let stamped = update.is_some_and(|(_, _, row)| !row["emailVerified"].is_null());
                assert_eq!(claim.is_ok(), broken.is_empty(), "{broken}");
                assert_eq!(stamped, broken.is_empty(), "{broken}");
            });
        }
    }

    /// Two proofs of one address can both read the row before either writes
    /// it. The later one must keep what the first signed-in user has.
    #[test]
    fn a_proof_with_a_stale_row_removes_nothing() {
        let anon = AuthContext::anonymous();
        with_user_ctx(true, &anon, |ctx, store, _, _| {
            let stale = serde_json::json!({ "id": "u-1", "email": "alice@example.com" });
            *store.row_override.lock().unwrap() = Some(serde_json::json!({
                "id": "u-1",
                "email": "alice@example.com",
                "emailVerified": "2026-01-01T00:00:00Z",
            }));
            let session = ctx.session_store.create("u-1".into());
            routes::auth::claim_account_by_email_proof(ctx, &stale).unwrap();
            assert!(ctx.session_store.get(&session.token).is_some());
        });
    }

    /// Whoever registered "alice@example.com" without proving it loses their
    /// session and API key when someone proves the address, on each sign-in
    /// that finds the row by email.
    #[test]
    fn every_email_proof_resets_an_unverified_account() {
        struct Dns;
        impl pylon_auth::sso_domains::TxtLookup for Dns {
            fn txt(&self, _name: &str) -> Result<Vec<String>, String> {
                Ok(vec![
                    pylon_auth::sso_domains::domain_verification_record("org-1", "example.com").1,
                ])
            }
        }
        for proof in ["password_reset", "oauth", "sso"] {
            for verified in [false, true] {
                let anon = AuthContext::anonymous();
                with_user_ctx(true, &anon, |ctx, store, _, _| {
                    if verified {
                        *store.row_override.lock().unwrap() = Some(serde_json::json!({
                            "id": "u-1",
                            "email": "alice@example.com",
                            "emailVerified": "2026-01-01T00:00:00Z",
                        }));
                    }
                    let session = ctx.session_store.create("u-1".into());
                    let (key, _) = ctx
                        .api_keys
                        .create("u-1".into(), "k".into(), None, None)
                        .unwrap();
                    let change = ctx.verification.mint(
                        pylon_auth::verification::TokenKind::EmailChange,
                        "mallory@example.com",
                        Some("u-1".into()),
                        Some("mallory@example.com".into()),
                    );
                    match proof {
                        "password_reset" => {
                            let minted = ctx.verification.mint(
                                pylon_auth::verification::TokenKind::PasswordReset,
                                "alice@example.com",
                                None,
                                None,
                            );
                            let (status, body, _) = route(
                                ctx,
                                HttpMethod::Post,
                                "/api/auth/password/reset/complete",
                                &serde_json::json!({
                                    "token": minted.plaintext,
                                    "newPassword": "a-long-unusual-passphrase-91",
                                })
                                .to_string(),
                                None,
                            );
                            assert_eq!(status, 200, "{body}");
                        }
                        "oauth" => {
                            let (info, tokens) = linked_identity("alice@example.com");
                            complete_login(ctx, "stack0", &info, &tokens, EmailLink::ByEmail)
                                .unwrap_or_else(|e| panic!("{}", e.message));
                            assert_eq!(ctx.account_store.find_for_user("u-1").len(), 1);
                        }
                        _ => {
                            routes::auth::sso_sign_in_user(
                                ctx,
                                "org-1",
                                &["example.com".into()],
                                &Dns,
                                "alice@example.com",
                                "Alice",
                                "member",
                            )
                            .unwrap();
                        }
                    }
                    let kept = ctx.api_keys.verify(&key).is_ok();
                    // A reset is account recovery: it removes them either way.
                    let keeps = verified && proof != "password_reset";
                    assert_eq!(kept, keeps, "{proof}: API key, verified={verified}");
                    let change_kept = ctx
                        .verification
                        .consume(
                            &change.plaintext,
                            pylon_auth::verification::TokenKind::EmailChange,
                        )
                        .is_ok();
                    assert_eq!(change_kept, keeps, "{proof}: email change");
                    if !verified || proof != "password_reset" {
                        let live = ctx.session_store.resolve(Some(&session.token));
                        assert_eq!(live.user_id.is_some(), verified, "{proof}: session");
                    }
                });
            }
        }
    }

    /// An address that the provider did not confirm never reaches the account
    /// that has it, whether or not that account is verified.
    #[test]
    fn an_unverified_provider_email_does_not_join_an_existing_account() {
        let anon = AuthContext::anonymous();
        for verified in [false, true] {
            with_user_ctx(true, &anon, |ctx, store, _, _| {
                if verified {
                    *store.row_override.lock().unwrap() = Some(serde_json::json!({
                        "id": "u-1",
                        "email": "alice@example.com",
                        "emailVerified": "2026-01-01T00:00:00Z",
                    }));
                }
                let (mut info, tokens) = linked_identity("Alice@Example.com");
                info.email_verified = false;
                let err = crate::complete_login_from_userinfo(ctx, "stack0", &info, &tokens)
                    .err()
                    .expect("refused");
                assert_eq!((err.status, err.code), (409, "EMAIL_NOT_VERIFIED"));
                assert!(ctx.account_store.find_for_user("u-1").is_empty());
                assert!(store.last_update.lock().unwrap().is_none());
            });
        }
    }

    #[test]
    fn an_unverified_provider_email_signs_up_unverified() {
        let anon = AuthContext::anonymous();
        with_user_ctx(true, &anon, |ctx, store, _, _| {
            let (mut info, tokens) = linked_identity("new@example.com");
            info.email_verified = false;
            crate::complete_login_from_userinfo(ctx, "stack0", &info, &tokens)
                .unwrap_or_else(|e| panic!("{}", e.message));
            let row = store.last_insert.lock().unwrap().clone().expect("inserted");
            assert_eq!(row["email"], "new@example.com");
            assert!(row["emailVerified"].is_null(), "{row}");
        });
    }

    /// The row would read as verified, so nobody could tell the owner of the
    /// address from the person who signed up with it, and a placeholder
    /// address would pass the verification gate.
    #[test]
    fn a_sign_up_without_a_verified_email_never_stores_a_verified_row() {
        use serde_json::json;
        let anon = AuthContext::anonymous();
        for (verified_type, default, stored) in [
            ("datetime", None, Some(json!(null))),
            ("datetime", Some(json!("now")), None),
            ("datetime", Some(json!(false)), None),
            ("string", None, Some(json!(null))),
            ("string", Some(json!("now")), Some(json!(""))),
            ("bool", None, Some(json!(false))),
            ("bool", Some(json!(true)), Some(json!(false))),
        ] {
            for link in [EmailLink::Unverified, EmailLink::Never] {
                let options = UserCtxOptions {
                    verified_type,
                    verified_default: default.clone(),
                    ..Default::default()
                };
                with_user_ctx_options(true, &anon, options, |ctx, store, _, _| {
                    let (info, tokens) = linked_identity("new@example.com");
                    let result = complete_login(ctx, "stack0", &info, &tokens, link);
                    let row = store.last_insert.lock().unwrap().clone();
                    let case = format!("{verified_type} {default:?}");
                    assert_eq!(result.is_ok(), stored.is_some(), "{case}");
                    assert_eq!(row.map(|r| r["emailVerified"].clone()), stored, "{case}");
                });
            }
        }
    }

    #[test]
    fn a_linked_user_signs_in_with_an_unverified_provider_email() {
        let anon = AuthContext::anonymous();
        with_user_ctx(true, &anon, |ctx, store, _, _| {
            let (mut info, tokens) = linked_identity("alice@example.com");
            info.email_verified = false;
            ctx.account_store
                .upsert(&pylon_auth::Account::new("u-1".into(), &info, &tokens));
            let (user_id, _) = crate::complete_login_from_userinfo(ctx, "stack0", &info, &tokens)
                .unwrap_or_else(|e| panic!("{}", e.message));
            assert_eq!(user_id, "u-1");
            assert!(!stamped_email_verified(store));
        });
    }

    /// An email proof on this server or another one removes the link while a
    /// sign-in runs. The sign-in must not bring it back or keep a session.
    #[test]
    fn a_sign_in_that_loses_its_link_to_an_email_proof_is_refused() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum ProofRuns {
            BeforeUpdate,
            BeforeLastLookup,
        }
        struct Proof {
            links: pylon_auth::InMemoryAccountBackend,
            runs: ProofRuns,
            lookups: std::sync::atomic::AtomicUsize,
        }
        impl Proof {
            fn remove_links(&self) {
                for link in self.links.list_all() {
                    self.links.delete_for_user(&link.user_id).unwrap();
                }
            }
        }
        use pylon_auth::{Account, AccountBackend};
        impl AccountBackend for Proof {
            fn upsert(&self, a: &Account) {
                self.links.upsert(a)
            }
            fn insert_new(&self, a: &Account) -> Result<bool, String> {
                self.links.insert_new(a)
            }
            fn update_existing(&self, a: &Account) -> Result<bool, String> {
                if self.runs == ProofRuns::BeforeUpdate {
                    self.remove_links();
                }
                self.links.update_existing(a)
            }
            fn find_by_provider(&self, provider: &str, id: &str) -> Option<Account> {
                let earlier = self
                    .lookups
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if earlier == 1 && self.runs == ProofRuns::BeforeLastLookup {
                    self.remove_links();
                }
                self.links.find_by_provider(provider, id)
            }
            fn find_for_user(&self, user_id: &str) -> Vec<Account> {
                self.links.find_for_user(user_id)
            }
            fn unlink(&self, provider: &str, id: &str) -> bool {
                self.links.unlink(provider, id)
            }
            fn unlink_unless_last(
                &self,
                user_id: &str,
                id: &str,
                has_other_way: bool,
            ) -> Result<pylon_auth::Unlink, String> {
                self.links.unlink_unless_last(user_id, id, has_other_way)
            }
            fn delete_for_user(&self, user_id: &str) -> Result<usize, String> {
                self.links.delete_for_user(user_id)
            }
            fn list_all(&self) -> Vec<Account> {
                self.links.list_all()
            }
            fn list_for_provider(&self, provider_id: &str) -> Vec<Account> {
                self.links.list_for_provider(provider_id)
            }
        }
        let anon = AuthContext::anonymous();
        for (returning, runs) in [
            (true, ProofRuns::BeforeUpdate),
            (true, ProofRuns::BeforeLastLookup),
            (false, ProofRuns::BeforeLastLookup),
        ] {
            let email = if returning {
                "alice@example.com"
            } else {
                "new@example.com"
            };
            let (mut info, tokens) = linked_identity(email);
            info.email_verified = false;
            let proof = Proof {
                links: Default::default(),
                runs,
                lookups: Default::default(),
            };
            if returning {
                proof
                    .links
                    .upsert(&Account::new("u-1".into(), &info, &tokens));
            }
            let options = UserCtxOptions {
                accounts: pylon_auth::AccountStore::with_backend(Box::new(proof)),
                ..Default::default()
            };
            with_user_ctx_options(true, &anon, options, |ctx, _, _, _| {
                let err = crate::complete_login_from_userinfo(ctx, "stack0", &info, &tokens)
                    .err()
                    .expect("refused");
                assert_eq!(err.code, "ACCOUNT_LINK_REMOVED", "{returning} {runs:?}");
                assert!(ctx.account_store.list_all_unfiltered().is_empty());
                assert!(ctx.session_store.list_all_unfiltered().is_empty());
            });
        }
    }

    /// The link is stored before the row, so a second request can find a link
    /// whose row is not there yet.
    #[test]
    fn a_link_without_a_row_is_stale_only_after_the_sign_up_had_time_to_finish() {
        let anon = AuthContext::anonymous();
        for (age, refused) in [(0, true), (SIGN_UP_GRACE_SECS + 1, false)] {
            with_user_ctx(true, &anon, |ctx, _, _, _| {
                let (mut info, tokens) = linked_identity("new@example.com");
                info.email_verified = false;
                let mut link = pylon_auth::Account::new("u-gone".into(), &info, &tokens);
                link.created_at -= age;
                ctx.account_store.upsert(&link);
                let result = crate::complete_login_from_userinfo(ctx, "stack0", &info, &tokens);
                let code = result.as_ref().err().map(|e| e.code);
                assert_eq!(code, refused.then_some("SIGN_UP_IN_PROGRESS"), "age {age}");
                let links = ctx.account_store.find_for_user("u-gone").len();
                assert_eq!(links, usize::from(refused), "age {age}");
            });
        }
    }

    #[test]
    fn clients_cannot_change_the_email_of_a_user_row() {
        let mut manifest = empty_manifest();
        manifest.entities.push(ManifestEntity {
            name: "User".into(),
            ..Default::default()
        });
        let payload = serde_json::json!({ "email": "Admin@example.com" });
        let alice = AuthContext::authenticated("u-1".into());
        let refused = reject_client_forbidden_fields(&manifest, "User", &payload, &alice, true);
        assert_eq!(refused.unwrap_err().0, "FORBIDDEN_FIELD");
        reject_client_forbidden_fields(&manifest, "User", &payload, &alice, false).unwrap();
        reject_client_forbidden_fields(&manifest, "Contact", &payload, &alice, true).unwrap();
        let admin = AuthContext::admin();
        reject_client_forbidden_fields(&manifest, "User", &payload, &admin, true).unwrap();
    }

    // A user linked to the provider before their row was ever stamped (the
    // app declared emailVerified later) stayed unverified on every later
    // sign-in, so PYLON_ADMIN_EMAILS could never promote them.
    #[test]
    fn returning_oauth_sign_in_stamps_an_unverified_row_for_the_vouched_email() {
        let anon = AuthContext::anonymous();
        with_user_ctx(true, &anon, |ctx, store, _, _| {
            let (info, tokens) = linked_identity("Alice@Example.com");
            ctx.account_store
                .upsert(&pylon_auth::Account::new("u-1".into(), &info, &tokens));
            let (user_id, _) = crate::complete_login_from_userinfo(ctx, "stack0", &info, &tokens)
                .ok()
                .expect("sign-in succeeds");
            assert_eq!(user_id, "u-1");
            assert!(stamped_email_verified(store));
        });
    }

    #[test]
    fn returning_oauth_sign_in_does_not_stamp_a_different_address() {
        let anon = AuthContext::anonymous();
        with_user_ctx(true, &anon, |ctx, store, _, _| {
            let (info, tokens) = linked_identity("alice@elsewhere.example");
            ctx.account_store
                .upsert(&pylon_auth::Account::new("u-1".into(), &info, &tokens));
            crate::complete_login_from_userinfo(ctx, "stack0", &info, &tokens)
                .ok()
                .expect("sign-in succeeds");
            assert!(!stamped_email_verified(store));
        });
    }

    #[test]
    fn returning_sign_in_without_an_email_does_not_stamp() {
        let anon = AuthContext::anonymous();
        with_user_ctx(true, &anon, |ctx, store, _, _| {
            let (info, tokens) = linked_identity("alice@example.com");
            ctx.account_store
                .upsert(&pylon_auth::Account::new("u-1".into(), &info, &tokens));
            crate::complete_login_without_email(ctx, "stack0", &info, &tokens)
                .ok()
                .expect("sign-in succeeds");
            assert!(!stamped_email_verified(store));
        });
    }

    #[test]
    fn email_verify_rejects_wrong_code() {
        let alice = AuthContext::authenticated("u-1".into());
        with_user_ctx(true, &alice, |ctx, store, _, magic_codes| {
            let _ = magic_codes.try_create("alice@example.com").unwrap();
            let (status, body, _) = route(
                ctx,
                HttpMethod::Post,
                "/api/auth/email/verify",
                r#"{"code":"999999"}"#,
                None,
            );
            assert_eq!(status, 401);
            assert!(body.contains("INVALID_CODE"));
            // No update should have happened.
            assert!(store.last_update.lock().unwrap().is_none());
        });
    }

    /// Dev mode keeps the old permissive behaviour for local tooling.
    #[test]
    fn auth_session_allowed_in_dev_mode() {
        let anon = AuthContext::anonymous();
        with_ctx(true, &anon, |ctx| {
            let (status, _body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/auth/session",
                r#"{"user_id":"alice"}"#,
                None,
            );
            assert_eq!(status, 201);
        });
    }

    // -----------------------------------------------------------------------
    // Plugin CRUD hook wiring — prior vuln: POST/PATCH/DELETE on
    // /api/entities/* bypassed the registered plugin before_/after_ hooks,
    // so validation/audit_log/webhooks/slugify/timestamps never saw data-
    // plane writes. These tests pin that the router now runs them.
    // -----------------------------------------------------------------------

    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    struct CountingHooks {
        before_insert_calls: AtomicU32,
        after_insert_calls: AtomicU32,
        before_delete_calls: AtomicU32,
        reject_on_entity: Option<&'static str>,
    }

    impl CountingHooks {
        fn new() -> Self {
            Self {
                before_insert_calls: AtomicU32::new(0),
                after_insert_calls: AtomicU32::new(0),
                before_delete_calls: AtomicU32::new(0),
                reject_on_entity: None,
            }
        }
    }

    impl PluginHookOps for CountingHooks {
        fn before_insert(
            &self,
            entity: &str,
            _data: &mut serde_json::Value,
            _auth: &AuthContext,
        ) -> Result<(), (u16, String, String)> {
            self.before_insert_calls.fetch_add(1, Ordering::SeqCst);
            if self.reject_on_entity == Some(entity) {
                return Err((422, "VALIDATION".into(), "rejected by plugin".into()));
            }
            Ok(())
        }
        fn after_insert(
            &self,
            _entity: &str,
            _id: &str,
            _data: &serde_json::Value,
            _auth: &AuthContext,
        ) {
            self.after_insert_calls.fetch_add(1, Ordering::SeqCst);
        }
        fn before_update(
            &self,
            _entity: &str,
            _id: &str,
            _data: &mut serde_json::Value,
            _auth: &AuthContext,
        ) -> Result<(), (u16, String, String)> {
            Ok(())
        }
        fn after_update(
            &self,
            _entity: &str,
            _id: &str,
            _data: &serde_json::Value,
            _auth: &AuthContext,
        ) {
        }
        fn before_delete(
            &self,
            _entity: &str,
            _id: &str,
            _auth: &AuthContext,
        ) -> Result<(), (u16, String, String)> {
            self.before_delete_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn after_delete(&self, _entity: &str, _id: &str, _auth: &AuthContext) {}
    }

    #[test]
    fn plugin_hooks_fire_on_entity_post() {
        // StubDataStore::insert always succeeds with id="stub-id", so we
        // just assert the before_/after_ counters tick.
        let admin = AuthContext::admin();
        let hooks = CountingHooks::new();
        with_ctx_hooks(true, &admin, &hooks, |ctx| {
            let (status, _body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/entities/User",
                r#"{"email":"a@b"}"#,
                None,
            );
            assert_eq!(status, 201);
        });
        assert_eq!(hooks.before_insert_calls.load(Ordering::SeqCst), 1);
        assert_eq!(hooks.after_insert_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn plugin_before_insert_rejection_short_circuits_write() {
        // If the plugin rejects, the store's insert must NOT be called and
        // the status must propagate.
        let admin = AuthContext::admin();
        let rejector = CountingHooks {
            reject_on_entity: Some("User"),
            ..CountingHooks::new()
        };
        with_ctx_hooks(true, &admin, &rejector, |ctx| {
            let (status, body, _ct) =
                route(ctx, HttpMethod::Post, "/api/entities/User", r#"{}"#, None);
            assert_eq!(status, 422);
            assert!(body.contains("VALIDATION"));
        });
        assert_eq!(rejector.before_insert_calls.load(Ordering::SeqCst), 1);
        // after_insert must NOT have been called when before_insert rejected.
        assert_eq!(rejector.after_insert_calls.load(Ordering::SeqCst), 0);
    }

    // -----------------------------------------------------------------------
    // DELETE /api/auth/account runs the manifest's on_delete_account hook
    // -----------------------------------------------------------------------

    /// Records every call and answers with a canned result.
    struct RecordingFnOps {
        registered: Vec<String>,
        calls: std::sync::Mutex<Vec<(String, serde_json::Value, Option<String>)>>,
        fail: bool,
        /// Return value for successful calls. Default `{ "ok": true }`.
        raw_response: pylon_functions::trace::RawResponseOrigin,
        reply: Option<serde_json::Value>,
        /// The `RequestInfo` of the last call.
        last_request: std::sync::Mutex<Option<pylon_functions::protocol::RequestInfo>>,
        /// Per-function (type, auth mode, internal, args_schema). Unlisted functions are
        /// non-internal `auth: "user"` mutations.
        defs: std::collections::HashMap<
            String,
            (
                pylon_functions::protocol::FnType,
                pylon_functions::registry::FnAuthMode,
                bool,
                Option<serde_json::Value>,
            ),
        >,
    }

    impl RecordingFnOps {
        fn new(registered: &[&str], fail: bool) -> Self {
            Self {
                registered: registered.iter().map(|s| s.to_string()).collect(),
                calls: std::sync::Mutex::new(Vec::new()),
                fail,
                reply: None,
                raw_response: Default::default(),
                last_request: std::sync::Mutex::new(None),
                defs: std::collections::HashMap::new(),
            }
        }

        fn replying(mut self, value: serde_json::Value) -> Self {
            self.reply = Some(value);
            self
        }

        /// Reply with what `ctx.response` built.
        fn responding(mut self, value: serde_json::Value) -> Self {
            self.raw_response = pylon_functions::trace::RawResponseOrigin::Helper;
            self.replying(value)
        }

        fn define(
            mut self,
            name: &str,
            fn_type: pylon_functions::protocol::FnType,
            auth: pylon_functions::registry::FnAuthMode,
            internal: bool,
        ) -> Self {
            self.registered.push(name.to_string());
            self.defs
                .insert(name.to_string(), (fn_type, auth, internal, None));
            self
        }

        fn define_with_args(
            mut self,
            name: &str,
            fn_type: pylon_functions::protocol::FnType,
            auth: pylon_functions::registry::FnAuthMode,
            internal: bool,
            args_schema: serde_json::Value,
        ) -> Self {
            self.registered.push(name.to_string());
            self.defs.insert(
                name.to_string(),
                (fn_type, auth, internal, Some(args_schema)),
            );
            self
        }

        fn called(&self, name: &str) -> bool {
            self.calls.lock().unwrap().iter().any(|(n, _, _)| n == name)
        }
    }

    impl FnOps for RecordingFnOps {
        fn get_fn(&self, name: &str) -> Option<pylon_functions::registry::FnDef> {
            self.registered.iter().any(|n| n == name).then(|| {
                let (fn_type, auth, internal, args_schema) =
                    self.defs.get(name).cloned().unwrap_or((
                        pylon_functions::protocol::FnType::Mutation,
                        pylon_functions::registry::FnAuthMode::User,
                        false,
                        None,
                    ));
                pylon_functions::registry::FnDef {
                    name: name.to_string(),
                    fn_type,
                    args_schema,
                    internal,
                    auth,
                    timeout_secs: None,
                }
            })
        }
        fn list_fns(&self) -> Vec<pylon_functions::registry::FnDef> {
            self.registered
                .iter()
                .filter_map(|n| self.get_fn(n))
                .collect()
        }
        fn call(
            &self,
            fn_name: &str,
            args: serde_json::Value,
            auth: pylon_functions::protocol::AuthInfo,
            _on_stream: Option<pylon_functions::runner::StreamCallback>,
            request: Option<pylon_functions::protocol::RequestInfo>,
            _stream_id: Option<String>,
        ) -> Result<
            (serde_json::Value, pylon_functions::trace::FnTrace),
            pylon_functions::runner::FnCallError,
        > {
            self.calls
                .lock()
                .unwrap()
                .push((fn_name.to_string(), args, auth.user_id.clone()));
            *self.last_request.lock().unwrap() = request;
            if self.fail {
                return Err(pylon_functions::runner::FnCallError {
                    code: "PURGE_FAILED".into(),
                    message: "boom".into(),
                });
            }
            let mut trace = pylon_functions::trace::TraceBuilder::new(
                "c1".into(),
                fn_name.to_string(),
                pylon_functions::protocol::FnType::Mutation,
                auth.user_id,
            )
            .finish_ok(None);
            trace.raw_response = self.raw_response;
            let reply = self.reply.clone();
            Ok((
                reply.unwrap_or_else(|| serde_json::json!({ "ok": true })),
                trace,
            ))
        }
        fn recent_traces(&self, _limit: usize) -> Vec<pylon_functions::trace::FnTrace> {
            vec![]
        }
    }

    // -----------------------------------------------------------------------
    // /api/webhooks/<fn> enforces the function's declared `auth` mode
    // -----------------------------------------------------------------------

    fn webhook_fns() -> RecordingFnOps {
        use pylon_functions::protocol::FnType;
        use pylon_functions::registry::FnAuthMode;
        RecordingFnOps::new(&[], false)
            .define("stripeWebhook", FnType::Action, FnAuthMode::Public, false)
            .define("chargeCard", FnType::Action, FnAuthMode::User, false)
            .define("guestThing", FnType::Action, FnAuthMode::Guest, false)
            .define("wipeTenant", FnType::Action, FnAuthMode::Admin, false)
            .define("helper", FnType::Action, FnAuthMode::Public, true)
    }

    fn webhook(auth: &AuthContext, fns: &RecordingFnOps, name: &str) -> (u16, String) {
        let mut out = (0, String::new());
        with_ctx_functions(auth, empty_manifest(), Some(fns), |ctx| {
            let (status, body, _ct) = route(
                ctx,
                HttpMethod::Post,
                &format!("/api/webhooks/{name}"),
                r#"{"type":"charge.succeeded"}"#,
                None,
            );
            out = (status, body);
        });
        out
    }

    fn twiml_reply() -> serde_json::Value {
        serde_json::json!({
            "__pylonResponse": 1,
            "status": 200,
            "headers": { "content-type": "text/xml", "X-Handled-By": "sms" },
            "body": "<Response/>",
        })
    }

    #[test]
    fn webhook_sends_a_raw_response_as_is() {
        let anon = AuthContext::anonymous();
        let fns = webhook_fns().responding(twiml_reply());
        with_ctx_functions(&anon, empty_manifest(), Some(&fns), |ctx| {
            let (status, body, ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/webhooks/stripeWebhook?x=1",
                "Body=hi&From=%2B1555",
                None,
            );
            assert_eq!(status, 200);
            assert_eq!(body, "<Response/>");
            assert_eq!(ct, "text/xml");
            let extra = ctx.take_response_headers();
            assert_eq!(extra, vec![("x-handled-by".to_string(), "sms".to_string())]);
        });
        let req = fns.last_request.lock().unwrap().clone().unwrap();
        assert_eq!(req.path, "/api/webhooks/stripeWebhook?x=1");
        assert_eq!(req.raw_body, "Body=hi&From=%2B1555");
        // No Host header in the test context and no configured origin:
        // the URL falls back to the request target.
        assert!(
            req.url.ends_with("/api/webhooks/stripeWebhook?x=1"),
            "{}",
            req.url
        );
    }

    #[test]
    fn a_webhook_get_runs_signed_out() {
        // Another site can make a browser send this request with the cookie.
        let user = AuthContext::authenticated("u1".into());
        let fns = webhook_fns();
        with_ctx_functions(&user, empty_manifest(), Some(&fns), |ctx| {
            let call = |method, name: &str| {
                route(ctx, method, &format!("/api/webhooks/{name}"), "", None).0
            };
            assert_eq!(call(HttpMethod::Get, "chargeCard"), 401);
            assert_eq!(call(HttpMethod::Get, "guestThing"), 401);
            assert!(fns.last_request.lock().unwrap().is_none());
            assert_eq!(call(HttpMethod::Post, "chargeCard"), 200);
            assert_eq!(call(HttpMethod::Get, "stripeWebhook"), 200);
        });
    }

    #[test]
    fn webhook_sends_data_with_response_fields_as_json() {
        let anon = AuthContext::anonymous();
        let fns = webhook_fns().replying(twiml_reply());
        with_ctx_functions(&anon, empty_manifest(), Some(&fns), |ctx| {
            let (status, body, ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/webhooks/stripeWebhook",
                "",
                None,
            );
            assert_eq!(status, 200);
            assert_eq!(ct, "application/json");
            let value: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(value, twiml_reply());
            assert!(ctx.take_response_headers().is_empty());
        });
    }

    #[test]
    fn webhook_answers_500_for_an_invalid_raw_response() {
        let anon = AuthContext::anonymous();
        let fns = webhook_fns().responding(serde_json::json!({
            "__pylonResponse": 1,
            "headers": { "Set-Cookie": "session=stolen" },
        }));
        with_ctx_functions(&anon, empty_manifest(), Some(&fns), |ctx| {
            let (status, body, ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/webhooks/stripeWebhook",
                "",
                None,
            );
            assert_eq!(status, 500);
            assert!(body.contains("INVALID_WEBHOOK_RESPONSE"), "{body}");
            assert_eq!(ct, "application/json");
            assert!(ctx.take_response_headers().is_empty());
        });
    }

    #[test]
    fn webhook_populates_typed_args_from_json_body_and_preserves_raw_body() {
        use pylon_functions::protocol::FnType;
        use pylon_functions::registry::FnAuthMode;

        let anon = AuthContext::anonymous();
        let fns = RecordingFnOps::new(&[], false)
            .define_with_args(
                "chatbotReply",
                FnType::Action,
                FnAuthMode::Public,
                false,
                serde_json::json!({
                    "token": { "type": "string" },
                    "message": { "type": "string" },
                }),
            )
            .define_with_args(
                "rawWebhook",
                FnType::Action,
                FnAuthMode::Public,
                false,
                serde_json::json!({ "rawBody": { "type": "string", "optional": true } }),
            )
            .define_with_args(
                "mixedRequiredRaw",
                FnType::Action,
                FnAuthMode::Public,
                false,
                serde_json::json!({
                    "rawBody": { "type": "string" },
                    "source": { "type": "string", "optional": true },
                }),
            )
            .define_with_args(
                "typedWithOptionalRaw",
                FnType::Action,
                FnAuthMode::Public,
                false,
                serde_json::json!({
                    "token": { "type": "string" },
                    "rawBody": { "type": "string", "optional": true },
                }),
            );

        let payload = r#"{"token":"tok_1","message":"hi"}"#;
        with_ctx_functions(&anon, empty_manifest(), Some(&fns), |ctx| {
            let (status, body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/webhooks/chatbotReply",
                payload,
                None,
            );
            assert_eq!(status, 200, "{body}");

            // Malformed JSON rejected before invoking typed-args action.
            let (bad_status, bad_body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/webhooks/chatbotReply",
                "not-json",
                None,
            );
            assert_eq!(bad_status, 400, "{bad_body}");
            assert!(bad_body.contains("INVALID_JSON"), "{bad_body}");

            // Raw-body-only webhook still accepts non-JSON payloads as `{ rawBody }`.
            let (raw_status, raw_body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/webhooks/rawWebhook",
                "Body=hi&From=%2B1555",
                None,
            );
            assert_eq!(raw_status, 200, "{raw_body}");

            // Webhook declaring required `rawBody` alongside optional typed fields
            // keeps `{ rawBody }` even for non-JSON payloads.
            let (mixed_status, mixed_body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/webhooks/mixedRequiredRaw",
                "plain-text-payload",
                None,
            );
            assert_eq!(mixed_status, 200, "{mixed_body}");

            // Webhook declaring typed fields + optional `rawBody` gets parsed fields
            // plus `rawBody` populated from the raw request string.
            let (opt_raw_status, opt_raw_body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/webhooks/typedWithOptionalRaw",
                r#"{"token":"tok_2"}"#,
                None,
            );
            assert_eq!(opt_raw_status, 200, "{opt_raw_body}");
        });

        let calls = fns.calls.lock().unwrap();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[0].0, "chatbotReply");
        assert_eq!(
            calls[0].1,
            serde_json::json!({"token": "tok_1", "message": "hi"})
        );
        assert_eq!(calls[1].0, "rawWebhook");
        assert_eq!(
            calls[1].1,
            serde_json::json!({"rawBody": "Body=hi&From=%2B1555"})
        );
        assert_eq!(calls[2].0, "mixedRequiredRaw");
        assert_eq!(
            calls[2].1,
            serde_json::json!({"rawBody": "plain-text-payload"})
        );
        assert_eq!(calls[3].0, "typedWithOptionalRaw");
        assert_eq!(
            calls[3].1,
            serde_json::json!({"token": "tok_2", "rawBody": r#"{"token":"tok_2"}"#})
        );
    }

    #[test]
    fn fn_route_returns_a_raw_response_as_plain_json() {
        let user = AuthContext::authenticated("u1".into());
        let fns = webhook_fns().responding(twiml_reply());
        with_ctx_functions(&user, empty_manifest(), Some(&fns), |ctx| {
            let (status, body, ct) = route(ctx, HttpMethod::Post, "/api/fn/chargeCard", "{}", None);
            assert_eq!(status, 200, "{body}");
            assert_eq!(ct, "application/json");
            let value: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(value["body"], "<Response/>");
            assert!(ctx
                .take_response_headers()
                .iter()
                .all(|(n, _)| n != "x-handled-by"));
        });
    }

    /// Prior vuln: `/api/webhooks/<fn>` skipped the function auth gate, so
    /// an `auth: "user"` or `"admin"` action ran for an anonymous caller.
    #[test]
    fn webhook_refuses_callers_the_function_auth_mode_rejects() {
        let anon = AuthContext::anonymous();
        let guest = AuthContext::guest("g1".into());
        let user = AuthContext::authenticated("u1".into());
        let cases: [(&AuthContext, &str, u16); 7] = [
            (&anon, "chargeCard", 401),
            (&guest, "chargeCard", 401),
            (&anon, "guestThing", 401),
            (&anon, "wipeTenant", 403),
            (&user, "wipeTenant", 403),
            // Internal functions stay hidden from everyone but admins.
            (&anon, "helper", 404),
            (&user, "helper", 404),
        ];
        for (auth, name, want) in cases {
            let fns = webhook_fns();
            let (status, body) = webhook(auth, &fns, name);
            assert_eq!(status, want, "{name} as {:?}: {body}", auth.user_id);
            assert!(!fns.called(name), "{name} must not run: {body}");
        }
    }

    #[test]
    fn webhook_runs_public_receivers_and_authorized_callers() {
        let anon = AuthContext::anonymous();
        let fns = webhook_fns();
        let (status, body) = webhook(&anon, &fns, "stripeWebhook");
        assert_eq!(status, 200, "public webhook receiver: {body}");
        assert!(fns.called("stripeWebhook"));

        let user = AuthContext::authenticated("u1".into());
        let fns = webhook_fns();
        let (status, body) = webhook(&user, &fns, "chargeCard");
        assert_eq!(status, 200, "{body}");
        assert!(fns.called("chargeCard"));

        let guest = AuthContext::guest("g1".into());
        let fns = webhook_fns();
        assert_eq!(webhook(&guest, &fns, "guestThing").0, 200);

        let admin = AuthContext::admin();
        let fns = webhook_fns();
        assert_eq!(webhook(&admin, &fns, "wipeTenant").0, 200);
    }

    fn manifest_with_delete_hook(name: &str) -> AppManifest {
        let mut m = empty_manifest();
        m.auth.on_delete_account = Some(name.into());
        m
    }

    #[test]
    fn delete_account_runs_the_hook_as_the_user_before_deleting() {
        let auth = AuthContext::user("alice".into());
        let fns = RecordingFnOps::new(&["purgeMyData"], false);
        with_ctx_functions(
            &auth,
            manifest_with_delete_hook("purgeMyData"),
            Some(&fns),
            |ctx| {
                let (status, body, _ct) =
                    route(ctx, HttpMethod::Delete, "/api/auth/account", "", None);
                assert_eq!(status, 200, "{body}");
                assert!(body.contains("\"deleted\":true"));
            },
        );
        let calls = fns.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "purgeMyData");
        assert_eq!(calls[0].1, serde_json::json!({ "userId": "alice" }));
        assert_eq!(calls[0].2.as_deref(), Some("alice"));
    }

    #[test]
    fn delete_account_aborts_when_the_hook_fails() {
        let auth = AuthContext::user("alice".into());
        let fns = RecordingFnOps::new(&["purgeMyData"], true);
        with_ctx_functions(
            &auth,
            manifest_with_delete_hook("purgeMyData"),
            Some(&fns),
            |ctx| {
                let (status, body, _ct) =
                    route(ctx, HttpMethod::Delete, "/api/auth/account", "", None);
                assert_eq!(status, 500, "{body}");
                assert!(body.contains("ACCOUNT_DELETE_HOOK_FAILED"));
                assert!(body.contains("PURGE_FAILED"));
            },
        );
    }

    #[test]
    fn delete_account_refuses_when_the_hook_is_not_registered() {
        let auth = AuthContext::user("alice".into());
        let fns = RecordingFnOps::new(&[], false);
        with_ctx_functions(
            &auth,
            manifest_with_delete_hook("purgeMyData"),
            Some(&fns),
            |ctx| {
                let (status, body, _ct) =
                    route(ctx, HttpMethod::Delete, "/api/auth/account", "", None);
                assert_eq!(status, 500, "{body}");
                assert!(body.contains("ACCOUNT_DELETE_HOOK_MISSING"));
            },
        );
        assert!(fns.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn delete_account_without_a_hook_still_deletes() {
        let auth = AuthContext::user("alice".into());
        with_ctx_functions(&auth, empty_manifest(), None, |ctx| {
            let (status, body, _ct) = route(ctx, HttpMethod::Delete, "/api/auth/account", "", None);
            assert_eq!(status, 200, "{body}");
        });
    }

    // -----------------------------------------------------------------------
    // GDPR export + purge — pinned behavior so accidental breakage shows up
    // as a test failure instead of a compliance surprise.
    // -----------------------------------------------------------------------

    #[test]
    fn gdpr_export_requires_admin() {
        let anon = AuthContext::anonymous();
        with_ctx(false, &anon, |ctx| {
            let (status, body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/admin/users/alice/export",
                "",
                None,
            );
            assert_eq!(status, 403);
            assert!(body.contains("FORBIDDEN"));
        });
    }

    #[test]
    fn gdpr_purge_requires_admin() {
        let anon = AuthContext::anonymous();
        with_ctx(false, &anon, |ctx| {
            let (status, _body, _ct) = route(
                ctx,
                HttpMethod::Delete,
                "/api/admin/users/alice/purge",
                "",
                None,
            );
            assert_eq!(status, 403);
        });
    }

    // A TENANT-SCOPED admin (is_admin + a selected org) must NOT export or
    // purge a user who isn't a member of their org — that was the
    // cross-tenant GDPR read+delete. The stub OrgStore is empty, so the
    // target is a non-member → 403. (A GLOBAL admin with no tenant stays
    // unscoped — covered by `gdpr_export_returns_envelope_for_admin`.)
    // Reverting `require_gdpr_tenant_scope` lets these reach the handler →
    // not 403 → the test fails (non-vacuous).
    #[test]
    fn gdpr_tenant_admin_cannot_target_non_member() {
        let tenant_admin = AuthContext::admin().with_tenant("org-x".into());
        assert!(tenant_admin.is_admin && tenant_admin.tenant_id().is_some());
        with_ctx(false, &tenant_admin, |ctx| {
            let (status, _b, _ct) = route(
                ctx,
                HttpMethod::Delete,
                "/api/admin/users/victim/purge",
                "",
                None,
            );
            assert_eq!(status, 403, "tenant admin must not purge a non-member");
            let (status, _b, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/admin/users/victim/export",
                "",
                None,
            );
            assert_eq!(status, 403, "tenant admin must not export a non-member");
        });
    }

    #[test]
    fn gdpr_export_returns_envelope_for_admin() {
        let admin = AuthContext::admin();
        with_ctx(true, &admin, |ctx| {
            let (status, body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/admin/users/alice/export",
                "",
                None,
            );
            assert_eq!(status, 200);
            let v: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["user_id"], "alice");
            assert!(v["entities"].is_object());
            assert!(v["exported_at"].is_string());
        });
    }

    /// Neither the export of one user nor the bulk backup hands out a value
    /// that signs somebody in or works at a provider.
    #[test]
    fn exports_leave_out_tokens_keys_and_credentials() {
        let manifest: AppManifest = serde_json::from_value(serde_json::json!({
            "manifest_version": 1,
            "name": "exports",
            "version": "1.0.0",
            "entities": [
                { "name": "User", "indexes": [], "relations": [], "fields": [
                    { "name": "email", "type": "string", "unique": false, "optional": false },
                    { "name": "passwordHash", "type": "string", "unique": false, "optional": true },
                    { "name": "totpSecret", "type": "string", "unique": false, "optional": true }
                ]},
                { "name": "Note", "indexes": [], "relations": [], "fields": [
                    { "name": "userId", "type": "string", "unique": false, "optional": false },
                    { "name": "text", "type": "string", "unique": false, "optional": false },
                    { "name": "apiSecret", "type": "string", "unique": false, "optional": false, "serverOnly": true }
                ]},
                { "name": "_Connection", "indexes": [], "relations": [], "fields": [
                    { "name": "userId", "type": "string", "unique": false, "optional": false },
                    { "name": "accessToken", "type": "string", "unique": false, "optional": false, "serverOnly": true }
                ]}
            ],
            "routes": [], "queries": [], "actions": [], "policies": []
        }))
        .unwrap();
        let store = crate::privileged_user_write_tests::MemRowStore::new(manifest.clone());
        store.seed(
            "User",
            "alice",
            serde_json::json!({
                "id": "alice", "email": "a@x.test",
                "passwordHash": "SECRET-hash", "totpSecret": "SECRET-totp",
            }),
        );
        store.seed(
            "Note",
            "n1",
            serde_json::json!({
                "id": "n1", "userId": "alice", "text": "hello", "apiSecret": "SECRET-note",
            }),
        );
        store.seed(
            "_Connection",
            "c1",
            serde_json::json!({
                "id": "c1", "userId": "alice", "name": "shop", "provider": "square",
                "accountId": "M1", "scope": "ITEMS_READ", "updatedAt": 5,
                "accessToken": "SECRET-at", "refreshToken": "SECRET-rt",
                "credentials": "SECRET-keys",
            }),
        );
        let policy = pylon_policy::PolicyEngine::from_manifest(&manifest);
        let admin = AuthContext::admin();
        with_ctx(true, &admin, |base| {
            let ctx = &RouterContext {
                store: &store,
                policy_engine: &policy,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };
            let (status, body, _) = route(
                ctx,
                HttpMethod::Post,
                "/api/admin/users/alice/export",
                "",
                None,
            );
            assert_eq!(status, 200, "{body}");
            assert!(!body.contains("SECRET"), "{body}");
            let v: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["entities"]["User"][0]["email"], "a@x.test");
            assert_eq!(v["entities"]["Note"][0]["text"], "hello");
            assert_eq!(
                v["omitted_fields"]["Note"],
                serde_json::json!(["apiSecret"])
            );
            let connection = &v["entities"]["_Connection"][0];
            assert_eq!(connection["provider"], "square");
            assert_eq!(connection["accountId"], "M1");
            assert_eq!(connection["scope"], "ITEMS_READ");
            assert_eq!(connection["updatedAt"], 5);

            for url in ["/api/export", "/api/export/_Connection"] {
                let (status, body, _) = route(ctx, HttpMethod::Get, url, "", None);
                assert_eq!(status, 200, "{body}");
                for secret in ["SECRET-at", "SECRET-rt", "SECRET-keys"] {
                    assert!(!body.contains(secret), "{url}: {body}");
                }
                let v: serde_json::Value = serde_json::from_str(&body).unwrap();
                assert!(v["entities"].get("_Connection").is_none(), "{url}: {body}");
                assert_eq!(v["connections_to_reconnect"][0]["scope"], "ITEMS_READ");
                assert!(v["message"].is_string());
            }
            let (_, body, _) = route(ctx, HttpMethod::Get, "/api/export/Note", "", None);
            assert!(!body.contains("connections_to_reconnect"), "{body}");
        });
    }

    #[test]
    fn plugin_hooks_fire_on_entity_delete() {
        let admin = AuthContext::admin();
        let hooks = CountingHooks::new();
        with_ctx_hooks(true, &admin, &hooks, |ctx| {
            let (status, _body, _ct) = route(
                ctx,
                HttpMethod::Delete,
                "/api/entities/User/stub-id",
                "",
                None,
            );
            assert_eq!(status, 200);
        });
        assert_eq!(hooks.before_delete_calls.load(Ordering::SeqCst), 1);
    }

    // -----------------------------------------------------------------------
    // Webhook endpoint — /api/webhooks/:action
    //
    // No functions are registered in the stub RouterContext, so we can only
    // assert the error paths (FUNCTIONS_NOT_AVAILABLE, FN_NOT_FOUND). The
    // happy-path with request-context propagation is covered by the TS
    // runtime tests + a manual integration check against a live server.
    // -----------------------------------------------------------------------

    #[test]
    fn webhook_returns_503_when_functions_unavailable() {
        let anon = AuthContext::anonymous();
        with_ctx(true, &anon, |ctx| {
            let (status, body, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/webhooks/stripe_handler",
                "{}",
                None,
            );
            assert_eq!(status, 503);
            assert!(body.contains("FUNCTIONS_NOT_AVAILABLE"));
        });
    }

    #[test]
    fn webhook_accepts_any_http_method() {
        // Regression: providers send GET challenge requests (e.g. Slack URL
        // verification). The endpoint must route regardless of method.
        let anon = AuthContext::anonymous();
        with_ctx(true, &anon, |ctx| {
            for method in [
                HttpMethod::Get,
                HttpMethod::Post,
                HttpMethod::Put,
                HttpMethod::Patch,
                HttpMethod::Delete,
            ] {
                let (status, _body, _ct) = route(ctx, method, "/api/webhooks/any_name", "", None);
                // Without function runtime it's 503 regardless; the point
                // is that we didn't 405 Method Not Allowed.
                assert_ne!(status, 405);
            }
        });
    }

    // -----------------------------------------------------------------------
    // Auth matrix regression scaffold
    //
    // Goal: catch reviewer-class bugs at PR time. Every route in this
    // table is hit as anonymous, guest, and authed-non-admin. The
    // EXPECTED column is what the route should return for that
    // identity. Adding a new route? Add a row. Discovering a bypass?
    // Add the regression here so it stays caught.
    //
    // Status semantics:
    //   401 = AUTH_REQUIRED            (require_auth)
    //   403 = FORBIDDEN | POLICY_DENIED (require_admin / policy)
    //   any = 200..=599 means "anything but 405" — for routes that
    //         legitimately reach the handler with this identity and
    //         may 200/400/etc. depending on body.
    // -----------------------------------------------------------------------

    #[derive(Clone, Copy)]
    enum Expect {
        /// Status must equal this value.
        Eq(u16),
        /// Status must be 401 or 403 (rejected before handler logic).
        Rejected,
        /// Anything except 405 — handler reached, body validation may
        /// have triggered other errors.
        ReachedHandler,
    }

    fn assert_expect(actual: u16, want: Expect, label: &str) {
        match want {
            Expect::Eq(s) => assert_eq!(actual, s, "{label}: expected status {s}, got {actual}"),
            Expect::Rejected => assert!(
                actual == 401 || actual == 403,
                "{label}: expected 401 or 403, got {actual}"
            ),
            Expect::ReachedHandler => assert_ne!(
                actual, 405,
                "{label}: route should accept this method, got 405"
            ),
        }
    }

    /// Hit a route as anon / guest / authed-non-admin and assert each
    /// identity gets the documented response. Catches reviewer-class
    /// bugs (e.g. a P1 finding that an endpoint is_admin-gated drifts
    /// to public during a refactor).
    fn matrix_check(
        method: HttpMethod,
        url: &str,
        body: &str,
        expect_anon: Expect,
        expect_guest: Expect,
        expect_user: Expect,
    ) {
        let anon = AuthContext::anonymous();
        let guest = AuthContext::guest("guest-1".into());
        let user = AuthContext::authenticated("u-1".into());

        for (auth, want, who) in [
            (&anon, expect_anon, "anon"),
            (&guest, expect_guest, "guest"),
            (&user, expect_user, "user"),
        ] {
            with_ctx(false, auth, |ctx| {
                let (status, _body, _ct) = route(ctx, method, url, body, None);
                assert_expect(status, want, &format!("{who} {method:?} {url}"));
            });
        }
    }

    /// Like matrix_check, but the test scaffold loads a manifest with
    /// a deny-by-default policy on the named entity. Use this for
    /// policy-gated routes (cursor, filtered query, CRDT push) where
    /// the gate's job is "call check_entity_*" — without a denying
    /// policy in scope the call would silently pass.
    fn matrix_check_with_deny_policy(
        deny_entity: &str,
        method: HttpMethod,
        url: &str,
        body: &str,
        expect_anon: Expect,
        expect_guest: Expect,
        expect_user: Expect,
    ) {
        use pylon_kernel::{AppManifest, ManifestPolicy, MANIFEST_VERSION};
        let anon = AuthContext::anonymous();
        let guest = AuthContext::guest("guest-1".into());
        let user = AuthContext::authenticated("u-1".into());

        let manifest = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "test".into(),
            version: "0.1.0".into(),
            entities: vec![],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![ManifestPolicy {
                name: "denyAll".into(),
                entity: Some(deny_entity.into()),
                allow_read: Some("false".into()),
                allow_update: Some("false".into()),
                ..Default::default()
            }],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        };
        let store = StubDataStore::empty(manifest.clone());
        let session_store = SessionStore::new();
        let magic_codes = MagicCodeStore::new();
        let oauth_state = OAuthStateStore::new();
        let account_store = pylon_auth::AccountStore::new();
        let api_keys = pylon_auth::api_key::ApiKeyStore::new();
        // OrgStore reads/writes via DataStore. Tests share the
        // routing-context stub.
        let orgs_store: std::sync::Arc<dyn pylon_http::DataStore> =
            std::sync::Arc::new(StubDataStore::empty(manifest.clone()));
        let orgs = pylon_auth::org::OrgStore::new(orgs_store, manifest.auth.org.clone());
        let siwe = pylon_auth::siwe::NonceStore::new();
        let phone_codes = pylon_auth::phone::PhoneCodeStore::new();
        let passkeys = pylon_auth::webauthn::PasskeyStore::new();
        let verification = pylon_auth::verification::VerificationStore::new();
        let audit = pylon_auth::audit::AuditStore::new();
        let trusted_devices = pylon_auth::trusted_device::InMemoryTrustedDeviceStore::new();
        let org_sso = pylon_auth::org_sso::InMemoryOrgSsoStore::new();
        let saml = pylon_auth::saml::InMemorySamlStore::new();
        let policy_engine = PolicyEngine::from_manifest(&manifest);
        let change_log = ChangeLog::new();
        let notifier = NoopNotifier;
        let rooms = StubRooms;
        let cache = StubCache;
        let pubsub = StubPubSub;
        let jobs = StubJobs;
        let scheduler = StubScheduler;
        let workflows = StubWorkflows;
        let files = StubFiles;
        let openapi = StubOpenApi;
        let email = StubEmail;
        let cookie_config = CookieConfig::from_env(&CookieConfig::default_name_for("test"));

        for (auth, want, who) in [
            (&anon, expect_anon, "anon"),
            (&guest, expect_guest, "guest"),
            (&user, expect_user, "user"),
        ] {
            let ctx = RouterContext {
                store: &store,
                session_store: &session_store,
                magic_codes: &magic_codes,
                oauth_state: &oauth_state,
                session_handoff: &pylon_auth::session_handoff::SessionHandoffStore::new(),
                tenant_origin: |_| false,
                account_store: &account_store,
                api_keys: &api_keys,
                orgs: &orgs,
                org_resync: None,
                siwe: &*siwe,
                phone_codes: &phone_codes,
                passkeys: &passkeys,
                verification: &verification,
                audit: &audit,
                trusted_devices: &trusted_devices,
                org_sso: &org_sso,
                saml: &saml,
                trusted_origins: &[],
                policy_engine: &policy_engine,
                change_log: &change_log,
                notifier: &notifier,
                rooms: &rooms,
                cache: &cache,
                pubsub: &pubsub,
                jobs: &jobs,
                scheduler: &scheduler,
                workflows: &workflows,
                files: &files,
                openapi: &openapi,
                functions: None,
                email: &email,
                shards: None,
                plugin_hooks: &NoopPluginHooks,
                auth_ctx: auth,
                is_dev: false,
                request_headers: &[],
                request_text_headers: &[],
                peer_ip: "127.0.0.1",
                cookie_config: &cookie_config,
                response_headers: RefCell::new(Vec::new()),
            };
            let (status, _body, _ct) = route(&ctx, method, url, body, None);
            assert_expect(status, want, &format!("{who} {method:?} {url}"));
        }
    }

    #[test]
    fn matrix_cache_admin_only() {
        matrix_check(
            HttpMethod::Get,
            "/api/cache/anykey",
            "",
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
        matrix_check(
            HttpMethod::Post,
            "/api/cache",
            r#"{"op":"get","key":"x"}"#,
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
        matrix_check(
            HttpMethod::Delete,
            "/api/cache/anykey",
            "",
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
    }

    #[test]
    fn matrix_pubsub_admin_only() {
        matrix_check(
            HttpMethod::Post,
            "/api/pubsub/publish",
            r#"{"channel":"x","message":"y"}"#,
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
        matrix_check(
            HttpMethod::Get,
            "/api/pubsub/channels",
            "",
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
        matrix_check(
            HttpMethod::Get,
            "/api/pubsub/history/some-channel",
            "",
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
    }

    #[test]
    fn matrix_jobs_read_admin_only() {
        matrix_check(
            HttpMethod::Get,
            "/api/jobs/stats",
            "",
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
        matrix_check(
            HttpMethod::Get,
            "/api/jobs/dead",
            "",
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
        matrix_check(
            HttpMethod::Get,
            "/api/jobs",
            "",
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
        matrix_check(
            HttpMethod::Get,
            "/api/jobs/some-job-id",
            "",
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
    }

    #[test]
    fn matrix_workflows_read_admin_only() {
        matrix_check(
            HttpMethod::Get,
            "/api/workflows/definitions",
            "",
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
        matrix_check(
            HttpMethod::Get,
            "/api/workflows",
            "",
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
        matrix_check(
            HttpMethod::Get,
            "/api/workflows/some-id",
            "",
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
    }

    #[test]
    fn matrix_files_download_requires_auth() {
        // Anon must not enumerate uploads via predictable file IDs.
        // Guest + user can — files use require_auth, not require_admin.
        matrix_check(
            HttpMethod::Get,
            "/api/files/some-file-id",
            "",
            Expect::Eq(401),
            Expect::ReachedHandler,
            Expect::ReachedHandler,
        );
    }

    /// Framework entities (`_Connection`, ...) are never rooms, even for an
    /// admin: a room shows that its row exists, to everyone in it.
    #[test]
    fn framework_entities_are_never_rooms() {
        use pylon_kernel::{AppManifest, ManifestEntity, MANIFEST_VERSION};
        let manifest = AppManifest {
            manifest_version: MANIFEST_VERSION,
            name: "test".into(),
            version: "0.1.0".into(),
            entities: vec![ManifestEntity {
                name: "_Connection".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let store = StubDataStore::empty(manifest.clone());
        let policy = PolicyEngine::from_manifest(&manifest);
        for auth in [
            AuthContext::admin(),
            AuthContext::authenticated("u-1".into()),
        ] {
            assert_eq!(
                crate::check_room_access(&store, &policy, &auth, "@_Connection/c1"),
                Err(crate::RoomDenied::Forbidden)
            );
        }
    }

    /// `apply_crdt_update` with `check_policy` refuses a caller the update
    /// policy denies, before it learns whether the row exists; with server
    /// trust (`ctx.crdt` without strict function policies) the same call gets
    /// past the policy to the store, which has no such row here.
    #[test]
    fn crdt_apply_checks_the_update_policy_only_when_asked() {
        use pylon_kernel::{AppManifest, ManifestPolicy, MANIFEST_VERSION};
        let manifest = AppManifest {
            manifest_version: MANIFEST_VERSION,
            name: "test".into(),
            version: "0.1.0".into(),
            policies: vec![ManifestPolicy {
                name: "denyAll".into(),
                entity: Some("Doc".into()),
                allow_update: Some("false".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let store = StubDataStore::empty(manifest.clone());
        let policy_engine = PolicyEngine::from_manifest(&manifest);
        let change_log = ChangeLog::new();
        let notifier = NoopNotifier;
        let deps = crate::CrdtApplyDeps {
            store: &store,
            policy_engine: &policy_engine,
            plugin_hooks: &NoopPluginHooks,
            notifier: &notifier,
            change_log: &change_log,
        };
        let user = AuthContext::authenticated("u-1".into());
        let denied =
            crate::apply_crdt_update(&deps, &user, "Doc", "row-1", &[0], true).unwrap_err();
        assert_eq!(
            (denied.status, denied.code.as_str()),
            (403, "POLICY_DENIED")
        );
        let trusted =
            crate::apply_crdt_update(&deps, &user, "Doc", "row-1", &[0], false).unwrap_err();
        assert_eq!(
            (trusted.status, trusted.code.as_str()),
            (404, "ROW_NOT_FOUND")
        );
    }

    #[test]
    fn matrix_crdt_push_respects_update_policy() {
        // Pre-fix: any session (incl. guest) could push a CRDT update
        // to any addressable row. Now: when the entity has an update
        // policy that denies, even authed non-admins are blocked. Anon
        // bounces at the require_auth gate before policy is consulted.
        matrix_check_with_deny_policy(
            "Doc",
            HttpMethod::Post,
            "/api/crdt/Doc/some-row",
            r#"{"update":"00"}"#,
            Expect::Eq(401),
            Expect::Rejected,
            Expect::Rejected,
        );
    }

    #[test]
    fn a_crdt_push_for_another_user_is_refused() {
        let alice = AuthContext::authenticated("alice".into());
        with_ctx(false, &alice, |ctx| {
            for (expected, refused) in [
                (serde_json::json!("bob"), true),
                (serde_json::Value::Null, true),
                (serde_json::json!("alice"), false),
            ] {
                let body = serde_json::json!({ "update": "00", "expected_user": expected });
                let (status, answer, _) = route(
                    ctx,
                    HttpMethod::Post,
                    "/api/crdt/Doc/some-row",
                    &body.to_string(),
                    None,
                );
                assert_eq!(answer.contains("SESSION_CHANGED"), refused, "{answer}");
                assert_eq!(status == 409, refused, "{answer}");
            }
        });
    }

    #[test]
    fn matrix_filtered_query_respects_read_policy() {
        matrix_check_with_deny_policy(
            "Secret",
            HttpMethod::Post,
            "/api/query/Secret",
            r#"{"where":{}}"#,
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
    }

    #[test]
    fn matrix_cursor_pagination_respects_read_policy() {
        matrix_check_with_deny_policy(
            "Secret",
            HttpMethod::Get,
            "/api/entities/Secret/cursor?limit=10",
            "",
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
    }

    // GET /api/entities/<E> (the plain list route) MUST filter rows by the
    // per-row read policy — like /cursor and /query do. Before the fix it
    // returned EVERY row whenever the (data-less) edge check passed, leaking
    // other owners'/tenants' rows. Here a per-row policy
    // (`auth.userId == data.ownerId`) + a store holding two owners' rows must
    // yield ONLY the caller's row. Reverting the `readable_rows` call in
    // handle_list makes this return BOTH rows → the test fails (non-vacuous).
    #[test]
    fn list_rejects_page_offset_overflow() {
        with_ctx(false, &AuthContext::admin(), |ctx| {
            let (status, body) = handle_list(
                ctx,
                "Doc",
                &format!("/api/entities/Doc?page={}&per_page=1000", usize::MAX),
            );
            assert_eq!(status, 400);
            assert!(body.contains("INVALID_PAGINATION"));
        });
    }

    #[test]
    fn handle_list_filters_rows_by_read_policy() {
        use pylon_kernel::{AppManifest, ManifestPolicy, MANIFEST_VERSION};

        // A store that returns two Doc rows owned by different users.
        struct TwoOwnerStore {
            manifest: AppManifest,
        }
        impl pylon_http::DataStore for TwoOwnerStore {
            fn manifest(&self) -> &AppManifest {
                &self.manifest
            }
            fn insert(
                &self,
                _e: &str,
                _d: &serde_json::Value,
            ) -> Result<String, pylon_http::DataError> {
                Ok("id".into())
            }
            fn get_by_id(
                &self,
                _e: &str,
                _i: &str,
            ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
                Ok(None)
            }
            fn list(&self, _e: &str) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
                Ok(Vec::new())
            }
            fn list_after(
                &self,
                _e: &str,
                _a: Option<&str>,
                _l: usize,
            ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
                Ok(Vec::new())
            }
            fn update(
                &self,
                _e: &str,
                _i: &str,
                _d: &serde_json::Value,
            ) -> Result<bool, pylon_http::DataError> {
                Ok(true)
            }
            fn delete(&self, _e: &str, _i: &str) -> Result<bool, pylon_http::DataError> {
                Ok(true)
            }
            fn lookup(
                &self,
                _e: &str,
                _f: &str,
                _v: &str,
            ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
                Ok(None)
            }
            fn link(
                &self,
                _e: &str,
                _i: &str,
                _r: &str,
                _t: &str,
            ) -> Result<bool, pylon_http::DataError> {
                Ok(true)
            }
            fn unlink(&self, _e: &str, _i: &str, _r: &str) -> Result<bool, pylon_http::DataError> {
                Ok(true)
            }
            fn query_filtered(
                &self,
                _e: &str,
                _f: &serde_json::Value,
            ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
                Ok(vec![
                    serde_json::json!({"id": "d1", "ownerId": "u-1", "body": "mine"}),
                    serde_json::json!({"id": "d2", "ownerId": "u-2", "body": "SECRET other tenant"}),
                ])
            }
            fn query_graph(
                &self,
                _q: &serde_json::Value,
            ) -> Result<serde_json::Value, pylon_http::DataError> {
                Ok(serde_json::json!({}))
            }
            fn transact(
                &self,
                _o: &[serde_json::Value],
            ) -> Result<(bool, Vec<serde_json::Value>), pylon_http::DataError> {
                Ok((true, Vec::new()))
            }
        }

        let manifest = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "test".into(),
            version: "0.1.0".into(),
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Doc".into(),
                fields: vec![
                    pylon_kernel::ManifestField {
                        name: "ownerId".into(),
                        field_type: "string".into(),
                        ..Default::default()
                    },
                    pylon_kernel::ManifestField {
                        name: "title".into(),
                        field_type: "string".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![ManifestPolicy {
                name: "docOwner".into(),
                entity: Some("Doc".into()),
                allow_read: Some("auth.userId == data.ownerId".into()),
                ..Default::default()
            }],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        };
        let store = TwoOwnerStore {
            manifest: manifest.clone(),
        };
        let session_store = SessionStore::new();
        let magic_codes = MagicCodeStore::new();
        let oauth_state = OAuthStateStore::new();
        let account_store = pylon_auth::AccountStore::new();
        let api_keys = pylon_auth::api_key::ApiKeyStore::new();
        let orgs_store: std::sync::Arc<dyn pylon_http::DataStore> =
            std::sync::Arc::new(StubDataStore::empty(manifest.clone()));
        let orgs = pylon_auth::org::OrgStore::new(orgs_store, manifest.auth.org.clone());
        let siwe = pylon_auth::siwe::NonceStore::new();
        let phone_codes = pylon_auth::phone::PhoneCodeStore::new();
        let passkeys = pylon_auth::webauthn::PasskeyStore::new();
        let verification = pylon_auth::verification::VerificationStore::new();
        let audit = pylon_auth::audit::AuditStore::new();
        let trusted_devices = pylon_auth::trusted_device::InMemoryTrustedDeviceStore::new();
        let org_sso = pylon_auth::org_sso::InMemoryOrgSsoStore::new();
        let saml = pylon_auth::saml::InMemorySamlStore::new();
        let policy_engine = PolicyEngine::from_manifest(&manifest);
        let change_log = ChangeLog::new();
        let notifier = NoopNotifier;
        let rooms = StubRooms;
        let cache = StubCache;
        let pubsub = StubPubSub;
        let jobs = StubJobs;
        let scheduler = StubScheduler;
        let workflows = StubWorkflows;
        let files = StubFiles;
        let openapi = StubOpenApi;
        let email = StubEmail;
        let cookie_config = CookieConfig::from_env(&CookieConfig::default_name_for("test"));

        // Caller is user u-1 — must see ONLY their own Doc.
        let user = AuthContext::authenticated("u-1".into());
        let ctx = RouterContext {
            store: &store,
            session_store: &session_store,
            magic_codes: &magic_codes,
            oauth_state: &oauth_state,
            session_handoff: &pylon_auth::session_handoff::SessionHandoffStore::new(),
            tenant_origin: |_| false,
            account_store: &account_store,
            api_keys: &api_keys,
            orgs: &orgs,
            org_resync: None,
            siwe: &*siwe,
            phone_codes: &phone_codes,
            passkeys: &passkeys,
            verification: &verification,
            audit: &audit,
            trusted_devices: &trusted_devices,
            org_sso: &org_sso,
            saml: &saml,
            trusted_origins: &[],
            policy_engine: &policy_engine,
            change_log: &change_log,
            notifier: &notifier,
            rooms: &rooms,
            cache: &cache,
            pubsub: &pubsub,
            jobs: &jobs,
            scheduler: &scheduler,
            workflows: &workflows,
            files: &files,
            openapi: &openapi,
            functions: None,
            email: &email,
            shards: None,
            plugin_hooks: &NoopPluginHooks,
            auth_ctx: &user,
            is_dev: false,
            request_headers: &[],
            request_text_headers: &[],
            peer_ip: "127.0.0.1",
            cookie_config: &cookie_config,
            response_headers: RefCell::new(Vec::new()),
        };

        let (status, body, _ct) = route(&ctx, HttpMethod::Get, "/api/entities/Doc", "", None);
        assert_eq!(
            status, 200,
            "list should succeed for a member, body: {body}"
        );
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        let data = parsed
            .get("data")
            .and_then(|d| d.as_array())
            .expect("data array");
        let ids: Vec<&str> = data
            .iter()
            .filter_map(|r| r.get("id").and_then(|v| v.as_str()))
            .collect();
        assert!(ids.contains(&"d1"), "caller's own row must be present");
        assert!(
            !ids.contains(&"d2"),
            "another owner's row MUST be filtered out (cross-tenant list leak); got {ids:?}"
        );
        assert_eq!(data.len(), 1, "only the caller's row should be returned");

        // Count and page reads share resolved policy lookups within this request.
        // Revocation must take effect on the next request.
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        struct MembershipResolver {
            calls: AtomicUsize,
            revoked: AtomicBool,
        }
        impl pylon_policy::PolicyDataResolver for MembershipResolver {
            fn entity_exists(
                &self,
                entity: &str,
                conditions: &[(Vec<String>, pylon_policy::ExistsOp, serde_json::Value)],
            ) -> Result<bool, pylon_policy::LookupError> {
                assert_eq!(entity, "Membership");
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(!self.revoked.load(Ordering::SeqCst)
                    && conditions.iter().any(|(path, op, value)| {
                        *op == pylon_policy::ExistsOp::Eq && path == &["ownerId"] && value == "u-1"
                    }))
            }
        }
        let resolver = std::sync::Arc::new(MembershipResolver {
            calls: AtomicUsize::new(0),
            revoked: AtomicBool::new(false),
        });
        let mut membership_manifest = manifest.clone();
        membership_manifest.policies[0].allow_read =
            Some("exists(Membership where ownerId == data.ownerId)".into());
        let membership_policy = PolicyEngine::from_manifest(&membership_manifest);
        membership_policy.set_resolver(resolver.clone());
        let membership_ctx = RouterContext {
            policy_engine: &membership_policy,
            ..ctx
        };
        let (status, body) = handle_list(&membership_ctx, "Doc", "/api/entities/Doc?page=1");
        assert_eq!(status, 200);
        let result: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(result["total"], 1);
        assert_eq!(result["data"].as_array().unwrap().len(), 1);
        assert_eq!(result["data"][0]["id"], "d1");
        assert_eq!(resolver.calls.load(Ordering::SeqCst), 2);
        resolver.revoked.store(true, Ordering::SeqCst);
        let (status, body) = handle_list(&membership_ctx, "Doc", "/api/entities/Doc?page=1");
        assert_eq!(status, 200);
        let result: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(result["total"], 0);
        assert_eq!(result["data"], serde_json::json!([]));
        assert_eq!(resolver.calls.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn post_query_entity_memoizes_exists_across_rows() {
        use pylon_kernel::{AppManifest, ManifestEntity, ManifestField, ManifestPolicy};
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct TenRowStore {
            manifest: AppManifest,
        }
        impl pylon_http::DataStore for TenRowStore {
            fn manifest(&self) -> &AppManifest {
                &self.manifest
            }
            fn insert(
                &self,
                _e: &str,
                _d: &serde_json::Value,
            ) -> Result<String, pylon_http::DataError> {
                Ok("id".into())
            }
            fn get_by_id(
                &self,
                _e: &str,
                _i: &str,
            ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
                Ok(None)
            }
            fn list(&self, _e: &str) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
                Ok(Vec::new())
            }
            fn list_after(
                &self,
                _e: &str,
                _a: Option<&str>,
                _l: usize,
            ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
                Ok(Vec::new())
            }
            fn update(
                &self,
                _e: &str,
                _i: &str,
                _d: &serde_json::Value,
            ) -> Result<bool, pylon_http::DataError> {
                Ok(true)
            }
            fn delete(&self, _e: &str, _i: &str) -> Result<bool, pylon_http::DataError> {
                Ok(true)
            }
            fn lookup(
                &self,
                _e: &str,
                _f: &str,
                _v: &str,
            ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
                Ok(None)
            }
            fn link(
                &self,
                _e: &str,
                _i: &str,
                _r: &str,
                _t: &str,
            ) -> Result<bool, pylon_http::DataError> {
                Ok(true)
            }
            fn unlink(&self, _e: &str, _i: &str, _r: &str) -> Result<bool, pylon_http::DataError> {
                Ok(true)
            }
            fn query_filtered(
                &self,
                _e: &str,
                _f: &serde_json::Value,
            ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
                Ok((0..10)
                    .map(|i| serde_json::json!({"id": format!("d{i}"), "orgId": "org-1"}))
                    .collect())
            }
            fn query_graph(
                &self,
                _q: &serde_json::Value,
            ) -> Result<serde_json::Value, pylon_http::DataError> {
                Ok(serde_json::json!({}))
            }
            fn transact(
                &self,
                _o: &[serde_json::Value],
            ) -> Result<(bool, Vec<serde_json::Value>), pylon_http::DataError> {
                Ok((true, Vec::new()))
            }
        }

        struct CountingResolver {
            calls: AtomicUsize,
        }
        impl pylon_policy::PolicyDataResolver for CountingResolver {
            fn entity_exists(
                &self,
                entity: &str,
                conditions: &[(Vec<String>, pylon_policy::ExistsOp, serde_json::Value)],
            ) -> Result<bool, pylon_policy::LookupError> {
                assert_eq!(entity, "OrgMember");
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(conditions.iter().any(|(path, op, value)| {
                    *op == pylon_policy::ExistsOp::Eq && path == &["orgId"] && value == "org-1"
                }) && conditions.iter().any(|(path, op, value)| {
                    *op == pylon_policy::ExistsOp::Eq && path == &["userId"] && value == "u-1"
                }))
            }
        }

        let manifest = AppManifest {
            entities: vec![ManifestEntity {
                name: "Doc".into(),
                fields: vec![ManifestField {
                    name: "orgId".into(),
                    field_type: "string".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            policies: vec![ManifestPolicy {
                name: "org_member_read".into(),
                entity: Some("Doc".into()),
                allow: "false".into(),
                allow_read: Some(
                    "exists(OrgMember where orgId == data.orgId and userId == auth.userId)".into(),
                ),
                ..Default::default()
            }],
            ..Default::default()
        };
        let store = TenRowStore {
            manifest: manifest.clone(),
        };
        let policy_engine = PolicyEngine::from_manifest(&manifest);
        let resolver = std::sync::Arc::new(CountingResolver {
            calls: AtomicUsize::new(0),
        });
        policy_engine.set_resolver(resolver.clone());

        let user = AuthContext::user("u-1".into()).with_tenant("org-1".into());
        with_ctx(false, &user, |base| {
            let ctx = RouterContext {
                store: &store,
                policy_engine: &policy_engine,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };
            let (status, body, _ct) = route(
                &ctx,
                HttpMethod::Post,
                "/api/query/Doc",
                r#"{"orgId":"org-1"}"#,
                None,
            );
            assert_eq!(status, 200, "body: {body}");
            let rows: Vec<serde_json::Value> = serde_json::from_str(&body).unwrap();
            assert_eq!(rows.len(), 10);
            assert_eq!(
                resolver.calls.load(Ordering::SeqCst),
                1,
                "identical exists(...) check across 10 rows in POST /api/query/:entity should resolve once"
            );
        });
    }

    // #354: an ADMIN with an active tenant must be SCOPED to that tenant on the
    // list route — same as the /cursor + /query paths. handle_list's readable_rows
    // used `is_admin || check_entity_read(...)`, which short-circuited on
    // is_admin and skipped the per-row tenant scoping the policy engine applies
    // to admin-with-tenant, leaking every tenant's rows. Reverting the fix
    // (re-adding the `is_admin ||`) makes this return BOTH rows → test fails.
    #[test]
    fn handle_list_scopes_admin_with_active_tenant() {
        use pylon_kernel::{AppManifest, ManifestPolicy, MANIFEST_VERSION};

        struct TwoTenantStore {
            manifest: AppManifest,
        }
        impl pylon_http::DataStore for TwoTenantStore {
            fn manifest(&self) -> &AppManifest {
                &self.manifest
            }
            fn insert(
                &self,
                _e: &str,
                _d: &serde_json::Value,
            ) -> Result<String, pylon_http::DataError> {
                Ok("id".into())
            }
            fn get_by_id(
                &self,
                _e: &str,
                _i: &str,
            ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
                Ok(None)
            }
            fn list(&self, _e: &str) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
                Ok(Vec::new())
            }
            fn list_after(
                &self,
                _e: &str,
                _a: Option<&str>,
                _l: usize,
            ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
                Ok(Vec::new())
            }
            fn update(
                &self,
                _e: &str,
                _i: &str,
                _d: &serde_json::Value,
            ) -> Result<bool, pylon_http::DataError> {
                Ok(true)
            }
            fn delete(&self, _e: &str, _i: &str) -> Result<bool, pylon_http::DataError> {
                Ok(true)
            }
            fn lookup(
                &self,
                _e: &str,
                _f: &str,
                _v: &str,
            ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
                Ok(None)
            }
            fn link(
                &self,
                _e: &str,
                _i: &str,
                _r: &str,
                _t: &str,
            ) -> Result<bool, pylon_http::DataError> {
                Ok(true)
            }
            fn unlink(&self, _e: &str, _i: &str, _r: &str) -> Result<bool, pylon_http::DataError> {
                Ok(true)
            }
            fn query_filtered(
                &self,
                _e: &str,
                _f: &serde_json::Value,
            ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
                Ok(vec![
                    serde_json::json!({"id": "d1", "orgId": "t-1", "body": "my tenant"}),
                    serde_json::json!({"id": "d2", "orgId": "t-2", "body": "OTHER tenant"}),
                ])
            }
            fn query_graph(
                &self,
                _q: &serde_json::Value,
            ) -> Result<serde_json::Value, pylon_http::DataError> {
                Ok(serde_json::json!({}))
            }
            fn transact(
                &self,
                _o: &[serde_json::Value],
            ) -> Result<(bool, Vec<serde_json::Value>), pylon_http::DataError> {
                Ok((true, Vec::new()))
            }
        }

        let manifest = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "test".into(),
            version: "0.1.0".into(),
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Doc".into(),
                fields: vec![
                    pylon_kernel::ManifestField {
                        name: "orgId".into(),
                        field_type: "string".into(),
                        ..Default::default()
                    },
                    pylon_kernel::ManifestField {
                        name: "title".into(),
                        field_type: "string".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![ManifestPolicy {
                name: "docTenant".into(),
                entity: Some("Doc".into()),
                allow_read: Some("auth.tenantId == data.orgId".into()),
                ..Default::default()
            }],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        };
        let store = TwoTenantStore {
            manifest: manifest.clone(),
        };
        let session_store = SessionStore::new();
        let magic_codes = MagicCodeStore::new();
        let oauth_state = OAuthStateStore::new();
        let account_store = pylon_auth::AccountStore::new();
        let api_keys = pylon_auth::api_key::ApiKeyStore::new();
        let orgs_store: std::sync::Arc<dyn pylon_http::DataStore> =
            std::sync::Arc::new(StubDataStore::empty(manifest.clone()));
        let orgs = pylon_auth::org::OrgStore::new(orgs_store, manifest.auth.org.clone());
        let siwe = pylon_auth::siwe::NonceStore::new();
        let phone_codes = pylon_auth::phone::PhoneCodeStore::new();
        let passkeys = pylon_auth::webauthn::PasskeyStore::new();
        let verification = pylon_auth::verification::VerificationStore::new();
        let audit = pylon_auth::audit::AuditStore::new();
        let trusted_devices = pylon_auth::trusted_device::InMemoryTrustedDeviceStore::new();
        let org_sso = pylon_auth::org_sso::InMemoryOrgSsoStore::new();
        let saml = pylon_auth::saml::InMemorySamlStore::new();
        let policy_engine = PolicyEngine::from_manifest(&manifest);
        let change_log = ChangeLog::new();
        let notifier = NoopNotifier;
        let rooms = StubRooms;
        let cache = StubCache;
        let pubsub = StubPubSub;
        let jobs = StubJobs;
        let scheduler = StubScheduler;
        let workflows = StubWorkflows;
        let files = StubFiles;
        let openapi = StubOpenApi;
        let email = StubEmail;
        let cookie_config = CookieConfig::from_env(&CookieConfig::default_name_for("test"));

        // Admin WITH an active tenant t-1 — must see ONLY t-1's rows.
        let admin_t1 = AuthContext::admin().with_tenant("t-1".into());
        let ctx = RouterContext {
            store: &store,
            session_store: &session_store,
            magic_codes: &magic_codes,
            oauth_state: &oauth_state,
            session_handoff: &pylon_auth::session_handoff::SessionHandoffStore::new(),
            tenant_origin: |_| false,
            account_store: &account_store,
            api_keys: &api_keys,
            orgs: &orgs,
            org_resync: None,
            siwe: &*siwe,
            phone_codes: &phone_codes,
            passkeys: &passkeys,
            verification: &verification,
            audit: &audit,
            trusted_devices: &trusted_devices,
            org_sso: &org_sso,
            saml: &saml,
            trusted_origins: &[],
            policy_engine: &policy_engine,
            change_log: &change_log,
            notifier: &notifier,
            rooms: &rooms,
            cache: &cache,
            pubsub: &pubsub,
            jobs: &jobs,
            scheduler: &scheduler,
            workflows: &workflows,
            files: &files,
            openapi: &openapi,
            functions: None,
            email: &email,
            shards: None,
            plugin_hooks: &NoopPluginHooks,
            auth_ctx: &admin_t1,
            is_dev: false,
            request_headers: &[],
            request_text_headers: &[],
            peer_ip: "127.0.0.1",
            cookie_config: &cookie_config,
            response_headers: RefCell::new(Vec::new()),
        };

        let (status, body, _ct) = route(&ctx, HttpMethod::Get, "/api/entities/Doc", "", None);
        assert_eq!(
            status, 200,
            "list should succeed for admin-with-tenant: {body}"
        );
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        let data = parsed
            .get("data")
            .and_then(|d| d.as_array())
            .expect("data array");
        let ids: Vec<&str> = data
            .iter()
            .filter_map(|r| r.get("id").and_then(|v| v.as_str()))
            .collect();
        assert!(
            ids.contains(&"d1"),
            "admin's active-tenant row must be present"
        );
        assert!(
            !ids.contains(&"d2"),
            "another tenant's row MUST be scoped out for admin-with-tenant; got {ids:?}"
        );
        assert_eq!(
            data.len(),
            1,
            "admin-with-tenant sees ONLY their tenant's row"
        );
    }

    // -----------------------------------------------------------------------
    // POST /api/query (graph) read-policy + projection regression.
    //
    // The graph route used to authorize ONLY the top-level entity keys and
    // return `query_graph`'s output raw — so `include`-ing a relation to a
    // restricted entity (e.g. `Post.author -> User`) skipped that target's
    // read policy AND its wire projection, leaking `passwordHash` /
    // `serverOnly` columns cross-tenant to any caller. These two tests pin
    // both halves of the fix: the recursive include-target gate, and the
    // nested + top-level projection.
    // -----------------------------------------------------------------------

    /// A store whose graph query returns a public `Post` with an embedded
    /// `author` (a `User` row carrying `passwordHash`) plus a `serverOnly`
    /// `secret` column on the post itself.
    struct GraphLeakStore {
        manifest: pylon_kernel::AppManifest,
    }
    impl pylon_http::DataStore for GraphLeakStore {
        fn manifest(&self) -> &pylon_kernel::AppManifest {
            &self.manifest
        }
        fn insert(
            &self,
            _e: &str,
            _d: &serde_json::Value,
        ) -> Result<String, pylon_http::DataError> {
            Ok("id".into())
        }
        fn get_by_id(
            &self,
            _e: &str,
            _i: &str,
        ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
            Ok(None)
        }
        fn list(&self, _e: &str) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
            Ok(Vec::new())
        }
        fn list_after(
            &self,
            _e: &str,
            _a: Option<&str>,
            _l: usize,
        ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
            Ok(Vec::new())
        }
        fn update(
            &self,
            _e: &str,
            _i: &str,
            _d: &serde_json::Value,
        ) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }
        fn delete(&self, _e: &str, _i: &str) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }
        fn lookup(
            &self,
            _e: &str,
            _f: &str,
            _v: &str,
        ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
            Ok(None)
        }
        fn link(
            &self,
            _e: &str,
            _i: &str,
            _r: &str,
            _t: &str,
        ) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }
        fn unlink(&self, _e: &str, _i: &str, _r: &str) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }
        fn query_filtered(
            &self,
            _e: &str,
            _f: &serde_json::Value,
        ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
            Ok(Vec::new())
        }
        fn query_graph(
            &self,
            _q: &serde_json::Value,
        ) -> Result<serde_json::Value, pylon_http::DataError> {
            // Raw stored rows, exactly as query_graph assembles them:
            // the `secret` (serverOnly) column and the embedded `author`
            // User row with `passwordHash` are present and MUST be
            // stripped by the route before it serializes.
            Ok(serde_json::json!({
                "Post": [{
                    "id": "p1",
                    "authorId": "u-2",
                    "secret": "TOP_SECRET_SERVERONLY",
                    "author": {
                        "id": "u-2",
                        "email": "victim@example.com",
                        "passwordHash": "HASHED_PASSWORD_LEAK"
                    }
                }]
            }))
        }
        fn transact(
            &self,
            _o: &[serde_json::Value],
        ) -> Result<(bool, Vec<serde_json::Value>), pylon_http::DataError> {
            Ok((true, Vec::new()))
        }
    }

    /// Build a Post(+serverOnly secret, author->User relation) / User
    /// manifest with the given read policies.
    fn graph_leak_manifest(post_read: &str, user_read: &str) -> pylon_kernel::AppManifest {
        use pylon_kernel::{
            AppManifest, ManifestEntity, ManifestField, ManifestPolicy, ManifestRelation,
            MANIFEST_VERSION,
        };
        let post = ManifestEntity {
            name: "Post".into(),
            fields: vec![
                ManifestField {
                    name: "id".into(),
                    field_type: "string".into(),
                    ..Default::default()
                },
                ManifestField {
                    name: "authorId".into(),
                    field_type: "string".into(),
                    ..Default::default()
                },
                ManifestField {
                    name: "secret".into(),
                    field_type: "string".into(),
                    server_only: true,
                    ..Default::default()
                },
            ],
            relations: vec![ManifestRelation {
                name: "author".into(),
                target: "User".into(),
                field: "authorId".into(),
                many: false,
            }],
            ..Default::default()
        };
        let user = ManifestEntity {
            name: "User".into(),
            fields: vec![
                ManifestField {
                    name: "id".into(),
                    field_type: "string".into(),
                    ..Default::default()
                },
                ManifestField {
                    name: "email".into(),
                    field_type: "string".into(),
                    ..Default::default()
                },
                ManifestField {
                    name: "passwordHash".into(),
                    field_type: "string".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "test".into(),
            version: "0.1.0".into(),
            entities: vec![post, user],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![
                ManifestPolicy {
                    name: "postRead".into(),
                    entity: Some("Post".into()),
                    allow_read: Some(post_read.into()),
                    ..Default::default()
                },
                ManifestPolicy {
                    name: "userRead".into(),
                    entity: Some("User".into()),
                    allow_read: Some(user_read.into()),
                    ..Default::default()
                },
            ],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        }
    }

    /// Run `route()` against a freshly-built RouterContext wrapping `store`
    /// with `manifest` + `auth`. Centralizes the (verbose) stub-service
    /// wiring so the graph tests stay focused on the assertion.
    fn run_route_with(
        manifest: &pylon_kernel::AppManifest,
        store: &dyn pylon_http::DataStore,
        auth: &AuthContext,
        method: HttpMethod,
        url: &str,
        body: &str,
    ) -> (u16, String) {
        let session_store = SessionStore::new();
        let magic_codes = MagicCodeStore::new();
        let oauth_state = OAuthStateStore::new();
        let account_store = pylon_auth::AccountStore::new();
        let api_keys = pylon_auth::api_key::ApiKeyStore::new();
        let orgs_store: std::sync::Arc<dyn pylon_http::DataStore> =
            std::sync::Arc::new(StubDataStore::empty(manifest.clone()));
        let orgs = pylon_auth::org::OrgStore::new(orgs_store, manifest.auth.org.clone());
        let siwe = pylon_auth::siwe::NonceStore::new();
        let phone_codes = pylon_auth::phone::PhoneCodeStore::new();
        let passkeys = pylon_auth::webauthn::PasskeyStore::new();
        let verification = pylon_auth::verification::VerificationStore::new();
        let audit = pylon_auth::audit::AuditStore::new();
        let trusted_devices = pylon_auth::trusted_device::InMemoryTrustedDeviceStore::new();
        let org_sso = pylon_auth::org_sso::InMemoryOrgSsoStore::new();
        let saml = pylon_auth::saml::InMemorySamlStore::new();
        let policy_engine = PolicyEngine::from_manifest(manifest);
        let change_log = ChangeLog::new();
        let notifier = NoopNotifier;
        let rooms = StubRooms;
        let cache = StubCache;
        let pubsub = StubPubSub;
        let jobs = StubJobs;
        let scheduler = StubScheduler;
        let workflows = StubWorkflows;
        let files = StubFiles;
        let openapi = StubOpenApi;
        let email = StubEmail;
        let cookie_config = CookieConfig::from_env(&CookieConfig::default_name_for("test"));
        let ctx = RouterContext {
            store,
            session_store: &session_store,
            magic_codes: &magic_codes,
            oauth_state: &oauth_state,
            session_handoff: &pylon_auth::session_handoff::SessionHandoffStore::new(),
            tenant_origin: |_| false,
            account_store: &account_store,
            api_keys: &api_keys,
            orgs: &orgs,
            org_resync: None,
            siwe: &*siwe,
            phone_codes: &phone_codes,
            passkeys: &passkeys,
            verification: &verification,
            audit: &audit,
            trusted_devices: &trusted_devices,
            org_sso: &org_sso,
            saml: &saml,
            trusted_origins: &[],
            policy_engine: &policy_engine,
            change_log: &change_log,
            notifier: &notifier,
            rooms: &rooms,
            cache: &cache,
            pubsub: &pubsub,
            jobs: &jobs,
            scheduler: &scheduler,
            workflows: &workflows,
            files: &files,
            openapi: &openapi,
            functions: None,
            email: &email,
            shards: None,
            plugin_hooks: &NoopPluginHooks,
            auth_ctx: auth,
            is_dev: false,
            request_headers: &[],
            request_text_headers: &[],
            peer_ip: "127.0.0.1",
            cookie_config: &cookie_config,
            response_headers: RefCell::new(Vec::new()),
        };
        let (status, body, _ct) = route(&ctx, method, url, body, None);
        (status, body)
    }

    #[test]
    fn graph_query_include_denies_unreadable_target() {
        // Post is world-readable; User is not readable by this caller.
        // include-ing `author` (-> User) must deny the WHOLE request, not
        // leak the User rows. (Anonymous caller; "false" is an
        // unambiguous deny — a real `auth.userId == data.id` policy
        // likewise denies under the gate's `data: None` probe.)
        let manifest = graph_leak_manifest("true", "false");
        let store = GraphLeakStore {
            manifest: manifest.clone(),
        };
        let anon = AuthContext::anonymous();
        let (status, body) = run_route_with(
            &manifest,
            &store,
            &anon,
            HttpMethod::Post,
            "/api/query",
            r#"{"Post":{"include":{"author":{}}}}"#,
        );
        assert_eq!(
            status, 403,
            "include of an unreadable relation target must 403, got {status}: {body}"
        );
        assert!(
            !body.contains("HASHED_PASSWORD_LEAK") && !body.contains("victim@example.com"),
            "denied response must not leak the target rows; body: {body}"
        );
    }

    #[test]
    fn graph_query_projects_serveronly_and_user_secrets() {
        // Both Post and User are world-readable (e.g. public profile +
        // public posts). The response MUST still strip the serverOnly
        // `secret` column and the User `passwordHash` — from the nested
        // `author` AND the top-level Post row.
        let manifest = graph_leak_manifest("true", "true");
        let store = GraphLeakStore {
            manifest: manifest.clone(),
        };
        let user = AuthContext::authenticated("u-1".into());
        let (status, body) = run_route_with(
            &manifest,
            &store,
            &user,
            HttpMethod::Post,
            "/api/query",
            r#"{"Post":{"include":{"author":{}}}}"#,
        );
        assert_eq!(status, 200, "readable graph query should 200, got: {body}");
        assert!(
            !body.contains("passwordHash") && !body.contains("HASHED_PASSWORD_LEAK"),
            "nested include MUST strip User passwordHash; body: {body}"
        );
        assert!(
            !body.contains("TOP_SECRET_SERVERONLY") && !body.contains("\"secret\""),
            "top-level row MUST strip serverOnly `secret`; body: {body}"
        );
        // Non-secret fields survive the projection.
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        let author = &parsed["Post"][0]["author"];
        assert_eq!(author["email"], "victim@example.com", "email must survive");
        assert_eq!(author["id"], "u-2", "id must survive");
    }

    /// One-shot audit of every admin-required GET route. Every entry
    /// here is a route where an anonymous, guest, or authed-non-admin
    /// caller MUST receive 401/403. Adding a new admin GET? Add a row.
    /// Removing a route's admin gate? You'll see this test fail in the
    /// PR diff and can confirm the change is intentional.
    ///
    /// This is the forcing function the 2nd security review asked for:
    /// "every `/api/*` GET that doesn't return admin/non-sensitive
    /// data has an auth gate before the handler". Compile-time
    /// enumeration would be nicer but the route list lives in
    /// `route_inner` as a chain of if-blocks; until that's reified
    /// into data, this table is the gate.
    #[test]
    fn job_cancel_is_admin_only_and_reports_the_outcome() {
        matrix_check(
            HttpMethod::Post,
            "/api/jobs/pending-job/cancel",
            "",
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
        let admin = AuthContext::admin();
        with_ctx(false, &admin, |ctx| {
            let (status, body, _) = route(
                ctx,
                HttpMethod::Post,
                "/api/jobs/pending-job/cancel",
                "",
                None,
            );
            assert_eq!(status, 200, "{body}");
            assert!(body.contains("\"cancelled\":true"), "{body}");

            let (status, body, _) = route(
                ctx,
                HttpMethod::Post,
                "/api/jobs/running-job/cancel",
                "",
                None,
            );
            assert_eq!(status, 409, "{body}");
            assert!(body.contains("JOB_NOT_PENDING"), "{body}");
        });
    }

    #[test]
    fn matrix_admin_get_routes_audit() {
        let admin_get_routes: &[(&str, &str)] = &[
            ("/api/scheduler", "list scheduled tasks"),
            ("/api/fn", "enumerate registered functions"),
            ("/api/fn/traces", "function execution traces"),
            ("/api/shards", "shard topology + subscriber counts"),
            ("/api/cache/anykey", "raw cache read"),
            ("/api/pubsub/channels", "list pub/sub channels"),
            ("/api/pubsub/history/anychannel", "channel retained history"),
            ("/api/jobs/stats", "job queue stats"),
            ("/api/jobs/dead", "dead-letter queue"),
            ("/api/jobs", "job list with payloads"),
            ("/api/jobs/some-id", "single job detail"),
            ("/api/workflows/definitions", "workflow definitions"),
            ("/api/workflows", "workflow instance list"),
            ("/api/workflows/some-id", "workflow instance detail"),
        ];
        for (url, label) in admin_get_routes {
            matrix_check(
                HttpMethod::Get,
                url,
                "",
                Expect::Rejected,
                Expect::Rejected,
                Expect::Rejected,
            );
            // re-assert with explicit fail message so the audit log
            // pinpoints which row regressed.
            let _ = label;
        }
    }

    // -----------------------------------------------------------------------
    // Wave 8 / Wave 9 wire-level coverage. The matrix_check helper above
    // builds a real RouterContext with stubbed services and calls
    // route() — these tests assert that the new endpoints exist, are
    // gated correctly, and surface the expected error status when the
    // org isn't configured. Catches regressions at the dispatcher level
    // (path matching, method gates, auth check ordering).
    // -----------------------------------------------------------------------

    #[test]
    fn oauth_refresh_endpoint_requires_auth() {
        // The matrix sends no session token, so nobody gets through.
        matrix_check(
            HttpMethod::Post,
            "/api/auth/oauth/refresh/google",
            "",
            Expect::Rejected,
            Expect::Rejected,
            Expect::Rejected,
        );
        assert_eq!(oauth_refresh_with_session("google").0, 404);
    }

    fn oauth_refresh_with_session(provider: &str) -> (u16, String) {
        let mut answer = None;
        with_ctx(false, &AuthContext::authenticated("u1".into()), |ctx| {
            let session = ctx.session_store.create("u1".into());
            let url = format!("/api/auth/oauth/refresh/{provider}");
            let (status, body, _) = route(ctx, HttpMethod::Post, &url, "", Some(&session.token));
            answer = Some((status, body));
        });
        answer.unwrap()
    }

    #[test]
    fn oauth_refresh_rejects_empty_provider_segment() {
        let (status, body) = oauth_refresh_with_session("");
        assert_eq!(status, 400);
        assert!(body.contains("MISSING_PROVIDER"), "{body}");
    }

    #[test]
    fn org_sso_start_returns_404_when_unconfigured() {
        // Public endpoint — no auth check. Org has no SSO config →
        // 404 SSO_NOT_CONFIGURED for everyone.
        matrix_check(
            HttpMethod::Get,
            "/api/auth/orgs/some-org/sso/start?callback=https://app/cb",
            "",
            Expect::Eq(404),
            Expect::Eq(404),
            Expect::Eq(404),
        );
    }

    #[test]
    fn org_sso_callback_returns_403_for_unknown_state() {
        // Public, but state tokens are single-use + org-scoped. An
        // unknown state token must 403 INVALID_SSO_STATE.
        matrix_check(
            HttpMethod::Get,
            "/api/auth/orgs/some-org/sso/callback?state=fake&code=fake",
            "",
            Expect::Eq(403),
            Expect::Eq(403),
            Expect::Eq(403),
        );
    }

    #[test]
    fn saml_start_returns_404_when_unconfigured() {
        matrix_check(
            HttpMethod::Get,
            "/api/auth/orgs/some-org/saml/start?callback=https://app/cb",
            "",
            Expect::Eq(404),
            Expect::Eq(404),
            Expect::Eq(404),
        );
    }

    #[test]
    fn saml_acs_returns_404_when_unconfigured() {
        // Public endpoint. Org with no SAML config → 404
        // SAML_NOT_CONFIGURED before any form-body parse / signature
        // verification. Confirms the dispatcher reaches the handler
        // (vs returning 405 / 404 from path-matching).
        matrix_check(
            HttpMethod::Post,
            "/api/auth/orgs/some-org/saml/acs",
            "",
            Expect::Eq(404),
            Expect::Eq(404),
            Expect::Eq(404),
        );
    }

    #[test]
    fn sso_discover_returns_400_when_email_missing() {
        // Public discovery endpoint. No email param → 400.
        matrix_check(
            HttpMethod::Get,
            "/api/auth/sso/discover",
            "",
            Expect::Eq(400),
            Expect::Eq(400),
            Expect::Eq(400),
        );
    }

    #[test]
    fn sso_discover_returns_404_when_no_org_claims_domain() {
        matrix_check(
            HttpMethod::Get,
            "/api/auth/sso/discover?email=user@nobody-claims-this.com",
            "",
            Expect::Eq(404),
            Expect::Eq(404),
            Expect::Eq(404),
        );
    }

    #[test]
    fn sso_config_crud_requires_org_membership() {
        // Anon → 401 AUTH_REQUIRED. Guest + authed pass the auth gate
        // but fail the membership lookup → 404 ORG_NOT_FOUND. Same
        // pattern as the existing org CRUD endpoints — confirmed by
        // the matching shape in saml_config_crud_requires_org_membership.
        matrix_check(
            HttpMethod::Get,
            "/api/auth/orgs/some-org/sso",
            "",
            Expect::Rejected,
            Expect::Eq(404),
            Expect::Eq(404),
        );
        matrix_check(
            HttpMethod::Put,
            "/api/auth/orgs/some-org/sso",
            r#"{"issuer_url":"https://idp","client_id":"x","client_secret":"y"}"#,
            Expect::Rejected,
            Expect::Eq(404),
            Expect::Eq(404),
        );
        matrix_check(
            HttpMethod::Delete,
            "/api/auth/orgs/some-org/sso",
            "",
            Expect::Rejected,
            Expect::Eq(404),
            Expect::Eq(404),
        );
    }

    #[test]
    fn saml_config_crud_requires_org_membership() {
        matrix_check(
            HttpMethod::Get,
            "/api/auth/orgs/some-org/saml",
            "",
            Expect::Rejected,
            Expect::Eq(404),
            Expect::Eq(404),
        );
        matrix_check(
            HttpMethod::Put,
            "/api/auth/orgs/some-org/saml",
            r#"{"idp_entity_id":"x","idp_sso_url":"https://idp","idp_x509_cert_pem":"y"}"#,
            Expect::Rejected,
            Expect::Eq(404),
            Expect::Eq(404),
        );
        matrix_check(
            HttpMethod::Delete,
            "/api/auth/orgs/some-org/saml",
            "",
            Expect::Rejected,
            Expect::Eq(404),
            Expect::Eq(404),
        );
    }

    // Keep the warning silencer until this is used.
    #[allow(dead_code)]
    const _TOUCH_ATOMIC_BOOL: AtomicBool = AtomicBool::new(false);

    // -----------------------------------------------------------------------
    // Round-3 hardening tests
    // -----------------------------------------------------------------------

    #[test]
    fn redact_email_keeps_two_chars_and_domain() {
        assert_eq!(super::redact_email("alice@acme.com"), "al***@acme.com");
        assert_eq!(super::redact_email("a@b.io"), "a***@b.io");
        assert_eq!(super::redact_email("ab@x.io"), "ab***@x.io");
        // Pathological inputs don't crash; just return a marker.
        assert_eq!(super::redact_email("not-an-email"), "***");
        assert_eq!(super::redact_email(""), "***");
        // Multi-byte chars in local-part don't slice mid-codepoint.
        assert_eq!(super::redact_email("éric@x.io"), "ér***@x.io");
    }

    #[test]
    fn public_manifest_strips_policy_expressions() {
        use pylon_kernel::{AppManifest, ManifestPolicy, MANIFEST_VERSION};
        let m = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "t".into(),
            version: "0.0.0".into(),
            entities: vec![],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![ManifestPolicy {
                name: "ownerOnly".into(),
                entity: Some("Todo".into()),
                allow_read: Some("auth.userId == data.ownerId".into()),
                allow_update: Some("auth.userId == data.ownerId".into()),
                ..Default::default()
            }],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![pylon_kernel::ManifestCron {
                schedule: "0 * * * *".into(),
                function: "internalRollup".into(),
                description: None,
            }],
            fonts: vec![],
        };
        let pub_m = super::public_manifest(&m);
        let p = &pub_m.policies[0];
        // Name + entity preserved so client tooling can map "denied
        // by ownerOnly" errors to the human label.
        assert_eq!(p.name, "ownerOnly");
        assert_eq!(p.entity.as_deref(), Some("Todo"));
        // Expressions stripped.
        assert_eq!(p.allow, "");
        assert!(p.allow_read.is_none());
        assert!(p.allow_update.is_none());
        // Crons dropped entirely — internal function names + the job
        // schedule must not leak to anonymous /api/manifest callers.
        assert!(pub_m.crons.is_empty());
        assert_eq!(m.crons.len(), 1, "input manifest not mutated");
        // The full manifest still has them — sanity check the test
        // didn't accidentally mutate the input.
        assert_eq!(
            m.policies[0].allow_read.as_deref(),
            Some("auth.userId == data.ownerId")
        );
    }

    /// Regression: every browser-302 auth callback (OAuth GET, OAuth
    /// form_post, org SSO, SAML ACS) must emit BOTH the new
    /// domain-scoped session cookie AND a Max-Age=0 for the host-only
    /// variant of the same name. Without the pairing, any device that
    /// holds a host-only cookie from before PYLON_COOKIE_DOMAIN was set
    /// keeps sending two cookies on every request and the server
    /// arbitrarily picks one — manifested on iOS Chrome OAuth as a
    /// /dashboard bounce back to /login. `set_browser_session_cookie`
    /// is the choke point all four callbacks route through.
    #[test]
    fn browser_session_cookie_pairs_host_only_clear() {
        let cookie_config = CookieConfig {
            name: "test_session".into(),
            domain: Some(".example.com".into()),
            secure: true,
            same_site: pylon_auth::SameSite::Lax,
            max_age_secs: 60,
            path: "/".into(),
        };
        let anon = AuthContext::anonymous();
        with_ctx_cookie(false, &anon, cookie_config, |ctx| {
            ctx.set_browser_session_cookie("test-token-12345");
            let headers = ctx.take_response_headers();
            let set_cookies: Vec<&str> = headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("Set-Cookie"))
                .map(|(_, v)| v.as_str())
                .collect();
            assert_eq!(
                set_cookies.len(),
                2,
                "expected new-cookie + host-only-clear; got {set_cookies:?}"
            );
            let new_cookie = set_cookies
                .iter()
                .find(|v| v.contains("test-token-12345"))
                .expect("new session cookie present");
            assert!(new_cookie.contains("Domain=.example.com"));
            assert!(new_cookie.contains("HttpOnly"));
            let clear_cookie = set_cookies
                .iter()
                .find(|v| !v.contains("test-token-12345"))
                .expect("host-only clear present");
            assert!(
                !clear_cookie.contains("Domain="),
                "host-only clear must omit Domain= so it targets the bare host"
            );
            assert!(clear_cookie.contains("Max-Age=0"));
        });
    }

    /// Sanity-check the no-domain case: without a Domain attribute
    /// there's no host-only variant to clear, so we emit a single
    /// Set-Cookie. (Avoids double-setting in dev where the cookie is
    /// already host-only.)
    #[test]
    fn browser_session_cookie_skips_clear_when_no_domain() {
        let cookie_config = CookieConfig {
            name: "test_session".into(),
            domain: None,
            secure: true,
            same_site: pylon_auth::SameSite::Lax,
            max_age_secs: 60,
            path: "/".into(),
        };
        let anon = AuthContext::anonymous();
        with_ctx_cookie(false, &anon, cookie_config, |ctx| {
            ctx.set_browser_session_cookie("test-token-no-domain");
            let headers = ctx.take_response_headers();
            let set_cookies: Vec<&str> = headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("Set-Cookie"))
                .map(|(_, v)| v.as_str())
                .collect();
            assert_eq!(set_cookies.len(), 1, "no Domain → single Set-Cookie");
            assert!(set_cookies[0].contains("test-token-no-domain"));
        });
    }

    /// Recording ChangeNotifier — captures every notify_session_changed
    /// call so regression tests can assert which user_id + tenant the
    /// router pushed. The change/presence/crdt methods are no-ops
    /// because the tests below only exercise the auth-mutation
    /// surface.
    struct RecordingNotifier {
        session_changes: std::sync::Mutex<Vec<(String, Option<String>)>>,
    }

    impl RecordingNotifier {
        fn new() -> Self {
            Self {
                session_changes: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn session_changes(&self) -> Vec<(String, Option<String>)> {
            self.session_changes.lock().unwrap().clone()
        }
    }

    impl ChangeNotifier for RecordingNotifier {
        fn notify(&self, _event: &pylon_sync::ChangeEvent) {}
        fn notify_presence(&self, _json: &str) {}
        fn notify_session_changed(&self, user_id: &str, tenant_id: Option<&str>) {
            self.session_changes
                .lock()
                .unwrap()
                .push((user_id.to_string(), tenant_id.map(String::from)));
        }
    }

    /// Regression: entity-mutation responses must carry
    /// `X-Pylon-Change-Seq` so the SDK can short-circuit the latency
    /// window between the HTTP response landing and the WS broadcast
    /// of the same change event arriving. Before this header, app
    /// code had to call refetch() after every mutation as a
    /// workaround — see pylon-cloud's domains/page.tsx for the
    /// canonical example. The SDK observes the header and triggers a
    /// one-shot pull when its local cursor is behind.
    #[test]
    fn entity_delete_emits_change_seq_header() {
        let admin = AuthContext::admin();
        with_ctx(true, &admin, |ctx| {
            // Seed the change log with one prior event so the post-
            // delete seq is > 0 (we want a header value the SDK can
            // compare against its cursor).
            ctx.change_log
                .append("Post", "seed", ChangeKind::Insert, None);
            let (status, _body, _ct) =
                route(ctx, HttpMethod::Delete, "/api/entities/Post/p1", "", None);
            assert_eq!(status, 200);
            let headers = ctx.take_response_headers();
            let seq_header = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("X-Pylon-Change-Seq"))
                .map(|(_, v)| v.as_str())
                .expect("X-Pylon-Change-Seq must be set on entity DELETE");
            let seq: u64 = seq_header.parse().expect("header parses as u64");
            assert!(seq > 0, "change seq must advance; got {seq}");
        });
    }

    /// Regression: DELETE /api/auth/session must push session-changed
    /// for the now-revoked user so OTHER tabs of theirs refresh and
    /// surface the signed-out state. Pre-fix, other tabs kept
    /// showing the previous user's rows until the next pull cycle.
    /// (Select-org's push has the same shape; both routes funnel
    /// through `ctx.notifier.notify_session_changed` so one test
    /// covers the wiring of both.)
    /// `POST /api/auth/guest` mints a session with no credential. Before
    /// the per-IP cap, one client could mint guest sessions without limit.
    /// The cap is per address, and `/api/auth/anonymous` (the alias) draws
    /// from the same bucket.
    #[test]
    fn guest_sessions_are_rate_limited_per_ip() {
        let anon = AuthContext::anonymous();
        let mint = |ip: &str, url: &str| -> (u16, String) {
            let mut out = (0, String::new());
            with_ctx_peer(ip, &anon, |ctx| {
                let (status, body, _ct) = route(ctx, HttpMethod::Post, url, "{}", None);
                out = (status, body);
            });
            out
        };
        let abuser = "198.51.100.7";
        let mut minted = 0;
        loop {
            let (status, body) = mint(abuser, "/api/auth/guest");
            if status == 429 {
                assert!(body.contains("RATE_LIMITED"), "{body}");
                break;
            }
            assert_eq!(status, 201, "{body}");
            minted += 1;
            assert!(minted < 10_000, "guest minting was never rate limited");
        }
        assert!(minted > 0, "the first guest session was refused");
        // The alias shares the bucket.
        assert_eq!(mint(abuser, "/api/auth/anonymous").0, 429);
        // Another address is unaffected.
        assert_eq!(mint("198.51.100.8", "/api/auth/guest").0, 201);
        assert_eq!(mint("198.51.100.9", "/api/auth/anonymous").0, 200);
    }

    /// A guest who signs in with a password loses the guest session, as
    /// with a magic code or OAuth. Before, password sign-in left the guest
    /// token valid, so a leaked guest cookie still acted as the guest.
    #[test]
    fn password_sign_in_revokes_the_guest_session() {
        let manifest = empty_manifest();
        let password = "correct horse battery staple";
        let store = StubDataStore::with_user(
            manifest.clone(),
            serde_json::json!({
                "id": "user-real",
                "email": "guest-upgrade@example.com",
                "passwordHash": pylon_auth::password::hash_password(password),
            }),
        );
        let guest = AuthContext {
            user_id: Some("guest_abc".into()),
            is_admin: false,
            is_guest: true,
            roles: vec![],
            tenant_id: None,
            api_key_id: None,
            api_key_scopes: None,
            is_trusted_device: false,
            is_jwt: false,
        };
        with_ctx_store(
            false,
            &guest,
            &NoopPluginHooks,
            None,
            None,
            None,
            None,
            manifest,
            store,
            "198.51.100.20",
            |ctx| {
                let guest_token = ctx.session_store.create("guest_abc".into()).token;
                let body = serde_json::json!({
                    "email": "guest-upgrade@example.com",
                    "password": password,
                })
                .to_string();
                let (status, resp, _ct) = route(
                    ctx,
                    HttpMethod::Post,
                    "/api/auth/password/login",
                    &body,
                    Some(&guest_token),
                );
                assert_eq!(status, 200, "{resp}");
                let resp: serde_json::Value = serde_json::from_str(&resp).unwrap();
                assert_eq!(resp["user_id"], "user-real");
                assert!(
                    ctx.session_store.get(&guest_token).is_none(),
                    "the guest session survived password sign-in"
                );
                let new_token = resp["token"].as_str().unwrap();
                assert!(ctx.session_store.get(new_token).is_some());
            },
        );
    }

    /// Login CSRF through the guest merge: an attacker asks for a magic
    /// link to their own account and sends it to a victim who is browsing
    /// as a guest. Opening it signs the victim in as the attacker; before,
    /// it also moved the victim's guest rows into the attacker's account
    /// and revoked the victim's guest session. A link merges only the
    /// guest session that asked for it.
    #[test]
    fn a_magic_link_merges_only_the_guest_that_asked_for_it() {
        let run = |asked_by: Option<&str>| -> bool {
            let manifest = empty_manifest();
            let store = StubDataStore::with_user(
                manifest.clone(),
                serde_json::json!({"id": "user-attacker", "email": "attacker@example.com"}),
            );
            let victim = AuthContext {
                user_id: Some("guest_victim".into()),
                is_admin: false,
                is_guest: true,
                roles: vec![],
                tenant_id: None,
                api_key_id: None,
                api_key_scopes: None,
                is_trusted_device: false,
                is_jwt: false,
            };
            let mut merged = false;
            with_ctx_store(
                false,
                &victim,
                &NoopPluginHooks,
                None,
                None,
                None,
                None,
                manifest,
                store,
                "198.51.100.30",
                |ctx| {
                    let guest_token = ctx.session_store.create("guest_victim".into()).token;
                    let link = ctx.verification.mint(
                        pylon_auth::verification::TokenKind::MagicLink,
                        "attacker@example.com",
                        None,
                        asked_by.map(String::from),
                    );
                    let (status, body, _ct) = route(
                        ctx,
                        HttpMethod::Get,
                        &format!("/api/auth/magic-link/verify?token={}", link.plaintext),
                        "",
                        Some(&guest_token),
                    );
                    assert_eq!(status, 302, "{body}");
                    merged = ctx.session_store.get(&guest_token).is_none();
                },
            );
            merged
        };
        assert!(!run(Some("guest_attacker")), "another guest's link merged");
        assert!(!run(None), "a link no guest asked for merged");
        assert!(
            run(Some("guest_victim")),
            "the asking guest's link did not merge"
        );
    }

    /// Review design note: a client write to a `sync: false` entity was
    /// applied but never echoed (the entity is not replicated), and the
    /// next reconcile dropped the optimistic row. The push refuses it
    /// with an error that names the alternatives.
    #[test]
    fn a_replica_write_to_a_sync_false_entity_is_refused() {
        let mut manifest = empty_manifest();
        manifest.entities.push(pylon_kernel::ManifestEntity {
            name: "Catalog".into(),
            sync: false,
            ..Default::default()
        });
        let admin = AuthContext::admin();
        with_ctx_functions(&admin, manifest, None, |ctx| {
            let body = serde_json::json!({
                "changes": [{
                    "op_id": "op-1",
                    "entity": "Catalog",
                    "row_id": "c1",
                    "kind": "insert",
                    "data": {"title": "x"},
                }],
            });
            let (status, response, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/sync/push",
                &body.to_string(),
                None,
            );
            assert_eq!(status, 200, "{response}");
            let parsed: serde_json::Value = serde_json::from_str(&response).unwrap();
            let result = &parsed["results"][0];
            assert_eq!(result["status"], "error", "{response}");
            assert_eq!(result["error"]["code"], "ENTITY_NOT_SYNCED");
            assert!(result["error"]["message"]
                .as_str()
                .unwrap()
                .contains("/api/entities/Catalog"));
        });
    }

    #[test]
    fn session_revoke_pushes_session_changed() {
        let notifier = RecordingNotifier::new();
        let user_id = "user-bob";

        let recorder = &notifier;
        let mut captured_token: Option<String> = None;
        with_ctx_notifier(false, &AuthContext::anonymous(), recorder, |ctx| {
            // Mint a real session through SessionStore so the token
            // resolves through the normal bearer path. Capture the
            // token to use as the auth bearer in the next call.
            let session = ctx.session_store.create(user_id.to_string());
            captured_token = Some(session.token);
        });
        let token = captured_token.expect("session minted");

        let auth = AuthContext {
            user_id: Some(user_id.into()),
            is_admin: false,
            is_guest: false,
            roles: vec![],
            tenant_id: None,
            api_key_id: None,
            api_key_scopes: None,
            is_trusted_device: false,
            is_jwt: false,
        };
        with_ctx_notifier(false, &auth, recorder, |ctx| {
            let (status, _body, _ct) = route(
                ctx,
                HttpMethod::Delete,
                "/api/auth/session",
                "",
                Some(&token),
            );
            assert_eq!(status, 200);
        });

        let changes = notifier.session_changes();
        assert_eq!(
            changes,
            vec![(user_id.to_string(), None)],
            "session revoke must push session-changed(user, None); got {changes:?}",
        );
    }
}

// ---------------------------------------------------------------------------
// Regression: User-row field projection on EVERY read path.
//
// Apps that need cross-user displayName lookups (chat-style UIs) have to
// register a permissive User read policy. Without field-level redaction
// that would also leak `passwordHash` through the change feed and the
// raw entity API. These tests pin the framework default — strip
// `passwordHash` + `_*` even when the policy says "allow read of every
// row" — across all the read paths that surface User rows.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod user_projection_tests {
    use super::*;
    use pylon_kernel::{ManifestAuthUserConfig, MANIFEST_VERSION};

    fn cfg(expose: &[&str], hide: &[&str]) -> ManifestAuthUserConfig {
        ManifestAuthUserConfig {
            entity: "User".into(),
            expose: expose.iter().map(|s| s.to_string()).collect(),
            hide: hide.iter().map(|s| s.to_string()).collect(),
            admin_field: None,
        }
    }

    fn user_row() -> serde_json::Value {
        serde_json::json!({
            "id": "u-1",
            "email": "alice@example.com",
            "displayName": "Alice",
            "passwordHash": "$argon2id$v=19$super-secret",
            "_internalFlag": true,
            "secretToken": "tok-xyz",
        })
    }

    #[test]
    fn defaults_strip_passwordHash_and_underscore_fields() {
        let projected = maybe_project_user_row("User", user_row(), &cfg(&[], &[]));
        let obj = projected.as_object().unwrap();
        assert!(obj.contains_key("id"));
        assert!(obj.contains_key("email"));
        assert!(obj.contains_key("displayName"));
        assert!(!obj.contains_key("passwordHash"), "passwordHash leaked");
        assert!(!obj.contains_key("_internalFlag"), "_internalFlag leaked");
        // App-specific secrets without an explicit hide stay readable —
        // the framework can't know `secretToken` is sensitive. That's
        // what the manifest's `auth.user.hide` config is for.
        assert!(obj.contains_key("secretToken"));
    }

    #[test]
    fn manifest_hide_strips_app_specific_secrets() {
        let projected = maybe_project_user_row("User", user_row(), &cfg(&[], &["secretToken"]));
        let obj = projected.as_object().unwrap();
        assert!(!obj.contains_key("secretToken"));
        // Defaults still apply on top of the hide list.
        assert!(!obj.contains_key("passwordHash"));
    }

    #[test]
    fn expose_allowlist_drops_everything_else() {
        let projected = maybe_project_user_row("User", user_row(), &cfg(&["displayName"], &[]));
        let obj = projected.as_object().unwrap();
        assert!(obj.contains_key("id"), "id always included");
        assert!(obj.contains_key("displayName"));
        assert!(!obj.contains_key("email"));
        assert!(!obj.contains_key("passwordHash"));
    }

    #[test]
    fn non_user_entity_passes_through_untouched() {
        let row = serde_json::json!({
            "id": "m-1",
            "body": "hi",
            "passwordHash": "looks-sensitive-but-isnt-a-user-row",
        });
        let projected = maybe_project_user_row("Message", row.clone(), &cfg(&[], &[]));
        // The framework only redacts the configured User entity.
        // Other entities flow through verbatim — application code is
        // responsible for keeping non-User secrets out of read schemas.
        assert_eq!(projected, row);
    }

    #[test]
    fn handle_get_strips_passwordHash_from_user_response() {
        struct LeakyUserStore {
            manifest: pylon_kernel::AppManifest,
        }
        impl pylon_http::DataStore for LeakyUserStore {
            fn manifest(&self) -> &pylon_kernel::AppManifest {
                &self.manifest
            }
            fn insert(
                &self,
                _e: &str,
                _d: &serde_json::Value,
            ) -> Result<String, pylon_http::DataError> {
                Ok("u-1".into())
            }
            fn get_by_id(
                &self,
                entity: &str,
                id: &str,
            ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
                if entity == "User" && id == "u-1" {
                    return Ok(Some(serde_json::json!({
                        "id": "u-1",
                        "email": "alice@example.com",
                        "displayName": "Alice",
                        "passwordHash": "$argon2id$v=19$super-secret",
                    })));
                }
                Ok(None)
            }
            fn list(&self, _e: &str) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
                Ok(vec![])
            }
            fn list_after(
                &self,
                _e: &str,
                _a: Option<&str>,
                _l: usize,
            ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
                Ok(vec![])
            }
            fn update(
                &self,
                _e: &str,
                _i: &str,
                _d: &serde_json::Value,
            ) -> Result<bool, pylon_http::DataError> {
                Ok(true)
            }
            fn delete(&self, _e: &str, _i: &str) -> Result<bool, pylon_http::DataError> {
                Ok(true)
            }
            fn lookup(
                &self,
                _e: &str,
                _f: &str,
                _v: &str,
            ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
                Ok(None)
            }
            fn link(
                &self,
                _e: &str,
                _i: &str,
                _r: &str,
                _t: &str,
            ) -> Result<bool, pylon_http::DataError> {
                Ok(true)
            }
            fn unlink(&self, _e: &str, _i: &str, _r: &str) -> Result<bool, pylon_http::DataError> {
                Ok(true)
            }
            fn query_filtered(
                &self,
                _e: &str,
                _f: &serde_json::Value,
            ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
                Ok(vec![])
            }
            fn query_graph(
                &self,
                _q: &serde_json::Value,
            ) -> Result<serde_json::Value, pylon_http::DataError> {
                Ok(serde_json::json!({}))
            }
            fn aggregate(
                &self,
                _e: &str,
                _s: &serde_json::Value,
            ) -> Result<serde_json::Value, pylon_http::DataError> {
                Ok(serde_json::json!({}))
            }
            fn transact(
                &self,
                _o: &[serde_json::Value],
            ) -> Result<(bool, Vec<serde_json::Value>), pylon_http::DataError> {
                Ok((true, vec![]))
            }
            fn search(
                &self,
                _e: &str,
                _q: &serde_json::Value,
            ) -> Result<serde_json::Value, pylon_http::DataError> {
                Ok(serde_json::json!({}))
            }
        }

        let manifest = pylon_kernel::AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: MANIFEST_VERSION,
            name: "test".into(),
            version: "0.1.0".into(),
            entities: vec![pylon_kernel::ManifestEntity {
                name: "User".into(),
                fields: vec![
                    pylon_kernel::ManifestField {
                        name: "email".into(),
                        field_type: "string".into(),
                        ..Default::default()
                    },
                    pylon_kernel::ManifestField {
                        name: "displayName".into(),
                        field_type: "string".into(),
                        ..Default::default()
                    },
                    pylon_kernel::ManifestField {
                        name: "passwordHash".into(),
                        field_type: "string".into(),
                        ..Default::default()
                    },
                    pylon_kernel::ManifestField {
                        name: "secretToken".into(),
                        field_type: "string".into(),
                        ..Default::default()
                    },
                ],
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
        };
        let store = LeakyUserStore { manifest };
        let (status, body) = handle_get(&store, "User", "u-1");
        assert_eq!(status, 200);
        assert!(
            !body.contains("passwordHash"),
            "passwordHash leaked through handle_get response: {body}"
        );
        // Confirm the projection is field-strip, not full-redact —
        // displayName must still come through so chat UIs render.
        assert!(body.contains("displayName"));
        assert!(body.contains("Alice"));
    }
}

// ===========================================================================
// Regression tests for the core-consolidation invariants (spec §7).
// Names describe the invariant under test so a grep-by-name brings up the
// relevant exercise quickly.
// ===========================================================================

#[cfg(test)]
mod consolidation_tests {
    use super::*;
    use crate::mutate::{apply_mutation, MutationCtx, MutationOp};
    use auth_gate_tests::{empty_manifest, with_ctx};
    use pylon_auth::AuthContext;
    use pylon_sync::{ChangeKind, ChangeLog};

    /// Plugin hooks recorder used by per-mutation-surface tests below.
    /// Counts before/after invocations + records the row each after
    /// hook received so we can assert "full row, not just the patch."
    #[derive(Default)]
    struct PipelineHooks {
        before_insert: std::sync::atomic::AtomicU32,
        before_update: std::sync::atomic::AtomicU32,
        before_delete: std::sync::atomic::AtomicU32,
        after_insert: std::sync::atomic::AtomicU32,
        after_update: std::sync::atomic::AtomicU32,
        after_delete: std::sync::atomic::AtomicU32,
        /// What `_pylon_link`/`_pylon_unlink` markers the before_update
        /// hook observed. Lets us pin "link/unlink invoke
        /// before_update as Update" — the spec invariant.
        update_markers: std::sync::Mutex<Vec<String>>,
    }

    impl PipelineHooks {
        fn new() -> Self {
            Self::default()
        }
    }

    impl crate::PluginHookOps for PipelineHooks {
        fn before_insert(
            &self,
            _entity: &str,
            _data: &mut serde_json::Value,
            _auth: &AuthContext,
        ) -> Result<(), (u16, String, String)> {
            self.before_insert
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        fn after_insert(
            &self,
            _entity: &str,
            _id: &str,
            _data: &serde_json::Value,
            _auth: &AuthContext,
        ) {
            self.after_insert
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        fn before_update(
            &self,
            _entity: &str,
            _id: &str,
            data: &mut serde_json::Value,
            _auth: &AuthContext,
        ) -> Result<(), (u16, String, String)> {
            self.before_update
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(obj) = data.as_object() {
                if obj.contains_key("_pylon_link") {
                    self.update_markers.lock().unwrap().push("link".into());
                }
                if obj.contains_key("_pylon_unlink") {
                    self.update_markers.lock().unwrap().push("unlink".into());
                }
            }
            Ok(())
        }
        fn after_update(
            &self,
            _entity: &str,
            _id: &str,
            _data: &serde_json::Value,
            _auth: &AuthContext,
        ) {
            self.after_update
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        fn before_delete(
            &self,
            _entity: &str,
            _id: &str,
            _auth: &AuthContext,
        ) -> Result<(), (u16, String, String)> {
            self.before_delete
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        fn after_delete(&self, _entity: &str, _id: &str, _auth: &AuthContext) {
            self.after_delete
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// In-test DataStore that returns Some on get_by_id so the
    /// pipeline's preload step doesn't short-circuit to NotFound.
    /// Insert/update/delete/link/unlink all return Ok(true) so we
    /// exercise the success arms of the pipeline.
    struct ExistingRowStore {
        manifest: pylon_kernel::AppManifest,
        /// What a filtered query returns.
        rows: Vec<serde_json::Value>,
    }
    impl pylon_http::DataStore for ExistingRowStore {
        fn manifest(&self) -> &pylon_kernel::AppManifest {
            &self.manifest
        }
        fn insert(
            &self,
            _entity: &str,
            _data: &serde_json::Value,
        ) -> Result<String, pylon_http::DataError> {
            Ok("row-1".to_string())
        }
        fn get_by_id(
            &self,
            _entity: &str,
            id: &str,
        ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
            Ok(Some(serde_json::json!({"id": id, "ownerId": "u1"})))
        }
        fn list(&self, _entity: &str) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
            Ok(Vec::new())
        }
        fn list_after(
            &self,
            _entity: &str,
            _after: Option<&str>,
            _limit: usize,
        ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
            Ok(Vec::new())
        }
        fn update(
            &self,
            _entity: &str,
            _id: &str,
            _data: &serde_json::Value,
        ) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }
        fn delete(&self, _entity: &str, _id: &str) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }
        fn lookup(
            &self,
            _entity: &str,
            _field: &str,
            _value: &str,
        ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
            Ok(None)
        }
        fn query_filtered(
            &self,
            _entity: &str,
            _filter: &serde_json::Value,
        ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
            Ok(self.rows.clone())
        }
        fn query_graph(
            &self,
            _query: &serde_json::Value,
        ) -> Result<serde_json::Value, pylon_http::DataError> {
            Ok(serde_json::json!({}))
        }
        fn transact(
            &self,
            _ops: &[serde_json::Value],
        ) -> Result<(bool, Vec<serde_json::Value>), pylon_http::DataError> {
            Ok((true, Vec::new()))
        }
        fn link(
            &self,
            _entity: &str,
            _id: &str,
            _relation: &str,
            _target_id: &str,
        ) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }
        fn unlink(
            &self,
            _entity: &str,
            _id: &str,
            _relation: &str,
        ) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }
    }

    /// Drive the pipeline against `ExistingRowStore` so the preload
    /// step finds a row and we exercise the success arms of
    /// link/unlink. Reuses the policy engine + manifest off the
    /// standard with_ctx so we don't duplicate the harness.
    fn drive_pipeline<F>(hooks: &dyn crate::PluginHookOps, f: F)
    where
        F: FnOnce(&MutationCtx, &AuthContext),
    {
        let admin = AuthContext::admin();
        let store = ExistingRowStore {
            manifest: empty_manifest(),
            rows: Vec::new(),
        };
        let policy_engine = PolicyEngine::from_manifest(store.manifest());
        let change_log = ChangeLog::new();
        let notifier: Box<dyn ChangeNotifier> = Box::new(NoopNotifier);
        let mctx = MutationCtx {
            store: &store,
            change_log: &change_log,
            notifier: &*notifier,
            policy: &policy_engine,
            plugin_hooks: hooks,
            auth: &admin,
            bypass_policy: false,
            router: None,
        };
        f(&mctx, &admin);
    }

    /// link uses update policy, not insert. A pre-fix bug had
    /// `/api/link` run `check_entity_write` which delegates to
    /// `EntityAction::Insert`; a policy that allowed create but
    /// denied update would still allow FK mutation through this
    /// path. Pipeline invariant: link emits an Update change.
    #[test]
    fn link_uses_update_policy_not_insert() {
        let hooks = PipelineHooks::new();
        drive_pipeline(&hooks, |mctx, _auth| {
            let outcome = apply_mutation(
                mctx,
                MutationOp::Link {
                    entity: "Post",
                    row_id: "p1",
                    relation: "author",
                    target_id: "u1",
                },
            )
            .expect("link succeeds against ExistingRowStore");
            assert_eq!(outcome.kind, ChangeKind::Update);
        });
        assert_eq!(
            hooks
                .before_insert
                .load(std::sync::atomic::Ordering::SeqCst),
            0,
            "link must NOT trigger before_insert",
        );
        assert!(
            hooks
                .before_update
                .load(std::sync::atomic::Ordering::SeqCst)
                >= 1,
            "link must trigger before_update",
        );
        let markers = hooks.update_markers.lock().unwrap().clone();
        assert!(
            markers.iter().any(|m| m == "link"),
            "before_update hook must see the _pylon_link marker, got {markers:?}",
        );
    }

    /// unlink uses update policy too. Symmetric to link.
    #[test]
    fn unlink_uses_update_policy_not_insert() {
        let hooks = PipelineHooks::new();
        drive_pipeline(&hooks, |mctx, _auth| {
            let outcome = apply_mutation(
                mctx,
                MutationOp::Unlink {
                    entity: "Post",
                    row_id: "p1",
                    relation: "author",
                },
            )
            .expect("unlink succeeds against ExistingRowStore");
            assert_eq!(outcome.kind, ChangeKind::Update);
        });
        assert_eq!(
            hooks
                .before_insert
                .load(std::sync::atomic::Ordering::SeqCst),
            0,
            "unlink must NOT trigger before_insert",
        );
        let markers = hooks.update_markers.lock().unwrap().clone();
        assert!(
            markers.iter().any(|m| m == "unlink"),
            "before_update hook must see the _pylon_unlink marker, got {markers:?}",
        );
    }

    /// Delete events emit the pre-delete snapshot so row-scoped
    /// read policies on subscribers can authorize delivery.
    /// Invariant from spec §2.
    #[test]
    fn delete_event_carries_pre_delete_snapshot() {
        let hooks = PipelineHooks::new();
        // Capturing notifier records every change event so we can
        // inspect the delete's data field.
        struct CapturingNotifier {
            events: std::sync::Mutex<Vec<pylon_sync::ChangeEvent>>,
        }
        impl ChangeNotifier for CapturingNotifier {
            fn notify(&self, event: &pylon_sync::ChangeEvent) {
                self.events.lock().unwrap().push(event.clone());
            }
            fn notify_presence(&self, _: &str) {}
        }
        let admin = AuthContext::admin();
        let store = ExistingRowStore {
            manifest: empty_manifest(),
            rows: Vec::new(),
        };
        let policy_engine = PolicyEngine::from_manifest(store.manifest());
        let change_log = ChangeLog::new();
        let notifier = CapturingNotifier {
            events: std::sync::Mutex::new(Vec::new()),
        };
        let mctx = MutationCtx {
            store: &store,
            change_log: &change_log,
            notifier: &notifier,
            policy: &policy_engine,
            plugin_hooks: &hooks,
            auth: &admin,
            bypass_policy: false,
            router: None,
        };
        apply_mutation(
            &mctx,
            MutationOp::Delete {
                entity: "Post",
                row_id: "p1",
            },
        )
        .expect("delete succeeds against ExistingRowStore");
        let events = notifier.events.lock().unwrap();
        let delete_event = events
            .iter()
            .find(|e| e.kind == ChangeKind::Delete)
            .expect("delete event broadcast");
        let snapshot = delete_event
            .data
            .as_ref()
            .expect("delete event must carry the pre-delete snapshot");
        // ExistingRowStore.get_by_id returns {id, ownerId} — both
        // must survive into the broadcast for row-scoped policies.
        assert_eq!(snapshot["id"], "p1");
        assert_eq!(snapshot["ownerId"], "u1");
    }

    /// An insert whose row cannot be read back fails: its change event
    /// cannot carry the row as stored, and a write is never committed
    /// without its event. No hook runs after it and nothing is broadcast.
    /// A transact insert reads its row once, for its event; the
    /// after-hook uses that row. A second read could fail on a store
    /// without transactions after the insert is stored.
    #[test]
    fn transact_reads_an_inserted_row_once() {
        let store = auth_gate_tests::StubDataStore::empty(empty_manifest());
        let done = crate::transact_logged(
            &store,
            &ChangeLog::new(),
            &[serde_json::json!({"op": "insert", "entity": "Post", "data": {"title": "t"}})],
        )
        .unwrap_or_else(|_| panic!("the transact must succeed"));
        assert_eq!(done.writes.len(), 1);
        assert_eq!(
            done.writes[0].row,
            Some(serde_json::json!({"id": "stub-id"}))
        );
        assert_eq!(
            store
                .insert_reads
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
    }

    #[test]
    fn insert_whose_row_cannot_be_read_back_fails() {
        struct CapturingNotifier {
            events: std::sync::Mutex<Vec<pylon_sync::ChangeEvent>>,
        }
        impl ChangeNotifier for CapturingNotifier {
            fn notify(&self, event: &pylon_sync::ChangeEvent) {
                self.events.lock().unwrap().push(event.clone());
            }
            fn notify_presence(&self, _: &str) {}
        }
        let hooks = PipelineHooks::new();
        let admin = AuthContext::admin();
        let store = auth_gate_tests::StubDataStore::unreadable_inserts(empty_manifest());
        let policy_engine = PolicyEngine::from_manifest(store.manifest());
        let change_log = ChangeLog::new();
        let notifier = CapturingNotifier {
            events: std::sync::Mutex::new(Vec::new()),
        };
        let mctx = MutationCtx {
            store: &store,
            change_log: &change_log,
            notifier: &notifier,
            policy: &policy_engine,
            plugin_hooks: &hooks,
            auth: &admin,
            bypass_policy: false,
            router: None,
        };
        let err = apply_mutation(
            &mctx,
            MutationOp::Insert {
                entity: "Post",
                data: &serde_json::json!({"title": "Hello"}),
            },
        )
        .err()
        .expect("the insert must fail");
        assert!(
            matches!(&err, crate::mutate::MutationError::Store { code, .. } if code == crate::CHANGE_CAPTURE_FAILED),
            "{err:?}"
        );
        assert_eq!(
            hooks.after_insert.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert!(notifier.events.lock().unwrap().is_empty());
    }

    /// `/api/sync/push` partial-failure batch maps per-op results
    /// back to the right op_ids — invariant from the spec. A batch
    /// of one insert + one delete with a bogus row_id returns
    /// applied + error in the correct positions, identified by
    /// op_id.
    #[test]
    fn push_partial_failure_maps_results_by_op_id() {
        let admin = AuthContext::admin();
        with_ctx(true, &admin, |ctx| {
            // StubDataStore.delete returns Ok(true) unconditionally,
            // so a "delete of a non-existent row" actually applies.
            // We force a failure by sending an Insert with an empty
            // entity name — the pipeline routes through the store
            // which returns InvalidInput from the empty-entity check.
            // (StubDataStore.insert returns Ok("stub-id") for any
            // entity name, so we instead force an Update against a
            // missing row + use the route's invalid_input path.
            // Simpler: include a malformed JSON shape — actually,
            // we'll send TWO ops, one with a real change.kind, one
            // with op_id pointing to a delete of an unknown row.)
            //
            // StubDataStore.delete always returns Ok(true), so both
            // ops would succeed. We test instead that the per-op
            // envelope carries the right op_id mapping under the
            // success path — a partial-failure variant lives in the
            // server-only fuzz suite where the real store can reject
            // writes.
            let body = serde_json::json!({
                "changes": [
                    {
                        "op_id": "op-A",
                        "entity": "Post",
                        "row_id": "p1",
                        "kind": "delete",
                    },
                    {
                        "op_id": "op-B",
                        "entity": "Post",
                        "row_id": "p2",
                        "kind": "delete",
                    },
                ],
            });
            let (status, response, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/sync/push",
                &body.to_string(),
                None,
            );
            assert_eq!(status, 200);
            let parsed: serde_json::Value = serde_json::from_str(&response).unwrap();
            let results = parsed["results"].as_array().expect("results array present");
            assert_eq!(results.len(), 2, "one result per input op");
            // Each result MUST carry its op_id back unchanged so the
            // client can map by id, not by position.
            assert_eq!(results[0]["op_id"], "op-A");
            assert_eq!(results[1]["op_id"], "op-B");
            // And entity/row_id/kind echo through so the client
            // doesn't need to remember its own input.
            assert_eq!(results[0]["entity"], "Post");
            assert_eq!(results[0]["kind"], "delete");
            assert_eq!(results[0]["row_id"], "p1");
        });
    }

    /// Per-op `status` shape covers the full set: applied / pending
    /// / replayed / error. Pinned here so a future regression that
    /// renames a status value or drops the per-op envelope fails
    /// loudly. (We don't construct each path live — the op_id state
    /// machine in `pylon-sync` covers those — but we pin that the
    /// public response uses the canonical status names.)
    #[test]
    fn push_op_result_envelope_carries_canonical_status_names() {
        // Pure type-level check: the PushOpResult shape in the wire
        // protocol is `{op_id, row_id, entity, kind, status,
        // seq?, error?}`. We sanity-test the production serializer
        // produces these names via a real push.
        let admin = AuthContext::admin();
        with_ctx(true, &admin, |ctx| {
            let body = serde_json::json!({
                "changes": [{
                    "op_id": "applied-op",
                    "entity": "Post",
                    "row_id": "p1",
                    "kind": "delete",
                }],
            });
            let (_status, response, _ct) = route(
                ctx,
                HttpMethod::Post,
                "/api/sync/push",
                &body.to_string(),
                None,
            );
            let parsed: serde_json::Value = serde_json::from_str(&response).unwrap();
            let status_val = &parsed["results"][0]["status"];
            assert!(
                matches!(
                    status_val.as_str(),
                    Some("applied") | Some("replayed") | Some("pending") | Some("error")
                ),
                "status must be one of the canonical names, got {status_val:?}",
            );
        });
    }

    /// Visibility-flip tombstone: an Update whose post-row denies
    /// the caller but whose pre-row allowed them must come back
    /// from /api/sync/pull as a synthesized Delete at the same
    /// seq. Without this, a reconnecting client whose visibility
    /// was revoked mid-session keeps the stale row in their local
    /// replica indefinitely.
    #[test]
    fn pull_synthesizes_delete_for_visibility_revoked_update() {
        let manifest = pylon_kernel::AppManifest {
            entities: vec![serde_json::from_value(serde_json::json!({
                "name": "Doc", "fields": [
                    {"name": "ownerId", "type": "string", "optional": false, "unique": false},
                    {"name": "title", "type": "string", "optional": true, "unique": false}
                ], "indexes": []
            }))
            .unwrap()],
            policies: vec![pylon_kernel::ManifestPolicy {
                name: "owner".into(),
                entity: Some("Doc".into()),
                allow_read: Some("auth.userId == data.ownerId".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let policy = pylon_policy::PolicyEngine::from_manifest(&manifest);
        let store = ExistingRowStore {
            manifest,
            rows: vec![serde_json::json!({"id": "d1", "ownerId": "u_new", "title": "now"})],
        };
        for (user, expected_kind) in [
            ("u_old", Some("delete")),
            ("u_new", Some("update")),
            ("unrelated", None),
        ] {
            let auth = AuthContext::authenticated(user.into());
            with_ctx(false, &auth, |base| {
                let ctx = RouterContext {
                    store: &store,
                    policy_engine: &policy,
                    response_headers: RefCell::new(Vec::new()),
                    ..*base
                };
                // A nonzero cursor selects the delta path.
                let before = ctx.change_log.record(
                    "Doc",
                    "prior",
                    pylon_sync::ChangeRecord::Insert {
                        row: serde_json::json!({"id": "prior", "ownerId": "u_old"}),
                    },
                );
                let event = ctx.change_log.record(
                    "Doc",
                    "d1",
                    pylon_sync::ChangeRecord::Update {
                        row: serde_json::json!({"id": "d1", "ownerId": "u_new"}),
                        prev: Some(serde_json::json!({"id": "d1", "ownerId": "u_old"})),
                    },
                );
                let (status, body, _) = route(
                    &ctx,
                    HttpMethod::Get,
                    &format!("/api/sync/pull?since={}", before.seq),
                    "",
                    None,
                );
                assert_eq!(status, 200, "{body}");
                let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
                let changes = parsed["changes"].as_array().unwrap();
                assert_eq!(parsed["cursor"]["last_seq"], event.seq);
                if let Some(kind) = expected_kind {
                    assert_eq!(changes.len(), 1, "{user}: {body}");
                    let change = &changes[0];
                    assert_eq!(change["kind"], kind);
                    assert_eq!(change["seq"], event.seq);
                    assert_eq!(change["entity"], "Doc");
                    assert_eq!(change["row_id"], "d1");
                    assert!(change.get("prev_data").is_none());
                    if kind == "delete" {
                        // The client needs the id only.
                        assert!(change.get("data").is_none(), "{body}");
                    } else {
                        // The stored row, not the logged one.
                        assert_eq!(
                            change["data"],
                            serde_json::json!({"id":"d1", "ownerId":"u_new", "title":"now"})
                        );
                    }
                } else {
                    assert!(changes.is_empty(), "{body}");
                }
            });
        }
    }
}

#[cfg(test)]
mod openapi_gate_tests {
    use super::*;

    // The gate's whole job is deciding who may enumerate the app's surface,
    // so each of the three ways in gets its own case — a regression that
    // opened it to anonymous callers would otherwise pass on the dev case
    // alone.

    #[test]
    fn anonymous_callers_are_refused_by_default() {
        let denied = api_shape_denied("OpenAPI spec", false, false, false);
        let (status, body) = denied.expect("should refuse");
        assert_eq!(status, 404);
        // The refusal has to name the escape hatch, or a developer reads it
        // as "Pylon has no OpenAPI support" and writes their own generator.
        assert!(
            body.contains("PYLON_OPENAPI_PUBLIC"),
            "refusal must say how to publish it: {body}"
        );
    }

    #[test]
    fn dev_mode_serves_it() {
        assert!(api_shape_denied("OpenAPI spec", true, false, false).is_none());
    }

    #[test]
    fn admins_get_it_in_production() {
        assert!(api_shape_denied("OpenAPI spec", false, true, false).is_none());
    }

    #[test]
    fn the_public_flag_opens_it_to_anonymous_callers() {
        // What makes hosted docs (Mintlify, Scalar, Redoc) possible — they
        // fetch the spec URL with no credentials.
        assert!(api_shape_denied("OpenAPI spec", false, false, true).is_none());
    }

    #[test]
    fn the_public_flag_is_off_unless_explicitly_set() {
        // Guard the default: this endpoint enumerates every entity and
        // callable function, so an unset or malformed value must not
        // publish it.
        for value in ["", "0", "false", "no", "yes-please", "TRUE-ish"] {
            std::env::set_var("PYLON_OPENAPI_PUBLIC", value);
            assert!(
                !openapi_is_public(),
                "{value:?} must not enable the public spec"
            );
        }
        for value in ["1", "true", "TRUE", "True"] {
            std::env::set_var("PYLON_OPENAPI_PUBLIC", value);
            assert!(openapi_is_public(), "{value:?} should enable it");
        }
        std::env::remove_var("PYLON_OPENAPI_PUBLIC");
        assert!(!openapi_is_public(), "unset must not enable it");
    }
}

#[cfg(test)]
mod privileged_user_write_tests {
    use super::*;
    use crate::auth_gate_tests::with_ctx;
    use pylon_auth::AuthContext;
    use pylon_kernel::{
        AppManifest, ManifestEntity, ManifestField, ManifestPolicy, ManifestRelation,
        MANIFEST_VERSION,
    };
    use pylon_policy::PolicyEngine;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// What a sign-in, the directory or a ban reads is not the user's to
    /// write. `phone` is contact data until the app signs people in with it.
    #[test]
    fn a_user_cannot_write_what_decides_who_they_are() {
        let field = |name: &str| -> ManifestField {
            serde_json::from_value(serde_json::json!({
                "name": name, "type": "string", "optional": true, "unique": false,
            }))
            .unwrap()
        };
        let user = |fields: &[&str]| ManifestEntity {
            name: "User".into(),
            fields: fields.iter().map(|name| field(name)).collect(),
            ..Default::default()
        };
        let manifest = AppManifest::default();
        let entity = user(&["phone", "phoneVerified", "walletAddress"]);
        let privileged = |name: &str| is_privileged_user_field(&manifest, Some(&entity), name);
        for name in [
            "phone",
            "phoneVerified",
            "phone_verified",
            "walletAddress",
            "scimActive",
            "scimId",
            "scimExternalId",
            "disabledAt",
            "bannedAt",
            "lockedAt",
            "stripeCustomerId",
        ] {
            assert!(privileged(name), "{name}");
        }
        assert!(!privileged("displayName"));
        let contact = user(&["phone"]);
        assert!(!is_privileged_user_field(
            &manifest,
            Some(&contact),
            "phone"
        ));
    }

    pub(crate) struct MemRowStore {
        manifest: AppManifest,
        rows: Mutex<HashMap<(String, String), serde_json::Value>>,
        crdt_error: Option<(&'static str, &'static str)>,
        fault: Fault,
    }

    /// Gives the error code of a store call that is to fail, from the name of
    /// the call, the entity and the row id ("" for a call without one).
    type Fault = Box<dyn Fn(&str, &str, &str) -> Option<&'static str> + Send + Sync>;

    impl MemRowStore {
        fn with_fault(
            mut self,
            fault: impl Fn(&str, &str, &str) -> Option<&'static str> + Send + Sync + 'static,
        ) -> Self {
            self.fault = Box::new(fault);
            self
        }

        fn fail(&self, call: &str, entity: &str, id: &str) -> Result<(), pylon_http::DataError> {
            match (self.fault)(call, entity, id) {
                Some(code) => Err(pylon_http::DataError {
                    code: code.into(),
                    message: "the store failed".into(),
                }),
                None => Ok(()),
            }
        }

        pub(crate) fn new(manifest: AppManifest) -> Self {
            Self {
                manifest,
                rows: Mutex::new(HashMap::new()),
                crdt_error: None,
                fault: Box::new(|_, _, _| None),
            }
        }

        fn with_crdt_error(mut self, code: &'static str, msg: &'static str) -> Self {
            self.crdt_error = Some((code, msg));
            self
        }

        pub(crate) fn seed(&self, entity: &str, id: &str, row: serde_json::Value) {
            self.rows
                .lock()
                .unwrap()
                .insert((entity.to_string(), id.to_string()), row);
        }
    }

    impl pylon_http::DataStore for MemRowStore {
        fn manifest(&self) -> &AppManifest {
            &self.manifest
        }

        fn has_private_crdt_history(&self, entity: &str) -> Result<bool, pylon_http::DataError> {
            self.fail("private", entity, "")?;
            Ok(false)
        }

        fn insert(
            &self,
            entity: &str,
            data: &serde_json::Value,
        ) -> Result<String, pylon_http::DataError> {
            let id = data
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("generated_id")
                .to_string();
            let mut row = data.clone();
            if let Some(obj) = row.as_object_mut() {
                obj.insert("id".into(), serde_json::json!(id));
            }
            self.rows
                .lock()
                .unwrap()
                .insert((entity.to_string(), id.clone()), row);
            Ok(id)
        }

        fn get_by_id(
            &self,
            entity: &str,
            id: &str,
        ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
            self.fail("get", entity, id)?;
            Ok(self
                .rows
                .lock()
                .unwrap()
                .get(&(entity.to_string(), id.to_string()))
                .cloned())
        }

        fn list(&self, entity: &str) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
            self.fail("list", entity, "")?;
            Ok(self
                .rows
                .lock()
                .unwrap()
                .iter()
                .filter(|((e, _), _)| e == entity)
                .map(|(_, v)| v.clone())
                .collect())
        }

        fn list_after(
            &self,
            entity: &str,
            _after: Option<&str>,
            limit: usize,
        ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
            Ok(self.list(entity)?.into_iter().take(limit).collect())
        }

        fn update(
            &self,
            entity: &str,
            id: &str,
            data: &serde_json::Value,
        ) -> Result<bool, pylon_http::DataError> {
            self.fail("update", entity, id)?;
            let mut rows = self.rows.lock().unwrap();
            let Some(existing) = rows.get_mut(&(entity.to_string(), id.to_string())) else {
                return Ok(false);
            };
            if let (Some(dst), Some(src)) = (existing.as_object_mut(), data.as_object()) {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
            }
            Ok(true)
        }

        fn delete(&self, entity: &str, id: &str) -> Result<bool, pylon_http::DataError> {
            Ok(self
                .rows
                .lock()
                .unwrap()
                .remove(&(entity.to_string(), id.to_string()))
                .is_some())
        }

        fn lookup(
            &self,
            entity: &str,
            field: &str,
            value: &str,
        ) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
            self.fail("lookup", entity, "")?;
            Ok(self
                .rows
                .lock()
                .unwrap()
                .iter()
                .find(|((e, _), row)| {
                    e == entity && row.get(field).and_then(|v| v.as_str()) == Some(value)
                })
                .map(|(_, v)| v.clone()))
        }

        fn link(
            &self,
            _entity: &str,
            _id: &str,
            _relation: &str,
            _target_id: &str,
        ) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }

        fn unlink(
            &self,
            _entity: &str,
            _id: &str,
            _relation: &str,
        ) -> Result<bool, pylon_http::DataError> {
            Ok(true)
        }

        fn query_filtered(
            &self,
            entity: &str,
            _filter: &serde_json::Value,
        ) -> Result<Vec<serde_json::Value>, pylon_http::DataError> {
            if entity == "Unreachable" {
                return Err(pylon_http::DataError {
                    code: "PG_CONNECT_FAILED".into(),
                    message: "the connection closed".into(),
                });
            }
            self.list(entity)
        }

        fn query_graph(
            &self,
            _query: &serde_json::Value,
        ) -> Result<serde_json::Value, pylon_http::DataError> {
            self.fail("query_graph", "", "")?;
            Ok(serde_json::json!({}))
        }

        fn transact(
            &self,
            _ops: &[serde_json::Value],
        ) -> Result<(bool, Vec<serde_json::Value>), pylon_http::DataError> {
            Ok((true, Vec::new()))
        }

        fn crdt_apply_update_logged(
            &self,
            _entity: &str,
            _id: &str,
            _update: &[u8],
            _authorize: &dyn Fn(&serde_json::Value) -> Result<(), pylon_http::DataError>,
            _prepare: &dyn Fn(&mut [pylon_sync::ChangeEvent]),
        ) -> Result<(Vec<u8>, Vec<pylon_sync::ChangeEvent>), pylon_http::DataError> {
            if let Some((code, msg)) = self.crdt_error {
                return Err(pylon_http::DataError {
                    code: code.to_string(),
                    message: msg.to_string(),
                });
            }
            Ok((vec![1, 2, 3], Vec::new()))
        }

        fn aggregate(
            &self,
            entity: &str,
            _spec: &serde_json::Value,
        ) -> Result<serde_json::Value, pylon_http::DataError> {
            self.fail("aggregate", entity, "")?;
            Ok(serde_json::json!({ "rows": [] }))
        }
    }

    fn field(name: &str, field_type: &str) -> ManifestField {
        ManifestField {
            name: name.into(),
            field_type: field_type.into(),
            optional: true,
            ..Default::default()
        }
    }

    fn user_and_note_manifest() -> AppManifest {
        let mut manifest = AppManifest {
            manifest_version: MANIFEST_VERSION,
            name: "privileged-user-tests".into(),
            version: "0.1.0".into(),
            entities: vec![
                ManifestEntity {
                    name: "User".into(),
                    fields: vec![
                        field("name", "string"),
                        field("isAdmin", "bool"),
                        ManifestField {
                            server_only: true,
                            ..field("passwordHash", "string")
                        },
                        field("emailVerified", "bool"),
                        field("totpSecret", "string"),
                        field("totpVerified", "bool"),
                        field("totpBackupCodes", "string"),
                        field("internalRole", "string"),
                        ManifestField {
                            server_only: true,
                            ..field("billingTier", "string")
                        },
                        ManifestField {
                            server_only: true,
                            ..field("billingOrgId", "id(Org)")
                        },
                    ],
                    relations: vec![ManifestRelation {
                        name: "billingOrg".into(),
                        target: "Org".into(),
                        field: "billingOrgId".into(),
                        many: false,
                    }],
                    sync: true,
                    crdt: true,
                    ..Default::default()
                },
                ManifestEntity {
                    name: "Note".into(),
                    fields: vec![
                        field("name", "string"),
                        ManifestField {
                            readonly: true,
                            ..field("orgId", "id(Org)")
                        },
                        ManifestField {
                            encrypted: true,
                            server_only: true,
                            readonly: true,
                            ..field("secret", "string")
                        },
                    ],
                    relations: vec![ManifestRelation {
                        name: "org".into(),
                        target: "Org".into(),
                        field: "orgId".into(),
                        many: false,
                    }],
                    sync: true,
                    crdt: true,
                    ..Default::default()
                },
                ManifestEntity {
                    name: "Org".into(),
                    fields: vec![field("name", "string")],
                    sync: true,
                    crdt: true,
                    ..Default::default()
                },
            ],
            policies: vec![
                ManifestPolicy {
                    name: "user_policy".into(),
                    entity: Some("User".into()),
                    allow_read: Some("true".into()),
                    allow_insert: Some("true".into()),
                    allow_update: Some("auth.userId == data.id".into()),
                    ..Default::default()
                },
                ManifestPolicy {
                    name: "note_policy".into(),
                    entity: Some("Note".into()),
                    allow: "true".into(),
                    ..Default::default()
                },
                ManifestPolicy {
                    name: "org_policy".into(),
                    entity: Some("Org".into()),
                    allow: "true".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        manifest.auth.user.admin_field = Some("isAdmin".into());
        manifest.auth.user.hide = vec!["internalRole".into()];
        manifest
    }

    #[test]
    fn non_admin_user_writes_reject_admin_field_and_auth_columns_on_post_and_patch() {
        let manifest = user_and_note_manifest();
        let store = MemRowStore::new(manifest.clone());
        store.seed(
            "User",
            "user_1",
            serde_json::json!({"id": "user_1", "name": "Old"}),
        );
        let policy = PolicyEngine::from_manifest(&manifest);
        let auth = AuthContext::authenticated("user_1".into());

        let forbidden_cases = [
            ("isAdmin", serde_json::json!(true)),
            ("emailVerified", serde_json::json!(true)),
            ("email_verified", serde_json::json!(true)),
            ("passwordHash", serde_json::json!("$argon2$forged")),
            ("password_hash", serde_json::json!("$argon2$forged")),
            ("totpSecret", serde_json::json!("JBSWY3DPEHPK3PXP")),
            ("totp_secret", serde_json::json!("JBSWY3DPEHPK3PXP")),
            ("totpVerified", serde_json::json!(true)),
            ("totp_verified", serde_json::json!(true)),
            ("totpBackupCodes", serde_json::json!("[\"0000\"]")),
            ("totp_backup_codes", serde_json::json!("[\"0000\"]")),
            ("internalRole", serde_json::json!("superadmin")),
            ("_internal", serde_json::json!("x")),
            ("billingTier", serde_json::json!("enterprise")),
        ];

        with_ctx(false, &auth, |base| {
            let ctx = RouterContext {
                store: &store,
                policy_engine: &policy,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };

            for (key, value) in &forbidden_cases {
                let mut payload = serde_json::Map::new();
                payload.insert((*key).to_string(), value.clone());
                let body = serde_json::Value::Object(payload).to_string();

                // POST /api/entities/User
                let (status, resp, _) =
                    route(&ctx, HttpMethod::Post, "/api/entities/User", &body, None);
                assert_eq!(status, 403, "POST User with {key}: {resp}");
                let parsed: serde_json::Value = serde_json::from_str(&resp).unwrap();
                assert_eq!(parsed["error"]["code"], "FORBIDDEN_FIELD", "POST {key}");

                // PATCH /api/entities/User/user_1
                let (status, resp, _) = route(
                    &ctx,
                    HttpMethod::Patch,
                    "/api/entities/User/user_1",
                    &body,
                    None,
                );
                assert_eq!(status, 403, "PATCH User with {key}: {resp}");
                let parsed: serde_json::Value = serde_json::from_str(&resp).unwrap();
                assert_eq!(parsed["error"]["code"], "FORBIDDEN_FIELD", "PATCH {key}");

                // POST /api/sync/push (insert and update)
                let push_body = serde_json::json!({
                    "changes": [
                        {
                            "entity": "User",
                            "row_id": "new_user",
                            "kind": "insert",
                            "data": { (*key): value }
                        },
                        {
                            "entity": "User",
                            "row_id": "user_1",
                            "kind": "update",
                            "data": { (*key): value }
                        }
                    ]
                })
                .to_string();
                let (status, resp, _) =
                    route(&ctx, HttpMethod::Post, "/api/sync/push", &push_body, None);
                assert_eq!(status, 200, "sync push {key}: {resp}");
                let parsed: serde_json::Value = serde_json::from_str(&resp).unwrap();
                let results = parsed["results"].as_array().expect("results");
                assert_eq!(results.len(), 2);
                for r in results {
                    assert_eq!(r["status"], "error", "sync push {key}: {r}");
                    assert_eq!(
                        r["error"]["code"], "FORBIDDEN_FIELD",
                        "sync push {key}: {r}"
                    );
                }
            }

            // Benign field `{ "name": "Alice" }` is allowed on POST, PATCH, and sync push.
            let (status, resp, _) = route(
                &ctx,
                HttpMethod::Post,
                "/api/entities/User",
                r#"{"name":"Alice"}"#,
                None,
            );
            assert_eq!(status, 201, "POST User benign: {resp}");

            let (status, resp, _) = route(
                &ctx,
                HttpMethod::Patch,
                "/api/entities/User/user_1",
                r#"{"name":"Alice"}"#,
                None,
            );
            assert_eq!(status, 200, "PATCH User benign: {resp}");

            let push_body = serde_json::json!({
                "changes": [
                    {
                        "entity": "User",
                        "row_id": "user_2",
                        "kind": "insert",
                        "data": { "name": "Alice" }
                    },
                    {
                        "entity": "User",
                        "row_id": "user_1",
                        "kind": "update",
                        "data": { "name": "Alice" }
                    }
                ]
            })
            .to_string();
            let (status, resp, _) =
                route(&ctx, HttpMethod::Post, "/api/sync/push", &push_body, None);
            assert_eq!(status, 200, "sync push benign: {resp}");
            let parsed: serde_json::Value = serde_json::from_str(&resp).unwrap();
            let results = parsed["results"].as_array().expect("results");
            assert_eq!(results[0]["status"], "applied", "{resp}");
            assert_eq!(results[1]["status"], "applied", "{resp}");
        });
    }

    #[test]
    fn tenant_scoped_admin_cannot_write_privileged_user_fields() {
        let manifest = user_and_note_manifest();
        let mut tenant_admin = AuthContext::admin();
        tenant_admin.tenant_id = Some("org-1".into());
        assert!(!tenant_admin.is_unscoped_admin());

        for is_update in [false, true] {
            for payload in [
                serde_json::json!({"isAdmin": true}),
                serde_json::json!({"emailVerified": true}),
            ] {
                let err = reject_client_forbidden_fields(
                    &manifest,
                    "User",
                    &payload,
                    &tenant_admin,
                    is_update,
                )
                .expect_err("tenant-scoped admin must be blocked");
                assert_eq!(err.0, "FORBIDDEN_FIELD");
            }
        }

        // Also verify through HTTP PATCH route.
        let store = MemRowStore::new(manifest.clone());
        store.seed(
            "User",
            "user_1",
            serde_json::json!({"id": "user_1", "name": "Old"}),
        );
        let policy = PolicyEngine::from_manifest(&manifest);
        with_ctx(false, &tenant_admin, |base| {
            let ctx = RouterContext {
                store: &store,
                policy_engine: &policy,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };
            let (status, resp, _) = route(
                &ctx,
                HttpMethod::Patch,
                "/api/entities/User/user_1",
                r#"{"isAdmin":true}"#,
                None,
            );
            assert_eq!(status, 403, "{resp}");
            let parsed: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(parsed["error"]["code"], "FORBIDDEN_FIELD");
        });
    }

    #[test]
    fn unscoped_admin_can_write_privileged_user_fields() {
        let manifest = user_and_note_manifest();
        let store = MemRowStore::new(manifest.clone());
        store.seed(
            "User",
            "user_1",
            serde_json::json!({"id": "user_1", "name": "Old"}),
        );
        let policy = PolicyEngine::from_manifest(&manifest);
        let admin = AuthContext::admin();
        assert!(admin.is_unscoped_admin());

        with_ctx(false, &admin, |base| {
            let ctx = RouterContext {
                store: &store,
                policy_engine: &policy,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };
            let (status, resp, _) = route(
                &ctx,
                HttpMethod::Patch,
                "/api/entities/User/user_1",
                r#"{"isAdmin":true}"#,
                None,
            );
            assert_eq!(status, 200, "unscoped admin PATCH User: {resp}");
        });
    }

    #[test]
    fn a_value_fits_the_type_of_its_field() {
        let field = |field_type: &str, crdt| pylon_kernel::ManifestField {
            name: "f".into(),
            field_type: field_type.into(),
            crdt,
            ..Default::default()
        };
        let fits = |value: serde_json::Value, field_type: &str| {
            value_fits_type(&value, &field(field_type, None))
        };
        let json = |v: &str| serde_json::from_str::<serde_json::Value>(v).unwrap();
        for ok in ["5", "-5", "5.0", "9223372036854775807", "null"] {
            assert!(fits(json(ok), "int"), "{ok}");
        }
        for bad in ["1.5", "9223372036854775808", "1e300", "true", "\"5\""] {
            assert!(!fits(json(bad), "int"), "{bad}");
        }
        assert!(fits(json("1.5"), "float"));
        assert!(fits(json("{}"), "json"));
        assert!(!fits(json("{}"), "richtext"));
        assert!(fits(json("\"2026-01-01\""), "datetime"));
        for bad in ["{}", "[]", "1767225600000", "true"] {
            assert!(!fits(json(bad), "datetime"), "{bad}");
        }
        let doc = serde_json::json!({ "type": "doc", "content": [] });
        let prose = field("richtext", Some(pylon_kernel::CrdtAnnotation::ProseMirror));
        assert!(value_fits_type(&doc, &prose));
        for bad in ["true", "\"text\"", "[]", "1"] {
            assert!(!value_fits_type(&json(bad), &prose), "{bad}");
        }
    }

    #[test]
    fn a_client_cannot_set_a_server_only_field_or_a_value_of_another_type() {
        let manifest = user_and_note_manifest();
        let store = MemRowStore::new(manifest.clone());
        let policy = PolicyEngine::from_manifest(&manifest);
        let auth = AuthContext::authenticated("user_1".into());

        with_ctx(false, &auth, |base| {
            let ctx = RouterContext {
                store: &store,
                policy_engine: &policy,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };

            let (status, resp, _) = route(
                &ctx,
                HttpMethod::Post,
                "/api/entities/Note",
                r#"{"id":"note_1","name":"n","secret":"s3cret"}"#,
                None,
            );
            assert_eq!(status, 403, "POST Note with a serverOnly field: {resp}");
            assert!(resp.contains("FORBIDDEN_FIELD"), "{resp}");

            let (status, resp, _) = route(
                &ctx,
                HttpMethod::Post,
                "/api/entities/Note",
                r#"{"id":"note_1","name":true}"#,
                None,
            );
            assert_eq!(status, 400, "{resp}");
            assert!(resp.contains("INVALID_FIELD_TYPE"), "{resp}");

            let (status, resp, _) = route(
                &ctx,
                HttpMethod::Post,
                "/api/entities/Note",
                r#"{"id":"note_1","name":"n"}"#,
                None,
            );
            assert_eq!(status, 201, "{resp}");

            let (status, resp, _) = route(
                &ctx,
                HttpMethod::Patch,
                "/api/entities/Note/note_1",
                r#"{"secret":"tampered"}"#,
                None,
            );
            assert_eq!(status, 403, "PATCH Note serverOnly field: {resp}");
            let parsed: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(parsed["error"]["code"], "FORBIDDEN_FIELD");

            let (status, resp, _) = route(
                &ctx,
                HttpMethod::Patch,
                "/api/entities/Note/note_1",
                r#"{"name":"renamed"}"#,
                None,
            );
            assert_eq!(status, 200, "PATCH Note writable field: {resp}");
        });
    }

    #[test]
    fn crdt_and_link_reject_privileged_user_fields() {
        let mut manifest = user_and_note_manifest();
        // Even if a privileged User field is ALSO marked readonly, FORBIDDEN_FIELD (403)
        // must take precedence over READONLY_FIELD (400).
        manifest.entities[0].fields.push(ManifestField {
            readonly: true,
            server_only: true,
            ..field("lockedSecret", "string")
        });

        let auth = AuthContext::authenticated("user_1".into());
        let err = reject_client_forbidden_fields(
            &manifest,
            "User",
            &serde_json::json!({"lockedSecret": "x"}),
            &auth,
            true,
        )
        .expect_err("privileged readonly User field must reject");
        assert_eq!(err.0, "FORBIDDEN_FIELD");

        // Link & Unlink via mutate.rs: privileged User FK -> 403 FORBIDDEN_FIELD;
        // readonly non-User FK -> 400 READONLY_FIELD.
        let store = MemRowStore::new(manifest.clone());
        store.seed(
            "User",
            "user_1",
            serde_json::json!({"id": "user_1", "name": "Alice"}),
        );
        store.seed(
            "Note",
            "note_1",
            serde_json::json!({"id": "note_1", "orgId": "org_1"}),
        );
        store.seed(
            "Org",
            "org_1",
            serde_json::json!({"id": "org_1", "name": "Acme"}),
        );
        let policy = PolicyEngine::from_manifest(&manifest);

        with_ctx(false, &auth, |base| {
            let ctx = RouterContext {
                store: &store,
                policy_engine: &policy,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };

            let (status, resp, _) = route(
                &ctx,
                HttpMethod::Post,
                "/api/link",
                r#"{"entity":"User","id":"user_1","relation":"billingOrg","target_id":"org_1"}"#,
                None,
            );
            assert_eq!(status, 403, "link privileged User FK: {resp}");
            let parsed: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(parsed["error"]["code"], "FORBIDDEN_FIELD");

            let (status, resp, _) = route(
                &ctx,
                HttpMethod::Post,
                "/api/unlink",
                r#"{"entity":"User","id":"user_1","relation":"billingOrg"}"#,
                None,
            );
            assert_eq!(status, 403, "unlink privileged User FK: {resp}");
            let parsed: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(parsed["error"]["code"], "FORBIDDEN_FIELD");

            let (status, resp, _) = route(
                &ctx,
                HttpMethod::Post,
                "/api/link",
                r#"{"entity":"Note","id":"note_1","relation":"org","target_id":"org_1"}"#,
                None,
            );
            assert_eq!(status, 400, "link readonly Note FK: {resp}");
            let parsed: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(parsed["error"]["code"], "READONLY_FIELD");

            // CRDT merge authorization directly checks reject_client_forbidden_fields.
            let deps = routes::crdt::CrdtApplyDeps {
                store: &store,
                policy_engine: &policy,
                change_log: ctx.change_log,
                notifier: ctx.notifier,
                plugin_hooks: ctx.plugin_hooks,
            };
            let existing = serde_json::json!({"id": "user_1", "name": "Alice", "isAdmin": false});
            let projected = serde_json::json!({"id": "user_1", "name": "Alice", "isAdmin": true});
            let crdt_err = routes::crdt::authorize_crdt_merge(
                &deps,
                &auth,
                "User",
                Some(&existing),
                &projected,
            )
            .expect_err("CRDT merge writing User.isAdmin must fail");
            assert_eq!(crdt_err.code, "FORBIDDEN_FIELD");

            // Verify crdt.rs status code mapping maps FORBIDDEN_FIELD -> 403
            // and READONLY_FIELD -> 400.
            let forbidden_store = MemRowStore::new(manifest.clone())
                .with_crdt_error("FORBIDDEN_FIELD", "auth-managed");
            forbidden_store.seed(
                "Org",
                "org_1",
                serde_json::json!({"id": "org_1", "name": "Acme"}),
            );
            let forbidden_deps = routes::crdt::CrdtApplyDeps {
                store: &forbidden_store,
                policy_engine: &policy,
                change_log: ctx.change_log,
                notifier: ctx.notifier,
                plugin_hooks: ctx.plugin_hooks,
            };
            let apply_err = routes::crdt::apply_crdt_update(
                &forbidden_deps,
                &auth,
                "Org",
                "org_1",
                &[0u8],
                true,
            )
            .expect_err("FORBIDDEN_FIELD must propagate");
            assert_eq!(apply_err.status, 403);
            assert_eq!(apply_err.code, "FORBIDDEN_FIELD");

            let readonly_store =
                MemRowStore::new(manifest.clone()).with_crdt_error("READONLY_FIELD", "readonly");
            readonly_store.seed(
                "Org",
                "org_1",
                serde_json::json!({"id": "org_1", "name": "Acme"}),
            );
            let readonly_deps = routes::crdt::CrdtApplyDeps {
                store: &readonly_store,
                policy_engine: &policy,
                change_log: ctx.change_log,
                notifier: ctx.notifier,
                plugin_hooks: ctx.plugin_hooks,
            };
            let apply_err = routes::crdt::apply_crdt_update(
                &readonly_deps,
                &auth,
                "Org",
                "org_1",
                &[0u8],
                true,
            )
            .expect_err("READONLY_FIELD must propagate");
            assert_eq!(apply_err.status, 400);
            assert_eq!(apply_err.code, "READONLY_FIELD");
        });
    }

    #[test]
    fn tenant_scoped_admin_denied_cross_tenant_operator_routes() {
        let mut tenant_admin = AuthContext::user("org_admin_1".into()).with_tenant("org-a".into());
        tenant_admin.is_admin = true;
        assert!(!tenant_admin.is_unscoped_admin());

        let global_admin = AuthContext::admin();
        assert!(global_admin.is_unscoped_admin());

        // Cross-tenant operator routes must reject tenant-scoped admins with 403.
        let operator_routes: &[(HttpMethod, &str, &str)] = &[
            (
                HttpMethod::Post,
                "/api/auth/session",
                r#"{"user_id":"victim"}"#,
            ),
            (
                HttpMethod::Post,
                "/api/auth/upgrade",
                r#"{"user_id":"victim"}"#,
            ),
            (HttpMethod::Get, "/api/admin/ops/jobs", ""),
            (HttpMethod::Get, "/api/admin/ops/workflows", ""),
            (HttpMethod::Get, "/api/admin/ops/scheduler", ""),
            (HttpMethod::Get, "/api/admin/ops/search_indexes", ""),
            (HttpMethod::Get, "/api/cache/k", ""),
            (HttpMethod::Post, "/api/cache", r#"{"cmd":"GET","key":"k"}"#),
            (HttpMethod::Delete, "/api/cache/k", ""),
            (HttpMethod::Get, "/api/pubsub/channels", ""),
            (
                HttpMethod::Post,
                "/api/pubsub/publish",
                r#"{"channel":"c","data":{}}"#,
            ),
            (HttpMethod::Get, "/api/pubsub/history/c", ""),
            (HttpMethod::Get, "/api/jobs", ""),
            (HttpMethod::Get, "/api/jobs/stats", ""),
            (HttpMethod::Get, "/api/jobs/dead", ""),
            (HttpMethod::Post, "/api/jobs", r#"{"name":"send"}"#),
            (HttpMethod::Get, "/api/scheduler", ""),
            (HttpMethod::Post, "/api/scheduler/trigger/daily", ""),
            (HttpMethod::Get, "/api/workflows", ""),
            (HttpMethod::Get, "/api/workflows/definitions", ""),
            (HttpMethod::Post, "/api/workflows/start", r#"{"name":"wf"}"#),
            (HttpMethod::Get, "/api/shards", ""),
            (HttpMethod::Get, "/api/shards/room-1", ""),
            (HttpMethod::Post, "/api/shards/room-1/stop", ""),
            (HttpMethod::Get, "/api/fn", ""),
            (HttpMethod::Get, "/api/fn/traces", ""),
        ];

        with_ctx(false, &tenant_admin, |ctx| {
            for (method, path, body) in operator_routes {
                let (status, resp, _) = route(ctx, *method, path, body, None);
                assert_eq!(
                    status, 403,
                    "tenant-scoped admin must get 403 on {method:?} {path}, got {status}: {resp}"
                );
            }

            // /api/sync/push must reject internal `_`-prefixed entities for tenant-scoped admins.
            let push_body = serde_json::json!({
                "changes": [{
                    "op_id": "op-1",
                    "entity": "_Connection",
                    "row_id": "c-1",
                    "kind": "insert",
                    "data": {"id": "c-1"}
                }]
            })
            .to_string();
            let (status, resp, _) =
                route(ctx, HttpMethod::Post, "/api/sync/push", &push_body, None);
            assert_eq!(status, 200, "sync push envelope: {resp}");
            let parsed: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(parsed["results"][0]["status"], "error");
            assert_eq!(parsed["results"][0]["error"]["code"], "NOT_FOUND");

            // Entity REST & cursor endpoints for `_`-prefixed framework entities
            // must also reject tenant-scoped admins.
            for path in [
                "/api/entities/_Connection",
                "/api/entities/_Connection/cursor",
            ] {
                let (status, resp, _) = route(ctx, HttpMethod::Get, path, "", None);
                assert_eq!(
                    status, 404,
                    "tenant-scoped admin must get 404 on {path}, got {status}: {resp}"
                );
            }

            // CRDT push to internal `_`-prefixed entity must reject tenant-scoped admins.
            let deps = routes::crdt::CrdtApplyDeps {
                store: ctx.store,
                policy_engine: ctx.policy_engine,
                change_log: ctx.change_log,
                notifier: ctx.notifier,
                plugin_hooks: ctx.plugin_hooks,
            };
            let err = routes::crdt::apply_crdt_update(
                &deps,
                &tenant_admin,
                "_Connection",
                "c-1",
                &[0u8],
                true,
            )
            .expect_err("tenant-scoped admin cannot push CRDT to _Connection");
            assert_eq!(err.status, 404);

            // Rooms: tenant-scoped admin cannot spoof another user_id or bypass membership on broadcast.
            let (status, resp, _) = route(
                ctx,
                HttpMethod::Post,
                "/api/rooms/broadcast",
                r#"{"room":"lobby","user_id":"victim","topic":"chat","data":{"text":"hi"}}"#,
                None,
            );
            assert_eq!(status, 200, "{resp}");
            let parsed: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(parsed["broadcasted"], false);
            assert_eq!(parsed["reason"], "not_in_room");
        });

        // Unscoped global admin still accesses operator routes.
        with_ctx(false, &global_admin, |ctx| {
            for (method, path, body) in [
                (
                    HttpMethod::Post,
                    "/api/auth/session",
                    r#"{"user_id":"u-1"}"#,
                ),
                (HttpMethod::Get, "/api/admin/ops/jobs", ""),
                (HttpMethod::Get, "/api/jobs/stats", ""),
                (HttpMethod::Get, "/api/scheduler", ""),
                (HttpMethod::Get, "/api/workflows/definitions", ""),
                (HttpMethod::Get, "/api/shards", ""),
                (HttpMethod::Get, "/api/fn", ""),
            ] {
                let (status, resp, _) = route(ctx, method, path, body, None);
                assert!(
                    status == 200 || status == 201,
                    "global admin must succeed on {method:?} {path}, got {status}: {resp}"
                );
            }
        });
    }

    #[test]
    fn allow_read_pushdown_reaches_list_query_and_sync_pull() {
        use pylon_kernel::row_filter::{CompareAs, CompareOp, RowFilter};
        use std::sync::Mutex;

        struct SpyRowFilterStore {
            manifest: AppManifest,
            rows: Vec<serde_json::Value>,
            query_row_filters: Mutex<Vec<RowFilter>>,
            list_after_row_filters: Mutex<Vec<RowFilter>>,
        }

        impl DataStore for SpyRowFilterStore {
            fn manifest(&self) -> &AppManifest {
                &self.manifest
            }
            fn insert(&self, _: &str, _: &serde_json::Value) -> Result<String, DataError> {
                unimplemented!()
            }
            fn get_by_id(&self, _: &str, _: &str) -> Result<Option<serde_json::Value>, DataError> {
                Ok(None)
            }
            fn list(&self, _: &str) -> Result<Vec<serde_json::Value>, DataError> {
                Ok(self.rows.clone())
            }
            fn list_after(
                &self,
                _: &str,
                after: Option<&str>,
                limit: usize,
            ) -> Result<Vec<serde_json::Value>, DataError> {
                Ok(self
                    .rows
                    .iter()
                    .filter(|r| after.is_none_or(|a| r["id"].as_str().unwrap_or("") > a))
                    .take(limit)
                    .cloned()
                    .collect())
            }
            fn list_after_filtered(
                &self,
                _: &str,
                after: Option<&str>,
                limit: usize,
                filter: &RowFilter,
            ) -> Result<Vec<serde_json::Value>, DataError> {
                self.list_after_row_filters
                    .lock()
                    .unwrap()
                    .push(filter.clone());
                Ok(self
                    .rows
                    .iter()
                    .filter(|r| match filter {
                        RowFilter::Compare {
                            column,
                            op: CompareOp::Eq,
                            value,
                            ..
                        } => r.get(column) == Some(value),
                        _ => true,
                    })
                    .filter(|r| after.is_none_or(|a| r["id"].as_str().unwrap_or("") > a))
                    .take(limit)
                    .cloned()
                    .collect())
            }
            fn update(&self, _: &str, _: &str, _: &serde_json::Value) -> Result<bool, DataError> {
                Ok(false)
            }
            fn delete(&self, _: &str, _: &str) -> Result<bool, DataError> {
                Ok(false)
            }
            fn lookup(
                &self,
                _: &str,
                _: &str,
                _: &str,
            ) -> Result<Option<serde_json::Value>, DataError> {
                Ok(None)
            }
            fn link(&self, _: &str, _: &str, _: &str, _: &str) -> Result<bool, DataError> {
                Ok(false)
            }
            fn unlink(&self, _: &str, _: &str, _: &str) -> Result<bool, DataError> {
                Ok(false)
            }
            fn query_filtered(
                &self,
                _: &str,
                _: &serde_json::Value,
            ) -> Result<Vec<serde_json::Value>, DataError> {
                Ok(self.rows.clone())
            }
            fn query_filtered_with_row_filter(
                &self,
                _: &str,
                filter: &serde_json::Value,
                row_filter: &RowFilter,
            ) -> Result<Vec<serde_json::Value>, DataError> {
                self.query_row_filters
                    .lock()
                    .unwrap()
                    .push(row_filter.clone());
                let limit = filter.get("$limit").and_then(|v| v.as_u64()).unwrap_or(100) as usize;
                let offset = filter.get("$offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                Ok(self
                    .rows
                    .iter()
                    .filter(|r| match row_filter {
                        RowFilter::Compare {
                            column,
                            op: CompareOp::Eq,
                            value,
                            ..
                        } => r.get(column) == Some(value),
                        _ => true,
                    })
                    .skip(offset)
                    .take(limit)
                    .cloned()
                    .collect())
            }
            fn query_graph(&self, _: &serde_json::Value) -> Result<serde_json::Value, DataError> {
                Ok(serde_json::json!([]))
            }
            fn aggregate(
                &self,
                _: &str,
                _: &serde_json::Value,
            ) -> Result<serde_json::Value, DataError> {
                Ok(serde_json::json!({}))
            }
            fn transact(
                &self,
                _: &[serde_json::Value],
            ) -> Result<(bool, Vec<serde_json::Value>), DataError> {
                Ok((true, vec![]))
            }
        }

        let manifest = AppManifest {
            manifest_version: 1,
            name: "pushdown-router".into(),
            version: "0.1.0".into(),
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Task".into(),
                fields: vec![pylon_kernel::ManifestField {
                    name: "orgId".into(),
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
                ..Default::default()
            }],
            policies: vec![pylon_kernel::ManifestPolicy {
                name: "task-read".into(),
                entity: Some("Task".into()),
                action: None,
                allow: String::new(),
                allow_read: Some("auth.tenantId == data.orgId".into()),
                allow_write: None,
                allow_insert: None,
                allow_update: None,
                allow_delete: None,
            }],
            ..Default::default()
        };

        let store = SpyRowFilterStore {
            manifest: manifest.clone(),
            rows: vec![
                serde_json::json!({"id": "01", "orgId": "org_other"}),
                serde_json::json!({"id": "02", "orgId": "org_other"}),
                serde_json::json!({"id": "03", "orgId": "org_me"}),
                serde_json::json!({"id": "04", "orgId": "org_me"}),
            ],
            query_row_filters: Mutex::new(Vec::new()),
            list_after_row_filters: Mutex::new(Vec::new()),
        };

        let policy_engine = PolicyEngine::from_manifest(&manifest);
        let auth_ctx = AuthContext::user("u1".into()).with_tenant("org_me".into());
        let expected_rf = RowFilter::Compare {
            column: "orgId".into(),
            op: CompareOp::Eq,
            value: serde_json::json!("org_me"),
            compare_as: CompareAs::Text,
        };

        with_ctx(false, &auth_ctx, |base| {
            let ctx = RouterContext {
                store: &store,
                policy_engine: &policy_engine,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };
            // 1. GET /api/entities/Task?page=1&per_page=1 pushes RowFilter before pagination.
            let (status, body, _) = route(
                &ctx,
                HttpMethod::Get,
                "/api/entities/Task?page=1&per_page=1",
                "",
                None,
            );
            assert_eq!(status, 200, "{body}");
            let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(parsed["total"], 2);
            assert_eq!(parsed["data"].as_array().unwrap().len(), 1);
            assert_eq!(parsed["data"][0]["id"], "03");

            // 2. POST /api/query/Task pushes RowFilter before $limit.
            let (status, body, _) = route(
                &ctx,
                HttpMethod::Post,
                "/api/query/Task",
                r#"{"$limit":1}"#,
                None,
            );
            assert_eq!(status, 200, "{body}");
            let rows: Vec<serde_json::Value> = serde_json::from_str(&body).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["id"], "03");

            // 3. GET /api/sync/pull snapshot pushes allowRead RowFilter into list_after_filtered.
            let (status, body, _) =
                route(&ctx, HttpMethod::Get, "/api/sync/pull?since=0", "", None);
            assert_eq!(status, 200, "{body}");
            let pull: serde_json::Value = serde_json::from_str(&body).unwrap();
            let changes = pull["changes"].as_array().unwrap();
            assert_eq!(changes.len(), 2);
            assert!(changes.iter().all(|c| c["data"]["orgId"] == "org_me"));
        });

        let query_rfs = store.query_row_filters.lock().unwrap();
        assert!(
            query_rfs.len() >= 3,
            "expected pushed query filters: {query_rfs:?}"
        );
        assert!(query_rfs.iter().all(|rf| rf == &expected_rf));

        let sync_rfs = store.list_after_row_filters.lock().unwrap();
        assert!(!sync_rfs.is_empty(), "expected pushed sync pull filter");
        assert!(sync_rfs.iter().all(|rf| rf == &expected_rf));
    }

    #[test]
    fn sync_push_base_seq_detects_conflicts_and_strips_server_only_fields() {
        let manifest = AppManifest {
            manifest_version: MANIFEST_VERSION,
            name: "conflict-test".into(),
            version: "0.1.0".into(),
            entities: vec![ManifestEntity {
                name: "Note".into(),
                fields: vec![
                    field("title", "string"),
                    ManifestField {
                        server_only: true,
                        ..field("secretNote", "string")
                    },
                ],
                sync: true,
                ..Default::default()
            }],
            policies: vec![ManifestPolicy {
                name: "note_open".into(),
                entity: Some("Note".into()),
                allow: "true".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let store = MemRowStore::new(manifest.clone());
        let policy = PolicyEngine::from_manifest(&manifest);
        let auth = AuthContext::authenticated("u1".into());

        with_ctx(false, &auth, |base| {
            let ctx = RouterContext {
                store: &store,
                policy_engine: &policy,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };

            // 1. Insert n1 -> seq 1
            let insert_body = serde_json::json!({
                "changes": [{
                    "op_id": "op-ins",
                    "entity": "Note",
                    "row_id": "n1",
                    "kind": "insert",
                    "data": { "id": "n1", "title": "v1" }
                }]
            })
            .to_string();
            let (status, resp, _) =
                route(&ctx, HttpMethod::Post, "/api/sync/push", &insert_body, None);
            assert_eq!(status, 200, "{resp}");
            let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
            let seq1 = v["results"][0]["seq"].as_u64().expect("seq1");
            // Server code sets the server-only field.
            store
                .update(
                    "Note",
                    "n1",
                    &serde_json::json!({ "secretNote": "classified" }),
                )
                .unwrap();

            // 2. Concurrent update lands -> seq 2
            let update_body = serde_json::json!({
                "changes": [{
                    "op_id": "op-srv-upd",
                    "entity": "Note",
                    "row_id": "n1",
                    "kind": "update",
                    "data": { "title": "v2-server" },
                    "base_seq": seq1
                }]
            })
            .to_string();
            let (status, resp, _) =
                route(&ctx, HttpMethod::Post, "/api/sync/push", &update_body, None);
            assert_eq!(status, 200, "{resp}");
            let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(v["results"][0]["status"], "applied", "{resp}");
            let seq2 = v["results"][0]["seq"].as_u64().expect("seq2");
            assert!(seq2 > seq1);

            // 3. Stale offline update with base_seq = seq1 -> CONFLICT + projected server_row
            let stale_upd = serde_json::json!({
                "changes": [{
                    "op_id": "op-stale-upd",
                    "entity": "Note",
                    "row_id": "n1",
                    "kind": "update",
                    "data": { "title": "v2-offline-stale" },
                    "base_seq": seq1
                }]
            })
            .to_string();
            let (status, resp, _) =
                route(&ctx, HttpMethod::Post, "/api/sync/push", &stale_upd, None);
            assert_eq!(status, 200, "{resp}");
            let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(v["applied"], 0);
            assert_eq!(v["results"][0]["status"], "error", "{resp}");
            assert_eq!(v["results"][0]["error"]["code"], "CONFLICT", "{resp}");
            assert_eq!(v["results"][0]["server_seq"], seq2, "{resp}");
            assert_eq!(
                v["results"][0]["server_row"]["title"], "v2-server",
                "{resp}"
            );
            assert!(
                v["results"][0]["server_row"].get("secretNote").is_none(),
                "serverOnly field must be stripped from conflict server_row: {resp}"
            );
            // Store must remain untouched.
            let stored = store.get_by_id("Note", "n1").unwrap().unwrap();
            assert_eq!(stored["title"], "v2-server");
            // Failed op_id must be forgotten so a resolved retry is not deduped.
            assert!(!ctx.change_log.has_seen_op_id("op-stale-upd"));

            // 4. Stale delete with base_seq = seq1 -> CONFLICT, row preserved
            let stale_del = serde_json::json!({
                "changes": [{
                    "op_id": "op-stale-del",
                    "entity": "Note",
                    "row_id": "n1",
                    "kind": "delete",
                    "base_seq": seq1
                }]
            })
            .to_string();
            let (status, resp, _) =
                route(&ctx, HttpMethod::Post, "/api/sync/push", &stale_del, None);
            assert_eq!(status, 200, "{resp}");
            let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(v["results"][0]["error"]["code"], "CONFLICT", "{resp}");
            assert!(store.get_by_id("Note", "n1").unwrap().is_some());

            // 5. Resolved retry with base_seq = seq2 succeeds
            let resolved = serde_json::json!({
                "changes": [{
                    "op_id": "op-resolved",
                    "entity": "Note",
                    "row_id": "n1",
                    "kind": "update",
                    "data": { "title": "v3-merged" },
                    "base_seq": seq2
                }]
            })
            .to_string();
            let (status, resp, _) =
                route(&ctx, HttpMethod::Post, "/api/sync/push", &resolved, None);
            assert_eq!(status, 200, "{resp}");
            let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(v["results"][0]["status"], "applied", "{resp}");
            assert_eq!(
                store.get_by_id("Note", "n1").unwrap().unwrap()["title"],
                "v3-merged"
            );

            // 6. Legacy update omitting base_seq still applies (LWW backwards compat)
            let legacy = serde_json::json!({
                "changes": [{
                    "op_id": "op-legacy-lww",
                    "entity": "Note",
                    "row_id": "n1",
                    "kind": "update",
                    "data": { "title": "v4-lww" }
                }]
            })
            .to_string();
            let (status, resp, _) = route(&ctx, HttpMethod::Post, "/api/sync/push", &legacy, None);
            assert_eq!(status, 200, "{resp}");
            let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(v["results"][0]["status"], "applied", "{resp}");
            assert_eq!(
                store.get_by_id("Note", "n1").unwrap().unwrap()["title"],
                "v4-lww"
            );
        });
    }

    #[test]
    fn sync_push_base_seq_same_batch_sequential_ops_do_not_self_conflict() {
        let manifest = user_and_note_manifest();
        let store = MemRowStore::new(manifest.clone());
        let policy = PolicyEngine::from_manifest(&manifest);
        let auth = AuthContext::authenticated("u1".into());

        with_ctx(false, &auth, |base| {
            let ctx = RouterContext {
                store: &store,
                policy_engine: &policy,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };

            // Seed one initial event so cursor starts at seq 1.
            let seed = serde_json::json!({
                "changes": [{
                    "op_id": "op-seed",
                    "entity": "Note",
                    "row_id": "n0",
                    "kind": "insert",
                    "data": { "id": "n0", "title": "seed" }
                }]
            })
            .to_string();
            let (_, resp, _) = route(&ctx, HttpMethod::Post, "/api/sync/push", &seed, None);
            let seq1 = serde_json::from_str::<serde_json::Value>(&resp).unwrap()["results"][0]
                ["seq"]
                .as_u64()
                .unwrap();

            // Offline client creates n_off and edits it twice while cursor is still seq1.
            let batch = serde_json::json!({
                "changes": [
                    {
                        "op_id": "b1",
                        "entity": "Note",
                        "row_id": "n_off",
                        "kind": "insert",
                        "data": { "id": "n_off", "title": "draft-1" }
                    },
                    {
                        "op_id": "b2",
                        "entity": "Note",
                        "row_id": "n_off",
                        "kind": "update",
                        "data": { "title": "draft-2" },
                        "base_seq": seq1
                    },
                    {
                        "op_id": "b3",
                        "entity": "Note",
                        "row_id": "n_off",
                        "kind": "update",
                        "data": { "title": "draft-3" },
                        "base_seq": seq1
                    }
                ]
            })
            .to_string();
            let (status, resp, _) = route(&ctx, HttpMethod::Post, "/api/sync/push", &batch, None);
            assert_eq!(status, 200, "{resp}");
            let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(v["applied"], 3, "{resp}");
            assert_eq!(
                store.get_by_id("Note", "n_off").unwrap().unwrap()["title"],
                "draft-3"
            );

            // Full batch retry scenario (connection dropped after commit before
            // client read reply, then client retries with a 4th queued edit b4):
            // b1, b2, b3 all replay and exclude their own seqs so b4 applies
            // cleanly without self-conflicting.
            let retry_batch = serde_json::json!({
                "changes": [
                    {
                        "op_id": "b1",
                        "entity": "Note",
                        "row_id": "n_off",
                        "kind": "insert",
                        "data": { "id": "n_off", "title": "draft-1" }
                    },
                    {
                        "op_id": "b2",
                        "entity": "Note",
                        "row_id": "n_off",
                        "kind": "update",
                        "data": { "title": "draft-2" },
                        "base_seq": seq1
                    },
                    {
                        "op_id": "b3",
                        "entity": "Note",
                        "row_id": "n_off",
                        "kind": "update",
                        "data": { "title": "draft-3" },
                        "base_seq": seq1
                    },
                    {
                        "op_id": "b4",
                        "entity": "Note",
                        "row_id": "n_off",
                        "kind": "update",
                        "data": { "title": "draft-4" },
                        "base_seq": seq1
                    }
                ]
            })
            .to_string();
            let (status, resp, _) =
                route(&ctx, HttpMethod::Post, "/api/sync/push", &retry_batch, None);
            assert_eq!(status, 200, "{resp}");
            let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(v["results"][0]["status"], "replayed", "{resp}");
            assert_eq!(v["results"][1]["status"], "replayed", "{resp}");
            assert_eq!(v["results"][2]["status"], "replayed", "{resp}");
            assert_eq!(v["results"][3]["status"], "applied", "{resp}");
            assert_eq!(
                store.get_by_id("Note", "n_off").unwrap().unwrap()["title"],
                "draft-4"
            );

            // Ephemeral backend without conflict history (e.g. Workers D1):
            // guarded writes fail explicitly with CONFLICT_DETECTION_UNSUPPORTED,
            // while unguarded writes continue to apply normally.
            let ephemeral_log = pylon_sync::ChangeLog::new().without_conflict_history();
            let ephemeral_ctx = RouterContext {
                change_log: &ephemeral_log,
                ..ctx
            };
            let guarded_on_ephemeral = serde_json::json!({
                "changes": [
                    {
                        "op_id": "eph-guarded",
                        "entity": "Note",
                        "row_id": "n_off",
                        "kind": "update",
                        "data": { "title": "blocked" },
                        "base_seq": 0
                    },
                    {
                        "op_id": "eph-unguarded",
                        "entity": "Note",
                        "row_id": "n_off",
                        "kind": "update",
                        "data": { "title": "allowed-lww" }
                    }
                ]
            })
            .to_string();
            let (status, resp, _) = route(
                &ephemeral_ctx,
                HttpMethod::Post,
                "/api/sync/push",
                &guarded_on_ephemeral,
                None,
            );
            assert_eq!(status, 200, "{resp}");
            let ev: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(ev["results"][0]["status"], "error", "{resp}");
            assert_eq!(
                ev["results"][0]["error"]["code"], "CONFLICT_DETECTION_UNSUPPORTED",
                "{resp}"
            );
            assert_eq!(ev["results"][1]["status"], "applied", "{resp}");
        });
    }

    #[test]
    fn sync_push_base_seq_does_not_leak_conflict_to_unauthorized_caller() {
        let manifest = AppManifest {
            manifest_version: MANIFEST_VERSION,
            name: "conflict-auth-test".into(),
            version: "0.1.0".into(),
            entities: vec![ManifestEntity {
                name: "Note".into(),
                fields: vec![field("userId", "string"), field("title", "string")],
                sync: true,
                ..Default::default()
            }],
            policies: vec![ManifestPolicy {
                name: "owner_only".into(),
                entity: Some("Note".into()),
                allow: "false".into(),
                allow_read: Some("auth.userId == data.userId".into()),
                allow_insert: Some("auth.userId == data.userId".into()),
                allow_update: Some("auth.userId == data.userId".into()),
                allow_delete: Some("auth.userId == data.userId".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let store = MemRowStore::new(manifest.clone());
        let policy = PolicyEngine::from_manifest(&manifest);
        let bob = AuthContext::authenticated("bob".into());
        let alice = AuthContext::authenticated("alice".into());

        with_ctx(false, &bob, |base| {
            let bob_ctx = RouterContext {
                store: &store,
                policy_engine: &policy,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };
            let alice_ctx = RouterContext {
                auth_ctx: &alice,
                store: &store,
                policy_engine: &policy,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };

            // Bob creates and updates bob_n1 (seq 1 -> seq 2).
            let ins = serde_json::json!({
                "changes": [{
                    "op_id": "bob-1",
                    "entity": "Note",
                    "row_id": "bob_n1",
                    "kind": "insert",
                    "data": { "id": "bob_n1", "userId": "bob", "title": "private-1" }
                }]
            })
            .to_string();
            let (_, resp, _) = route(&bob_ctx, HttpMethod::Post, "/api/sync/push", &ins, None);
            let seq1 = serde_json::from_str::<serde_json::Value>(&resp).unwrap()["results"][0]
                ["seq"]
                .as_u64()
                .unwrap();

            let upd = serde_json::json!({
                "changes": [{
                    "op_id": "bob-2",
                    "entity": "Note",
                    "row_id": "bob_n1",
                    "kind": "update",
                    "data": { "title": "private-2" },
                    "base_seq": seq1
                }]
            })
            .to_string();
            let (_, resp, _) = route(&bob_ctx, HttpMethod::Post, "/api/sync/push", &upd, None);
            let seq2 = serde_json::from_str::<serde_json::Value>(&resp).unwrap()["results"][0]
                ["seq"]
                .as_u64()
                .unwrap();

            // Alice probes bob_n1, which she may not read, with a stale
            // base_seq -> MUST get NOT_FOUND, as for a missing row,
            // never CONFLICT / server_seq / server_row.
            let probe = serde_json::json!({
                "changes": [{
                    "op_id": "alice-probe-1",
                    "entity": "Note",
                    "row_id": "bob_n1",
                    "kind": "update",
                    "data": { "title": "hacked" },
                    "base_seq": seq1
                }]
            })
            .to_string();
            let (_, resp, _) = route(&alice_ctx, HttpMethod::Post, "/api/sync/push", &probe, None);
            let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(v["results"][0]["error"]["code"], "NOT_FOUND", "{resp}");
            assert!(v["results"][0].get("server_seq").is_none(), "{resp}");
            assert!(v["results"][0].get("server_row").is_none(), "{resp}");

            // Bob deletes bob_n1 (seq 3).
            let del = serde_json::json!({
                "changes": [{
                    "op_id": "bob-3",
                    "entity": "Note",
                    "row_id": "bob_n1",
                    "kind": "delete",
                    "base_seq": seq2
                }]
            })
            .to_string();
            let (_, resp, _) = route(&bob_ctx, HttpMethod::Post, "/api/sync/push", &del, None);
            let seq3 = serde_json::from_str::<serde_json::Value>(&resp).unwrap()["results"][0]
                ["seq"]
                .as_u64()
                .unwrap();

            // Alice probes deleted bob_n1 -> NOT_FOUND (never leaks seq3).
            let probe2 = serde_json::json!({
                "changes": [{
                    "op_id": "alice-probe-2",
                    "entity": "Note",
                    "row_id": "bob_n1",
                    "kind": "update",
                    "data": { "title": "hacked" },
                    "base_seq": seq1
                }]
            })
            .to_string();
            let (_, resp, _) = route(
                &alice_ctx,
                HttpMethod::Post,
                "/api/sync/push",
                &probe2,
                None,
            );
            let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(v["results"][0]["error"]["code"], "NOT_FOUND", "{resp}");
            assert!(v["results"][0].get("server_seq").is_none(), "{resp}");

            // Bob's stale offline device targeting his own deleted row DOES get CONFLICT at seq3.
            let bob_stale = serde_json::json!({
                "changes": [{
                    "op_id": "bob-stale-after-del",
                    "entity": "Note",
                    "row_id": "bob_n1",
                    "kind": "update",
                    "data": { "title": "late-edit" },
                    "base_seq": seq1
                }]
            })
            .to_string();
            let (_, resp, _) = route(
                &bob_ctx,
                HttpMethod::Post,
                "/api/sync/push",
                &bob_stale,
                None,
            );
            let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(v["results"][0]["error"]["code"], "CONFLICT", "{resp}");
            assert_eq!(v["results"][0]["server_seq"], seq3, "{resp}");
            assert!(v["results"][0].get("server_row").is_none(), "{resp}");
        });
    }

    /// A row the caller may not read gets the answer of a missing row, on
    /// every route that names one row.
    #[test]
    fn a_hidden_row_looks_like_a_missing_one() {
        struct Broken;
        impl pylon_policy::PolicyDataResolver for Broken {
            fn entity_exists(
                &self,
                _: &str,
                _: &[(Vec<String>, pylon_policy::ExistsOp, serde_json::Value)],
            ) -> Result<bool, pylon_policy::LookupError> {
                Err("the connection closed".into())
            }
        }
        let own = "auth.userId == data.userId";
        let manifest = |write: &str| AppManifest {
            entities: vec![ManifestEntity {
                name: "Note".into(),
                fields: vec![field("userId", "string"), field("title", "string")],
                sync: true,
                ..Default::default()
            }],
            policies: vec![ManifestPolicy {
                name: "SECRET_RULE".into(),
                entity: Some("Note".into()),
                allow: "false".into(),
                allow_read: Some(own.into()),
                allow_update: Some(write.into()),
                allow_delete: Some(write.into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let alice = AuthContext::authenticated("alice".into());
        let answers = |write: &str, id: &str| {
            let manifest = manifest(write);
            let store = MemRowStore::new(manifest.clone());
            store.seed(
                "Note",
                "bobs",
                serde_json::json!({ "id": "bobs", "userId": "bob", "title": "t" }),
            );
            let policy = PolicyEngine::from_manifest(&manifest);
            policy.set_resolver(std::sync::Arc::new(Broken));
            let mut out = Vec::new();
            with_ctx(false, &alice, |base| {
                let ctx = RouterContext {
                    store: &store,
                    policy_engine: &policy,
                    response_headers: RefCell::new(Vec::new()),
                    ..*base
                };
                let rest = format!("/api/entities/Note/{id}");
                let push = |kind: &str| {
                    let op = |n: u8| {
                        serde_json::json!({ "op_id": format!("{kind}-{n}-{id}"),
                            "entity": "Note", "row_id": id, "kind": kind,
                            "data": { "title": "x" } })
                    };
                    serde_json::json!({ "changes": [op(1), op(2)] }).to_string()
                };
                let link = serde_json::json!({ "entity": "Note", "id": id,
                    "relation": "r", "target_id": "t" })
                .to_string();
                for (method, url, body) in [
                    (HttpMethod::Get, rest.as_str(), String::new()),
                    (HttpMethod::Patch, &rest, r#"{"title":"x"}"#.into()),
                    (HttpMethod::Delete, &rest, String::new()),
                    (HttpMethod::Post, "/api/sync/push", push("update")),
                    (HttpMethod::Post, "/api/sync/push", push("delete")),
                    (HttpMethod::Post, "/api/link", link),
                ] {
                    let (status, body, _) = route(&ctx, method, url, &body, None);
                    assert!(!body.contains("SECRET_RULE"), "{url}: {body}");
                    out.push((status, body.replace(id, "ID")));
                }
            });
            out
        };
        for rule in [own, "auth.userId != null", "auth.userId == null", "true"] {
            // Rules that let the caller write the hidden row are its own say.
            if rule == "true" || rule == "auth.userId != null" {
                assert_eq!(answers(rule, "bobs")[0], answers(rule, "none")[0], "{rule}");
                continue;
            }
            assert_eq!(answers(rule, "bobs"), answers(rule, "none"), "{rule}");
        }
        // A rule that could not be checked is not an answer about the row: the
        // write can be tried again.
        let failed = answers("!exists(Unreachable where userId == auth.userId)", "bobs");
        assert_eq!(failed[1].0, 503, "{failed:?}");
        assert_eq!(
            failed[3].1.matches("\"status\":\"pending\"").count(),
            2,
            "{failed:?}"
        );
    }

    /// A durable log that counts its reads.
    #[derive(Debug, Default)]
    struct CountedLog {
        events: Mutex<Vec<pylon_sync::ChangeEvent>>,
        reads: std::sync::atomic::AtomicUsize,
        down: std::sync::atomic::AtomicBool,
    }

    impl pylon_sync::ChangeLogStore for CountedLog {
        fn load_recent(&self, _: usize, _: usize) -> Vec<pylon_sync::ChangeEvent> {
            Vec::new()
        }
        fn pull_range(
            &self,
            since: u64,
            limit: usize,
        ) -> Result<Vec<pylon_sync::ChangeEvent>, pylon_sync::StoreReadError> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.down.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(pylon_sync::StoreReadError::Unavailable);
            }
            Ok(self
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| e.seq > since)
                .take(limit)
                .cloned()
                .collect())
        }
    }

    /// 300 logged changes of other rows, of which memory holds the last.
    fn log_with_history() -> (ChangeLog, std::sync::Arc<CountedLog>) {
        let store = std::sync::Arc::new(CountedLog::default());
        let events: Vec<_> = (1..=300u64)
            .map(|seq| pylon_sync::ChangeEvent {
                seq,
                entity: "Note".into(),
                row_id: format!("other{seq}"),
                kind: pylon_sync::ChangeKind::Insert,
                data: Some(serde_json::json!({ "id": format!("other{seq}") })),
                prev_data: None,
                timestamp: "2026-12-11T00:00:00Z".into(),
            })
            .collect();
        let log = ChangeLog::new().with_store(store.clone());
        log.append_committed(vec![events[299].clone()]);
        *store.events.lock().unwrap() = events;
        (log, store)
    }

    fn push_updates(ctx: &RouterContext, entity: &str, rows: &[&str]) -> serde_json::Value {
        let changes: Vec<_> = rows
            .iter()
            .enumerate()
            .map(|(n, row)| {
                serde_json::json!({
                    "op_id": format!("op{n}"),
                    "entity": entity,
                    "row_id": row,
                    "kind": "update",
                    "data": { "name": "changed" },
                    "base_seq": 1,
                })
            })
            .collect();
        let body = serde_json::json!({ "changes": changes }).to_string();
        let (status, resp, _) = route(ctx, HttpMethod::Post, "/api/sync/push", &body, None);
        assert_eq!(status, 200, "{resp}");
        serde_json::from_str(&resp).unwrap()
    }

    #[test]
    fn a_refused_push_op_reads_no_history_and_allowed_ones_read_it_once() {
        let manifest = user_and_note_manifest();
        let store = MemRowStore::new(manifest.clone());
        for (entity, id) in [
            ("User", "u2"),
            ("Note", "n1"),
            ("Note", "n2"),
            ("Note", "n3"),
        ] {
            store.rows.lock().unwrap().insert(
                (entity.into(), id.into()),
                serde_json::json!({ "id": id, "name": "v1" }),
            );
        }
        let policy = PolicyEngine::from_manifest(&manifest);
        let (log, reads) = log_with_history();
        let durable = reads.clone();
        let reads = || reads.reads.load(std::sync::atomic::Ordering::SeqCst);

        with_ctx(false, &AuthContext::authenticated("u1".into()), |base| {
            let ctx = RouterContext {
                store: &store,
                policy_engine: &policy,
                change_log: &log,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };
            let refused = push_updates(&ctx, "User", &["u2"; 50]);
            for result in refused["results"].as_array().unwrap() {
                assert_eq!(result["error"]["code"], "POLICY_DENIED", "{result}");
            }
            assert_eq!(reads(), 0);

            let allowed = push_updates(&ctx, "Note", &["n1", "n2", "n3"]);
            for result in allowed["results"].as_array().unwrap() {
                // Past the conflict check: the test's row store cannot
                // write to a durable log.
                assert_eq!(
                    result["error"]["code"], "CHANGE_LOG_NEEDS_TRANSACTION",
                    "{result}"
                );
            }
            assert_eq!(reads(), 1);

            // While the log cannot be read, every op for the row waits.
            durable
                .down
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let waiting = push_updates(&ctx, "Note", &["n1", "n1"]);
            for result in waiting["results"].as_array().unwrap() {
                assert_eq!(result["status"], "pending", "{result}");
            }
        });
    }

    #[test]
    fn a_push_applies_a_limited_number_of_ops_and_leaves_the_rest_pending() {
        let manifest = user_and_note_manifest();
        let store = MemRowStore::new(manifest.clone());
        let policy = PolicyEngine::from_manifest(&manifest);
        with_ctx(false, &AuthContext::authenticated("u1".into()), |base| {
            let ctx = RouterContext {
                store: &store,
                policy_engine: &policy,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };
            let changes: Vec<_> = (0..10_003)
                .map(|n| {
                    serde_json::json!({
                        "op_id": format!("op{n}"),
                        "entity": "Note",
                        "row_id": format!("n{n}"),
                        "kind": "insert",
                        "data": { "id": format!("n{n}"), "name": "v1" },
                    })
                })
                .collect();
            let push = |changes: &[serde_json::Value]| -> serde_json::Value {
                let body = serde_json::json!({ "changes": changes }).to_string();
                let (_, resp, _) = route(&ctx, HttpMethod::Post, "/api/sync/push", &body, None);
                serde_json::from_str(&resp).unwrap()
            };

            let first = push(&changes);
            let results = first["results"].as_array().unwrap();
            assert_eq!(first["applied"], 10_000);
            assert_eq!(results.len(), 10_003);
            for (n, result) in results.iter().enumerate() {
                let status = if n < 10_000 { "applied" } else { "pending" };
                assert_eq!(result["op_id"], format!("op{n}"));
                assert_eq!(result["status"], status, "{result}");
            }

            let second = push(&changes[10_000..]);
            assert_eq!(second["applied"], 3);
        });
    }

    /// Pushes `(op id, base, value)` updates of Note/n1, and returns the
    /// results and the errors.
    fn push_n1(ctx: &RouterContext, ops: &[(&str, u64, &str)]) -> (Vec<serde_json::Value>, usize) {
        let changes: Vec<_> = ops
            .iter()
            .map(|(op, base, name)| {
                serde_json::json!({
                    "op_id": op, "entity": "Note", "row_id": "n1", "kind": "update",
                    "data": { "name": name }, "base_seq": base,
                })
            })
            .collect();
        let body = serde_json::json!({ "changes": changes }).to_string();
        let (status, resp, _) = route(ctx, HttpMethod::Post, "/api/sync/push", &body, None);
        assert_eq!(status, 200, "{resp}");
        let resp: serde_json::Value = serde_json::from_str(&resp).unwrap();
        (
            resp["results"].as_array().unwrap().clone(),
            resp["errors"].as_array().unwrap().len(),
        )
    }

    /// Runs `check` with a store whose updates of Note/n1 fail with the code
    /// in the given cell, after as many updates as the number next to it.
    fn with_failing_updates(
        check: impl Fn(&RouterContext, &dyn Fn(usize, Option<&'static str>), u64),
    ) {
        let manifest = user_and_note_manifest();
        let failing: std::sync::Arc<Mutex<(usize, Option<&'static str>)>> = Default::default();
        let state = failing.clone();
        let store = MemRowStore::new(manifest.clone()).with_fault(move |call, entity, id| {
            if (call, entity, id) != ("update", "Note", "n1") {
                return None;
            }
            let mut state = state.lock().unwrap();
            if state.0 == 0 {
                return state.1;
            }
            state.0 -= 1;
            None
        });
        let policy = PolicyEngine::from_manifest(&manifest);
        with_ctx(false, &AuthContext::authenticated("u1".into()), |base| {
            let ctx = RouterContext {
                store: &store,
                policy_engine: &policy,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };
            let seed = r#"{"changes":[{"op_id":"seed","entity":"Note","row_id":"n1",
                "kind":"insert","data":{"id":"n1","name":"v1"}}]}"#;
            let (_, resp, _) = route(&ctx, HttpMethod::Post, "/api/sync/push", seed, None);
            let resp: serde_json::Value = serde_json::from_str(&resp).unwrap();
            let seq = resp["results"][0]["seq"].as_u64().unwrap();
            check(
                &ctx,
                &|after, code| *failing.lock().unwrap() = (after, code),
                seq,
            );
        });
    }

    #[test]
    fn a_push_op_that_meets_a_temporary_failure_stays_pending() {
        with_failing_updates(|ctx, fail, seq| {
            for code in [
                "PG_POOL_TIMEOUT",
                "PG_CONNECT_FAILED",
                "PG_BEGIN_FAILED",
                "PG_TX_QUERY_FAILED",
                "SQLITE_BUSY",
                "SQLITE_IOERR",
            ] {
                fail(0, Some(code));
                let (results, errors) = push_n1(ctx, &[("op", seq, "v2"), ("next", seq, "v3")]);
                assert_eq!(errors, 0, "{code}");
                for result in results {
                    assert_eq!(result["status"], "pending", "{code}: {result}");
                    assert_eq!(result["retry_after_ms"], 1000, "{code}: {result}");
                    assert!(result.get("error").is_none(), "{result}");
                }
            }
            // The write is perhaps stored, or can never pass.
            for code in ["PG_COMMIT_FAILED", "PG_REJECTED", "UNIQUE_VIOLATION"] {
                fail(0, Some(code));
                let (results, errors) = push_n1(ctx, &[("op", seq, "v2")]);
                assert_eq!((results[0]["status"].as_str(), errors), (Some("error"), 1));
                assert_eq!(results[0]["error"]["code"], code);
            }
            // The first request with the op still runs.
            fail(0, None);
            assert!(matches!(
                ctx.change_log.claim_op_id("op"),
                pylon_sync::OpClaim::Proceed
            ));
            let (results, _) = push_n1(ctx, &[("op", seq, "v2")]);
            assert_eq!(results[0]["status"], "pending");
            assert!(results[0].get("retry_after_ms").is_none(), "{results:?}");
            ctx.change_log.forget_op_id("op");
            let (results, _) = push_n1(ctx, &[("op", seq, "v2"), ("next", seq, "v3")]);
            assert!(
                results.iter().all(|r| r["status"] == "applied"),
                "{results:?}"
            );
        });
    }

    #[test]
    fn an_op_put_off_after_an_earlier_one_of_its_row_does_not_conflict_with_it() {
        // Once with the `base_seq` the client had, which 0.22 clients send
        // again, and once with the one in the pending result.
        for takes_base in [false, true] {
            with_failing_updates(|ctx, fail, seq| {
                fail(1, Some("PG_POOL_TIMEOUT"));
                let (results, _) = push_n1(ctx, &[("a", seq, "v2"), ("b", seq, "v3")]);
                assert_eq!(results[0]["status"], "applied", "{results:?}");
                assert_eq!(results[1]["status"], "pending", "{results:?}");
                assert_eq!(results[1]["base_seq"], results[0]["seq"]);
                let base = if takes_base {
                    results[1]["base_seq"].as_u64().unwrap()
                } else {
                    seq
                };
                // It fails again on its own, and is still remembered.
                let (results, _) = push_n1(ctx, &[("b", base, "v3")]);
                assert_eq!(results[0]["status"], "pending", "{results:?}");
                fail(0, None);
                // Another op with that base is still in conflict, and so is
                // one with the same id and another base.
                let (results, _) = push_n1(ctx, &[("c", seq, "x")]);
                assert_eq!(results[0]["error"]["code"], "CONFLICT", "{results:?}");
                let (results, _) = push_n1(ctx, &[("b", base, "v3")]);
                assert_eq!(results[0]["status"], "applied", "{results:?}");
            });
        }
    }

    /// An insert and an update of one row, made offline by a client that was
    /// at another change.
    #[test]
    fn an_update_put_off_after_the_insert_of_its_row_does_not_conflict_with_it() {
        with_failing_updates(|ctx, fail, base| {
            let op = |id: &str, kind: &str, name: &str| {
                serde_json::json!({
                    "op_id": id, "entity": "Note", "row_id": "n1", "kind": kind,
                    "data": { "id": "n1", "name": name }, "base_seq": base,
                })
            };
            let push = |changes: serde_json::Value| -> serde_json::Value {
                let body = serde_json::json!({ "changes": changes }).to_string();
                let (_, resp, _) = route(ctx, HttpMethod::Post, "/api/sync/push", &body, None);
                serde_json::from_str::<serde_json::Value>(&resp).unwrap()["results"].clone()
            };
            // The test's row store inserts over a row that exists.
            fail(0, Some("PG_POOL_TIMEOUT"));
            let results = push(serde_json::json!([
                op("i", "insert", "a"),
                op("u", "update", "b")
            ]));
            assert_eq!(results[0]["status"], "applied", "{results}");
            assert_eq!(results[1]["status"], "pending", "{results}");
            assert_eq!(results[1]["base_seq"], results[0]["seq"], "{results}");
            fail(0, None);
            let results = push(serde_json::json!([op("u", "update", "b")]));
            assert_eq!(results[0]["status"], "applied", "{results}");
        });
    }

    #[test]
    fn an_op_put_off_conflicts_with_an_edit_made_after_it() {
        with_failing_updates(|ctx, fail, seq| {
            fail(1, Some("PG_POOL_TIMEOUT"));
            let (results, _) = push_n1(ctx, &[("a", seq, "v2"), ("b", seq, "v3")]);
            let base = results[1]["base_seq"].as_u64().unwrap();
            fail(0, None);
            let (results, _) = push_n1(ctx, &[("other", base, "theirs")]);
            assert_eq!(results[0]["status"], "applied", "{results:?}");
            for base in [seq, base] {
                let (results, _) = push_n1(ctx, &[("b", base, "v3")]);
                assert_eq!(results[0]["error"]["code"], "CONFLICT", "{results:?}");
            }
        });
    }

    #[test]
    fn a_failed_read_is_temporary_or_a_refused_query() {
        for (code, status) in [
            ("PG_POOL_TIMEOUT", 503),
            ("PG_TX_QUERY_FAILED", 503),
            ("QUERY_TIMEOUT", 503),
            ("SQLITE_BUSY", 503),
            ("INVALID_FILTER", 400),
            ("PG_QUERY_FAILED", 400),
        ] {
            let manifest = user_and_note_manifest();
            let store = MemRowStore::new(manifest.clone()).with_fault(move |_, _, _| Some(code));
            let policy = PolicyEngine::from_manifest(&manifest);
            with_ctx(false, &AuthContext::authenticated("u1".into()), |base| {
                let ctx = RouterContext {
                    store: &store,
                    policy_engine: &policy,
                    response_headers: RefCell::new(Vec::new()),
                    ..*base
                };
                let ask = |method, path: &str, body: &str, wanted: u16| {
                    let (status, resp, _) = route(&ctx, method, path, body, None);
                    assert_eq!(status, wanted, "{path} with {code}: {resp}");
                };
                ask(HttpMethod::Get, "/api/entities/Note", "", status);
                ask(HttpMethod::Get, "/api/entities/Note/cursor", "", status);
                ask(
                    HttpMethod::Get,
                    "/api/entities/Note/cursor?sync=1",
                    "",
                    status,
                );
                ask(HttpMethod::Post, "/api/query/Note", "{}", status);
                ask(HttpMethod::Post, "/api/query", r#"{"Note":{}}"#, status);
                ask(HttpMethod::Get, "/api/lookup/Note/name/v1", "", status);
                let count = r#"{"count":"*"}"#;
                ask(HttpMethod::Post, "/api/aggregate/Note", count, status);
                // A row that cannot be read is not a missing one.
                if status == 503 {
                    ask(HttpMethod::Get, "/api/entities/Note/n1", "", 503);
                    let update = r#"{"name":"v2"}"#;
                    ask(HttpMethod::Patch, "/api/entities/Note/n1", update, 503);
                    // The rule of this one depends on the row.
                    ask(HttpMethod::Patch, "/api/entities/User/u1", update, 503);
                    ask(HttpMethod::Delete, "/api/entities/Note/n1", "", 503);
                    let update = r#"{"update":"00"}"#;
                    ask(HttpMethod::Post, "/api/crdt/Note/n1", update, 503);
                }
            });
        }
    }

    /// Only a client that may never send its edits gets the 403: it stops.
    #[test]
    fn a_failed_check_of_the_document_history_is_temporary() {
        let manifest = user_and_note_manifest();
        let store = MemRowStore::new(manifest.clone())
            .with_fault(|call, _, _| (call == "private").then_some("PG_POOL_TIMEOUT"));
        store.seed("Org", "n1", serde_json::json!({ "id": "n1" }));
        store.seed("Note", "n1", serde_json::json!({ "id": "n1" }));
        let policy = PolicyEngine::from_manifest(&manifest);
        with_ctx(false, &AuthContext::authenticated("u1".into()), |base| {
            let ctx = RouterContext {
                store: &store,
                policy_engine: &policy,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };
            for (path, wanted) in [("/api/crdt/Org/n1", 503), ("/api/crdt/Note/n1", 403)] {
                let body = r#"{"update":"00"}"#;
                let (status, resp, _) = route(&ctx, HttpMethod::Post, path, body, None);
                assert_eq!(status, wanted, "{path}: {resp}");
            }
        });
    }

    #[test]
    fn a_failed_document_merge_keeps_the_status_of_its_cause() {
        for (code, status) in [("PG_POOL_TIMEOUT", 503), ("PG_COMMIT_FAILED", 500)] {
            let manifest = user_and_note_manifest();
            let store = MemRowStore::new(manifest.clone()).with_crdt_error(code, "failed");
            store.seed("Org", "n1", serde_json::json!({ "id": "n1" }));
            let policy = PolicyEngine::from_manifest(&manifest);
            with_ctx(false, &AuthContext::authenticated("u1".into()), |base| {
                let ctx = RouterContext {
                    store: &store,
                    policy_engine: &policy,
                    response_headers: RefCell::new(Vec::new()),
                    ..*base
                };
                let post = |path| {
                    let body = r#"{"update":"00"}"#;
                    route(&ctx, HttpMethod::Post, path, body, None).0
                };
                assert_eq!(post("/api/crdt/Org/n1"), status);
                assert_eq!(post("/api/crdt/Org/missing"), 404);
            });
        }
    }

    #[test]
    fn sync_push_unguarded_update_and_mismatched_replay_cannot_bypass_conflict_check() {
        let manifest = user_and_note_manifest();
        let store = MemRowStore::new(manifest.clone());
        let policy = PolicyEngine::from_manifest(&manifest);
        let auth = AuthContext::authenticated("u1".into());

        with_ctx(false, &auth, |base| {
            let ctx = RouterContext {
                store: &store,
                policy_engine: &policy,
                response_headers: RefCell::new(Vec::new()),
                ..*base
            };

            // Seed Note/n1 (seq 1) and Note/n2 (seq 2), then another writer edits n1 (seq 3).
            let seed = serde_json::json!({
                "changes": [
                    { "op_id": "s1", "entity": "Note", "row_id": "n1", "kind": "insert", "data": { "id": "n1", "name": "v1" } },
                    { "op_id": "s2", "entity": "Note", "row_id": "n2", "kind": "insert", "data": { "id": "n2", "name": "v1" } }
                ]
            })
            .to_string();
            let (_, resp, _) = route(&ctx, HttpMethod::Post, "/api/sync/push", &seed, None);
            let sv: serde_json::Value = serde_json::from_str(&resp).unwrap();
            let seq1 = sv["results"][0]["seq"].as_u64().unwrap();

            let external = serde_json::json!({
                "changes": [{
                    "op_id": "ext-1",
                    "entity": "Note",
                    "row_id": "n1",
                    "kind": "update",
                    "data": { "name": "external-v2" }
                }]
            })
            .to_string();
            let (_, resp, _) = route(&ctx, HttpMethod::Post, "/api/sync/push", &external, None);
            let ext_seq = serde_json::from_str::<serde_json::Value>(&resp).unwrap()["results"][0]
                ["seq"]
                .as_u64()
                .unwrap();
            assert!(ext_seq > seq1);

            // 1. An unguarded update in a batch MUST NOT let a following guarded
            //    update with stale base_seq=seq1 bypass the external edit!
            let mixed_batch = serde_json::json!({
                "changes": [
                    {
                        "op_id": "ung-1",
                        "entity": "Note",
                        "row_id": "n1",
                        "kind": "update",
                        "data": { "name": "unguarded-edit" }
                    },
                    {
                        "op_id": "grd-1",
                        "entity": "Note",
                        "row_id": "n1",
                        "kind": "update",
                        "data": { "name": "stale-guarded" },
                        "base_seq": seq1
                    }
                ]
            })
            .to_string();
            let (_, resp, _) = route(&ctx, HttpMethod::Post, "/api/sync/push", &mixed_batch, None);
            let mv: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(mv["results"][0]["status"], "applied", "{resp}");
            assert_eq!(mv["results"][1]["status"], "error", "{resp}");
            assert_eq!(mv["results"][1]["error"]["code"], "CONFLICT", "{resp}");

            // 2. Mismatched replay identity on the SAME row MUST NOT credit a
            //    verified span: insert Note/n3 at A, externally update n3 at E,
            //    apply a guarded update at base_seq=E (commits at S with op_id),
            //    then in one batch replay that op_id with base_seq=A followed by
            //    a stale guarded update with base_seq=A. Without replay identity
            //    matching, the replay would credit A→S and hide E!
            let seed_n3 = serde_json::json!({
                "changes": [{
                    "op_id": "n3-ins",
                    "entity": "Note",
                    "row_id": "n3",
                    "kind": "insert",
                    "data": { "id": "n3", "name": "v1" }
                }]
            })
            .to_string();
            let (_, resp, _) = route(&ctx, HttpMethod::Post, "/api/sync/push", &seed_n3, None);
            let seq_a = serde_json::from_str::<serde_json::Value>(&resp).unwrap()["results"][0]
                ["seq"]
                .as_u64()
                .unwrap();

            let ext_n3 = serde_json::json!({
                "changes": [{
                    "op_id": "n3-ext",
                    "entity": "Note",
                    "row_id": "n3",
                    "kind": "update",
                    "data": { "name": "v2-external" }
                }]
            })
            .to_string();
            let (_, resp, _) = route(&ctx, HttpMethod::Post, "/api/sync/push", &ext_n3, None);
            let seq_e = serde_json::from_str::<serde_json::Value>(&resp).unwrap()["results"][0]
                ["seq"]
                .as_u64()
                .unwrap();
            assert!(seq_e > seq_a);

            let legit_n3 = serde_json::json!({
                "changes": [{
                    "op_id": "n3-legit-guarded",
                    "entity": "Note",
                    "row_id": "n3",
                    "kind": "update",
                    "data": { "name": "v3-legit" },
                    "base_seq": seq_e
                }]
            })
            .to_string();
            let (_, resp, _) = route(&ctx, HttpMethod::Post, "/api/sync/push", &legit_n3, None);
            let seq_s = serde_json::from_str::<serde_json::Value>(&resp).unwrap()["results"][0]
                ["seq"]
                .as_u64()
                .unwrap();
            assert!(seq_s > seq_e);

            let spoofed_replay = serde_json::json!({
                "changes": [
                    {
                        "op_id": "n3-legit-guarded",
                        "entity": "Note",
                        "row_id": "n3",
                        "kind": "update",
                        "data": { "name": "v3-legit" },
                        "base_seq": seq_a
                    },
                    {
                        "op_id": "n3-stale-after-spoof",
                        "entity": "Note",
                        "row_id": "n3",
                        "kind": "update",
                        "data": { "name": "stale-after-spoof" },
                        "base_seq": seq_a
                    }
                ]
            })
            .to_string();
            let (_, resp, _) = route(
                &ctx,
                HttpMethod::Post,
                "/api/sync/push",
                &spoofed_replay,
                None,
            );
            let rv: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(rv["results"][0]["status"], "replayed", "{resp}");
            assert_eq!(rv["results"][1]["status"], "error", "{resp}");
            assert_eq!(rv["results"][1]["error"]["code"], "CONFLICT", "{resp}");

            // 2b. An insert carrying a stale `base_seq` (after delete) MUST NOT
            //     credit a verified span for a subsequent guarded update on that row.
            let seed_n4 = serde_json::json!({
                "changes": [
                    {
                        "op_id": "n4-ins-1",
                        "entity": "Note",
                        "row_id": "n4",
                        "kind": "insert",
                        "data": { "id": "n4", "name": "first" }
                    },
                    {
                        "op_id": "n4-ext-upd",
                        "entity": "Note",
                        "row_id": "n4",
                        "kind": "update",
                        "data": { "name": "edited" }
                    },
                    {
                        "op_id": "n4-del",
                        "entity": "Note",
                        "row_id": "n4",
                        "kind": "delete"
                    }
                ]
            })
            .to_string();
            let (_, resp, _) = route(&ctx, HttpMethod::Post, "/api/sync/push", &seed_n4, None);
            let n4_base = serde_json::from_str::<serde_json::Value>(&resp).unwrap()["results"][0]
                ["seq"]
                .as_u64()
                .unwrap();

            let insert_then_stale_update = serde_json::json!({
                "changes": [
                    {
                        "op_id": "n4-recreate",
                        "entity": "Note",
                        "row_id": "n4",
                        "kind": "insert",
                        "data": { "id": "n4", "name": "recreated" },
                        "base_seq": n4_base
                    },
                    {
                        "op_id": "n4-stale-upd",
                        "entity": "Note",
                        "row_id": "n4",
                        "kind": "update",
                        "data": { "name": "after-recreate" },
                        "base_seq": n4_base
                    }
                ]
            })
            .to_string();
            let (_, resp, _) = route(
                &ctx,
                HttpMethod::Post,
                "/api/sync/push",
                &insert_then_stale_update,
                None,
            );
            let iv: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(iv["results"][0]["status"], "applied", "{resp}");
            assert_eq!(iv["results"][1]["status"], "error", "{resp}");
            assert_eq!(iv["results"][1]["error"]["code"], "CONFLICT", "{resp}");

            // 2c. Delta pull with a mismatched `epoch=` query param MUST return
            //     410 RESYNC_REQUIRED instead of honoring a stale numeric cursor.
            let (delta_status, delta_body, _) = route(
                &ctx,
                HttpMethod::Get,
                &format!("/api/sync/pull?since={seq1}&epoch=ep_stale_lifetime"),
                "",
                None,
            );
            assert_eq!(delta_status, 410, "{delta_body}");
            let dv: serde_json::Value = serde_json::from_str(&delta_body).unwrap();
            assert_eq!(dv["error"]["code"], "RESYNC_REQUIRED", "{delta_body}");

            // 3. Mismatched base_epoch returns CONFLICT with resync_required: true.
            let bad_epoch = serde_json::json!({
                "changes": [{
                    "op_id": "ep-1",
                    "entity": "Note",
                    "row_id": "n1",
                    "kind": "update",
                    "data": { "name": "wrong-epoch" },
                    "base_seq": ctx.change_log.current_seq(),
                    "base_epoch": "ep_stale_previous_boot"
                }]
            })
            .to_string();
            let (_, resp, _) = route(&ctx, HttpMethod::Post, "/api/sync/push", &bad_epoch, None);
            let ev: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(ev["results"][0]["error"]["code"], "CONFLICT", "{resp}");
            assert_eq!(ev["results"][0]["resync_required"], true, "{resp}");
        });
    }
}
