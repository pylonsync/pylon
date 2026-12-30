//! Bidirectional NDJSON protocol between Rust runtime and TypeScript process.
//!
//! Messages are newline-delimited JSON objects. Each function invocation gets
//! a unique `call_id` for multiplexing concurrent calls over a single connection.

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Rust → TypeScript messages
// ---------------------------------------------------------------------------

/// Invoke a function on the TypeScript side.
#[derive(Debug, Clone, Serialize)]
pub struct CallMessage {
    #[serde(rename = "type")]
    pub msg_type: &'static str, // always "call"
    pub call_id: String,
    pub fn_name: String,
    pub fn_type: FnType,
    pub args: serde_json::Value,
    pub auth: AuthInfo,
    /// HTTP request context — present only when the action is invoked via
    /// a custom HTTP route (`defineRoute` binding). Actions called from
    /// other actions via `ctx.runAction` or from jobs don't get this.
    /// Enables Stripe-webhook-style signature verification + access to
    /// raw headers/body the router would otherwise discard.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<RequestInfo>,
    /// Resumable-stream id assigned by the host when this call arrived
    /// over the SSE fn path. Surfaced to the handler as `ctx.stream.id`
    /// so app code (e.g. the agent loop) can persist it and let other
    /// devices attach via GET /api/fn-streams/<id>. Absent for
    /// non-streaming invocations.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_id: Option<String>,
    /// Set only when server code started this call with
    /// `ctx.agents.run`. The TS runtime then requires the target to be an
    /// `agent()` and hands `context` to its tool handlers. The host sets
    /// it; nothing a client sends can.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentInvocation>,
}

/// How an agent was started by `ctx.agents.run`. See
/// [`CallMessage::agent`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentInvocation {
    /// App JSON the caller passed as `context`. Every tool handler of the
    /// run receives it. `None` when the caller passed none.
    #[serde(default)]
    pub context: Option<serde_json::Value>,
}

/// HTTP request metadata forwarded to TypeScript actions invoked via
/// `defineRoute` bindings. All fields are strings so the TS side can use
/// them directly without re-parsing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestInfo {
    /// Uppercased method — `POST`, `GET`, etc.
    pub method: String,
    /// Full request path (with query string if any).
    pub path: String,
    /// The full URL the client requested: public scheme and host, then
    /// `path`. Webhook providers that sign the whole URL (Twilio) verify
    /// against this. See `pylon_router::public_url` for how the scheme
    /// and host are chosen.
    #[serde(default)]
    pub url: String,
    /// Lowercased header names → values. Multi-value headers are joined
    /// with `, ` per RFC 7230. This trades some fidelity for a map shape
    /// that's ergonomic to consume from TS.
    pub headers: std::collections::HashMap<String, String>,
    /// The exact bytes of the request body, UTF-8-decoded. Webhook
    /// signature verification (Stripe, GitHub) needs the bytes that were
    /// signed, so this is NOT the parsed JSON.
    pub raw_body: String,
    /// The client IP the runtime resolved for rate limits and the audit
    /// log: configured client-IP headers (CF-Connecting-IP only from a
    /// Cloudflare edge), then X-Forwarded-For with the trusted proxy hops,
    /// then the socket address. `None` when the platform exposes no peer
    /// address.
    #[serde(default)]
    pub client_ip: Option<String>,
}

impl CallMessage {
    pub fn new(
        call_id: String,
        fn_name: String,
        fn_type: FnType,
        args: serde_json::Value,
        auth: AuthInfo,
    ) -> Self {
        Self {
            msg_type: "call",
            call_id,
            fn_name,
            fn_type,
            args,
            auth,
            request: None,
            stream_id: None,
            agent: None,
        }
    }

    /// Mark the call as an agent run started by `ctx.agents.run`.
    pub fn with_agent(mut self, agent: AgentInvocation) -> Self {
        self.agent = Some(agent);
        self
    }

    /// Attach HTTP request metadata (used when the call originated from a
    /// `defineRoute` HTTP binding rather than a programmatic invocation).
    pub fn with_request(mut self, request: RequestInfo) -> Self {
        self.request = Some(request);
        self
    }

    /// Attach the resumable-stream id (SSE fn path only).
    pub fn with_stream_id(mut self, stream_id: String) -> Self {
        self.stream_id = Some(stream_id);
        self
    }
}

/// Render an SSR route on the TypeScript side. Sent from Rust to Bun
/// when an incoming HTTP GET matches a file-based SSR route in the
/// manifest. The Bun-side `@pylonsync/ssr` adapter resolves the
/// component from the `component` path, calls
/// `renderToReadableStream(<App />)`, and streams chunks back via
/// `RenderChunk` messages, terminating with `RenderDone` (or
/// `RenderError` on failure).
///
/// `route_path` is the canonical pattern (e.g. `/blog/:slug`),
/// `url` is the incoming concrete path (`/blog/hello-world`).
/// `params` is the pre-extracted dynamic-segment map. `auth` mirrors
/// the standard call envelope so `<Page>` can render auth-aware UI.
#[derive(Debug, Clone, Serialize)]
pub struct RenderRouteMessage {
    #[serde(rename = "type")]
    pub msg_type: &'static str, // always "render_route"
    pub call_id: String,
    pub component: String,
    /// Layout chain walked root → leaf. Each entry is a project-
    /// relative module path. The Bun adapter dynamically imports
    /// each layout's default export and wraps them around the page
    /// component (leaf → root assembly so the outermost layout's
    /// children is the next layout, terminating with the page).
    /// Empty when no layouts apply.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layouts: Vec<String>,
    pub route_path: String,
    pub url: String,
    /// The request's host when the server trusts it (its own URL, a
    /// `PYLON_TRUSTED_HOSTS` entry, a ready platform/tenant domain, or
    /// loopback in dev), else "". Exactly the host dimension of the SSR cache
    /// key, so a page that renders from `props.host` never shares a cache
    /// entry across hosts, and a forged `Host` header reads "".
    #[serde(default)]
    pub host: String,
    pub params: serde_json::Value,
    pub search_params: serde_json::Value,
    pub headers: std::collections::HashMap<String, String>,
    pub cookies: std::collections::HashMap<String, String>,
    pub auth: AuthInfo,
    /// Whether the request carried a session cookie (by name), exposed to the
    /// page as the identity-FREE `props.session.exists` so it can render a binary
    /// auth-aware nav without reading real `auth` (which would taint caching).
    /// Presence, not validity — a present-but-invalid cookie reads `true` and the
    /// client resolves the real (anonymous) session. Default false (back-compat).
    #[serde(default)]
    pub session_present: bool,
    /// This host puts `X-Pylon-Nav: 1` on the navigation responses of pages.
    /// The page passes it on, so its client takes page data from marked
    /// responses only.
    #[serde(default)]
    pub nav_marked: bool,
    /// Initial HTTP status the Bun-side response controller starts at.
    /// `None` (default 200) for normal page renders; `Some(404)` when the
    /// host dispatches a `not-found.tsx` render for an unmatched URL so the
    /// boundary streams at 404 without the component calling `setStatus`.
    /// Skipped on serialize when `None` so existing renders are unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_status: Option<u16>,
    /// Design render (dev only). The runtime skips the hydration tail, the
    /// dev HUD and the live-reload snippet, inlines the stylesheet with no
    /// size cap, and adds a `<base href>` so the HTML can be shown in a
    /// `srcdoc` iframe. Skipped on serialize when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub design: bool,
}

impl RenderRouteMessage {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        call_id: String,
        component: String,
        layouts: Vec<String>,
        route_path: String,
        url: String,
        host: String,
        params: serde_json::Value,
        search_params: serde_json::Value,
        headers: std::collections::HashMap<String, String>,
        cookies: std::collections::HashMap<String, String>,
        auth: AuthInfo,
        session_present: bool,
        initial_status: Option<u16>,
        design: bool,
    ) -> Self {
        Self {
            msg_type: "render_route",
            call_id,
            component,
            layouts,
            route_path,
            url,
            host,
            params,
            search_params,
            headers,
            cookies,
            auth,
            session_present,
            nav_marked: true,
            initial_status,
            design,
        }
    }
}

/// Outbound message for a `route.ts` form/method handler (#276). Like
/// `RenderRouteMessage` but carries the HTTP `method` + the parsed `form`
/// fields instead of layouts. The Bun `ssr-form-runtime` picks the matching
/// handler export (POST/PUT/PATCH/DELETE), runs it with the form + request
/// context, and replies through the SAME `response_start` / `render_chunk` /
/// `render_done` (+ `db`) protocol a render uses — except the `db` ops here
/// may WRITE (a form handler is mutation-shaped), so the host answers them
/// against a broadcast-capable store.
#[derive(Debug, Clone, Serialize)]
pub struct HandleFormMessage {
    #[serde(rename = "type")]
    pub msg_type: &'static str, // always "handle_form"
    pub call_id: String,
    pub component: String,
    pub route_path: String,
    pub method: String,
    pub url: String,
    pub params: serde_json::Value,
    pub search_params: serde_json::Value,
    /// Parsed form fields: name → value (string) or values (array of strings
    /// for repeated fields). `application/x-www-form-urlencoded` + multipart
    /// TEXT fields.
    pub form: serde_json::Value,
    /// The raw request body, decoded as UTF-8 (lossy).
    ///
    /// `form` only carries PARSED fields, which exists for
    /// `application/x-www-form-urlencoded` and nothing else. A route handler
    /// answering a machine — a JSON API, a webhook that must verify a
    /// signature over the exact bytes, a JSON-RPC endpoint like MCP — needs
    /// the body as sent. Empty for a GET.
    pub body: String,
    pub headers: std::collections::HashMap<String, String>,
    pub cookies: std::collections::HashMap<String, String>,
    pub auth: AuthInfo,
}

