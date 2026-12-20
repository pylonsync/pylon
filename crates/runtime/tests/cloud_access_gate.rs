//! The org-only access gate (`PYLON_CLOUD_ACCESS=org`) end to end: the real
//! request loop, a stub control plane on a local port, and raw HTTP.
//!
//! Each group checks one way around the gate:
//!
//! 1. Every route family, and random paths, refuse every bad credential.
//!    The route table is checked against the source, so a new route literal
//!    fails `route_table_matches_the_source` until it is listed here.
//! 2. The same with a `*.fly.dev` Host and a spoofed `X-Forwarded-Host`.
//! 3. The side listeners (port+1, +2, +3 and WebTransport) do not start.
//! 4. The routes that stay open do only what they say.
//! 5. The sign-in callback: state, redeem errors, open redirects.
//! 6. Revocation closes open WebSockets, fn SSE calls and resumed fn
//!    streams, and the relay token lives at most two minutes.
//! 7. A member list that never loaded, or went stale, denies.
//! 8. The boot refuses an incomplete configuration (also unit-tested in
//!    `cloud_access.rs`).
//! 9. What the Apple form_post callback gives a non-member (an app session)
//!    gets no app bytes.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pylon_functions::protocol::FnType;
use pylon_functions::registry::{FnAuthMode, FnDef};
use pylon_kernel::AppManifest;
use pylon_runtime::cloud_access::{
    CloudAccess, CloudAccessConfig, Denial, ACCESS_COOKIE, STATE_COOKIE,
};
use pylon_runtime::Runtime;

const PROJECT: &str = "proj_1";
const TOKEN: &str = "project-token";
const SECRET: &str = "test-cloud-access-secret-0123456789abcdef";
const ADMIN_TOKEN: &str = "admin-token-for-gate-tests";
const METRICS_TOKEN: &str = "metrics-token-for-gate-tests";
const CONNECTIONS_TOKEN: &str = "connections-token-for-gate-tests-0123456789";
const DEV_FILE_TOKEN: &str = "dev-file-token-for-gate-tests";
const RELAY_SECRET: &str = "relay-secret-for-gate-tests-0123456789abcdef";
const APP_ORIGIN: &str = "https://acme.stack0.app";
/// `PYLON_CANONICAL_HOST`. Its `www.` sibling redirects to it.
const CANONICAL_HOST: &str = "acme-canonical.example.com";
/// The UDP port WebTransport would bind.
const WT_PORT: u16 = 30_977;
const REQUIRED_BODY: &str = r#"{"error":{"code":"CLOUD_ACCESS_REQUIRED","message":"Sign in to Stack0 Cloud with an account in the organization that owns this app."}}"#;

/// Every route literal in the routing source. See
/// `route_table_matches_the_source`.
const ROUTE_TABLE: &[&str] = &[
    "/.well-known/",
    "/.well-known/openid-configuration",
    "//",
    "/Users",
    "/_pylon/build/",
    "/_pylon/connections",
    "/_pylon/connections/",
    "/_pylon/dev/diagnostics",
    "/_pylon/dev/files/",
    "/_pylon/dev/git/",
    "/_pylon/dev/git/commit",
    "/_pylon/dev/git/sync",
    "/_pylon/dev/live",
    "/_pylon/dev/render",
    "/_pylon/image",
    "/_pylon/og",
    "/_pylon/review-loader.js",
    "/_pylon/review.js",
    "/_pylon/review/notes",
    "/_pylon/review/shots",
    "/_pylon/shard/webtransport",
    "/_pylon/shards/op",
    "/_pylon/version",
    "/accept",
    "/admin/",
    "/admin/changes/stream",
    "/admin/entities",
    "/admin/entities/",
    "/admin/fn/",
    "/admin/fn/traces",
    "/admin/health",
    "/admin/jobs",
    "/admin/jobs/",
    "/admin/jobs/dead",
    "/admin/jobs/stats",
    "/admin/logs/",
    "/admin/logs/tail",
    "/admin/operators",
    "/admin/operators/",
    "/admin/studio-ticket",
    "/admin/workflows",
    "/admin/workflows/",
    "/admin/workflows/definitions",
    "/api",
    "/api/",
    "/api/__test__/reset",
    "/api/actions/",
    "/api/admin/",
    "/api/admin/audit",
    "/api/admin/auth/",
    "/api/admin/encryption",
    "/api/admin/encryption/rotate",
    "/api/admin/ops/",
    "/api/admin/retention/run",
    "/api/admin/users/",
    "/api/aggregate/",
    "/api/ai/complete",
    "/api/ai/stream",
    "/api/auth/",
    "/api/auth/account",
    "/api/auth/anonymous",
    "/api/auth/api-keys",
    "/api/auth/api-keys/",
    "/api/auth/audit",
    "/api/auth/audit/tenant",
    "/api/auth/callback/",
    "/api/auth/email/change/confirm",
    "/api/auth/email/change/request",
    "/api/auth/email/send-verification",
    "/api/auth/email/verify",
    "/api/auth/federated/",
    "/api/auth/guest",
    "/api/auth/handoff",
    "/api/auth/invites/",
    "/api/auth/invites/by-id/",
    "/api/auth/invites/mine",
    "/api/auth/jwt",
    "/api/auth/login/",
    "/api/auth/magic-link/send",
    "/api/auth/magic-link/verify",
    "/api/auth/magic/send",
    "/api/auth/magic/verify",
    "/api/auth/me",
    "/api/auth/native-session",
    "/api/auth/native/",
    "/api/auth/native/steam",
    "/api/auth/oauth/refresh/",
    "/api/auth/orgs",
    "/api/auth/orgs/",
    "/api/auth/orgs/refresh",
    "/api/auth/passkey/keys",
    "/api/auth/passkey/keys/",
    "/api/auth/passkey/login/begin",
    "/api/auth/passkey/login/finish",
    "/api/auth/passkey/register/begin",
    "/api/auth/passkey/register/finish",
    "/api/auth/password/change",
    "/api/auth/password/login",
    "/api/auth/password/register",
    "/api/auth/password/reset/complete",
    "/api/auth/password/reset/request",
    "/api/auth/phone/send-code",
    "/api/auth/phone/verify",
    "/api/auth/providers",
    "/api/auth/refresh",
    "/api/auth/select-org",
    "/api/auth/session",
    "/api/auth/sessions",
    "/api/auth/sessions/trusted-mint",
    "/api/auth/siwe/nonce",
    "/api/auth/siwe/verify",
    "/api/auth/sso/discover",
    "/api/auth/totp/backup-codes/regenerate",
    "/api/auth/totp/disable",
    "/api/auth/totp/enroll",
    "/api/auth/totp/verify",
    "/api/auth/trusted-devices",
    "/api/auth/trusted-devices/",
    "/api/auth/upgrade",
    "/api/batch",
    "/api/billing/checkout",
    "/api/billing/webhook",
    "/api/cache",
    "/api/cache/",
    "/api/connections/",
    "/api/crdt/",
    "/api/entities/",
    "/api/export",
    "/api/export/",
    "/api/files/",
    "/api/files/confirm",
    "/api/files/init",
    "/api/files/local-put/",
    "/api/files/upload",
    "/api/fn",
    "/api/fn-streams/",
    "/api/fn/",
    "/api/fn/traces",
    "/api/import",
    "/api/jobs",
    "/api/jobs/",
    "/api/jobs/dead",
    "/api/jobs/dead/",
    "/api/jobs/stats",
    "/api/link",
    "/api/llm/complete",
    "/api/lookup/",
    "/api/manifest",
    "/api/openapi.json",
    "/api/pubsub/channels",
    "/api/pubsub/history/",
    "/api/pubsub/publish",
    "/api/query",
    "/api/query/",
    "/api/rooms",
    "/api/rooms/",
    "/api/rooms/broadcast",
    "/api/rooms/heartbeat",
    "/api/rooms/join",
    "/api/rooms/leave",
    "/api/rooms/presence",
    "/api/scheduler",
    "/api/scheduler/trigger/",
    "/api/search/",
    "/api/shards",
    "/api/shards/",
    "/api/sync/pull",
    "/api/sync/push",
    "/api/sync/relay-token",
    "/api/sync/ws",
    "/api/transact",
    "/api/unlink",
    "/api/vector-search/",
    "/api/webhooks/",
    "/api/workflows",
    "/api/workflows/",
    "/api/workflows/definitions",
    "/api/workflows/start",
    "/auth-url",
    "/billing/cancel",
    "/billing/success",
    "/callback",
    "/cancel",
    "/connect",
    "/cursor",
    "/events",
    "/events/",
    "/favicon.ico",
    "/health",
    "/health/",
    "/health/deep",
    "/health/ready",
    "/input",
    "/kick",
    "/login",
    "/manifest.webmanifest",
    "/metrics",
    "/metrics/",
    "/oidc",
    "/oidc/",
    "/oidc/authorize",
    "/oidc/jwks",
    "/oidc/revoke",
    "/oidc/token",
    "/oidc/userinfo",
    "/page",
    "/password",
    "/pylon-sw.js",
    "/retry",
    "/saml/acs",
    "/saml/start",
    "/scim/v2/",
    "/shard",
    "/sso/callback",
    "/sso/start",
    "/stop",
    "/studio",
    "/studio/",
    "/studio/enter",
    "/studio/extensions.js",
    "/studio/login",
    "/studio/logout",
];

// ---------------------------------------------------------------------------
// Stub control plane
// ---------------------------------------------------------------------------

#[derive(Default)]
struct StubState {
    /// (user id, revokedAfter)
    members: Vec<(String, Option<i64>)>,
    /// Answer the member list with 500.
    fail: bool,
    /// code -> (user id, host)
    codes: HashMap<String, (String, String)>,
    /// The Cloud user `/app-access` signs in.
    signed_in: Option<String>,
    /// Redeem answers with another project id.
    wrong_project: bool,
    member_pulls: usize,
    /// Member list requests received, failed ones included.
    member_requests: usize,
    /// Delays for the next member list answers, in order. The list is read
    /// when the request arrives, before the delay.
    member_delays: std::collections::VecDeque<Duration>,
}

