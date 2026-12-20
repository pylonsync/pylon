//! Integration tests for the pylon HTTP server.
//!
//! Each test starts a real in-memory server on a random port and exercises
//! the API over plain HTTP using a minimal `TcpStream`-based client.
//! No external dependencies beyond what the runtime crate already exposes.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use pylon_kernel::*;
use pylon_runtime::Runtime;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Minimal HTTP/1.1 client for testing. Returns `(status_code, body)`.
///
/// Sends a single request with `Connection: close` and reads until EOF.
/// Deliberately simple -- no redirect following, no chunked decoding.
fn http_request(method: &str, url: &str, body: Option<&str>) -> (u16, String) {
    http_request_with_auth(method, url, body, None)
}

/// Test admin token. `start_test_server` sets `PYLON_ADMIN_TOKEN` to this
/// value the first time it's called, so passing `Some(TEST_ADMIN_TOKEN)` to
/// `http_request_with_auth` unlocks admin-only endpoints like /api/batch,
/// /api/transact, and /api/import.
const TEST_ADMIN_TOKEN: &str = "testadmin_integration";

fn http_request_with_auth(
    method: &str,
    url: &str,
    body: Option<&str>,
    auth: Option<&str>,
) -> (u16, String) {
    let host = url.strip_prefix("http://").unwrap_or(url);
    let (host_port, path) = match host.find('/') {
        Some(i) => (&host[..i], &host[i..]),
        None => (host, "/"),
    };

    let body_str = body.unwrap_or("");
    let content_length = body_str.len();
    let auth_header = match auth {
        Some(token) => format!("Authorization: Bearer {token}\r\n"),
        None => String::new(),
    };
    // Origin is mandatory on state-changing methods — the CSRF plugin
    // rejects POST/PATCH/DELETE without it. Dev mode's allowlist is `*`,
    // so echoing the host back always passes.
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host_port}\r\nOrigin: http://{host_port}\r\nContent-Type: application/json\r\nContent-Length: {content_length}\r\n{auth_header}Connection: close\r\n\r\n{body_str}"
    );

    let mut stream = TcpStream::connect(host_port).expect("Failed to connect");
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    stream
        .write_all(request.as_bytes())
        .expect("Failed to write request");

    let mut response = String::new();
    stream.read_to_string(&mut response).ok();

    // Parse status code from the first line: "HTTP/1.1 200 OK"
    let status: u16 = response
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);

    // Body is everything after the first blank line (\r\n\r\n).
    let body = response.split("\r\n\r\n").nth(1).unwrap_or("").to_string();

    (status, body)
}