impl HandleFormMessage {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        call_id: String,
        component: String,
        route_path: String,
        method: String,
        url: String,
        params: serde_json::Value,
        search_params: serde_json::Value,
        form: serde_json::Value,
        body: String,
        headers: std::collections::HashMap<String, String>,
        cookies: std::collections::HashMap<String, String>,
        auth: AuthInfo,
    ) -> Self {
        Self {
            msg_type: "handle_form",
            call_id,
            component,
            route_path,
            method,
            url,
            params,
            search_params,
            form,
            body,
            headers,
            cookies,
            auth,
        }
    }
}

/// Result of a DB operation, sent back to TypeScript.
///
/// `op_id` is echoed from the request. The TS runtime settles only the
/// operation with that id, so concurrent operations of one call stay apart
/// and a reply that arrives after its operation timed out is dropped. A TS
/// runtime that sends no `op_id` gets a reply without one.
#[derive(Debug, Clone, Serialize)]
pub struct DbResultMessage {
    #[serde(rename = "type")]
    pub msg_type: &'static str, // always "result"
    pub call_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub op_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorInfo>,
}

impl DbResultMessage {
    pub fn ok_with_op(call_id: String, op_id: Option<String>, data: serde_json::Value) -> Self {
        Self {
            msg_type: "result",
            call_id,
            op_id,
            data: Some(data),
            error: None,
        }
    }

    pub fn err_with_op(call_id: String, op_id: Option<String>, code: &str, message: &str) -> Self {
        Self {
            msg_type: "result",
            call_id,
            op_id,
            data: None,
            error: Some(ErrorInfo {
                code: code.to_string(),
                message: message.to_string(),
            }),
        }
    }
}

/// One event from an in-flight `ctx.llm.stream(...)` call. Fire-and-
/// forget: the TS side routes it to the caller's `onEvent` callback by
/// `op_id` and does NOT resolve the pending promise — the terminal
/// `result` message does that.
///
/// `event` is the serialized `pylon_runtime::llm::StreamEvent`
/// (`text_delta` / `tool_use_start` / `tool_input_delta` / `done`).
#[derive(Debug, Clone, Serialize)]
pub struct LlmEventMessage {
    #[serde(rename = "type")]
    pub msg_type: &'static str, // always "llm_event"
    pub call_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub op_id: Option<String>,
    pub event: serde_json::Value,
}

impl LlmEventMessage {
    pub fn new(call_id: String, op_id: Option<String>, event: serde_json::Value) -> Self {
        Self {
            msg_type: "llm_event",
            call_id,
            op_id,
            event,
        }
    }
}

/// Rust → Bun: cancel an in-flight call. Sent when a call exceeds its
/// idle timeout, INSTEAD of killing the whole multiplexed child (which
/// took down every co-tenant call and SSR render on that runner). The
/// TS runtime aborts the call's `ctx.signal`, makes its next ctx.* RPC
/// throw `CALL_CANCELLED`, and drops any of its pending RPC promises.
/// Best-effort: a child whose event loop is blocked can't process it —
/// that case is the supervisor's wedge-strike kill, not ours.
#[derive(Debug, Clone, Serialize)]
pub struct CancelCallMessage {
    #[serde(rename = "type")]
    pub msg_type: &'static str, // always "cancel"
    pub call_id: String,
    /// Why the call was cancelled, for the TS-side debug log.
    pub reason: String,
}

impl CancelCallMessage {
    pub fn new(call_id: String, reason: impl Into<String>) -> Self {
        Self {
            msg_type: "cancel",
            call_id,
            reason: reason.into(),
        }
    }
}

/// Rust → TS: asks whether the runtime's event loop still turns. The runtime
/// answers `{"type":"pong"}` from the loop itself, so a handler that waits on
/// the network answers and a loop that is blocked does not. A runtime that
/// has no answer for it ignores the frame.
#[derive(Debug, Clone, Serialize)]
pub struct PingMessage {
    #[serde(rename = "type")]
    pub msg_type: &'static str, // always "ping"
}

impl Default for PingMessage {
    fn default() -> Self {
        Self { msg_type: "ping" }
    }
}

// ---------------------------------------------------------------------------
// TypeScript → Rust messages
// ---------------------------------------------------------------------------

/// A message from the TypeScript handler back to Rust.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type")]
pub enum TsMessage {
    /// DB operation request.
    #[serde(rename = "db")]
    Db(DbOpMessage),

    /// Stream a chunk to the HTTP client (SSE).
    #[serde(rename = "stream")]
    Stream(StreamChunkMessage),

    /// Schedule a function for later execution.
    #[serde(rename = "schedule")]
    Schedule(ScheduleMessage),

    /// Elevate the call's auth context after the handler has done
    /// its own authentication check (HMAC signature verify, JWT
    /// validation, custom token check). Used by webhook receivers
    /// — they're necessarily public (external systems POST to
    /// them) but need to schedule internal:true workers after
    /// they've proven the request came from a trusted source.
    ///
    /// The framework doesn't verify the developer actually checked
    /// anything before elevating — that's on them. The `reason`
    /// field is mandatory so every elevation is auditable.
    #[serde(rename = "elevate_auth")]
    ElevateAuth(ElevateAuthMessage),

    /// Cancel a previously scheduled function.
    #[serde(rename = "cancel_schedule")]
    CancelSchedule(CancelScheduleMessage),

    /// Call another function (for actions calling queries/mutations).
    #[serde(rename = "run_fn")]
    RunFn(RunFnMessage),

    /// `ctx.agents.run(name, { input, as, context })` — run an `agent()`
    /// as a named user from server code (webhooks, jobs). The host checks
    /// that the caller may do this, then runs the agent as a nested call
    /// with that user's auth. Replied to with a `result` frame carrying
    /// the agent's result.
    #[serde(rename = "run_agent")]
    RunAgent(RunAgentMessage),

    /// `ctx.files.signedUrl(fileId, {ttlSecs})` — mint a short-lived
    /// HMAC-signed download path for `/api/files/<id>`. The host signs
    /// with its file-URL secret; the GET handler honors the signature
    /// as an alternative to the owner check, so app functions can
    /// authorize cross-user reads (review/moderation flows) behind
    /// their own membership gates.
    #[serde(rename = "sign_file_url")]
    SignFileUrl(SignFileUrlMessage),

    /// `ctx.files.store(data, opts)` / `ctx.files.delete(id)` from an
    /// action — write to or remove from the app's file storage. Refused
    /// in queries and mutations: a file write cannot roll back with the
    /// transaction.
    #[serde(rename = "files_op")]
    FilesOp(FilesOpMessage),

    /// `ctx.crdt.snapshot/since/apply` from an action: read or merge into a
    /// row's live CRDT document. Refused in queries and mutations: a merge is
    /// broadcast to everyone editing as it lands, so it cannot roll back with
    /// a transaction.
    #[serde(rename = "crdt_op")]
    CrdtOp(CrdtOpMessage),

    /// `ctx.shards.ticket(shardId, {subscriberId, claims, ttlSecs})` — mint
    /// a signed shard ticket. The host signs with its ticket secret; the
    /// shard transports verify it. See `pylon_realtime::ticket`.
    #[serde(rename = "sign_shard_ticket")]
    SignShardTicket(SignShardTicketMessage),

    /// `ctx.shards.create/stop/get/list` — manage the app's WebAssembly
    /// shards. `create` and `stop` are refused outside actions.
    #[serde(rename = "shard_op")]
    ShardOp(ShardOpMessage),

    /// Send a transactional email via the runtime's configured provider.
    /// Only valid from action handlers — mutations + queries reject by
    /// the time the dispatcher hands the message off.
    #[serde(rename = "send_email")]
    SendEmail(SendEmailMessage),

    /// Call the configured LLM provider. The request body is the
    /// Anthropic Messages shape (model, messages, system, tools,
    /// max_tokens). Available from all handler types — agents
    /// commonly run tool-use loops out of queries.
    #[serde(rename = "llm_complete")]
    LlmComplete(LlmCompleteMessage),

    /// Streaming variant of [`TsMessage::LlmComplete`]. The host pumps
    /// `llm_event` messages back as the provider emits them, then
    /// replies with the assembled final response — same shape
    /// `llm_complete` returns, so a tool-use loop can inspect
    /// `stop_reason` after streaming the text out.
    #[serde(rename = "llm_stream")]
    LlmStream(LlmStreamMessage),