struct Stub {
    port: u16,
    state: Arc<Mutex<StubState>>,
}

impl Stub {
    fn start(members: &[&str]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(StubState {
            members: members.iter().map(|m| (m.to_string(), None)).collect(),
            ..Default::default()
        }));
        let st = Arc::clone(&state);
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let st = Arc::clone(&st);
                std::thread::spawn(move || stub_handle(conn, &st));
            }
        });
        Self { port, state }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn set_members(&self, members: &[(&str, Option<i64>)]) {
        self.state.lock().unwrap().members =
            members.iter().map(|(u, r)| (u.to_string(), *r)).collect();
    }

    fn pulls(&self) -> usize {
        self.state.lock().unwrap().member_pulls
    }

    fn issue_code(&self, user: &str, host: &str) -> String {
        let code = format!("code-{}", pylon_runtime::cloud_access::new_nonce());
        self.state
            .lock()
            .unwrap()
            .codes
            .insert(code.clone(), (user.to_string(), host.to_string()));
        code
    }
}

fn stub_handle(mut conn: TcpStream, st: &Mutex<StubState>) {
    conn.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        match conn.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let len: usize = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse().ok())?
        })
        .unwrap_or(0);
    while buf.len() < head_end + len {
        match conn.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let body = String::from_utf8_lossy(&buf[head_end..]).to_string();
    let first = head.lines().next().unwrap_or("").to_string();
    let target = first.split(' ').nth(1).unwrap_or("").to_string();
    let authed = head
        .lines()
        .any(|l| l.eq_ignore_ascii_case(&format!("authorization: Bearer {TOKEN}")));
    let reply = |conn: &mut TcpStream, status: &str, extra: &str, body: &str| {
        let _ = conn.write_all(
            format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        );
    };
    if target == "/api/fn/listProjectAccessMembers" {
        let mut s = st.lock().unwrap();
        if !authed {
            return reply(&mut conn, "401 Unauthorized", "", "{}");
        }
        s.member_requests += 1;
        let delay = s.member_delays.pop_front().unwrap_or_default();
        let answer = if s.fail {
            None
        } else {
            s.member_pulls += 1;
            let user_ids: Vec<&str> = s.members.iter().map(|(u, _)| u.as_str()).collect();
            let revoked_after: serde_json::Map<String, serde_json::Value> = s
                .members
                .iter()
                .filter_map(|(u, r)| r.map(|r| (u.clone(), r.into())))
                .collect();
            Some(
                serde_json::json!({ "userIds": user_ids, "revokedAfter": revoked_after })
                    .to_string(),
            )
        };
        drop(s);
        std::thread::sleep(delay);
        return match answer {
            Some(body) => reply(&mut conn, "200 OK", "", &body),
            None => reply(&mut conn, "500 Internal Server Error", "", "{}"),
        };
    }
    if target == "/api/fn/redeemAppAccessCode" {
        if !authed {
            return reply(&mut conn, "401 Unauthorized", "", "{}");
        }
        let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        let code = v["code"].as_str().unwrap_or("");
        let host = v["host"].as_str().unwrap_or("");
        let mut s = st.lock().unwrap();
        // Single use: the code is gone after the first try.
        return match s.codes.remove(code) {
            Some((user, h)) if h == host => {
                let project = if s.wrong_project {
                    "proj_other"
                } else {
                    PROJECT
                };
                reply(
                    &mut conn,
                    "200 OK",
                    "",
                    &serde_json::json!({"userId": user, "projectId": project}).to_string(),
                )
            }
            _ => reply(
                &mut conn,
                "400 Bad Request",
                "",
                r#"{"error":"invalid code"}"#,
            ),
        };
    }
    if let Some(query) = target.strip_prefix("/app-access?") {
        let q: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        let user = st.lock().unwrap().signed_in.clone();
        let Some(user) = user else {
            return reply(&mut conn, "403 Forbidden", "", "{}");
        };
        let host = q.get("host").cloned().unwrap_or_default();
        if q.get("project").map(String::as_str) != Some(PROJECT) || !q.contains_key("next") {
            return reply(&mut conn, "400 Bad Request", "", "{}");
        }
        let code = format!("code-{}", pylon_runtime::cloud_access::new_nonce());
        st.lock()
            .unwrap()
            .codes
            .insert(code.clone(), (user, host.clone()));
        let location = format!(
            "http://{host}/_pylon/cloud-access/callback?code={code}&state={}",
            q.get("state").cloned().unwrap_or_default()
        );
        return reply(
            &mut conn,
            "302 Found",
            &format!("Location: {location}\r\n"),
            "",
        );
    }
    reply(&mut conn, "404 Not Found", "", "{}")
}

// ---------------------------------------------------------------------------
// The app under test
// ---------------------------------------------------------------------------

struct StubFnOps;

fn def(name: &str, webhook: bool) -> FnDef {
    FnDef {
        name: name.into(),
        fn_type: FnType::Action,
        args_schema: None,
        internal: false,
        auth: FnAuthMode::Public,
        timeout_secs: None,
        webhook,
    }
}

fn trace(name: &str) -> pylon_functions::trace::FnTrace {
    pylon_functions::trace::FnTrace {
        call_id: "stub".into(),
        fn_name: name.into(),
        fn_type: FnType::Action,
        user_id: None,
        started_at: 0,
        duration_ms: 0.0,
        outcome: pylon_functions::trace::FnOutcome::Ok { value: None },
        ops: vec![],
        ops_omitted: 0,
        schedules_omitted: 0,
        stream_bytes: 0,
        stream_chunks: 0,
        schedules: vec![],
    }
}

/// What an app route answers when it runs: a gate response never has it.
const APP_BYTES: &str = "APP-BYTES-7f3e";

impl pylon_router::FnOps for StubFnOps {
    fn get_fn(&self, name: &str) -> Option<FnDef> {
        match name {
            "hookFn" => Some(def(name, true)),
            "plainFn" | "foreverFn" => Some(def(name, false)),
            _ => None,
        }
    }

    fn list_fns(&self) -> Vec<FnDef> {
        vec![]
    }