/// Build a test manifest with `Todo` and `User` entities.
fn test_manifest() -> AppManifest {
    AppManifest {
        required_env: Vec::new(),
        build: Default::default(),
        shards: Vec::new(),
        services: Vec::new(),
        offline: None,
        manifest_version: 1,
        name: "integration-test".into(),
        version: "0.1.0".into(),
        entities: vec![
            ManifestEntity {
                name: "Todo".into(),
                fields: vec![
                    ManifestField {
                        name: "title".into(),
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
                    },
                    ManifestField {
                        name: "done".into(),
                        field_type: "bool".into(),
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
                    },
                ],
                indexes: vec![],
                relations: vec![],
                search: None,
                crdt: true,
                sync: true,
                ..Default::default()
            },
            ManifestEntity {
                name: "User".into(),
                fields: vec![
                    ManifestField {
                        name: "email".into(),
                        field_type: "string".into(),
                        optional: false,
                        unique: true,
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
                    },
                    ManifestField {
                        name: "displayName".into(),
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
                    },
                ],
                indexes: vec![],
                relations: vec![],
                search: None,
                crdt: true,
                sync: true,
                ..Default::default()
            },
        ],
        routes: vec![],
        queries: vec![],
        actions: vec![],
        // These tests exercise CRUD / sync / pagination MECHANICS, not policy
        // enforcement, so the entities are explicitly public. An entity with NO
        // policy is default-DENIED (the framework's secure-by-default posture —
        // see pylon_policy `_default_deny`), so the manifest must declare the
        // intent; an empty `policies` list is what a real app would have to
        // change too. (Policy-enforcement behavior is covered by the policy
        // crate's own tests + the access-control integration tests.)
        policies: vec![
            ManifestPolicy {
                name: "todo_public".into(),
                entity: Some("Todo".into()),
                allow: "true".into(),
                ..Default::default()
            },
            ManifestPolicy {
                name: "user_public".into(),
                entity: Some("User".into()),
                allow: "true".into(),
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

/// Find 4 contiguous available TCP ports (server uses port, port+1 WS,
/// port+2 SSE, port+3 shard-WS).
///
/// To avoid TOCTOU races between tests picking the same "free" port, we:
/// 1. Walk forward from a per-process random offset in the ephemeral range.
/// 2. Use a process-wide atomic counter so parallel tests never ask for
///    the same base port.
/// 3. Trial-bind all 4 ports in one shot; if any fails, advance and retry.
///
/// This is bulletproof as long as no other process on the box is also
/// walking the same range, which is fine for `cargo test` on a dev box or
/// in CI.
fn available_port() -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    // Random offset so two parallel `cargo test` invocations (e.g. one local,
    // one triggered by a watcher) don't stomp each other immediately — but
    // BELOW the ephemeral range (Linux 32768-60999), because a port up there
    // can be handed to this suite's own client sockets between the probe and
    // the server's bind, which surfaces as EADDRINUSE on CI.
    static NEXT_PORT: AtomicU16 = AtomicU16::new(0);
    // Initialize on first use with a random offset in [28000, 31000).
    let seed = NEXT_PORT.load(Ordering::Relaxed);
    if seed == 0 {
        let off: u16 = rand::random::<u16>() % 3_000 + 28_000;
        let _ = NEXT_PORT.compare_exchange(0, off, Ordering::Relaxed, Ordering::Relaxed);
    }

    for _ in 0..200 {
        // Allocate a 4-port block per test (WS is port+1, SSE port+2, shard-WS port+3).
        let base = NEXT_PORT.fetch_add(4, Ordering::Relaxed);
        if base == 0 {
            continue;
        }
        if let Some(p) = try_bind_block(base) {
            return p;
        }
    }
    panic!("could not find 4 free contiguous ports after 200 attempts");
}

/// `base` when the 4 contiguous ports starting there are free the way the
/// server binds them (see `pylon_runtime::listen::port_is_free`).
fn try_bind_block(base: u16) -> Option<u16> {
    (0..4)
        .all(|offset| pylon_runtime::listen::port_is_free(base + offset))
        .then_some(base)
}

/// Start a test server in a background thread. Returns the base URL
/// (e.g. `http://127.0.0.1:54321`).
///
/// Blocks until the server is accepting connections (up to 2.5 s).
fn start_test_server() -> String {
    start_server_with(Arc::new(Runtime::in_memory(test_manifest()).unwrap()))
}

/// Start a test server on `runtime` and return its base URL.
fn start_server_with(runtime: Arc<Runtime>) -> String {
    // All tests share the same admin token so they can exercise admin-only
    // endpoints (batch, transact, import). Setting this once is safe across
    // threads — same value, never mutated — but we funnel through `Once` so
    // it's clear a single test run only writes the env var once.
    static INIT_ADMIN: std::sync::Once = std::sync::Once::new();
    INIT_ADMIN.call_once(|| {
        // Safety: called before any server thread is spawned. No other
        // thread can be reading `PYLON_ADMIN_TOKEN` concurrently.
        unsafe {
            std::env::set_var("PYLON_ADMIN_TOKEN", TEST_ADMIN_TOKEN);
        }
    });

    let port = available_port();

    // Once per BINARY, not once per server. `cargo test` runs a binary's tests
    // on several threads by default, so a per-call `set_var` here is a data
    // race against every other thread reading the environment — which is why
    // set_var is unsafe. It surfaced as servers that never came up and tests
    // failing on `connect: ConnectionRefused`, on CI only.
    static DEV_MODE: std::sync::Once = std::sync::Once::new();
    DEV_MODE.call_once(|| {
        // SAFETY: exactly once, and before any server thread is spawned.
        unsafe { std::env::set_var("PYLON_DEV_MODE", "1") };
    });
    let rt = Arc::clone(&runtime);
    std::thread::spawn(move || {
        let _ = pylon_runtime::server::start(rt, port);
    });

    // Poll until the server is accepting connections.
    let base = format!("http://127.0.0.1:{port}");
    for _ in 0..50 {
        if TcpStream::connect(format!("127.0.0.1:{port}")).is_ok() {
            return base;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("Server failed to start on port {port}");
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn crud_lifecycle() {
    let base = start_test_server();

    // INSERT
    let (status, body) = http_request(
        "POST",
        &format!("{base}/api/entities/Todo"),
        Some(r#"{"title": "Buy milk", "done": false}"#),
    );
    assert_eq!(status, 201, "INSERT should return 201: {body}");
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    let id = resp["id"]
        .as_str()
        .expect("response must contain id")
        .to_string();

    // GET
    let (status, body) = http_request("GET", &format!("{base}/api/entities/Todo/{id}"), None);
    assert_eq!(status, 200, "GET should return 200: {body}");
    let row: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(row["title"], "Buy milk");

    // UPDATE (PATCH)
    let (status, body) = http_request(
        "PATCH",
        &format!("{base}/api/entities/Todo/{id}"),
        Some(r#"{"done": true}"#),
    );
    assert_eq!(status, 200, "PATCH should return 200: {body}");

    // Verify the update
    let (_, body) = http_request("GET", &format!("{base}/api/entities/Todo/{id}"), None);
    let row: serde_json::Value = serde_json::from_str(&body).unwrap();
    // SQLite stores bool columns as INTEGER 0/1, but reads map them
    // back to JSON booleans per the schema — typed clients (Swift)
    // reject 0/1 where the codegen says Bool.
    assert_eq!(row["done"], true);

    // DELETE
    let (status, _) = http_request("DELETE", &format!("{base}/api/entities/Todo/{id}"), None);
    assert_eq!(status, 200, "DELETE should return 200");

    // Verify deletion
    let (status, _) = http_request("GET", &format!("{base}/api/entities/Todo/{id}"), None);
    assert_eq!(status, 404, "GET after DELETE should return 404");
}

#[test]
fn list_and_pagination() {
    let base = start_test_server();

    // Insert 5 todos.
    for i in 0..5 {
        let (status, _) = http_request(
            "POST",
            &format!("{base}/api/entities/Todo"),
            Some(&format!(r#"{{"title": "Todo {i}", "done": false}}"#)),
        );
        assert_eq!(status, 201, "insert {i} failed");
    }

    // List all (no pagination params).
    let (status, body) = http_request("GET", &format!("{base}/api/entities/Todo"), None);
    assert_eq!(status, 200);
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    // Response shape is {data, count, offset, limit} — `count` is "rows
    // returned" not "total in table"; cursor pagination at
    // /api/entities/:e/cursor is the right path for total counts.
    assert_eq!(resp["count"], 5);

    // Offset/limit pagination.
    let (_, body) = http_request(
        "GET",
        &format!("{base}/api/entities/Todo?limit=2&offset=0"),
        None,
    );
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(resp["data"].as_array().unwrap().len(), 2);

    // Cursor-based pagination.
    let (status, body) = http_request(
        "GET",
        &format!("{base}/api/entities/Todo/cursor?limit=2"),
        None,
    );
    assert_eq!(status, 200);
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(resp["data"].as_array().unwrap().len(), 2);
    assert!(resp["has_more"].as_bool().unwrap());
}

#[test]
fn auth_session_flow() {
    let base = start_test_server();

    // Create a named session.
    let (status, body) = http_request(
        "POST",
        &format!("{base}/api/auth/session"),
        Some(r#"{"user_id": "user-1"}"#),
    );
    assert!(
        status == 200 || status == 201,
        "session create: status={status} body={body}"
    );
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(resp["token"].as_str().is_some(), "token missing");

    // Create a guest session.
    let (status, body) = http_request("POST", &format!("{base}/api/auth/guest"), None);
    assert!(
        status == 200 || status == 201,
        "guest session: status={status} body={body}"
    );
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(resp["guest"].as_bool().unwrap());
}

#[test]
fn trusted_mint_round_trip() {
    // Trusted-mint endpoint is opt-in via PYLON_TRUSTED_SECRET. Set it
    // BEFORE starting any server so the gate is active for this test.
    // Safety: process-global env writes during test setup are
    // single-threaded by virtue of `start_test_server`'s `INIT_ADMIN`
    // pattern; no other test reads this var.
    const SECRET: &str = "trusted_mint_integration_secret";
    unsafe {
        std::env::set_var("PYLON_TRUSTED_SECRET", SECRET);
    }
    let base = start_test_server();

    fn signed_post(base: &str, secret: &str, body: &str, ts_offset: i64) -> (u16, String) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let ts = (now + ts_offset) as u64;
        let sig = pylon_auth::trusted_mint::sign(secret, ts, body.as_bytes());
        signed_post_raw(base, &ts.to_string(), &sig, body)
    }

    fn signed_post_raw(base: &str, ts: &str, sig: &str, body: &str) -> (u16, String) {
        let url = format!("{base}/api/auth/sessions/trusted-mint");
        let host = url.strip_prefix("http://").unwrap_or(&url);
        let (host_port, path) = host
            .split_once('/')
            .map(|(h, p)| (h, format!("/{p}")))
            .unwrap();
        let request = format!(
            "POST {path} HTTP/1.1\r\n\
             Host: {host_port}\r\n\
             Origin: http://{host_port}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             X-Pylon-Trusted-Timestamp: {ts}\r\n\
             X-Pylon-Trusted-Signature: {sig}\r\n\
             Connection: close\r\n\
             \r\n\
             {body}",
            body.len(),
        );
        let mut stream = TcpStream::connect(host_port).expect("connect");
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        stream.write_all(request.as_bytes()).expect("write");
        let mut response = String::new();
        stream.read_to_string(&mut response).ok();
        let status: u16 = response
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body = response.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
        (status, body)
    }

    // 1) Happy path: createIfMissing=true, brand-new email → 200, created=true.
    let body = r#"{"email":"buyer@example.com","createIfMissing":true,"intent":"stripe_checkout_success"}"#;
    let (status, resp_body) = signed_post(&base, SECRET, body, 0);
    assert_eq!(status, 200, "first mint should succeed: {resp_body}");
    let resp: serde_json::Value = serde_json::from_str(&resp_body).unwrap();
    assert!(resp["token"].as_str().is_some(), "no token: {resp_body}");
    assert_eq!(resp["created"], serde_json::Value::Bool(true));
    let first_user_id = resp["userId"].as_str().unwrap().to_string();
    assert!(!first_user_id.is_empty());

    // 2) Same email a second time → 200, created=false (existing user
    //    re-signed-in). Different signed timestamp so the signature
    //    differs even though the body is byte-identical.
    let (status, resp_body) = signed_post(&base, SECRET, body, 1);
    assert_eq!(status, 200, "second mint should re-sign-in: {resp_body}");
    let resp: serde_json::Value = serde_json::from_str(&resp_body).unwrap();
    assert_eq!(resp["created"], serde_json::Value::Bool(false));
    assert_eq!(
        resp["userId"].as_str(),
        Some(first_user_id.as_str()),
        "re-sign-in should land on the same user row",
    );

    // 3) Bad signature → 401 BAD_SIGNATURE.
    let (status, resp_body) = signed_post_raw(
        &base,
        &std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .to_string(),
        "deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
        body,
    );
    assert_eq!(status, 401, "bad sig should be 401: {resp_body}");
    assert!(
        resp_body.contains("BAD_SIGNATURE"),
        "expected BAD_SIGNATURE error: {resp_body}",
    );

    // 4) Stale timestamp (10 min in the past) → 401 STALE_TIMESTAMP.
    //    Signature has to match the offset timestamp to isolate the
    //    freshness check from the signature check.
    let (status, resp_body) = signed_post(&base, SECRET, body, -10 * 60);
    assert_eq!(status, 401, "stale ts should be 401: {resp_body}");
    assert!(
        resp_body.contains("STALE_TIMESTAMP"),
        "expected STALE_TIMESTAMP error: {resp_body}",
    );

    // 5) Unknown email without createIfMissing → 400 USER_NOT_FOUND.
    let body = r#"{"email":"ghost@example.com","createIfMissing":false}"#;
    let (status, resp_body) = signed_post(&base, SECRET, body, 0);
    assert_eq!(status, 400, "missing user should be 400: {resp_body}");
    assert!(
        resp_body.contains("USER_NOT_FOUND"),
        "expected USER_NOT_FOUND error: {resp_body}",
    );

    // 6) Missing X-Pylon-Trusted-Signature → 401 MISSING_SIGNATURE.
    //    `signed_post_raw` with sig="" exercises the empty-header gate.
    let (status, resp_body) = signed_post_raw(
        &base,
        &std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .to_string(),
        "",
        r#"{"email":"x@y.z","createIfMissing":true}"#,
    );
    assert_eq!(status, 401, "missing sig should be 401: {resp_body}");
    assert!(
        resp_body.contains("MISSING_SIGNATURE"),
        "expected MISSING_SIGNATURE error: {resp_body}",
    );

    // 7) INVALID_JSON after signature verifies — body is unparseable
    //    but signed with the right secret. The handler must still
    //    write a SignInFailed audit (verified separately by reading
    //    the audit log via the `audit-` endpoint is out of scope for
    //    this test; we just check the user-visible status here).
    let bad_body = "not json at all";
    let (status, resp_body) = signed_post(&base, SECRET, bad_body, 0);
    assert_eq!(status, 400, "invalid json should be 400: {resp_body}");
    assert!(
        resp_body.contains("INVALID_JSON"),
        "expected INVALID_JSON: {resp_body}",
    );

    // 8) Missing email field after sig verifies → 400 MISSING_EMAIL.
    let no_email = r#"{"createIfMissing":true}"#;
    let (status, resp_body) = signed_post(&base, SECRET, no_email, 0);
    assert_eq!(status, 400, "missing email should be 400: {resp_body}");
    assert!(
        resp_body.contains("MISSING_EMAIL"),
        "expected MISSING_EMAIL: {resp_body}",
    );

    // 9) Malformed email (no @) → 400 INVALID_EMAIL.
    let bad_email = r#"{"email":"notanemail","createIfMissing":true}"#;
    let (status, resp_body) = signed_post(&base, SECRET, bad_email, 0);
    assert_eq!(status, 400, "bad email should be 400: {resp_body}");
    assert!(
        resp_body.contains("INVALID_EMAIL"),
        "expected INVALID_EMAIL: {resp_body}",
    );

    // 10) Emitted Set-Cookie present even though the request carried
    //     no Origin header. This is the critical Stripe-Checkout
    //     fix from the Codex review — a server-to-server proxy
    //     needs the cookie to forward to the browser, and the
    //     previous `maybe_set_session_cookie` silently dropped it
    //     when Origin was absent.
    let body = r#"{"email":"cookie@example.com","createIfMissing":true}"#;
    let url = format!("{base}/api/auth/sessions/trusted-mint");
    let host = url.strip_prefix("http://").unwrap_or(&url);
    let (host_port, path) = host
        .split_once('/')
        .map(|(h, p)| (h, format!("/{p}")))
        .unwrap();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let sig = pylon_auth::trusted_mint::sign(SECRET, now_secs, body.as_bytes());
    // No Origin header — mimics Node-fetch from a Next.js server
    // route. The CSRF plugin won't reject because the route is
    // explicitly trusted via HMAC.
    let request = format!(
        "POST {path} HTTP/1.1\r\n\
         Host: {host_port}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         X-Pylon-Trusted-Timestamp: {now_secs}\r\n\
         X-Pylon-Trusted-Signature: {sig}\r\n\
         Connection: close\r\n\
         \r\n\
         {body}",
        body.len(),
    );
    let mut stream = TcpStream::connect(host_port).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    stream.write_all(request.as_bytes()).expect("write");
    let mut full_response = String::new();
    stream.read_to_string(&mut full_response).ok();
    // The full raw response — we want to inspect headers, not just
    // status + body, so we read the whole thing.
    let status: u16 = full_response
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    assert_eq!(
        status, 200,
        "no-origin mint should still succeed: {full_response}",
    );
    let has_set_cookie = full_response
        .lines()
        .any(|l| l.to_ascii_lowercase().starts_with("set-cookie:"));
    assert!(
        has_set_cookie,
        "Set-Cookie must be emitted even without Origin header (Stripe-Checkout flow). \
         Full response: {full_response}",
    );
}

#[test]
fn health_and_metrics() {
    let base = start_test_server();

    // Health check.
    let (status, body) = http_request("GET", &format!("{base}/health"), None);
    assert_eq!(status, 200, "health: {body}");
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(resp["status"], "ok");

    // Make a few COUNTED requests so the metrics counter is non-zero.
    // /health and /metrics use early fast-paths that bypass the request
    // counter, so hit a normal API endpoint to actually bump `requests.total`.
    http_request("GET", &format!("{base}/api/entities/Todo"), None);
    http_request("GET", &format!("{base}/api/entities/Todo"), None);

    // /metrics is gated whenever an operator token is configured — and
    // `start_test_server` sets PYLON_ADMIN_TOKEN, so dev-mode's open path is
    // OFF here (the secure model: configuring a token locks metrics down even
    // in dev). Fetch with the admin bearer, the way a Prometheus scraper or
    // the Studio dashboard would.
    let (status, body) = http_request_with_auth(
        "GET",
        &format!("{base}/metrics"),
        None,
        Some(TEST_ADMIN_TOKEN),
    );
    assert_eq!(status, 200, "metrics: {body}");
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    // The metrics snapshot must record at least the requests we just made.
    assert!(
        resp["requests"]["total"].as_u64().unwrap_or(0) > 0,
        "expected non-zero total requests"
    );
}

/// `?q=` on an entity with no searchable text field returns the rows
/// unfiltered by search, the same as an entity without a search index.
#[test]
fn search_on_an_entity_without_an_index_falls_back() {
    let mut manifest = test_manifest();
    let todo = manifest
        .entities
        .iter_mut()
        .find(|e| e.name == "Todo")
        .unwrap();
    for field in todo.fields.iter_mut() {
        field.unsearchable = true;
    }
    let base = start_server_with(Arc::new(Runtime::in_memory(manifest).unwrap()));
    let (status, body) = http_request(
        "POST",
        &format!("{base}/api/entities/Todo"),
        Some(r#"{"title": "Buy milk", "done": false}"#),
    );
    assert_eq!(status, 201, "insert: {body}");
    let (status, body) = http_request("GET", &format!("{base}/api/entities/Todo?q=milk"), None);
    assert_eq!(status, 200, "search: {body}");
    assert!(body.contains("Buy milk"), "search: {body}");
}

#[test]
fn error_handling() {
    let base = start_test_server();

    // Unknown entity. Under default-deny, an entity with no registered policy
    // is refused with 403 — and the API deliberately does NOT distinguish
    // "entity doesn't exist" (404) from "exists but denied" (403), so an
    // unknown name reads the same as a denied one (no entity enumeration). All
    // three are acceptable "you can't read this" answers.
    let (status, _) = http_request("GET", &format!("{base}/api/entities/Nonexistent"), None);
    assert!(
        status == 400 || status == 403 || status == 404,
        "unknown entity should be 400/403/404, got {status}"
    );

    // Invalid JSON body.
    let (status, _) = http_request(
        "POST",
        &format!("{base}/api/entities/Todo"),
        Some("not json"),
    );
    assert_eq!(status, 400, "invalid JSON should be 400");

    // Missing required field (SQLite NOT NULL constraint).
    let (status, _) = http_request(
        "POST",
        &format!("{base}/api/entities/Todo"),
        Some(r#"{"done": false}"#),
    );
    assert_eq!(status, 400, "missing required field should be 400");

    // Non-existent row.
    let (status, _) = http_request(
        "GET",
        &format!("{base}/api/entities/Todo/nonexistent-id"),
        None,
    );
    assert_eq!(status, 404, "non-existent row should be 404");

    // Unknown route.
    let (status, _) = http_request("GET", &format!("{base}/api/doesnotexist"), None);
    assert_eq!(status, 404, "unknown route should be 404");
}

#[test]
fn batch_operations() {
    let base = start_test_server();

    // /api/batch is admin-only — use the test admin token.
    let (status, body) = http_request_with_auth(
        "POST",
        &format!("{base}/api/batch"),
        Some(
            r#"{
                "operations": [
                    {"op": "insert", "entity": "Todo", "data": {"title": "A", "done": false}},
                    {"op": "insert", "entity": "Todo", "data": {"title": "B", "done": false}}
                ]
            }"#,
        ),
        Some(TEST_ADMIN_TOKEN),
    );
    assert_eq!(status, 200, "batch: {body}");
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(resp["succeeded"], 2);
}

/// The `/api/transact` endpoint acquires `lock_conn_pub()` and then calls
/// `rt.insert()` which internally calls `lock_conn()` on the same
/// non-reentrant `Mutex`. This deadlocks the request thread, causing the
/// Tests atomic transactions via /api/transact.
/// Previously deadlocked because the handler held the conn lock and called
/// rt.insert() which tried to re-lock. Fixed by using _with_conn variants.
#[test]
fn transaction() {
    let base = start_test_server();

    // /api/transact is admin-only — use the test admin token.
    let (status, body) = http_request_with_auth(
        "POST",
        &format!("{base}/api/transact"),
        Some(
            r#"[
                {"op": "insert", "entity": "Todo", "data": {"title": "TX1", "done": false}},
                {"op": "insert", "entity": "Todo", "data": {"title": "TX2", "done": false}}
            ]"#,
        ),
        Some(TEST_ADMIN_TOKEN),
    );
    assert_eq!(status, 200, "transact: {body}");
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(resp["committed"].as_bool().unwrap());
}

#[test]
fn cache_via_http() {
    let base = start_test_server();

    // /api/cache/* is admin-gated post-pentest review (raw kv with no
    // per-key authz; app code reaches it through server functions
    // that apply policy). Pass the admin token on every call.
    let admin = Some(TEST_ADMIN_TOKEN);

    // SET
    let (status, body) = http_request_with_auth(
        "POST",
        &format!("{base}/api/cache"),
        Some(r#"{"cmd": "SET", "key": "test_key", "value": "hello"}"#),
        admin,
    );
    assert_eq!(status, 200, "cache SET: {body}");

    // GET
    let (status, body) =
        http_request_with_auth("GET", &format!("{base}/api/cache/test_key"), None, admin);
    assert_eq!(status, 200, "cache GET: {body}");
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(resp["result"], "hello");

    // DEL
    let (status, _) =
        http_request_with_auth("DELETE", &format!("{base}/api/cache/test_key"), None, admin);
    assert_eq!(status, 200, "cache DEL should succeed");

    // GET after DEL (miss).
    let (status, _) =
        http_request_with_auth("GET", &format!("{base}/api/cache/test_key"), None, admin);
    assert_eq!(status, 404, "cache GET after DEL should be 404");

    // Anon request must be rejected — that's the gate's whole point.
    let (status, _) = http_request("GET", &format!("{base}/api/cache/test_key"), None);
    assert_eq!(status, 403, "cache GET without admin should be 403");
}

#[test]
fn rooms_via_http() {
    let base = start_test_server();

    // Rooms are auth-gated — admin token works the same as a user session
    // for this endpoint and avoids a separate guest-auth round-trip.
    let (status, body) = http_request_with_auth(
        "POST",
        &format!("{base}/api/rooms/join"),
        Some(r#"{"room": "lobby", "user_id": "alice"}"#),
        Some(TEST_ADMIN_TOKEN),
    );
    assert_eq!(status, 200, "join: {body}");
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(resp["joined"], "lobby");

    // List rooms.
    let (status, body) = http_request_with_auth(
        "GET",
        &format!("{base}/api/rooms"),
        None,
        Some(TEST_ADMIN_TOKEN),
    );
    assert_eq!(status, 200, "list rooms: {body}");

    // Leave the room.
    let (status, body) = http_request_with_auth(
        "POST",
        &format!("{base}/api/rooms/leave"),
        Some(r#"{"room": "lobby", "user_id": "alice"}"#),
        Some(TEST_ADMIN_TOKEN),
    );
    assert_eq!(status, 200, "leave: {body}");
}

/// Regression: a non-admin authed user attempting to broadcast to a
/// room they have NOT joined must be rejected at the router layer
/// with `{"broadcasted": false, "reason": "not_in_room"}`, mirroring
/// `set_presence`'s membership gate. Before this fix any authed user
/// could fan out arbitrary topics into rooms they never joined,
/// hitting every real member of the room.
#[test]
fn broadcast_requires_room_membership() {
    let base = start_test_server();

    // Mint a guest session: a non-admin authenticated identity.
    let (status, body) = http_request("POST", &format!("{base}/api/auth/guest"), None);
    assert!(
        status == 200 || status == 201,
        "guest mint: status={status} body={body}"
    );
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    let guest_token = resp["token"]
        .as_str()
        .expect("guest token missing")
        .to_string();
    assert_eq!(resp["guest"].as_bool().unwrap_or(false), true);

    // An admin seeds the room with a real member so the room exists
    // and has a victim of the would-be broadcast.
    let (status, body) = http_request_with_auth(
        "POST",
        &format!("{base}/api/rooms/join"),
        Some(r#"{"room": "doc:1", "user_id": "alice"}"#),
        Some(TEST_ADMIN_TOKEN),
    );
    assert_eq!(status, 200, "admin join seed: {body}");

    // Guest tries to broadcast into "doc:1" without ever joining.
    // The router must return 200 with `broadcasted: false,
    // reason: "not_in_room"` and must NOT call into the runtime
    // (no event reaches alice).
    let (status, body) = http_request_with_auth(
        "POST",
        &format!("{base}/api/rooms/broadcast"),
        Some(r#"{"room": "doc:1", "topic": "spam", "data": {"x": 1}}"#),
        Some(&guest_token),
    );
    assert_eq!(status, 200, "broadcast (non-member): {body}");
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        resp["broadcasted"].as_bool(),
        Some(false),
        "expected broadcasted=false, got {body}"
    );
    assert_eq!(
        resp["reason"].as_str(),
        Some("not_in_room"),
        "expected reason=not_in_room, got {body}"
    );

    // Sanity: an admin can still broadcast (server-to-server path)
    // when the admin itself is a member — this is the
    // "admin spoofing a real member" path. Admin already joined as
    // "alice" above, so spoofing user_id=alice must succeed.
    let (status, body) = http_request_with_auth(
        "POST",
        &format!("{base}/api/rooms/broadcast"),
        Some(
            r#"{"room": "doc:1", "topic": "announce", "user_id": "alice", "data": {"msg": "ok"}}"#,
        ),
        Some(TEST_ADMIN_TOKEN),
    );
    assert_eq!(status, 200, "admin broadcast as member: {body}");
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        resp["broadcasted"].as_bool(),
        Some(true),
        "admin-as-member broadcast should succeed: {body}"
    );

    // And: an admin spoofing a NON-member sender is rejected at the
    // runtime layer (defense in depth). The router doesn't gate
    // admins, so the only thing between the admin and a fake-sender
    // broadcast is RoomManager::broadcast.
    let (status, body) = http_request_with_auth(
        "POST",
        &format!("{base}/api/rooms/broadcast"),
        Some(r#"{"room": "doc:1", "topic": "spoof", "user_id": "ghost", "data": {}}"#),
        Some(TEST_ADMIN_TOKEN),
    );
    assert_eq!(status, 200, "admin spoof non-member: {body}");
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        resp["broadcasted"].as_bool(),
        Some(false),
        "admin spoof of non-member must be rejected by runtime: {body}"
    );
}

#[test]
fn openapi_spec() {
    let base = start_test_server();

    let (status, body) = http_request("GET", &format!("{base}/api/openapi.json"), None);
    assert_eq!(status, 200, "openapi: {body}");
    let spec: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(spec["openapi"], "3.1.0");
    assert!(
        spec["paths"].as_object().unwrap().len() > 10,
        "expected >10 path entries in OpenAPI spec"
    );
    // Both ways a caller authenticates against this server. A generated client
    // that knows only about bearer tokens can't drive a browser session.
    let schemes = &spec["components"]["securitySchemes"];
    assert!(schemes["BearerAuth"].is_object(), "spec: {body}");
    assert!(schemes["CookieAuth"].is_object(), "spec: {body}");
}

#[test]
fn sync_pull() {
    let base = start_test_server();

    // Insert some data so the change log is non-empty.
    http_request(
        "POST",
        &format!("{base}/api/entities/Todo"),
        Some(r#"{"title": "Sync test", "done": false}"#),
    );

    // Pull changes since sequence 0.
    let (status, body) = http_request("GET", &format!("{base}/api/sync/pull?since=0"), None);
    assert_eq!(status, 200, "sync pull: {body}");
    let resp: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(
        !resp["changes"].as_array().unwrap().is_empty(),
        "expected at least one change"
    );
}

#[test]
fn cors_headers_present() {
    let base = start_test_server();

    // Make a raw request and inspect response headers.
    let host = base.strip_prefix("http://").unwrap();
    let mut stream = TcpStream::connect(host).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    write!(
        stream,
        "GET /health HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();

    let mut response = String::new();
    stream.read_to_string(&mut response).ok();

    assert!(
        response.contains("Access-Control-Allow-Origin"),
        "missing CORS header in response:\n{response}"
    );
    assert!(
        response.contains("X-Content-Type-Options: nosniff"),
        "missing nosniff header"
    );
    assert!(
        response.contains("X-Frame-Options: DENY"),
        "missing X-Frame-Options header"
    );
}

#[test]
fn body_size_limit_normal_request_accepted() {
    let base = start_test_server();

    // A normal-sized request should succeed.
    let (status, body) = http_request(
        "POST",
        &format!("{base}/api/entities/Todo"),
        Some(r#"{"title": "Normal sized", "done": false}"#),
    );
    assert_eq!(status, 201, "normal body should be accepted: {body}");
}