    /// The handler aborted one `ctx.llm.stream` (its AbortSignal fired).
    /// The host cancels that provider request. No reply.
    #[serde(rename = "llm_cancel")]
    LlmCancel(LlmCancelMessage),

    /// `ctx.services.instance / destroy` and an instance's `fetch`: the
    /// machines of a service declared with `per`. Actions only. The host
    /// sends `services_event` frames (the response head, body chunks, and
    /// a heartbeat while it waits) before the terminal reply.
    #[serde(rename = "services_op")]
    ServicesOp(ServicesOpMessage),

    /// The handler aborted one `services_op` (its AbortSignal fired). The
    /// host drops the request to the instance. No reply.
    #[serde(rename = "services_cancel")]
    ServicesCancel(LlmCancelMessage),

    /// `ctx.llm.embed(texts)` — batch-embed via the configured
    /// embeddings provider (a separate axis from chat: openai|voyage).
    /// Replied to with `{ embeddings: number[][], model, totalTokens }`.
    #[serde(rename = "llm_embed")]
    LlmEmbed(LlmEmbedMessage),

    /// `ctx.rooms.broadcast(room, topic, data)` — push an arbitrary
    /// event to every subscriber of a presence room, originating from
    /// the server rather than a member client.
    #[serde(rename = "room_broadcast")]
    RoomBroadcast(RoomBroadcastMessage),

    /// `ctx.connections.*` op. Wired to the runtime's
    /// ConnectionManager.
    #[serde(rename = "connection")]
    Connection(ConnectionOpMessage),

    /// `ctx.audit.log` / `ctx.audit.list` — the application audit log.
    /// The host stamps the actor and tenant from the call's auth.
    #[serde(rename = "audit_op")]
    AuditOp(AuditOpMessage),

    /// `ctx.apiKeys.create` / `ctx.apiKeys.revoke` — mint or revoke an
    /// API key for one of the app's users from server code, without the
    /// admin-only `/api/auth/session` route. The host allows it only in
    /// actions that are internal or have elevated.
    #[serde(rename = "api_key_op")]
    ApiKeyOp(ApiKeyOpMessage),

    /// `ctx.auth.providerToken(provider, { userId })` and
    /// `ctx.auth.verifyOidcToken(token)`. The runner checks the function
    /// type and who may act for another user; the host reads the account
    /// store or this app's OIDC token store.
    #[serde(rename = "auth_op")]
    AuthOp(AuthOpMessage),

    /// `ctx.workflows.*` — start a durable workflow or deliver an event
    /// to a waiting one, from app code (mutations/actions). The host
    /// routes it to the WorkflowEngine via the workflow_op_hook.
    #[serde(rename = "workflow_op")]
    WorkflowOp(WorkflowOpMessage),

    /// Function completed successfully.
    #[serde(rename = "return")]
    Return(ReturnMessage),

    /// Function failed with an error.
    #[serde(rename = "error")]
    Error(ErrorMessage),

    /// Initial handshake from the runtime: the list of functions it loaded.
    /// Sent once at startup before any other message.
    #[serde(rename = "ready")]
    Ready(ReadyMessage),

    /// The answer to a [`PingMessage`]. It belongs to no call.
    #[serde(rename = "pong")]
    Pong,

    /// SSR — emit the response status + headers BEFORE the body chunks
    /// start flowing. Fire-and-forget; the host wires it into the HTTP
    /// response head. Sent once per render, before any RenderChunk.
    /// If the handler returns without emitting this, the host defaults
    /// to status 200 + `Content-Type: text/html; charset=utf-8`.
    #[serde(rename = "response_start")]
    ResponseStart(ResponseStartMessage),

    /// SSR — a chunk of the rendered HTML body. Bytes are base64-
    /// encoded so newlines + binary safety work over the NDJSON pipe.
    /// Fire-and-forget; the host writes the decoded bytes to the
    /// streaming response body as they arrive (the existing pipe is
    /// already non-buffered — Bun stdout → Rust mpsc → tiny_http
    /// chunked transfer encoding).
    #[serde(rename = "render_chunk")]
    RenderChunk(RenderChunkMessage),

    /// SSR — the renderer finished cleanly. No more body chunks
    /// coming. The host closes the response body. Carries no payload
    /// beyond `call_id` (status + headers came in ResponseStart).
    #[serde(rename = "render_done")]
    RenderDone(RenderDoneMessage),

    /// Hydration — Bun finished bundling the client entry; the
    /// `path` field carries the absolute path on disk to read from.
    /// One-shot reply to `BundleClientMessage`.
    #[serde(rename = "bundle_client_result")]
    BundleClientResult(BundleClientResultMessage),

    /// A frame the host could not read, made by the reader thread so that the
    /// call it belongs to fails at once. Never on the wire.
    #[serde(skip)]
    Unreadable(UnreadableFrame),
}

/// See [`TsMessage::Unreadable`].
#[derive(Debug, Clone)]
pub struct UnreadableFrame {
    pub call_id: String,
    /// The operation the frame asked for. `None` for a frame that is not a
    /// request, such as the function's result.
    pub op_id: Option<String>,
    pub message: String,
}

impl UnreadableFrame {
    pub const CODE: &'static str = "VALUE_NOT_READABLE";
}

impl TsMessage {
    /// The `call_id` this message belongs to, or `None` for the one-shot
    /// startup `Ready` handshake (the only message with no call to route to).
    ///
    /// This is what makes concurrent calls over a single Bun connection safe:
    /// the host's reader thread routes EVERY message to the waiting call by
    /// this id, so two in-flight renders can never receive each other's output.
    /// Every variant except `Ready` carries a `call_id` (the protocol was
    /// designed for it); a missing arm here would silently drop that message
    /// type, so this match is deliberately exhaustive (no `_` catch-all).
    pub fn call_id(&self) -> Option<&str> {
        match self {
            TsMessage::Ready(_) | TsMessage::Pong => None,
            TsMessage::Db(m) => Some(&m.call_id),
            TsMessage::Stream(m) => Some(&m.call_id),
            TsMessage::Schedule(m) => Some(&m.call_id),
            TsMessage::ElevateAuth(m) => Some(&m.call_id),
            TsMessage::CancelSchedule(m) => Some(&m.call_id),
            TsMessage::RunFn(m) => Some(&m.call_id),
            TsMessage::RunAgent(m) => Some(&m.call_id),
            TsMessage::SignFileUrl(m) => Some(&m.call_id),
            TsMessage::FilesOp(m) => Some(&m.call_id),
            TsMessage::CrdtOp(m) => Some(&m.call_id),
            TsMessage::SignShardTicket(m) => Some(&m.call_id),
            TsMessage::ShardOp(m) => Some(&m.call_id),
            TsMessage::SendEmail(m) => Some(&m.call_id),
            TsMessage::LlmComplete(m) => Some(&m.call_id),
            TsMessage::LlmStream(m) => Some(&m.call_id),
            TsMessage::LlmCancel(m) => Some(&m.call_id),
            TsMessage::ServicesOp(m) => Some(&m.call_id),
            TsMessage::ServicesCancel(m) => Some(&m.call_id),
            TsMessage::LlmEmbed(m) => Some(&m.call_id),
            TsMessage::RoomBroadcast(m) => Some(&m.call_id),
            TsMessage::Connection(m) => Some(&m.call_id),
            TsMessage::WorkflowOp(m) => Some(&m.call_id),
            TsMessage::AuditOp(m) => Some(&m.call_id),
            TsMessage::ApiKeyOp(m) => Some(&m.call_id),
            TsMessage::AuthOp(m) => Some(&m.call_id),
            TsMessage::Return(m) => Some(&m.call_id),
            TsMessage::Error(m) => Some(&m.call_id),
            TsMessage::ResponseStart(m) => Some(&m.call_id),
            TsMessage::RenderChunk(m) => Some(&m.call_id),
            TsMessage::RenderDone(m) => Some(&m.call_id),
            TsMessage::BundleClientResult(m) => Some(&m.call_id),
            TsMessage::Unreadable(m) => Some(&m.call_id),
        }
    }