    fn call(
        &self,
        fn_name: &str,
        _args: serde_json::Value,
        _auth: pylon_functions::protocol::AuthInfo,
        mut on_stream: Option<pylon_functions::runner::StreamCallback>,
        _request: Option<pylon_functions::protocol::RequestInfo>,
        _stream_id: Option<String>,
    ) -> Result<
        (serde_json::Value, pylon_functions::trace::FnTrace),
        pylon_functions::runner::FnCallError,
    > {
        if fn_name == "foreverFn" {
            if let Some(cb) = on_stream.as_mut() {
                for _ in 0..200 {
                    cb(pylon_functions::runner::StreamEvent::Chunk(
                        pylon_functions::runner::StreamChunk {
                            data: APP_BYTES,
                            event: None,
                        },
                    ));
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
        Ok((serde_json::json!({ "app": APP_BYTES }), trace(fn_name)))
    }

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
        _headers: HashMap<String, String>,
        _cookies: HashMap<String, String>,
        _auth: pylon_functions::protocol::AuthInfo,
        _on_response_start: Option<pylon_functions::runner::ResponseStartCallback>,
        _on_chunk: pylon_functions::runner::ByteStreamCallback,
    ) -> Result<(), pylon_functions::runner::FnCallError> {
        Err(pylon_functions::runner::FnCallError {
            code: "STUB".into(),
            message: "no forms".into(),
        })
    }

    fn recent_traces(&self, _limit: usize) -> Vec<pylon_functions::trace::FnTrace> {
        vec![]
    }
}

fn manifest() -> AppManifest {
    AppManifest {
        required_env: Vec::new(),
        build: Default::default(),
        shards: Vec::new(),
        services: Vec::new(),
        offline: None,
        manifest_version: 1,
        name: "cloud-access-gate".into(),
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

fn available_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(31_000);
    for _ in 0..200 {
        let base = NEXT.fetch_add(4, Ordering::Relaxed);
        if (0..4).all(|off| pylon_runtime::listen::port_is_free(base + off)) {
            return base;
        }
    }
    panic!("no free 4-port block");
}

fn config(stub: &Stub) -> CloudAccessConfig {
    CloudAccessConfig {
        cloud_url: stub.url(),
        project_id: PROJECT.into(),
        project_token: TOKEN.into(),
        secret: SECRET.into(),
        previous_secret: None,
        public_url: Some(APP_ORIGIN.into()),
        refresh_interval: Duration::from_millis(100),
        retry_interval: Duration::from_millis(50),
        max_staleness: Duration::from_secs(600),
        cookie_ttl: Duration::from_secs(12 * 3600),
    }
}

/// Start a gated server. Waits until it serves and, when `wait_ready`, until
/// the first member list loaded.
fn start_gated(cfg: CloudAccessConfig, wait_ready: bool) -> u16 {
    start_gated_with(cfg, wait_ready, None)
}

fn start_gated_with(
    cfg: CloudAccessConfig,
    wait_ready: bool,
    shard_registry: Option<Arc<dyn pylon_realtime::DynShardRegistry>>,
) -> u16 {
    static ENV: std::sync::Once = std::sync::Once::new();
    ENV.call_once(|| unsafe {
        // Production mode, as on Cloud. Set once, before any server starts.
        std::env::remove_var("PYLON_DEV_MODE");
        std::env::set_var("PYLON_CORS_ORIGIN", APP_ORIGIN);
        std::env::set_var("PYLON_ADMIN_TOKEN", ADMIN_TOKEN);
        std::env::set_var("PYLON_METRICS_TOKEN", METRICS_TOKEN);
        std::env::set_var("PYLON_CONNECTIONS_TOKEN", CONNECTIONS_TOKEN);
        std::env::set_var("PYLON_DEV_FILE_API_TOKEN", DEV_FILE_TOKEN);
        // The test runtime is in memory; production refuses that for
        // sessions unless told.
        std::env::set_var("PYLON_SESSION_IN_MEMORY", "1");
        // A sync relay, so /api/sync/relay-token mints. The relay URL is
        // never dialed by these tests.
        std::env::set_var("PYLON_SYNC_RELAY_URL", "https://relay.invalid");
        std::env::set_var("PYLON_SYNC_RELAY_SECRET", RELAY_SECRET);
        std::env::set_var("PYLON_SYNC_RELAY_TOKEN_TTL_SECS", "900");
        // WebTransport for shards. It starts only with a shard registry,
        // which only `side_listeners_do_not_start` passes.
        std::env::set_var("PYLON_WEBTRANSPORT_PORT", WT_PORT.to_string());
        std::env::set_var("PYLON_CANONICAL_HOST", CANONICAL_HOST);
    });
    let port = available_port();
    let rt = Arc::new(Runtime::in_memory(manifest()).unwrap());
    let fn_ops: Arc<dyn pylon_router::FnOps> = Arc::new(StubFnOps);
    std::thread::spawn(move || {
        if let Err(e) = pylon_runtime::server::start_server_for_test_with_cloud_access(
            rt,
            port,
            Some(fn_ops),
            shard_registry,
            cfg,
        ) {
            panic!("server failed: {e}");
        }
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    if wait_ready {
        while Instant::now() < deadline {
            if get(port, "/health/ready", &[]).status == 200 {
                return port;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        panic!("the gated server never became ready on {port}");
    }
    port
}

fn mint(cfg: &CloudAccessConfig, user: &str, iat: i64) -> String {
    CloudAccess::new(cfg.clone()).mint_cookie(user, iat)
}

fn now() -> i64 {
    pylon_runtime::cloud_access::unix_now()
}

// ---------------------------------------------------------------------------
// Raw HTTP
// ---------------------------------------------------------------------------

struct Resp {
    status: u16,
    head: String,
    body: String,
}

impl Resp {
    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }

    fn headers(&self, name: &str) -> Vec<&str> {
        self.head
            .lines()
            .filter_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case(name).then(|| v.trim())
            })
            .collect()
    }

    fn set_cookie(&self, name: &str) -> Option<String> {
        self.headers("Set-Cookie").into_iter().find_map(|c| {
            let (k, rest) = c.split_once('=')?;
            (k == name).then(|| rest.split(';').next().unwrap_or("").to_string())
        })
    }

    /// The sign-in state cookie this response sets, as `name=value`.
    fn state_cookie(&self) -> Option<String> {
        self.headers("Set-Cookie").into_iter().find_map(|c| {
            let pair = c.split(';').next()?;
            let (k, v) = pair.split_once('=')?;
            (k.starts_with(&format!("{STATE_COOKIE}_")) && !v.is_empty()).then(|| pair.to_string())
        })
    }

    /// Whether this response clears the cookie `name`.
    fn clears_cookie(&self, name: &str) -> bool {
        self.headers("Set-Cookie")
            .iter()
            .any(|c| c.starts_with(&format!("{name}=;")) && c.contains("Max-Age=0"))
    }
}

fn dechunk(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(line_end) = rest.windows(2).position(|w| w == b"\r\n") {
        let Ok(size) = usize::from_str_radix(
            std::str::from_utf8(&rest[..line_end]).unwrap_or("0").trim(),
            16,
        ) else {
            break;
        };
        rest = &rest[line_end + 2..];
        if size == 0 || rest.len() < size {
            out.extend_from_slice(&rest[..size.min(rest.len())]);
            break;
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[(size + 2).min(rest.len())..];
    }
    out
}

fn raw(port: u16, request: &[u8]) -> Resp {
    let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(10))).ok();
    s.write_all(request).expect("write");
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    let split = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .unwrap_or(buf.len());
    let head = String::from_utf8_lossy(&buf[..split]).to_string();
    let body_bytes = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        dechunk(&buf[split..])
    } else {
        buf[split..].to_vec()
    };
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Resp {
        status,
        head,
        body: String::from_utf8_lossy(&body_bytes).to_string(),
    }
}

fn request(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Resp {
    let mut req = format!("{method} {path} HTTP/1.1\r\n");
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        req.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    raw(port, req.as_bytes())
}

fn get(port: u16, path: &str, headers: &[(&str, &str)]) -> Resp {
    request(port, "GET", path, headers, "")
}

/// Call the app function `plainFn` with `cookie`. Over SSE, because the
/// stub `FnOps` backs the streaming path (the JSON path needs Bun).
fn call_app(port: u16, cookie: &str) -> Resp {
    request(
        port,
        "POST",
        "/api/fn/plainFn",
        &[
            ("Cookie", cookie),
            ("Origin", APP_ORIGIN),
            ("Accept", "text/event-stream"),
            ("Content-Type", "application/json"),
        ],
        "{}",
    )
}

fn assert_app_answered(r: &Resp, what: &str) {
    assert_eq!(r.status, 200, "{what}: {} {}", r.head, r.body);
    assert!(r.body.contains(APP_BYTES), "{what}: {}", r.body);
}

/// A probe URL for a route literal.
fn probe(literal: &str) -> String {
    if literal.ends_with('/') {
        format!("{literal}x")
    } else {
        literal.to_string()
    }
}

/// Routes the gate leaves open for a credential (group 4 covers them).
fn is_open_route(method: &str, path: &str, credential: &str) -> bool {
    let plain = !path.contains("..") && !path.to_ascii_lowercase().contains("%2e");
    let metrics_read = credential == "metrics token"
        && method == "GET"
        && (path == "/metrics" || path == "/health/deep" || (plain && path.starts_with("/admin/")));
    metrics_read
        || matches!(
            (method, path),
            ("GET", "/health")
                | ("GET", "/health/ready")
                | ("POST", "/_pylon/shards/op")
                | ("POST", "/api/billing/webhook")
        )
}

fn assert_denied(r: &Resp, what: &str) {
    assert_eq!(r.status, 401, "{what}: {} {}", r.head, r.body);
    assert_eq!(r.body, REQUIRED_BODY, "{what}");
    assert!(
        !r.body.contains(APP_BYTES) && !r.head.contains(APP_BYTES),
        "{what}"
    );
    assert!(r.set_cookie(ACCESS_COOKIE).is_none(), "{what}");
}

const WS_HEADERS: &[(&str, &str)] = &[
    ("Upgrade", "websocket"),
    ("Connection", "Upgrade"),
    ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
    ("Sec-WebSocket-Version", "13"),
];

/// The bad credentials of group 1, as extra headers.
fn bad_credentials(cfg: &CloudAccessConfig) -> Vec<(&'static str, Vec<(String, String)>)> {
    let n = now();
    let cookie = |v: String| vec![("Cookie".to_string(), format!("{ACCESS_COOKIE}={v}"))];
    let good = mint(cfg, "member_1", n);
    let (payload, mac) = good.split_once('.').unwrap();
    let mut mac_chars: Vec<char> = mac.chars().collect();
    mac_chars[0] = if mac_chars[0] == 'A' { 'B' } else { 'A' };
    let forged = format!("{payload}.{}", mac_chars.into_iter().collect::<String>());
    let mut other = cfg.clone();
    other.project_id = "proj_other".into();
    vec![
        ("no credential", vec![]),
        ("forged MAC", cookie(forged)),
        (
            "another project",
            cookie(CloudAccess::new(other).mint_cookie("member_1", n)),
        ),
        ("expired", cookie(mint(cfg, "member_1", n - 13 * 3600))),
        (
            "issued before revokedAfter",
            cookie(mint(cfg, "revoked_user", n - 100)),
        ),
        ("removed member", cookie(mint(cfg, "gone_user", n))),
        (
            "app session bearer",
            vec![(
                "Authorization".to_string(),
                "Bearer app-session-token".to_string(),
            )],
        ),
        ("operator token as cookie", cookie(ADMIN_TOKEN.to_string())),
        (
            "metrics token",
            vec![(
                "Authorization".to_string(),
                format!("Bearer {METRICS_TOKEN}"),
            )],
        ),
        (
            "connections token",
            vec![(
                "Authorization".to_string(),
                format!("Bearer {CONNECTIONS_TOKEN}"),
            )],
        ),
        (
            "dev file token",
            vec![(
                "Authorization".to_string(),
                format!("Bearer {DEV_FILE_TOKEN}"),
            )],
        ),
    ]
}

fn gated_server_with_members() -> (Stub, CloudAccessConfig, u16) {
    let stub = Stub::start(&[]);
    stub.set_members(&[("member_1", None), ("revoked_user", Some(now() - 50))]);
    let cfg = config(&stub);
    let port = start_gated(cfg.clone(), true);
    (stub, cfg, port)
}

// ---------------------------------------------------------------------------
// 1. Every route refuses every bad credential
// ---------------------------------------------------------------------------

/// Every route literal, plus paths no route names, as probe URLs.
fn probe_paths() -> Vec<String> {
    let mut paths: Vec<String> = ROUTE_TABLE.iter().map(|l| probe(l)).collect();
    paths.extend(
        [
            "/",
            "/inbox",
            "/x/y/z?q=1",
            "/api/fn/plainFn",
            "/api/fn/hookFn",
            "/api/webhooks/plainFn",
            "/api/fn-streams/abc",
            "/api/sync/relay-token",
            "/health/deep",
            "/health?probe=1",
            "/%2e%2e/admin/entities",
            "/api/../admin/entities",
            "/admin/../api/fn/plainFn",
            "/_pylon/dev/../../api/fn/plainFn",
            "/_pylon/connections/%2e%2e/%2e%2e/api/fn/plainFn",
            "/studio/enter?ticket=abc",
        ]
        .map(String::from),
    );
    paths
}

/// Send every method, a WebSocket upgrade and a page load to every probe
/// path with every bad credential, with `host` as the extra host headers.
/// Each answer must be the gate's, with no app bytes.
fn sweep_routes(port: u16, cfg: &CloudAccessConfig, host: &[(&str, &str)]) {
    let paths = probe_paths();
    let creds = bad_credentials(cfg);
    let cloud_url = cfg.cloud_url.as_str();
    // A page load on a fly.dev host goes to the public URL; on any other
    // host, to Cloud sign-in.
    // The gate reads `Host` only; `X-Forwarded-Host` is client input.
    let effective_host = host
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Host"))
        .map(|(_, v)| v.to_string())
        .unwrap_or_default();
    let page_target = if effective_host.ends_with(".fly.dev") {
        format!("{APP_ORIGIN}/")
    } else {
        format!("{cloud_url}/app-access?")
    };
    std::thread::scope(|scope| {
        for (label, extra) in &creds {
            let paths = &paths;
            let page_target = &page_target;
            scope.spawn(move || {
                let mut base: Vec<(&str, &str)> = host.to_vec();
                base.extend(extra.iter().map(|(k, v)| (k.as_str(), v.as_str())));
                for path in paths {
                    for method in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
                        if is_open_route(method, path, label) {
                            continue;
                        }
                        let mut h = base.clone();
                        h.push(("Origin", APP_ORIGIN));
                        let r = request(port, method, path, &h, "{}");
                        assert_denied(&r, &format!("{host:?} {label}: {method} {path}"));
                    }
                    if is_open_route("GET", path, label) {
                        continue;
                    }
                    // A WebSocket upgrade on every route.
                    let mut h = base.clone();
                    h.extend_from_slice(WS_HEADERS);
                    let r = get(port, path, &h);
                    assert_denied(&r, &format!("{host:?} {label}: upgrade {path}"));
                    // A page load is redirected, with no app bytes.
                    let mut h = base.clone();
                    h.push(("Accept", "text/html"));
                    let r = get(port, path, &h);
                    let what = format!("{host:?} {label}: page {path}");
                    assert_eq!(r.status, 302, "{what}: {}", r.head);
                    let loc = r.header("Location").unwrap_or("");
                    assert!(loc.starts_with(page_target.as_str()), "{what}: {loc}");
                    assert!(r.body.is_empty(), "{what}: {}", r.body);
                    assert!(r.set_cookie(ACCESS_COOKIE).is_none(), "{what}");
                }
            });
        }
    });
}

#[test]
fn every_route_refuses_every_bad_credential() {
    let (_stub, cfg, port) = gated_server_with_members();
    sweep_routes(port, &cfg, &[]);
}

#[test]
fn a_member_cookie_passes_the_gate() {
    let (_stub, cfg, port) = gated_server_with_members();
    let cookie = format!("{ACCESS_COOKIE}={}", mint(&cfg, "member_1", now()));
    let r = call_app(port, &cookie);
    assert_app_answered(&r, "member");
    // No shared cache may store what a member gets.
    let cc = r.header("Cache-Control").unwrap_or("");
    assert!(cc.starts_with("private"), "{cc}");
    assert!(!cc.contains("public") && !cc.contains("s-maxage"), "{cc}");
    // A cookie signed with the right key but for a user the list does not
    // have is refused; checked in group 1. A cookie issued after the
    // revocation time passes.
    let cookie = format!("{ACCESS_COOKIE}={}", mint(&cfg, "revoked_user", now()));
    assert_app_answered(&call_app(port, &cookie), "cookie issued after revokedAfter");
}

// ---------------------------------------------------------------------------
// The route table
// ---------------------------------------------------------------------------

/// Route literals in production code: every string literal that starts
/// with `/` in the routing files, macro arguments included, outside items
/// marked `#[cfg(test)]`. The files are parsed with `syn`.
fn scan_route_literals() -> std::collections::BTreeSet<String> {
    use syn::visit::Visit;

    fn is_cfg_test(attrs: &[syn::Attribute]) -> bool {
        attrs.iter().any(|a| {
            a.path().is_ident("cfg")
                && a.parse_args::<syn::Meta>()
                    .is_ok_and(|m| m.path().is_ident("test"))
        })
    }

    fn is_route_literal(v: &str) -> bool {
        v.len() > 1
            && v.starts_with('/')
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._~:/-".contains(&b))
    }

    #[derive(Default)]
    struct Literals(std::collections::BTreeSet<String>);

    impl Literals {
        fn tokens(&mut self, tokens: proc_macro2::TokenStream) {
            for tree in tokens {
                match tree {
                    proc_macro2::TokenTree::Group(g) => self.tokens(g.stream()),
                    proc_macro2::TokenTree::Literal(lit) => {
                        if let Ok(s) = syn::parse_str::<syn::LitStr>(&lit.to_string()) {
                            self.add(&s.value());
                        }
                    }
                    _ => {}
                }
            }
        }

        fn add(&mut self, v: &str) {
            if is_route_literal(v) {
                self.0.insert(v.to_string());
            }
        }
    }

    impl<'ast> Visit<'ast> for Literals {
        fn visit_item(&mut self, item: &'ast syn::Item) {
            let attrs: &[syn::Attribute] = match item {
                syn::Item::Mod(m) => &m.attrs,
                syn::Item::Fn(f) => &f.attrs,
                syn::Item::Impl(i) => &i.attrs,
                syn::Item::Const(c) => &c.attrs,
                syn::Item::Static(s) => &s.attrs,
                syn::Item::Struct(s) => &s.attrs,
                syn::Item::Enum(e) => &e.attrs,
                syn::Item::Use(u) => &u.attrs,
                _ => &[],
            };
            if !is_cfg_test(attrs) {
                syn::visit::visit_item(self, item);
            }
        }

        fn visit_lit_str(&mut self, lit: &'ast syn::LitStr) {
            self.add(&lit.value());
        }

        fn visit_macro(&mut self, mac: &'ast syn::Macro) {
            self.tokens(mac.tokens.clone());
        }
    }

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let crates = root.parent().unwrap();
    let mut files = Vec::new();
    for dir in [
        crates.join("runtime/src/server/routes"),
        crates.join("runtime/src/server"),
        crates.join("runtime/src/frontend"),
        crates.join("router/src/routes"),
    ] {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let p = entry.unwrap().path();
            if p.extension().is_some_and(|e| e == "rs") {
                files.push(p);
            }
        }
    }
    for f in [
        "runtime/src/server.rs",
        "runtime/src/frontend.rs",
        "runtime/src/shard_route.rs",
        "router/src/lib.rs",
    ] {
        files.push(crates.join(f));
    }
    let mut found = Literals::default();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        let parsed = syn::parse_file(&text)
            .unwrap_or_else(|e| panic!("{} does not parse: {e}", file.display()));
        found.visit_file(&parsed);
    }
    found.0
}

#[test]
fn route_table_matches_the_source() {
    let found = scan_route_literals();
    let table: std::collections::BTreeSet<String> =
        ROUTE_TABLE.iter().map(|s| s.to_string()).collect();
    let missing: Vec<_> = found.difference(&table).collect();
    let stale: Vec<_> = table.difference(&found).collect();
    assert!(
        missing.is_empty() && stale.is_empty(),
        "The routing source and ROUTE_TABLE in tests/cloud_access_gate.rs differ.\n\
         Add these to ROUTE_TABLE (the gate test then probes them): {missing:?}\n\
         Remove these from ROUTE_TABLE: {stale:?}"
    );
}

// ---------------------------------------------------------------------------
// 2. Host variants
// ---------------------------------------------------------------------------

#[test]
fn fly_dev_host_and_spoofed_forwarded_host_are_gated() {
    let (_stub, cfg, port) = gated_server_with_members();
    for host in [
        vec![("Host", "pylon-acme.fly.dev")],
        vec![
            ("Host", "pylon-acme.fly.dev"),
            ("X-Forwarded-Host", "acme.stack0.app"),
        ],
        vec![
            ("Host", "evil.example"),
            ("X-Forwarded-Host", "pylon-acme.fly.dev"),
        ],
        vec![("Host", "acme.stack0.app")],
    ] {
        sweep_routes(port, &cfg, &host);
    }
    // A page load on the fly.dev host goes to the public URL, not to a
    // sign-in for the fly.dev host.
    let r = get(
        port,
        "/inbox?a=1",
        &[("Host", "pylon-acme.fly.dev"), ("Accept", "text/html")],
    );
    assert_eq!(r.status, 302);
    assert_eq!(
        r.header("Location"),
        Some("https://acme.stack0.app/inbox?a=1")
    );
    assert!(r.body.is_empty());
    // On the public host, a page load goes to Cloud sign-in for that host.
    let r = get(
        port,
        "/inbox",
        &[("Host", "acme.stack0.app"), ("Accept", "text/html")],
    );
    assert_eq!(r.status, 302);
    let loc = r.header("Location").unwrap();
    assert!(
        loc.starts_with(&format!("{}/app-access?", cfg.cloud_url)),
        "{loc}"
    );
    assert!(loc.contains("host=acme.stack0.app"), "{loc}");
    assert!(loc.contains("project=proj_1"), "{loc}");
    assert!(loc.contains("next=%2Finbox"), "{loc}");
    // A forwarded host changes neither the sign-in host nor the fly.dev
    // check: the gate reads `Host`.
    let r = get(
        port,
        "/inbox",
        &[
            ("Host", "acme.stack0.app"),
            ("X-Forwarded-Host", "evil.example"),
            ("Accept", "text/html"),
        ],
    );
    let loc = r.header("Location").unwrap();
    assert!(loc.contains("host=acme.stack0.app"), "{loc}");
    assert!(!loc.contains("evil"), "{loc}");
    let r = get(
        port,
        "/inbox",
        &[
            ("Host", "evil.example"),
            ("X-Forwarded-Host", "pylon-acme.fly.dev"),
            ("Accept", "text/html"),
        ],
    );
    let loc = r.header("Location").unwrap();
    assert!(
        loc.starts_with(&format!("{}/app-access?", cfg.cloud_url)),
        "{loc}"
    );
    assert!(loc.contains("host=evil.example"), "{loc}");
}