    /// The id of the operation this message asks for. `None` for a message
    /// that has no reply, and for a request from a TS runtime that sends no
    /// ids. Exhaustive, so a new request type cannot forget its id.
    pub fn op_id(&self) -> Option<&str> {
        match self {
            TsMessage::Db(m) => m.op_id.as_deref(),
            TsMessage::Schedule(m) => m.op_id.as_deref(),
            TsMessage::ElevateAuth(m) => m.op_id.as_deref(),
            TsMessage::CancelSchedule(m) => m.op_id.as_deref(),
            TsMessage::RunFn(m) => m.op_id.as_deref(),
            TsMessage::RunAgent(m) => m.op_id.as_deref(),
            TsMessage::SignFileUrl(m) => m.op_id.as_deref(),
            TsMessage::FilesOp(m) => m.op_id.as_deref(),
            TsMessage::CrdtOp(m) => m.op_id.as_deref(),
            TsMessage::SignShardTicket(m) => m.op_id.as_deref(),
            TsMessage::ShardOp(m) => m.op_id.as_deref(),
            TsMessage::SendEmail(m) => m.op_id.as_deref(),
            TsMessage::LlmComplete(m) => m.op_id.as_deref(),
            TsMessage::LlmStream(m) => m.op_id.as_deref(),
            TsMessage::ServicesOp(m) => m.op_id.as_deref(),
            TsMessage::LlmEmbed(m) => m.op_id.as_deref(),
            TsMessage::RoomBroadcast(m) => m.op_id.as_deref(),
            TsMessage::Connection(m) => m.op_id.as_deref(),
            TsMessage::WorkflowOp(m) => m.op_id.as_deref(),
            TsMessage::AuditOp(m) => m.op_id.as_deref(),
            TsMessage::ApiKeyOp(m) => m.op_id.as_deref(),
            TsMessage::AuthOp(m) => m.op_id.as_deref(),
            TsMessage::Unreadable(m) => m.op_id.as_deref(),
            TsMessage::Stream(_)
            | TsMessage::LlmCancel(_)
            | TsMessage::ServicesCancel(_)
            | TsMessage::Return(_)
            | TsMessage::Error(_)
            | TsMessage::Ready(_)
            | TsMessage::Pong
            | TsMessage::ResponseStart(_)
            | TsMessage::RenderChunk(_)
            | TsMessage::RenderDone(_)
            | TsMessage::BundleClientResult(_) => None,
        }
    }
}

/// `ctx.workflows.*` from app code. `op` selects the operation; unused
/// fields stay None. Replied to with a `result` frame.
#[derive(Debug, Clone, Deserialize)]
pub struct WorkflowOpMessage {
    pub call_id: String,
    /// Echoed on the reply. See [`DbResultMessage::op_id`].
    #[serde(default)]
    pub op_id: Option<String>,
    /// "start" | "send_event" | "cancel" | "get" | "list"
    pub op: String,
    /// start: lookup key. list: key filter.
    #[serde(default)]
    pub key: Option<String>,
    /// cancel: reason stored on the run.
    #[serde(default)]
    pub reason: Option<String>,
    /// list: status filter.
    #[serde(default)]
    pub status: Option<String>,
    /// list: max rows.
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub input: Option<serde_json::Value>,
    #[serde(default)]
    pub workflow_id: Option<String>,
    #[serde(default)]
    pub event: Option<String>,
    #[serde(default)]
    pub data: Option<serde_json::Value>,
}

/// `ctx.auth.providerToken` / `ctx.auth.verifyOidcToken` from app code.
/// Replied to with a `result` frame.
#[derive(Debug, Clone, Deserialize)]
pub struct AuthOpMessage {
    pub call_id: String,
    /// Echoed on the reply. See [`DbResultMessage::op_id`].
    #[serde(default)]
    pub op_id: Option<String>,
    /// `"provider_token"` or `"verify_oidc_token"`.
    pub op: String,
    /// provider_token: the OAuth/OIDC provider id (`"google"`, or the
    /// `<name>` of `PYLON_OAUTH_<NAME>_OIDC_ISSUER`).
    #[serde(default)]
    pub provider: Option<String>,
    /// provider_token: whose linked account. `None` means the caller.
    #[serde(default)]
    pub user_id: Option<String>,
    /// verify_oidc_token: the access token to resolve.
    #[serde(default)]
    pub token: Option<String>,
}

/// `ctx.apiKeys.*` from app code. `op` is "create" or "revoke".
/// Replied to with a `result` frame.
#[derive(Debug, Clone, Deserialize)]
pub struct ApiKeyOpMessage {
    pub call_id: String,
    /// Echoed on the reply. See [`DbResultMessage::op_id`].
    #[serde(default)]
    pub op_id: Option<String>,
    pub op: String,
    /// The user the key belongs to (create) or is revoked for (revoke).
    pub user_id: String,
    /// create: a label for the key.
    #[serde(default)]
    pub name: Option<String>,
    /// create: optional expiry, unix seconds.
    #[serde(default)]
    pub expires_at: Option<u64>,
    /// revoke: the key id returned by create.
    #[serde(default)]
    pub key_id: Option<String>,
}

/// `ctx.audit.*` from app code. `op` is "log" or "list"; unused fields
/// stay None. Replied to with a `result` frame.
#[derive(Debug, Clone, Deserialize)]
pub struct AuditOpMessage {
    pub call_id: String,
    /// Echoed on the reply. See [`DbResultMessage::op_id`].
    #[serde(default)]
    pub op_id: Option<String>,
    pub op: String,
    /// log: the action name. list: action filter.
    #[serde(default)]
    pub action: Option<String>,
    /// log: entity the event is about. list: entity filter.
    #[serde(default)]
    pub entity: Option<String>,
    /// log: row id. list: row id filter.
    #[serde(default)]
    pub entity_id: Option<String>,
    /// log: user the event is about, when not the actor.
    #[serde(default)]
    pub subject: Option<String>,
    /// log: extra details (an object).
    #[serde(default)]
    pub meta: Option<serde_json::Value>,
    /// list: actor filter.
    #[serde(default)]
    pub actor: Option<String>,
    /// list: tenant to read (admin callers only).
    #[serde(default)]
    pub tenant: Option<String>,
    /// list: only events before this time (unix seconds).
    #[serde(default)]
    pub before: Option<u64>,
    /// list: paging cursor, the id of the last event of the previous page.
    #[serde(default)]
    pub before_id: Option<String>,
    /// list: max rows.
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Handshake payload from the TS runtime.
#[derive(Debug, Clone, Deserialize)]
pub struct ReadyMessage {
    #[serde(default)]
    pub functions: Vec<crate::registry::FnDef>,
    /// Workflows discovered in the app's `workflows/` directory. The host
    /// registers each with the WorkflowEngine; execution comes back through
    /// the pool as `__pylon_workflow_run` calls. `#[serde(default)]` keeps
    /// older TS runtimes (which don't emit the field) deserializing.
    #[serde(default)]
    pub workflows: Vec<WorkflowInfo>,
    /// True when the runtime reports raw responses in
    /// [`ReturnMessage::raw_response`]. Older runtimes do not send it.
    #[serde(default)]
    pub raw_responses: bool,
    #[serde(default)]
    pub error: Option<String>,
}

/// One workflow declared by the TS runtime in the ready handshake.
#[derive(Debug, Clone, Deserialize)]
pub struct WorkflowInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Max retries per step; `None` → the engine default.
    #[serde(default)]
    pub max_retries: Option<u32>,
}

/// A database operation request from TypeScript.
#[derive(Debug, Clone, Deserialize)]
pub struct DbOpMessage {
    pub call_id: String,
    /// Optional per-RPC id minted by the TS side. When present, the Rust
    /// reply echoes it back on `DbResultMessage.op_id` so the TS runtime
    /// can demux concurrent DB ops from a single handler (Promise.all).
    /// Legacy TS runtimes that don't send op_id keep the old behavior:
    /// only one in-flight RPC per call_id at a time.
    #[serde(default)]
    pub op_id: Option<String>,
    pub op: DbOp,
    pub entity: String,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub data: Option<serde_json::Value>,
    #[serde(default)]
    pub field: Option<String>,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub relation: Option<String>,
    #[serde(default)]
    pub target_id: Option<String>,
    /// Cursor pagination — `paginate` op only. Opaque id-after cursor.
    #[serde(default)]
    pub after: Option<String>,
    /// Cursor pagination — `paginate` op only. Requested page size.
    #[serde(default)]
    pub limit: Option<u32>,
    /// When `true`, this op was emitted by `ctx.db.unsafe.*` instead
    /// of plain `ctx.db.*`. The framework's caller-aware policy gate
    /// (gated by `PYLON_STRICT_FN_POLICIES=1`, currently in Phase 1)
    /// skips enforcement on `unsafe` ops — the developer has
    /// explicitly asserted that this call needs to bypass row-level
    /// access control (admin tools, cron sweeps, cross-tenant
    /// reads). Plain `ctx.db.*` is the safe default; the unsafe
    /// path requires the keyword + an explicit comment per
    /// codebase convention (`pylon lint` will flag bare
    /// `ctx.db.unsafe.*` without a justification comment in a
    /// future rule).
    ///
    /// Default `false` — old TS runtimes that don't send the field
    /// keep the safe-default shape. Skipped on serialize when
    /// `false` so the wire format stays compact.
    #[serde(default, skip_serializing_if = "is_false_local")]
    pub unsafe_op: bool,
    /// When `true`, this read was emitted by SSR `serverData.*` (whose results
    /// are serialized into the client-visible `__PYLON_DATA__` hydration blob),
    /// NOT server-function `ctx.db.*`. Client-visible reads get the same
    /// treatment as the entity/sync API: per-row read-policy filtering + the
    /// `server_only`/`passwordHash` wire projection. `serverData.unsafe.*`
    /// carries `unsafe_op` too and stays server-trust (raw, unfiltered).
    ///
    /// Default `false` — server-function `ctx.db` reads and old TS runtimes
    /// keep the server-trust shape. Skipped on serialize when `false`.
    #[serde(default, skip_serializing_if = "is_false_local")]
    pub ssr_read: bool,
}