// ---------------------------------------------------------------------------
// 3. Side listeners
// ---------------------------------------------------------------------------

struct Zone;

impl pylon_realtime::SimState for Zone {
    type Input = i64;
    type Snapshot = String;
    type Error = String;

    fn apply_input(
        &mut self,
        _: &pylon_realtime::SubscriberId,
        _: i64,
        _: Instant,
    ) -> Result<(), String> {
        Ok(())
    }
    fn tick(&mut self, _dt: Duration) {}
    fn snapshot(&self) -> String {
        APP_BYTES.to_string()
    }
}

#[test]
fn side_listeners_do_not_start() {
    let stub = Stub::start(&["member_1"]);
    // A shard registry, so the shard WebSocket port and WebTransport would
    // start without the gate.
    let registry: Arc<pylon_realtime::ShardRegistry<Zone>> =
        Arc::new(pylon_realtime::ShardRegistry::new());
    let port = start_gated_with(config(&stub), true, Some(registry));
    // Give the side listeners the time they would take to bind.
    std::thread::sleep(Duration::from_millis(800));
    assert!(TcpStream::connect(("127.0.0.1", port)).is_ok());
    for off in 1..=3 {
        assert!(
            TcpStream::connect_timeout(
                &format!("127.0.0.1:{}", port + off).parse().unwrap(),
                Duration::from_millis(500)
            )
            .is_err(),
            "port +{off} accepted a connection"
        );
    }
    // WebTransport would hold its UDP port.
    assert!(
        std::net::UdpSocket::bind(("0.0.0.0", WT_PORT)).is_ok(),
        "WebTransport bound UDP {WT_PORT}"
    );
}

// ---------------------------------------------------------------------------
// 4. The routes that stay open
// ---------------------------------------------------------------------------

#[test]
fn open_routes_do_only_what_they_say() {
    let (_stub, _cfg, port) = gated_server_with_members();

    assert_eq!(get(port, "/health", &[]).status, 200);
    assert_eq!(get(port, "/health/ready", &[]).status, 200);
    assert_denied(&get(port, "/health/deep", &[]), "/health/deep");

    // The admin token opens any route; as a cookie it opens nothing.
    let admin = format!("Bearer {ADMIN_TOKEN}");
    let r = request(
        port,
        "POST",
        "/api/fn/plainFn",
        &[
            ("Authorization", &admin),
            ("Origin", APP_ORIGIN),
            ("Accept", "text/event-stream"),
            ("Content-Type", "application/json"),
        ],
        "{}",
    );
    assert_app_answered(&r, "admin bearer");
    assert_denied(
        &call_app(port, &format!("{ACCESS_COOKIE}={ADMIN_TOKEN}")),
        "admin token as a cookie",
    );
    // The metrics token opens GET /metrics and GET /admin/*, nothing else.
    let metrics = format!("Bearer {METRICS_TOKEN}");
    let r = get(port, "/metrics", &[("Authorization", &metrics)]);
    assert_eq!(r.status, 200, "{}", r.head);
    assert_ne!(
        get(port, "/admin/entities", &[("Authorization", &metrics)]).body,
        REQUIRED_BODY
    );
    // The control plane's deep probe sends the metrics token.
    let r = get(port, "/health/deep", &[("Authorization", &metrics)]);
    assert_ne!(r.body, REQUIRED_BODY, "{} {}", r.head, r.body);
    assert_ne!(r.status, 401, "{} {}", r.head, r.body);
    assert_denied(
        &get(port, "/", &[("Authorization", &metrics)]),
        "metrics on /",
    );
    // A path that leaves /admin/ is not an admin route.
    for path in ["/admin/../inbox", "/admin/%2e%2e/inbox", "/admin//inbox"] {
        assert_denied(
            &get(port, path, &[("Authorization", &metrics)]),
            &format!("metrics on {path}"),
        );
        let r = get(
            port,
            path,
            &[("Authorization", &metrics), ("Accept", "text/html")],
        );
        assert_eq!(r.status, 302, "metrics page {path}: {}", r.head);
        assert!(r.body.is_empty());
    }
    assert_denied(
        &request(
            port,
            "POST",
            "/admin/operators",
            &[("Authorization", &metrics)],
            "{}",
        ),
        "metrics on a write",
    );

    // No other token is an operator credential, on the routes that take
    // it or anywhere else.
    for (token, path) in [
        (CONNECTIONS_TOKEN, "/_pylon/connections"),
        (DEV_FILE_TOKEN, "/_pylon/dev/diagnostics"),
        (DEV_FILE_TOKEN, "/inbox"),
    ] {
        let bearer = format!("Bearer {token}");
        assert_denied(
            &get(
                port,
                path,
                &[("Authorization", &bearer), ("X-Pylon-Design", "1")],
            ),
            &format!("{token} on {path}"),
        );
    }

    // Only an action marked `webhook: true` is reachable, and only through
    // /api/webhooks.
    let r = request(
        port,
        "POST",
        "/api/webhooks/hookFn",
        &[("Content-Type", "application/json")],
        "{}",
    );
    assert_app_answered(&r, "webhook: true action");
    assert_denied(
        &request(port, "POST", "/api/webhooks/plainFn", &[], "{}"),
        "unmarked action",
    );
    assert_denied(
        &request(
            port,
            "POST",
            "/api/fn/hookFn",
            &[("Origin", APP_ORIGIN)],
            "{}",
        ),
        "webhook action through /api/fn",
    );
    assert_denied(
        &request(port, "POST", "/api/webhooks/nope", &[], "{}"),
        "unknown action",
    );

    // Signed machine calls and Stripe reach their handlers, which check the
    // signature themselves.
    let r = request(port, "POST", "/_pylon/shards/op", &[], "{}");
    assert_ne!(r.body, REQUIRED_BODY);
    assert!(!r.body.contains(APP_BYTES));
    let r = request(port, "POST", "/api/billing/webhook", &[], "{}");
    assert_ne!(r.body, REQUIRED_BODY);
    assert!(!r.body.contains(APP_BYTES));

    // A preflight gets headers only.
    let r = request(
        port,
        "OPTIONS",
        "/api/fn/plainFn",
        &[("Origin", APP_ORIGIN)],
        "",
    );
    assert_eq!(r.status, 204);
    assert!(r.body.is_empty());
}

#[test]
fn apple_form_post_reaches_only_the_callback() {
    let (_stub, _cfg, port) = gated_server_with_members();
    // The JSON variant (the SDK flow) and GET stay gated.
    assert_denied(
        &request(
            port,
            "POST",
            "/api/auth/callback/apple",
            &[("Content-Type", "application/json")],
            r#"{"state":"x","code":"y"}"#,
        ),
        "apple JSON",
    );
    assert_denied(&get(port, "/api/auth/callback/apple", &[]), "apple GET");

    // A non-member completes the form_post: it reaches the auth handler.
    let r = request(
        port,
        "POST",
        "/api/auth/callback/apple",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        "state=s&code=c",
    );
    assert_ne!(r.body, REQUIRED_BODY, "{} {}", r.head, r.body);
    assert!(!r.body.contains(APP_BYTES));
    // Whatever it set and wherever it sends the browser, the next request
    // carries no access cookie and gets no app bytes.
    let app_cookies: Vec<String> = r
        .headers("Set-Cookie")
        .iter()
        .map(|c| c.split(';').next().unwrap_or("").to_string())
        .collect();
    assert!(app_cookies.iter().all(|c| !c.starts_with(ACCESS_COOKIE)));
    let target = r.header("Location").unwrap_or("/").to_string();
    let target = if target.starts_with('/') {
        target
    } else {
        "/".into()
    };
    let cookie = app_cookies.join("; ");
    let page = get(
        port,
        &target,
        &[("Accept", "text/html"), ("Cookie", &cookie)],
    );
    assert_eq!(page.status, 302, "{}", page.head);
    assert!(page.body.is_empty());
    assert_denied(&call_app(port, &cookie), "after the apple callback");
}

/// What a completed Apple callback gives a browser is an app session. A
/// valid app session, as a cookie or a bearer, gets no app bytes without
/// org access, on the redirect target or anywhere else.
#[test]
fn a_valid_app_session_alone_gets_no_app_bytes() {
    let (_stub, cfg, port) = gated_server_with_members();
    let admin = format!("Bearer {ADMIN_TOKEN}");
    let r = request(
        port,
        "POST",
        "/api/auth/session",
        &[
            ("Authorization", &admin),
            ("Content-Type", "application/json"),
        ],
        r#"{"user_id":"app_user"}"#,
    );
    assert_eq!(r.status, 201, "{} {}", r.head, r.body);
    let v: serde_json::Value = serde_json::from_str(&r.body).unwrap();
    let token = v["token"].as_str().unwrap().to_string();
    let session_cookie = format!(
        "{}={token}",
        pylon_auth::CookieConfig::default_name_for(&manifest().name)
    );
    let bearer = format!("Bearer {token}");

    // With org access, the session is valid in the app.
    let access = format!("{ACCESS_COOKIE}={}", mint(&cfg, "member_1", now()));
    let r = get(
        port,
        "/api/auth/me",
        &[("Cookie", &access), ("Authorization", &bearer)],
    );
    assert_eq!(r.status, 200, "{} {}", r.head, r.body);
    assert!(r.body.contains("app_user"), "{}", r.body);

    // Without it, nothing.
    for (label, header) in [
        ("session cookie", ("Cookie", session_cookie.as_str())),
        ("session bearer", ("Authorization", bearer.as_str())),
    ] {
        for path in [
            "/",
            "/api/auth/me",
            "/api/fn/plainFn",
            "/api/sync/relay-token",
        ] {
            for method in ["GET", "POST"] {
                let r = request(port, method, path, &[header, ("Origin", APP_ORIGIN)], "{}");
                assert_denied(&r, &format!("{label}: {method} {path}"));
            }
            let r = get(port, path, &[header, ("Accept", "text/html")]);
            assert_eq!(r.status, 302, "{label}: page {path}: {}", r.head);
            assert!(r.body.is_empty(), "{label}: page {path}");
        }
        let mut h = vec![header];
        h.extend_from_slice(WS_HEADERS);
        assert_denied(&get(port, "/api/sync/ws", &h), &format!("{label}: ws"));
    }
}

// ---------------------------------------------------------------------------
// 5. Callback
// ---------------------------------------------------------------------------

/// Start a sign-in: the page redirect, then the stub control plane's
/// redirect. Returns (state cookie as `name=value`, callback path).
fn begin_sign_in(port: u16, stub: &Stub, path: &str) -> (String, String) {
    let host = format!("127.0.0.1:{port}");
    let r = get(port, path, &[("Accept", "text/html")]);
    assert_eq!(r.status, 302, "{}", r.head);
    let state = r.state_cookie().expect("state cookie");
    let loc = r.header("Location").unwrap().to_string();
    let cp = loc.strip_prefix(&stub.url()).unwrap().to_string();
    let r2 = raw(
        stub.port,
        format!("GET {cp} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes(),
    );
    assert_eq!(r2.status, 302, "{}", r2.head);
    let back = r2.header("Location").unwrap().to_string();
    let callback = back
        .strip_prefix(&format!("http://{host}"))
        .unwrap()
        .to_string();
    (state, callback)
}

#[test]
fn sign_in_flow_sets_the_cookie_and_returns_to_the_page() {
    let (stub, _cfg, port) = gated_server_with_members();
    stub.state.lock().unwrap().signed_in = Some("member_1".into());
    // The page redirect sets a 10-minute state cookie bound to the host.
    let r = get(port, "/inbox?tab=2", &[("Accept", "text/html")]);
    assert_eq!(r.status, 302, "{}", r.head);
    assert!(r.body.is_empty());
    let set = r
        .headers("Set-Cookie")
        .into_iter()
        .find(|c| c.starts_with(&format!("{STATE_COOKIE}_")))
        .expect("state cookie")
        .to_string();
    assert_eq!(STATE_COOKIE, "__Host-pylon_access_state");
    for attr in [
        "Path=/",
        "Secure",
        "HttpOnly",
        "SameSite=Lax",
        "Max-Age=600",
    ] {
        assert!(set.contains(attr), "{set}");
    }
    assert!(!set.to_ascii_lowercase().contains("domain="), "{set}");

    let (state, callback) = begin_sign_in(port, &stub, "/inbox?tab=2");
    let r = get(port, &callback, &[("Cookie", &state)]);
    assert_eq!(r.status, 302, "{} {}", r.head, r.body);
    assert_eq!(r.header("Location"), Some("/inbox?tab=2"));
    let access = r.set_cookie(ACCESS_COOKIE).expect("access cookie");
    let set = r
        .headers("Set-Cookie")
        .into_iter()
        .find(|c| c.starts_with(ACCESS_COOKIE))
        .unwrap()
        .to_string();
    for attr in ["Path=/", "Secure", "HttpOnly", "SameSite=Lax"] {
        assert!(set.contains(attr), "{set}");
    }
    assert!(!set.to_ascii_lowercase().contains("domain="), "{set}");
    // The state cookie is cleared.
    let state_name = state.split('=').next().unwrap();
    assert!(r.clears_cookie(state_name), "{}", r.head);
    // The cookie works.
    assert_app_answered(
        &call_app(port, &format!("{ACCESS_COOKIE}={access}")),
        "signed in",
    );
    // The same callback again: the code is single-use.
    let r = get(port, &callback, &[("Cookie", &state)]);
    assert_eq!(r.status, 400);
    assert!(r.set_cookie(ACCESS_COOKIE).is_none());
}

#[test]
fn callback_refuses_bad_state_codes_and_non_members() {
    let (stub, _cfg, port) = gated_server_with_members();
    stub.state.lock().unwrap().signed_in = Some("member_1".into());

    // No state cookie, and a state cookie from another sign-in.
    let (_state, callback) = begin_sign_in(port, &stub, "/");
    let r = get(port, &callback, &[]);
    assert_eq!(r.status, 400);
    assert!(r.set_cookie(ACCESS_COOKIE).is_none());
    let (_s1, callback1) = begin_sign_in(port, &stub, "/");
    let (s2, _c2) = begin_sign_in(port, &stub, "/");
    let r = get(port, &callback1, &[("Cookie", &s2)]);
    assert_eq!(r.status, 400);
    assert!(r.set_cookie(ACCESS_COOKIE).is_none());

    // An unknown code.
    let (state, callback) = begin_sign_in(port, &stub, "/");
    let state_param = callback.split("state=").nth(1).unwrap();
    let r = get(
        port,
        &format!("/_pylon/cloud-access/callback?code=forged&state={state_param}"),
        &[("Cookie", &state)],
    );
    assert_eq!(r.status, 400);
    assert!(r.set_cookie(ACCESS_COOKIE).is_none());

    // A code the control plane says is for another project.
    stub.state.lock().unwrap().wrong_project = true;
    let (state, callback) = begin_sign_in(port, &stub, "/");
    let r = get(port, &callback, &[("Cookie", &state)]);
    assert_eq!(r.status, 400);
    assert!(r.set_cookie(ACCESS_COOKIE).is_none());
    stub.state.lock().unwrap().wrong_project = false;

    // A Cloud user who is not in the member list.
    stub.state.lock().unwrap().signed_in = Some("stranger".into());
    let (state, callback) = begin_sign_in(port, &stub, "/");
    let r = get(port, &callback, &[("Cookie", &state)]);
    assert_eq!(r.status, 403);
    assert!(r.set_cookie(ACCESS_COOKIE).is_none());
    assert!(!r.body.contains(APP_BYTES));
}

#[test]
fn sign_ins_started_at_once_in_two_tabs_both_complete() {
    let (stub, _cfg, port) = gated_server_with_members();
    stub.state.lock().unwrap().signed_in = Some("member_1".into());
    // Both tabs start before either gets its redirect: the page loads carry
    // the same cookies (none).
    let (s1, callback1) = begin_sign_in(port, &stub, "/one");
    let (s2, callback2) = begin_sign_in(port, &stub, "/two");
    // The browser keeps one value per cookie name, the last one set.
    let mut jar = std::collections::BTreeMap::new();
    for c in [&s1, &s2] {
        let (name, value) = c.split_once('=').unwrap();
        jar.insert(name.to_string(), value.to_string());
    }
    let jar = jar
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    let r = get(port, &callback1, &[("Cookie", &jar)]);
    assert_eq!(r.status, 302, "{} {}", r.head, r.body);
    assert_eq!(r.header("Location"), Some("/one"));
    assert!(
        !r.clears_cookie(s2.split('=').next().unwrap()),
        "{}",
        r.head
    );
    let r = get(port, &callback2, &[("Cookie", &s2)]);
    assert_eq!(r.status, 302, "{} {}", r.head, r.body);
    assert_eq!(r.header("Location"), Some("/two"));
    assert!(r.set_cookie(ACCESS_COOKIE).is_some());
}

#[test]
fn a_member_added_after_the_last_pull_gets_in_at_once() {
    let stub = Stub::start(&["member_1"]);
    let mut cfg = config(&stub);
    // No scheduled pull during the test.
    cfg.refresh_interval = Duration::from_secs(3600);
    let port = start_gated_with(cfg, true, None);
    // The user joins the org after the last pull, then signs in.
    stub.set_members(&[("member_1", None), ("newcomer", None)]);
    stub.state.lock().unwrap().signed_in = Some("newcomer".into());
    let pulls = stub.pulls();
    let (state, callback) = begin_sign_in(port, &stub, "/inbox");
    let r = get(port, &callback, &[("Cookie", &state)]);
    assert_eq!(r.status, 302, "{} {}", r.head, r.body);
    assert_eq!(r.header("Location"), Some("/inbox"));
    let access = r.set_cookie(ACCESS_COOKIE).expect("access cookie");
    assert_eq!(stub.pulls(), pulls + 1, "one pull for the miss");
    assert_app_answered(
        &call_app(port, &format!("{ACCESS_COOKIE}={access}")),
        "newcomer",
    );

    // A Cloud user who is still not a member gets 403 after the pull.
    stub.state.lock().unwrap().signed_in = Some("stranger".into());
    let (state, callback) = begin_sign_in(port, &stub, "/");
    let r = get(port, &callback, &[("Cookie", &state)]);
    assert_eq!(r.status, 403, "{}", r.head);
    assert!(r.set_cookie(ACCESS_COOKIE).is_none());
}

/// Wait until the stub has received `n` member list requests.
fn wait_for_member_requests(stub: &Stub, n: usize) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while stub.state.lock().unwrap().member_requests < n {
        assert!(
            std::time::Instant::now() < deadline,
            "the stub got {} member list requests, not {n}",
            stub.state.lock().unwrap().member_requests
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// An identity for `user` with a cookie issued now.
fn identity_of(access: &CloudAccess, user: &str) -> pylon_runtime::cloud_access::AccessIdentity {
    access
        .verify_cookie(&access.mint_cookie(user, now()), now())
        .unwrap()
}

#[test]
fn a_scheduled_pull_does_not_undo_a_sign_in_refresh() {
    let stub = Stub::start(&["member_1"]);
    let access = Arc::new(CloudAccess::new(config(&stub)));
    // A scheduled pull reads the list, then its answer is slow.
    stub.state
        .lock()
        .unwrap()
        .member_delays
        .push_back(Duration::from_millis(1500));
    let scheduled = {
        let access = Arc::clone(&access);
        std::thread::spawn(move || access.tick())
    };
    wait_for_member_requests(&stub, 1);
    // The user joins after that read, then signs in.
    stub.set_members(&[("member_1", None), ("newcomer", None)]);
    let newcomer = identity_of(&access, "newcomer");
    assert_eq!(
        access.refresh_for_sign_in(&newcomer, now(), std::time::Instant::now()),
        Ok(())
    );
    assert!(scheduled.join().unwrap());
    assert_eq!(
        access.check(&identity_of(&access, "newcomer"), now()),
        Ok(()),
        "the older list replaced the newer one"
    );
}

#[test]
fn sign_ins_at_the_same_time_share_one_failed_pull() {
    let stub = Stub::start(&[]);
    let access = Arc::new(CloudAccess::new(config(&stub)));
    {
        let mut s = stub.state.lock().unwrap();
        s.fail = true;
        s.member_delays.extend([Duration::from_millis(500); 3]);
    }
    let since = std::time::Instant::now();
    let sign_ins: Vec<_> = (0..3)
        .map(|_| {
            let access = Arc::clone(&access);
            let stranger = identity_of(&access, "stranger");
            std::thread::spawn(move || access.refresh_for_sign_in(&stranger, now(), since))
        })
        .collect();
    // No list has loaded, so every sign-in is refused as unavailable.
    for t in sign_ins {
        assert_eq!(t.join().unwrap(), Err(Denial::Unavailable));
    }
    assert_eq!(stub.state.lock().unwrap().member_requests, 1);
    // A sign-in that redeemed its code after that pull started gets a pull.
    let stranger = identity_of(&access, "stranger");
    assert_eq!(
        access.refresh_for_sign_in(&stranger, now(), std::time::Instant::now()),
        Err(Denial::Unavailable)
    );
    assert_eq!(stub.state.lock().unwrap().member_requests, 2);
}

#[test]
fn a_sign_in_that_waited_on_a_pull_that_added_it_does_not_pull_again() {
    let stub = Stub::start(&["first", "second"]);
    let access = Arc::new(CloudAccess::new(config(&stub)));
    // The first sign-in's pull is slow.
    stub.state
        .lock()
        .unwrap()
        .member_delays
        .push_back(Duration::from_millis(800));
    let first = {
        let access = Arc::clone(&access);
        let id = identity_of(&access, "first");
        let since = std::time::Instant::now();
        std::thread::spawn(move || access.refresh_for_sign_in(&id, now(), since))
    };
    wait_for_member_requests(&stub, 1);
    // The second sign-in redeems its code after that pull started. The
    // pull it waits on already has it.
    let second = identity_of(&access, "second");
    assert_eq!(
        access.refresh_for_sign_in(&second, now(), std::time::Instant::now()),
        Ok(())
    );
    assert_eq!(first.join().unwrap(), Ok(()));
    assert_eq!(stub.state.lock().unwrap().member_requests, 1);
}

#[test]
fn a_sibling_host_goes_to_the_canonical_host_before_sign_in() {
    let (_stub, _cfg, port) = gated_server_with_members();
    let sibling = format!("www.{CANONICAL_HOST}");
    let r = get(
        port,
        "/inbox?tab=2",
        &[("Host", &sibling), ("Accept", "text/html")],
    );
    assert_eq!(r.status, 308, "{}", r.head);
    assert_eq!(
        r.header("Location"),
        Some(format!("https://{CANONICAL_HOST}/inbox?tab=2").as_str())
    );
    assert!(r.state_cookie().is_none(), "{}", r.head);
    // The redirect carries no app data, and a shared cache does not keep it.
    assert!(r.body.is_empty());
    let cache = r.header("Cache-Control").unwrap_or("");
    assert!(cache.starts_with("private"), "{}", r.head);
    // On the canonical host the sign-in starts, for that host.
    let r = get(
        port,
        "/inbox?tab=2",
        &[("Host", CANONICAL_HOST), ("Accept", "text/html")],
    );
    assert_eq!(r.status, 302, "{}", r.head);
    let location = r.header("Location").unwrap();
    assert!(
        location.contains(&format!("host={CANONICAL_HOST}&")),
        "{location}"
    );
    assert!(r.state_cookie().is_some());
}

#[test]
fn the_canonical_redirect_reads_the_host_as_the_gate_does() {
    let (_stub, _cfg, port) = gated_server_with_members();
    let sibling = format!("www.{CANONICAL_HOST}");
    // X-Forwarded-Host is client input: the `Host` header decides.
    let r = get(
        port,
        "/inbox",
        &[
            ("Host", &sibling),
            ("X-Forwarded-Host", CANONICAL_HOST),
            ("Accept", "text/html"),
        ],
    );
    assert_eq!(r.status, 308, "{}", r.head);
    let r = get(
        port,
        "/inbox",
        &[
            ("Host", CANONICAL_HOST),
            ("X-Forwarded-Host", &sibling),
            ("Accept", "text/html"),
        ],
    );
    assert_eq!(r.status, 302, "{}", r.head);
    assert!(r
        .header("Location")
        .unwrap()
        .contains(&format!("host={CANONICAL_HOST}&")));
}

#[test]
fn the_gate_answers_preflights_and_callbacks_on_a_sibling_host() {
    let (stub, _cfg, port) = gated_server_with_members();
    let sibling = format!("www.{CANONICAL_HOST}");
    // A browser does not follow a redirected preflight.
    let r = request(
        port,
        "OPTIONS",
        "/api/fn/plainFn",
        &[
            ("Host", &sibling),
            ("Origin", APP_ORIGIN),
            ("Access-Control-Request-Method", "POST"),
        ],
        "",
    );
    assert_eq!(r.status, 204, "{}", r.head);
    assert_eq!(r.header("Access-Control-Allow-Origin"), Some(APP_ORIGIN));
    // A sign-in that started on the sibling finishes there: its state
    // cookie is on the sibling only.
    let nonce = pylon_runtime::cloud_access::new_nonce();
    let state = format!(
        "{}={}",
        pylon_runtime::cloud_access::state_cookie_name(&nonce).unwrap(),
        pylon_runtime::cloud_access::state_cookie_value(&nonce, "/inbox", now())
    );
    let code = stub.issue_code("member_1", &sibling);
    let r = get(
        port,
        &format!("/_pylon/cloud-access/callback?code={code}&state={nonce}"),
        &[("Host", &sibling), ("Cookie", &state)],
    );
    assert_eq!(r.status, 302, "{} {}", r.head, r.body);
    assert_eq!(r.header("Location"), Some("/inbox"));
    assert!(r.set_cookie(ACCESS_COOKIE).is_some());

    // Only a GET is the callback. A HEAD page load on that path goes to the
    // canonical host like any other page load.
    let r = request(
        port,
        "HEAD",
        "/_pylon/cloud-access/callback?code=x&state=y",
        &[("Host", &sibling), ("Accept", "text/html")],
        "",
    );
    assert_eq!(r.status, 308, "{}", r.head);
    assert!(r.state_cookie().is_none(), "{}", r.head);
}

#[test]
fn callback_never_redirects_off_the_host() {
    let (stub, _cfg, port) = gated_server_with_members();
    let host = format!("127.0.0.1:{port}");
    for next in [
        "//evil.com",
        "https://evil.com/",
        "/\\evil.com",
        "/a\\b",
        "http:evil.com",
    ] {
        let nonce = pylon_runtime::cloud_access::new_nonce();
        // A state cookie crafted with an off-host path.
        let state = format!(
            "{}={nonce}.{}.{}",
            pylon_runtime::cloud_access::state_cookie_name(&nonce).unwrap(),
            now(),
            base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, next)
        );
        let code = stub.issue_code("member_1", &host);
        let r = get(
            port,
            &format!("/_pylon/cloud-access/callback?code={code}&state={nonce}"),
            &[("Cookie", &state)],
        );
        assert_eq!(r.status, 302, "{next}: {}", r.head);
        assert_eq!(r.header("Location"), Some("/"), "{next}");
    }
    // A page load at an off-host-looking path stores `/`.
    let r = get(port, "//evil.com/x", &[("Accept", "text/html")]);
    if r.status == 302 {
        let state = r.state_cookie().unwrap();
        let nonce = state
            .split('=')
            .nth(1)
            .unwrap()
            .split('.')
            .next()
            .unwrap()
            .to_string();
        let code = stub.issue_code("member_1", &host);
        let r = get(
            port,
            &format!("/_pylon/cloud-access/callback?code={code}&state={nonce}"),
            &[("Cookie", &state)],
        );
        assert_eq!(r.header("Location"), Some("/"));
    }
}

// ---------------------------------------------------------------------------
// 6. Revocation
// ---------------------------------------------------------------------------

/// Open a WebSocket on /api/sync/ws and read the 101.
fn open_ws(port: u16, cookie: &str) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let req = format!(
        "GET /api/sync/ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {APP_ORIGIN}\r\n\
         Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\nCookie: {cookie}\r\n\r\n"
    );
    s.write_all(req.as_bytes()).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        let n = s.read(&mut b).expect("handshake");
        assert!(
            n == 1,
            "closed during handshake: {}",
            String::from_utf8_lossy(&buf)
        );
        buf.push(b[0]);
    }
    let head = String::from_utf8_lossy(&buf);
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    s
}