// Used via `skip_serializing_if = "is_false_local"` — serde
// resolves the path by string so rustc can't see the use.
#[allow(dead_code)]
fn is_false_local(b: &bool) -> bool {
    !*b
}

/// Database operations available to TypeScript functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DbOp {
    Get,
    List,
    /// Cursor-paginated list. Uses `after` + `limit` on [`DbOpMessage`].
    /// Response shape: `{ page: Row[], nextCursor: string | null, isDone: bool }`.
    Paginate,
    Insert,
    Update,
    /// Insert many rows of one entity: `data` is an array of rows.
    /// Response shape: `{ ids: string[] }`, in order.
    InsertMany,
    /// Update many rows of one entity: `data` is an array of
    /// `{ id, data }`. Response shape: `{ updated: boolean[] }`, in order.
    UpdateMany,
    Delete,
    Lookup,
    Query,
    /// Count every row that matches the filter on `data`, in the database.
    /// `$order`, `$limit` and `$offset` are ignored.
    /// Response shape: `{ count: number }`.
    Count,
    QueryGraph,
    Link,
    Unlink,
    /// Faceted full-text search. The query body is whatever the entity
    /// declares in its `search:` config — query string, filters,
    /// facets, sort, page, pageSize. Carried on `data`.
    /// Response shape: `{ hits, facetCounts, total, tookMs }`.
    Search,
    /// Exact k-NN over a `vector(dims)` field. Query body carried on
    /// `data`: `{ field, vector, limit?, metric?, filter? }`.
    /// Response shape: `{ hits: [{id, score, doc}], tookMs }`.
    VectorSearch,
    /// Acquire a transaction-scoped advisory lock. Used to close
    /// TOCTOU races on quota / uniqueness checks. The lock key travels
    /// on `entity` (we reuse the field rather than carving a new
    /// protocol slot — the message shape is `{ op: "advisory_lock",
    /// entity: "<key>" }`). Held until the mutation tx commits or
    /// rolls back.
    AdvisoryLock,
}

/// A stream chunk to forward to the HTTP client as SSE.
#[derive(Debug, Clone, Deserialize)]
pub struct StreamChunkMessage {
    pub call_id: String,
    pub data: String,
    /// Optional event type for SSE (defaults to "message").
    #[serde(default)]
    pub event: Option<String>,
}

/// Schedule a function for future execution.
#[derive(Debug, Clone, Deserialize)]
pub struct ScheduleMessage {
    pub call_id: String,
    /// Echoed on the reply. See [`DbResultMessage::op_id`].
    #[serde(default)]
    pub op_id: Option<String>,
    pub fn_name: String,
    pub args: serde_json::Value,
    /// Run after this many milliseconds.
    #[serde(default)]
    pub delay_ms: Option<u64>,
    /// Run at this Unix timestamp (ms since epoch).
    #[serde(default)]
    pub run_at: Option<u64>,
}

/// Cancel a scheduled function.
#[derive(Debug, Clone, Deserialize)]
pub struct CancelScheduleMessage {
    pub call_id: String,
    /// Echoed on the reply. See [`DbResultMessage::op_id`].
    #[serde(default)]
    pub op_id: Option<String>,
    pub schedule_id: String,
}

/// Elevate the call's auth context. See `TsMessage::ElevateAuth`.
#[derive(Debug, Clone, Deserialize)]
pub struct ElevateAuthMessage {
    pub call_id: String,
    /// Echoed on the reply. See [`DbResultMessage::op_id`].
    #[serde(default)]
    pub op_id: Option<String>,
    /// Flip caller_is_admin to true for the rest of this call. Allows
    /// subsequent `ctx.scheduler.runAfter` calls to enqueue internal:
    /// true targets without bouncing through an HTTP loopback with the
    /// platform admin token.
    #[serde(default)]
    pub admin: bool,
    /// Human-readable rationale for the elevation. Logged at INFO so
    /// an operator can audit who elevated and why (e.g. "github
    /// webhook hmac verified"). Mandatory — empty reason is rejected
    /// at the handler so accidental elevations always carry blame.
    pub reason: String,
}

/// Call another function from within an action.
#[derive(Debug, Clone, Deserialize)]
pub struct RunFnMessage {
    pub call_id: String,
    /// Echoed on the reply. See [`DbResultMessage::op_id`].
    #[serde(default)]
    pub op_id: Option<String>,
    pub fn_name: String,
    pub fn_type: FnType,
    pub args: serde_json::Value,
}

/// See [`TsMessage::RunAgent`].
#[derive(Debug, Clone, Deserialize)]
pub struct RunAgentMessage {
    pub call_id: String,
    /// Echoed on the reply. See [`DbResultMessage::op_id`].
    #[serde(default)]
    pub op_id: Option<String>,
    /// The agent's function name (its file name in `functions/`).
    pub agent: String,
    /// The agent action's args: `{ input, runId?, title? }`.
    pub args: serde_json::Value,
    /// The user the run belongs to and runs as.
    pub user_id: String,
    /// Run with admin rights. Only an admin caller may ask for this.
    #[serde(default)]
    pub admin: bool,
    #[serde(default)]
    pub context: Option<serde_json::Value>,
}

/// See [`TsMessage::SignFileUrl`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignFileUrlMessage {
    pub call_id: String,
    /// Echoed on the reply. See [`DbResultMessage::op_id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op_id: Option<String>,
    pub file_id: String,
    /// Requested lifetime in seconds. `None` → the host default (300);
    /// the host clamps to its maximum regardless.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
}

/// See [`TsMessage::FilesOp`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilesOpMessage {
    pub call_id: String,
    /// Echoed on the reply, so each op's reply settles only that op. Absent
    /// from older TS runtimes, whose replies match by `call_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op_id: Option<String>,
    #[serde(flatten)]
    pub op: FilesOp,
}

/// See [`TsMessage::CrdtOp`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrdtOpMessage {
    pub call_id: String,
    /// Echoed on the reply so concurrent ops from one handler stay apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op_id: Option<String>,
    pub entity: String,
    pub id: String,
    /// `ctx.crdt.unsafe.*`: server trust even under strict function
    /// policies, like `ctx.db.unsafe`.
    #[serde(default, skip_serializing_if = "is_false_local")]
    pub unsafe_op: bool,
    #[serde(flatten)]
    pub op: CrdtOp,
}

/// One `ctx.crdt` operation. Bytes travel as base64.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CrdtOp {
    /// The row's full document. Reply: `{ snapshot: base64 }`, or null when
    /// the row does not exist (or the caller may not read it).
    Snapshot,
    /// The changes since a version the caller holds (Loro's encoded version
    /// vector). Reply: `{ update: base64 }`, or null as for `snapshot`.
    Since { version_base64: String },
    /// Merge a Loro update and broadcast it. Reply: `{ ok: true }`.
    Apply { update_base64: String },
}

/// One `ctx.files` operation: a write (store, delete; actions only), or a
/// read of a stored file (info anywhere, read in actions).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FilesOp {
    /// Store bytes (base64) as a new file.
    Store {
        name: String,
        #[serde(default)]
        content_type: Option<String>,
        data_base64: String,
        /// Readable by anyone, signed in or not.
        #[serde(default)]
        public: bool,
    },
    /// Fetch a URL on the host and store the response as a new file. The
    /// bytes go from the source to storage without passing through the
    /// function. Reply: `{ id, url, size }`, as for `store`.
    StoreFromUrl {
        url: String,
        name: String,
        /// Unset: the response's `Content-Type`.
        #[serde(default)]
        content_type: Option<String>,
        /// Readable by anyone, signed in or not.
        #[serde(default)]
        public: bool,
    },
    /// Delete a stored file.
    Delete { file_id: String },
    /// What the host knows of a stored file: its content type and, on a
    /// backend that tracks it, its owner. Reply: `{ id, contentType,
    /// ownerId, public, ownerTracked }`, or null when a tracking backend
    /// has no such file.
    Info { file_id: String },
    /// A stored file's bytes (base64). Reply: `{ id, contentType, size,
    /// data_base64 }`.
    Read { file_id: String },
    /// A URL a service outside the app can fetch the file from, with no
    /// session. Reply: `{ url }`.
    ExternalUrl {
        file_id: String,
        /// Unset: one hour.
        #[serde(default)]
        ttl_secs: Option<u64>,
    },
}