/// Read from `s` until the bytes so far contain `APP_BYTES`. Returns them.
fn read_until_app_bytes(s: &mut TcpStream, what: &str) -> String {
    s.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let mut acc = Vec::new();
    let mut b = [0u8; 4096];
    let deadline = Instant::now() + Duration::from_secs(5);
    while !String::from_utf8_lossy(&acc).contains(APP_BYTES) {
        assert!(
            Instant::now() < deadline,
            "{what}: no data: {}",
            String::from_utf8_lossy(&acc)
        );
        let n = s.read(&mut b).expect("stream read");
        assert!(
            n > 0,
            "{what}: closed early: {}",
            String::from_utf8_lossy(&acc)
        );
        acc.extend_from_slice(&b[..n]);
    }
    String::from_utf8_lossy(&acc).to_string()
}

/// Open an SSE fn call and read its first chunk. Returns the socket and the
/// stream id the response names.
fn open_sse(port: u16, cookie: &str) -> (TcpStream, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let req = format!(
        "POST /api/fn/foreverFn HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {APP_ORIGIN}\r\n\
         Accept: text/event-stream\r\nContent-Type: application/json\r\nCookie: {cookie}\r\n\
         Content-Length: 2\r\n\r\n{{}}"
    );
    s.write_all(req.as_bytes()).unwrap();
    let head = read_until_app_bytes(&mut s, "fn SSE");
    let stream_id = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("X-Pylon-Stream-Id")
                .then(|| v.trim().to_string())
        })
        .expect("X-Pylon-Stream-Id on the SSE response");
    (s, stream_id)
}