impl FilesOp {
    /// Store, delete and read move bytes outside the transaction, so they
    /// run only in actions. An external URL is a capability that outlives
    /// the call and may call the storage provider, so it is actions only
    /// too. Info only reads metadata.
    pub fn action_only(&self) -> bool {
        !matches!(self, FilesOp::Info { .. })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignShardTicketMessage {
    pub call_id: String,
    /// Echoed on the reply. See [`DbResultMessage::op_id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op_id: Option<String>,
    pub shard: String,
    /// The subscriber id the ticket admits. `None` → the calling user's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscriber_id: Option<String>,
    /// App claims the shard's authorization hooks read.
    #[serde(default)]
    pub claims: serde_json::Value,
    /// Lifetime in seconds. `None` → the host default; the host clamps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
}

/// See [`TsMessage::ShardOp`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShardOpMessage {
    pub call_id: String,
    /// Echoed on the reply. See [`DbResultMessage::op_id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op_id: Option<String>,
    /// "create" | "stop" | "get" | "list" | "transfer" | "publish" | "send"
    pub op: String,
    /// The shard kind (`create`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The shard id (`create`, `stop`, `get`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Passed to the module's init (`create`); the message's data
    /// (`publish`); the input (`send`).
    #[serde(default)]
    pub params: serde_json::Value,
    /// The machine to create the shard on (`create`), when the app runs on
    /// several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// The subscriber to move (`transfer`, from shard `id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscriber: Option<String>,
    /// The shard to move it to (`transfer`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// Claims for the target's ticket (`transfer`).
    #[serde(default)]
    pub claims: serde_json::Value,
    /// The message's topic (`publish`, whose target is `to` and whose data
    /// is `params`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
}

/// Send a transactional email via the runtime's configured provider.
/// Mirror of Pylon's auth-side EmailAdapter — exposed to actions so
/// app code (invites, notifications, password handoffs) can use the
/// same transport without rebuilding HTTP clients per provider.
#[derive(Debug, Clone, Deserialize)]
pub struct SendEmailMessage {
    pub call_id: String,
    /// Echoed on the reply. See [`DbResultMessage::op_id`].
    #[serde(default)]
    pub op_id: Option<String>,
    pub to: String,
    pub subject: String,
    pub body: String,
    /// Optional HTML body (options-form `ctx.email.send({html})`).
    /// `default` keeps frames from older TS runtimes deserializing.
    #[serde(default)]
    pub html: Option<String>,
    /// Base64 attachments (options-form). Wire fields are snake_case
    /// (`content_type`); the TS runtime maps from its camelCase surface.
    #[serde(default)]
    pub attachments: Vec<pylon_kernel::EmailAttachment>,
}

/// Call the configured LLM provider. The `request` field is forwarded
/// to [`pylon_runtime::llm::LlmClient::complete`] verbatim — the TS
/// side builds it once, the host doesn't transform the shape (so
/// callers can use new fields like `tool_choice` without a host
/// release).
#[derive(Debug, Clone, Deserialize)]
pub struct LlmCompleteMessage {
    pub call_id: String,
    /// Echoed on the reply. See [`DbResultMessage::op_id`].
    #[serde(default)]
    pub op_id: Option<String>,
    /// Anthropic Messages-shaped request body. See pylon_runtime::llm
    /// for the canonical Rust type; the TS SDK normalizes provider
    /// differences.
    pub request: serde_json::Value,
}

/// Streaming LLM request. Same `request` shape as
/// [`LlmCompleteMessage`]; the host forwards to
/// `pylon_runtime::llm::LlmClient::stream` and emits an
/// [`LlmEventMessage`] per provider event before the final result.
///
/// Carries `op_id` (unlike `llm_complete`) so the events and the
/// terminal result route back to the right in-flight stream when a
/// handler runs more than one concurrently.
#[derive(Debug, Clone, Deserialize)]
pub struct LlmStreamMessage {
    pub call_id: String,
    #[serde(default)]
    pub op_id: Option<String>,
    pub request: serde_json::Value,
}

/// See [`TsMessage::ServicesOp`]. `request` is
/// `{ op: "instance" | "destroy" | "fetch", name, key, method?, path?,
/// headers?, body? }` with `body` in base64; the runtime's services code
/// owns its shape.
#[derive(Debug, Clone, Deserialize)]
pub struct ServicesOpMessage {
    pub call_id: String,
    #[serde(default)]
    pub op_id: Option<String>,
    pub request: serde_json::Value,
}

/// Rust → Bun: one event of a `services_op` before its reply, routed by
/// `op_id` like [`LlmEventMessage`]. `event` is `{ kind: "head", status,
/// headers }`, `{ kind: "chunk", data }` (base64) or `{ kind: "waiting" }`.
#[derive(Debug, Clone, Serialize)]
pub struct ServicesEventMessage {
    #[serde(rename = "type")]
    pub msg_type: &'static str, // always "services_event"
    pub call_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub op_id: Option<String>,
    pub event: serde_json::Value,
}

impl ServicesEventMessage {
    pub fn new(call_id: String, op_id: Option<String>, event: serde_json::Value) -> Self {
        Self {
            msg_type: "services_event",
            call_id,
            op_id,
            event,
        }
    }
}

/// Cancel one in-flight `llm_stream`, addressed by the `op_id` it was
/// sent with.
#[derive(Debug, Clone, Deserialize)]
pub struct LlmCancelMessage {
    pub call_id: String,
    #[serde(default)]
    pub op_id: Option<String>,
}

/// Batch-embed request. `request` is `{ input: string[], model? }` —
/// forwarded to `pylon_runtime::llm::EmbeddingsClient::embed` verbatim.
/// Carries `op_id` so a handler can run several embeds concurrently.
#[derive(Debug, Clone, Deserialize)]
pub struct LlmEmbedMessage {
    pub call_id: String,
    #[serde(default)]
    pub op_id: Option<String>,
    pub request: serde_json::Value,
}

/// Server-originated room broadcast. `data` is arbitrary app JSON —
/// the framework doesn't interpret it, it just fans out to every
/// subscriber of `room`.
#[derive(Debug, Clone, Deserialize)]
pub struct RoomBroadcastMessage {
    pub call_id: String,
    #[serde(default)]
    pub op_id: Option<String>,
    pub room: String,
    pub topic: String,
    #[serde(default)]
    pub data: serde_json::Value,
}

/// `ctx.connections.<op>(name, ...)` request. `op` is one of:
/// - `"authorize_url"` — returns `{url}`. Optional
///   `post_redirect` in body for post-callback browser destination.
/// - `"get"` — returns `{access_token, scope, expires_at}`.
///   Refreshes silently when needed.
/// - `"list"` — returns `{connections: [...]}` for the signed-in user.
/// - `"disconnect"` — removes the stored `_Connection` row.
#[derive(Debug, Clone, Deserialize)]
pub struct ConnectionOpMessage {
    pub call_id: String,
    /// Echoed on the reply. See [`DbResultMessage::op_id`].
    #[serde(default)]
    pub op_id: Option<String>,
    pub op: String,
    /// Op-specific payload. For all ops except `list`, must include
    /// `name`. `authorize_url` accepts optional `post_redirect`.
    #[serde(default)]
    pub payload: serde_json::Value,
}

/// Function returned successfully.
#[derive(Debug, Clone, Deserialize)]
pub struct ReturnMessage {
    pub call_id: String,
    pub value: serde_json::Value,
    /// True when the runtime's `ctx.response` helper built the value. The
    /// value itself is app data and cannot say so.
    #[serde(default)]
    pub raw_response: bool,
}

/// SSR — initial response headers emitted before body chunks.
#[derive(Debug, Clone, Deserialize)]
pub struct ResponseStartMessage {
    pub call_id: String,
    /// HTTP status code (200, 404, 500, ...). Default 200 if absent.
    #[serde(default)]
    pub status: Option<u16>,
    /// Response headers. Multi-value headers join with `, `.
    #[serde(default)]
    pub headers: std::collections::HashMap<String, String>,
}

/// SSR — a base64-encoded chunk of the rendered response body.
#[derive(Debug, Clone, Deserialize)]
pub struct RenderChunkMessage {
    pub call_id: String,
    /// Base64-encoded body bytes. Decoded by the host before writing
    /// to the streaming response.
    pub data: String,
}

/// SSR — render completed cleanly. No more chunks.
#[derive(Debug, Clone, Deserialize)]
pub struct RenderDoneMessage {
    pub call_id: String,
}

/// Hydration — host asks Bun to bundle the client entry. Bun
/// discovers `app/**/page.tsx` + `app/**/layout.tsx`, generates a
/// hydration entry that imports each, wraps it with React +
/// react-dom/client, calls Bun.build({ target: "browser" }), and
/// writes the result to `.pylon/client.js` under the project cwd.
/// Returns the absolute path so the host can stream it directly
/// from disk on `/_pylon/client.js` requests — no base64 round-trip
/// over NDJSON for a ~150kB bundle.
///
/// Phase 1.5d: built once at boot, cached forever. File-watcher
/// invalidation comes with the dev-time HMR plumbing in Phase 1.5e.
#[derive(Debug, Clone, Serialize)]
pub struct BundleClientMessage {
    #[serde(rename = "type")]
    pub msg_type: &'static str, // always "bundle_client"
    pub call_id: String,
    /// Project-relative directory holding the route tree
    /// (`<app_dir>/**​/page.tsx`). Usually `"app"`; the full-stack app
    /// that namespaces its frontend under a subdir (e.g. `web/app` via
    /// `discoverAppRoutes({appDir:"web/app"})`) sends that here so the
    /// client bundler walks the same dir the SSR manifest was built
    /// from. Empty → the Bun side defaults to `"app"`.
    pub app_dir: String,
}

impl BundleClientMessage {
    pub fn new(call_id: String, app_dir: String) -> Self {
        Self {
            msg_type: "bundle_client",
            call_id,
            app_dir,
        }
    }
}

/// Hydration — Bun → host after `Bun.build` finishes. Uses per-route
/// entries with shared chunks, returning:
///   - `path`: absolute path to the manifest JSON
///     (`<cwd>/.pylon/client-build/manifest.json`). The host reads
///     this to discover which entry file + chunks each route needs.
///   - `outdir`: absolute path to the build output directory. The
///     host serves any file under it at `/_pylon/build/<rel>`.
///
/// `path` stayed in the schema (instead of being renamed
/// `manifest_path`) so single-version old/new Bun runtimes can talk
/// to a matching-version host — the wire field name is the contract.
#[derive(Debug, Clone, Deserialize)]
pub struct BundleClientResultMessage {
    pub call_id: String,
    /// Absolute path to the manifest JSON. Empty on error.
    #[serde(default)]
    pub path: String,
    /// Absolute path to the build output directory. Files under
    /// this directory are served at `/_pylon/build/<relative>`.
    /// Empty on error.
    #[serde(default)]
    pub outdir: String,
    /// Optional failure message. Mutually exclusive with usable
    /// `path` / `outdir`.
    #[serde(default)]
    pub error: Option<String>,
}

/// Function failed.
#[derive(Debug, Clone, Deserialize)]
pub struct ErrorMessage {
    pub call_id: String,
    pub code: String,
    pub message: String,
}

// ---------------------------------------------------------------------------
// Shared types
// ---------------------------------------------------------------------------

/// Function type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FnType {
    Query,
    Mutation,
    Action,
}