/// Resume a fn stream on `GET /api/fn-streams/<id>` and read its first
/// chunk.
fn open_fn_stream(port: u16, cookie: &str, stream_id: &str) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let req = format!(
        "GET /api/fn-streams/{stream_id} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
         Origin: {APP_ORIGIN}\r\nAccept: text/event-stream\r\nCookie: {cookie}\r\n\r\n"
    );
    s.write_all(req.as_bytes()).unwrap();
    let head = read_until_app_bytes(&mut s, "fn stream resume");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    s
}

/// The lifetime of the relay token `cookie` gets, in seconds.
fn relay_token_ttl(port: u16, cookie: &str) -> i64 {
    let r = get(
        port,
        "/api/sync/relay-token",
        &[("Cookie", cookie), ("Origin", APP_ORIGIN)],
    );
    assert_eq!(r.status, 200, "{} {}", r.head, r.body);
    let v: serde_json::Value = serde_json::from_str(&r.body).unwrap();
    v["exp"].as_i64().expect("exp") - now()
}

/// True when the peer closes `s` within `within`. Data that arrives first
/// is read and dropped.
fn closes_within(s: &mut TcpStream, within: Duration) -> bool {
    s.set_read_timeout(Some(Duration::from_millis(100))).ok();
    let deadline = Instant::now() + within;
    let mut b = [0u8; 4096];
    while Instant::now() < deadline {
        match s.read(&mut b) {
            Ok(0) => return true,
            Ok(_) => {}
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => return true,
        }
    }
    false
}

#[test]
fn removing_a_member_closes_their_open_connections() {
    let stub = Stub::start(&["member_1", "member_2"]);
    let cfg = config(&stub);
    let port = start_gated(cfg.clone(), true);
    let c1 = format!("{ACCESS_COOKIE}={}", mint(&cfg, "member_1", now()));
    let c2 = format!("{ACCESS_COOKIE}={}", mint(&cfg, "member_2", now()));
    let mut ws1 = open_ws(port, &c1);
    let (mut sse1, stream_id) = open_sse(port, &c1);
    let mut resumed1 = open_fn_stream(port, &c1, &stream_id);
    let mut ws2 = open_ws(port, &c2);
    // Nothing closes while both are members.
    assert!(!closes_within(&mut ws1, Duration::from_millis(400)));
    // The relay token lives at most two minutes, though the app asks for 15.
    let ttl = relay_token_ttl(port, &c1);
    assert!((1..=120).contains(&ttl), "relay token ttl {ttl}");

    stub.set_members(&[("member_2", None)]);
    assert!(
        closes_within(&mut ws1, Duration::from_secs(3)),
        "member_1's socket stayed open"
    );
    assert!(
        closes_within(&mut sse1, Duration::from_secs(3)),
        "member_1's fn SSE stayed open"
    );
    assert!(
        closes_within(&mut resumed1, Duration::from_secs(3)),
        "member_1's resumed fn stream stayed open"
    );
    assert!(
        !closes_within(&mut ws2, Duration::from_millis(500)),
        "member_2 lost access"
    );

    // New requests are refused, the relay token included.
    assert_denied(&call_app(port, &c1), "removed member");
    assert_denied(
        &get(port, "/api/sync/relay-token", &[("Cookie", &c1)]),
        "relay token",
    );
}

#[test]
fn revoked_after_closes_connections_of_older_cookies() {
    let stub = Stub::start(&["member_1"]);
    let cfg = config(&stub);
    let port = start_gated(cfg.clone(), true);
    let c1 = format!("{ACCESS_COOKIE}={}", mint(&cfg, "member_1", now() - 10));
    let mut ws = open_ws(port, &c1);
    stub.set_members(&[("member_1", Some(now() - 5))]);
    assert!(closes_within(&mut ws, Duration::from_secs(3)));
}

// ---------------------------------------------------------------------------
// 7. A member list that never loaded, or went stale
// ---------------------------------------------------------------------------

#[test]
fn no_member_list_means_no_access() {
    let stub = Stub::start(&["member_1"]);
    stub.state.lock().unwrap().fail = true;
    let cfg = config(&stub);
    let port = start_gated(cfg.clone(), false);
    std::thread::sleep(Duration::from_millis(300));
    let cookie = format!("{ACCESS_COOKIE}={}", mint(&cfg, "member_1", now()));
    assert_eq!(get(port, "/health", &[]).status, 200);
    assert_eq!(get(port, "/health/ready", &[]).status, 503);
    let r = get(port, "/", &[("Accept", "text/html"), ("Cookie", &cookie)]);
    assert_eq!(r.status, 503);
    assert!(!r.body.contains(APP_BYTES));
    let r = call_app(port, &cookie);
    assert_eq!(r.status, 503);
    assert!(r.body.contains("CLOUD_ACCESS_UNAVAILABLE"), "{}", r.body);
    // It loads: the member gets in.
    stub.state.lock().unwrap().fail = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while get(port, "/health/ready", &[]).status != 200 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_app_answered(&call_app(port, &cookie), "after the list loaded");
}

#[test]
fn a_stale_member_list_denies_and_closes_connections() {
    let stub = Stub::start(&["member_1"]);
    let mut cfg = config(&stub);
    cfg.max_staleness = Duration::from_millis(600);
    let port = start_gated(cfg.clone(), true);
    let cookie = format!("{ACCESS_COOKIE}={}", mint(&cfg, "member_1", now()));
    let mut ws = open_ws(port, &cookie);
    // Pulls start failing. The last list holds until the bound passes.
    stub.state.lock().unwrap().fail = true;
    let pulls = stub.pulls();
    assert_app_answered(&call_app(port, &cookie), "within the staleness bound");
    assert!(
        closes_within(&mut ws, Duration::from_secs(3)),
        "socket outlived the stale list"
    );
    let r = call_app(port, &cookie);
    assert_eq!(r.status, 503, "{}", r.body);
    assert_eq!(stub.pulls(), pulls, "no pull succeeded");
}

// ---------------------------------------------------------------------------
// 8. Boot
// ---------------------------------------------------------------------------

#[test]
fn boot_refuses_an_incomplete_configuration() {
    let full: Vec<(&'static str, &'static str)> = vec![
        ("PYLON_CLOUD_ACCESS", "org"),
        ("PYLON_CLOUD_URL", "https://cloud.example.com"),
        ("PYLON_PROJECT_ID", PROJECT),
        ("PYLON_DOMAINS_TOKEN", TOKEN),
        ("PYLON_CLOUD_ACCESS_SECRET", SECRET),
    ];
    fn lookup(pairs: Vec<(&'static str, &'static str)>) -> impl Fn(&str) -> Option<String> {
        move |k: &str| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }
    assert!(CloudAccessConfig::from_lookup(lookup(full.clone()))
        .unwrap()
        .is_some());
    for i in 1..full.len() {
        let mut pairs = full.clone();
        pairs.remove(i);
        assert!(
            CloudAccessConfig::from_lookup(lookup(pairs)).is_err(),
            "without {}",
            full[i].0
        );
    }
    assert!(CloudAccessConfig::from_lookup(lookup(vec![]))
        .unwrap()
        .is_none());

    // The real boot: a child process with each value missing in turn. Each
    // must exit with the error before it listens.
    let exe = std::env::current_exe().unwrap();
    for i in 1..full.len() {
        let missing = full[i].0;
        let port = available_port();
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(["--exact", "boot_child", "--nocapture", "--test-threads=1"])
            .env(BOOT_CHILD_ENV, port.to_string())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        for (k, v) in &full {
            cmd.env_remove(k);
            if *k != missing {
                cmd.env(k, v);
            }
        }
        let mut child = cmd.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("the server started without {missing}");
            }
            assert!(
                TcpStream::connect(("127.0.0.1", port)).is_err(),
                "the server listened without {missing}"
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        let mut out = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut out)
            .unwrap();
        assert!(status.success(), "without {missing}: {out}");
        assert!(
            out.contains("BOOT-REFUSED") && out.contains(missing),
            "without {missing}: {out}"
        );
    }
}

/// Set on the child process of `boot_refuses_an_incomplete_configuration`:
/// the port for [`boot_child`] to start on.
const BOOT_CHILD_ENV: &str = "PYLON_GATE_TEST_BOOT_CHILD_PORT";

/// Runs only as that child: start the server from the process env, as the
/// `pylon` binary does, and report the boot error.
#[test]
fn boot_child() {
    let Some(port) = std::env::var(BOOT_CHILD_ENV)
        .ok()
        .and_then(|p| p.parse::<u16>().ok())
    else {
        return;
    };
    let rt = Arc::new(Runtime::in_memory(manifest()).unwrap());
    match pylon_runtime::server::start(rt, port) {
        Err(e) => println!("BOOT-REFUSED: {e}"),
        Ok(()) => panic!("the server ran and stopped without an error"),
    }
}