/// Auth context passed to function handlers.
///
/// Mirrors the runtime's `AuthContext` fields a mutation can
/// legitimately read: authenticated user id, admin flag, active
/// tenant, and JWT/manifest-issued roles. Functions that gate on
/// `ctx.auth.tenantId` (anything org-scoped) or `ctx.auth.roles`
/// (RBAC-style policies) need these forwarded — reactive query
/// re-runs in particular have to carry the FULL identity captured
/// at subscribe time, not a stripped-down subset, or role-gated
/// policies see empty roles on re-run and silently deny.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    pub is_admin: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    /// True for an anonymous guest session. `user_id` is set for these —
    /// a stable id, not an account — so a handler that only checks
    /// `user_id != null` treats a guest as a signed-in user. Functions
    /// declaring `auth: "user"` never see one (the runtime rejects it
    /// first), but `auth: "public"` and `auth: "guest"` handlers do, and
    /// entitlement checks need to tell the two apart.
    ///
    /// Defaults to false so a runner from before this field still parses.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_guest: bool,
    /// True when server code gave the admin right (`ctx.auth.elevate`), so
    /// it does not depend on the user's account. A scheduled job keeps such
    /// a right; it checks a right of the account again when it runs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub elevated: bool,
}

/// Error info in protocol messages.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorInfo {
    pub code: String,
    pub message: String,
}

#[cfg(test)]
mod tests {

    #[test]
    fn files_ops_from_the_ts_runtime_parse() {
        // The frames runtime.ts sends (runtime-files.test.ts pins them).
        let store: TsMessage = serde_json::from_str(
            r#"{"type":"files_op","call_id":"c_u","op":"store_from_url","url":"https://media.example.com/take.mp4","name":"take.mp4","content_type":null,"public":false}"#,
        )
        .unwrap();
        match store {
            TsMessage::FilesOp(m) => match m.op {
                FilesOp::StoreFromUrl {
                    url,
                    name,
                    content_type,
                    public,
                } => {
                    assert_eq!(url, "https://media.example.com/take.mp4");
                    assert_eq!(name, "take.mp4");
                    assert_eq!(content_type, None);
                    assert!(!public);
                    assert!(FilesOp::StoreFromUrl {
                        url,
                        name,
                        content_type,
                        public
                    }
                    .action_only());
                }
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
        let external: TsMessage = serde_json::from_str(
            r#"{"type":"files_op","call_id":"c_e","op":"external_url","file_id":"private_f1","ttl_secs":null}"#,
        )
        .unwrap();
        match external {
            TsMessage::FilesOp(m) => {
                assert!(m.op.action_only());
                assert!(
                    matches!(m.op, FilesOp::ExternalUrl { ref file_id, ttl_secs: None } if file_id == "private_f1")
                );
            }
            other => panic!("{other:?}"),
        }
    }

    use super::*;

    /// `is_guest` is the only thing separating an anonymous guest session
    /// from a real account on the wire — both carry a `user_id`. If it
    /// stops crossing the pipe, every `auth: "public"` handler that gates
    /// on having an account silently starts trusting guests.
    #[test]
    fn guest_flag_crosses_the_wire() {
        let guest = AuthInfo {
            user_id: Some("guest_a1b2".into()),
            is_admin: false,
            tenant_id: None,
            roles: Vec::new(),
            is_guest: true,
            elevated: false,
        };
        let json = serde_json::to_string(&guest).expect("serialize");
        assert!(json.contains("\"is_guest\":true"), "{json}");
        let back: AuthInfo = serde_json::from_str(&json).expect("deserialize");
        assert!(back.is_guest);

        // Absent means not a guest, so a runner from before the field
        // existed keeps the behaviour it was built with.
        let old: AuthInfo =
            serde_json::from_str(r#"{"user_id":"u1","is_admin":false}"#).expect("deserialize");
        assert!(!old.is_guest);

        // And a real account does not pay for the field on every call.
        let account = AuthInfo {
            user_id: Some("u1".into()),
            is_admin: false,
            tenant_id: None,
            roles: Vec::new(),
            is_guest: false,
            elevated: false,
        };
        let json = serde_json::to_string(&account).expect("serialize");
        assert!(!json.contains("is_guest"), "{json}");
    }

    /// The streaming LLM + room surfaces are wire-format contracts with
    /// the TS runtime. A rename on either side silently breaks
    /// `ctx.llm.stream` / `ctx.rooms.broadcast` at runtime — nothing
    /// else type-checks across the pipe.
    #[test]
    fn services_op_parses_and_its_event_names_the_op() {
        let msg: TsMessage = serde_json::from_str(
            r#"{"type":"services_op","call_id":"c1","op_id":"c1#2","request":{"op":"instance","name":"editor","key":"f1"}}"#,
        )
        .expect("services_op must deserialize");
        assert_eq!(msg.call_id(), Some("c1"));
        assert!(matches!(msg, TsMessage::ServicesOp(m) if m.request["key"] == "f1"));
        let cancel: TsMessage =
            serde_json::from_str(r#"{"type":"services_cancel","call_id":"c1","op_id":"c1#2"}"#)
                .unwrap();
        assert!(
            matches!(cancel, TsMessage::ServicesCancel(m) if m.op_id.as_deref() == Some("c1#2"))
        );
        let event = ServicesEventMessage::new(
            "c1".into(),
            Some("c1#2".into()),
            serde_json::json!({ "kind": "head", "status": 200 }),
        );
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("\"type\":\"services_event\""), "got {json}");
        assert!(json.contains("\"op_id\":\"c1#2\""), "got {json}");
    }

    #[test]
    fn llm_cancel_parses_and_routes_by_call_id() {
        let msg: TsMessage =
            serde_json::from_str(r#"{"type":"llm_cancel","call_id":"c1","op_id":"c1#4"}"#)
                .expect("llm_cancel must deserialize");
        assert_eq!(msg.call_id(), Some("c1"));
        assert!(matches!(msg, TsMessage::LlmCancel(m) if m.op_id.as_deref() == Some("c1#4")));
    }

    #[test]
    fn llm_stream_and_room_broadcast_parse_from_ts() {
        let stream: TsMessage = serde_json::from_str(
            r#"{"type":"llm_stream","call_id":"c1","op_id":"c1#3","request":{"messages":[]}}"#,
        )
        .expect("llm_stream must deserialize");
        match stream {
            TsMessage::LlmStream(m) => {
                assert_eq!(m.call_id, "c1");
                assert_eq!(m.op_id.as_deref(), Some("c1#3"));
                assert!(m.request.get("messages").is_some());
            }
            other => panic!("expected LlmStream, got {other:?}"),
        }

        // op_id is optional on the wire so an older TS runtime that
        // doesn't mint one still parses (it just can't multiplex).
        let no_op: TsMessage =
            serde_json::from_str(r#"{"type":"llm_stream","call_id":"c1","request":{}}"#)
                .expect("llm_stream without op_id must deserialize");
        assert!(matches!(no_op, TsMessage::LlmStream(m) if m.op_id.is_none()));

        let bcast: TsMessage = serde_json::from_str(
            r#"{"type":"room_broadcast","call_id":"c2","op_id":"c2#1","room":"r1","topic":"agent.delta","data":{"text":"hi"}}"#,
        )
        .expect("room_broadcast must deserialize");
        match bcast {
            TsMessage::RoomBroadcast(m) => {
                assert_eq!(m.room, "r1");
                assert_eq!(m.topic, "agent.delta");
                assert_eq!(m.data.get("text").and_then(|t| t.as_str()), Some("hi"));
            }
            other => panic!("expected RoomBroadcast, got {other:?}"),
        }

        // `data` defaults — a broadcast with no payload is legal.
        let bare: TsMessage = serde_json::from_str(
            r#"{"type":"room_broadcast","call_id":"c2","room":"r1","topic":"ping"}"#,
        )
        .expect("room_broadcast without data must deserialize");
        assert!(matches!(bare, TsMessage::RoomBroadcast(m) if m.data.is_null()));

        // Both route by call_id like every other message.
        let m: TsMessage =
            serde_json::from_str(r#"{"type":"llm_stream","call_id":"cX","request":{}}"#).unwrap();
        assert_eq!(m.call_id(), Some("cX"));
    }

    #[test]
    fn vector_search_and_llm_embed_parse_from_ts() {
        // Exact wire names the TS runtime emits — a serde rename drift
        // here silently breaks ctx.db.vectorSearch / ctx.llm.embed.
        let vs: TsMessage = serde_json::from_str(
            r#"{"type":"db","call_id":"c1","op_id":"c1#1","op":"vector_search","entity":"Doc","data":{"field":"embedding","vector":[1.0,0.0],"limit":5}}"#,
        )
        .expect("vector_search db op must deserialize");
        match vs {
            TsMessage::Db(m) => {
                assert_eq!(m.op, DbOp::VectorSearch);
                assert_eq!(m.entity, "Doc");
                assert!(m.data.unwrap().get("vector").is_some());
            }
            other => panic!("expected Db, got {other:?}"),
        }

        let embed: TsMessage = serde_json::from_str(
            r#"{"type":"llm_embed","call_id":"c2","op_id":"c2#1","request":{"input":["hello"],"model":null}}"#,
        )
        .expect("llm_embed must deserialize");
        match embed {
            TsMessage::LlmEmbed(m) => {
                assert_eq!(m.call_id, "c2");
                assert_eq!(m.op_id.as_deref(), Some("c2#1"));
                assert!(m.request.get("input").is_some());
            }
            other => panic!("expected LlmEmbed, got {other:?}"),
        }
    }

    /// `llm_event` is fire-and-forget: the TS dispatcher keys it by
    /// op_id and must NOT mistake it for the terminal `result`.
    #[test]
    fn llm_event_serializes_with_op_id() {
        let msg = LlmEventMessage::new(
            "c1".into(),
            Some("c1#2".into()),
            serde_json::json!({"type": "text_delta", "text": "hi"}),
        );
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"llm_event\""), "got {json}");
        assert!(json.contains("\"op_id\":\"c1#2\""), "got {json}");
        assert!(json.contains("\"text_delta\""), "got {json}");

        // No op_id → the field is omitted rather than sent as null, so
        // the TS side's `op_id ?? call_id` fallback engages.
        let bare = LlmEventMessage::new("c1".into(), None, serde_json::json!({}));
        assert!(!serde_json::to_string(&bare).unwrap().contains("op_id"));
    }

    #[test]
    fn call_message_serializes() {
        let msg = CallMessage::new(
            "c1".into(),
            "placeBid".into(),
            FnType::Mutation,
            serde_json::json!({"lotId": "lot_1", "amount": 100}),
            AuthInfo {
                user_id: Some("user_1".into()),
                is_admin: false,
                tenant_id: None,
                roles: Vec::new(),
                is_guest: false,
                elevated: false,
            },
        );
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"call\""));
        assert!(json.contains("\"fn_type\":\"mutation\""));
    }

    #[test]
    fn ts_message_deserializes_db_op() {
        let json = r#"{"type":"db","call_id":"c1","op":"get","entity":"Lot","id":"lot_1"}"#;
        let msg: TsMessage = serde_json::from_str(json).unwrap();
        match msg {
            TsMessage::Db(db) => {
                assert_eq!(db.call_id, "c1");
                assert_eq!(db.op, DbOp::Get);
                assert_eq!(db.entity, "Lot");
                assert_eq!(db.id.as_deref(), Some("lot_1"));
            }
            _ => panic!("expected Db message"),
        }
    }

    #[test]
    fn ts_message_deserializes_auth_op() {
        // Exactly what runtime.ts sends for ctx.auth.providerToken.
        let json = r#"{"type":"auth_op","call_id":"c1","op":"provider_token","provider":"stack0","user_id":null}"#;
        match serde_json::from_str::<TsMessage>(json).unwrap() {
            TsMessage::AuthOp(m) => {
                assert_eq!(m.call_id, "c1");
                assert_eq!(m.op, "provider_token");
                assert_eq!(m.provider.as_deref(), Some("stack0"));
                assert!(m.user_id.is_none());
                assert!(m.token.is_none());
            }
            _ => panic!("expected AuthOp message"),
        }
        let json = r#"{"type":"auth_op","call_id":"c2","op":"verify_oidc_token","token":"tok"}"#;
        let msg = serde_json::from_str::<TsMessage>(json).unwrap();
        assert_eq!(msg.call_id(), Some("c2"));
        match msg {
            TsMessage::AuthOp(m) => assert_eq!(m.token.as_deref(), Some("tok")),
            _ => panic!("expected AuthOp message"),
        }
    }

    #[test]
    fn ts_message_deserializes_stream() {
        let json = r#"{"type":"stream","call_id":"c1","data":"hello"}"#;
        let msg: TsMessage = serde_json::from_str(json).unwrap();
        match msg {
            TsMessage::Stream(s) => {
                assert_eq!(s.data, "hello");
                assert!(s.event.is_none());
            }
            _ => panic!("expected Stream message"),
        }
    }

    #[test]
    fn ts_message_deserializes_return() {
        let json = r#"{"type":"return","call_id":"c1","value":{"ok":true}}"#;
        let msg: TsMessage = serde_json::from_str(json).unwrap();
        match msg {
            TsMessage::Return(r) => {
                assert_eq!(r.value, serde_json::json!({"ok": true}));
            }
            _ => panic!("expected Return message"),
        }
    }

    #[test]
    fn ts_message_deserializes_schedule() {
        let json = r#"{"type":"schedule","call_id":"c1","fn_name":"closeLot","args":{"lotId":"x"},"delay_ms":5000}"#;
        let msg: TsMessage = serde_json::from_str(json).unwrap();
        match msg {
            TsMessage::Schedule(s) => {
                assert_eq!(s.fn_name, "closeLot");
                assert_eq!(s.delay_ms, Some(5000));
            }
            _ => panic!("expected Schedule message"),
        }
    }

    #[test]
    fn db_result_ok() {
        let msg = DbResultMessage::ok_with_op("c1".into(), None, serde_json::json!({"id": "x"}));
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"result\""));
        assert!(!json.contains("\"error\""));
    }

    #[test]
    fn db_result_err() {
        let msg = DbResultMessage::err_with_op("c1".into(), None, "NOT_FOUND", "not found");
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"error\""));
        assert!(!json.contains("\"data\""));
    }

    #[test]
    fn send_email_old_frame_still_deserializes() {
        // Frames from TS runtimes predating html/attachments carry only
        // to/subject/body — `#[serde(default)]` must keep them parsing.
        let json =
            r#"{"type":"send_email","call_id":"c1","to":"u@t.com","subject":"s","body":"b"}"#;
        let msg: TsMessage = serde_json::from_str(json).unwrap();
        match msg {
            TsMessage::SendEmail(m) => {
                assert_eq!(m.to, "u@t.com");
                assert_eq!(m.html, None);
                assert!(m.attachments.is_empty());
            }
            _ => panic!("expected SendEmail message"),
        }
    }

    #[test]
    fn send_email_options_frame_deserializes_with_verbatim_content_type() {
        let json = r#"{"type":"send_email","call_id":"c1","to":"u@t.com","subject":"s","body":"b","html":"<p>x</p>","attachments":[{"filename":"invite.ics","content_type":"text/calendar; method=REQUEST","content":"QUJD"}]}"#;
        let msg: TsMessage = serde_json::from_str(json).unwrap();
        match msg {
            TsMessage::SendEmail(m) => {
                assert_eq!(m.html.as_deref(), Some("<p>x</p>"));
                assert_eq!(m.attachments.len(), 1);
                assert_eq!(
                    m.attachments[0].content_type,
                    "text/calendar; method=REQUEST"
                );
            }
            _ => panic!("expected SendEmail message"),
        }
    }
}
