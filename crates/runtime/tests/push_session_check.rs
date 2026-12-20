//! A client write names the session it was made in (`expect`), and the
//! server refuses it with `409 SESSION_CHANGED` when the request's session
//! names another user or tenant.
//!
//! The case this guards: the client queues a write while the app shows
//! org A, the session switches to org B (`/api/auth/select-org`, from this
//! tab or another), and the push reaches the server before the client has
//! read the new session. Without the check the write is applied in org B.
//!
//! Each scenario runs against a real server on SQLite and, with
//! `PYLON_TEST_PG_URL` set, on Postgres (one database, so
//! `--test-threads=1`):
//!
//! ```sh
//! PYLON_TEST_PG_URL=postgres://localhost:5432/pylon_test \
//!   cargo test -p pylon-runtime --test push_session_check -- --test-threads=1
//! ```

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use pylon_kernel::*;
use pylon_runtime::Runtime;
use serde_json::{json, Value};

/// Org ids. Client-supplied row ids must be 40-char lowercase hex.
const ORG_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ORG_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn field(name: &str) -> ManifestField {
    ManifestField {
        name: name.into(),
        field_type: "string".into(),
        optional: true,
        ..Default::default()
    }
}

fn manifest() -> AppManifest {
    AppManifest {
        manifest_version: MANIFEST_VERSION,
        name: "push-session-check".into(),
        version: "0.1.0".into(),
        entities: vec![
            ManifestEntity {
                name: "Org".into(),
                fields: vec![field("name")],
                ..Default::default()
            },
            ManifestEntity {
                name: "OrgMember".into(),
                fields: vec![field("orgId"), field("userId"), field("role")],
                ..Default::default()
            },
            // Any signed-in user may write a note, so only the session
            // check stands between an org-A write and org B.
            ManifestEntity {
                name: "Note".into(),
                fields: vec![field("title")],
                sync: true,
                ..Default::default()
            },
        ],
        policies: vec![
            ManifestPolicy {
                name: "Note_signed_in".into(),
                entity: Some("Note".into()),
                allow: "auth.userId != null".into(),
                ..Default::default()
            },
            ManifestPolicy {
                name: "Org_admin".into(),
                entity: Some("Org".into()),
                allow: "auth.isAdmin".into(),
                ..Default::default()
            },
            ManifestPolicy {
                name: "OrgMember_admin".into(),
                entity: Some("OrgMember".into()),
                allow: "auth.isAdmin".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    }
}

fn request(port: u16, method: &str, path: &str, body: &str, token: Option<&str>) -> (u16, Value) {
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{auth}Connection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    stream.write_all(req.as_bytes()).expect("write");
    let mut resp = String::new();
    stream.read_to_string(&mut resp).ok();
    let status = resp
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = resp.split("\r\n\r\n").nth(1).unwrap_or("");
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

fn free_port() -> u16 {
    // The server binds port..port+3 (HTTP, WS, SSE, shard WS).
    for _ in 0..200 {
        let base = 20_000 + rand::random::<u16>() % 8_000;
        if (0..4).all(|o| pylon_runtime::listen::port_is_free(base + o)) {
            return base;
        }
    }
    panic!("no free port block");
}

struct App {
    name: &'static str,
    port: u16,
    runtime: Arc<Runtime>,
    /// alice, a member of org A and org B, with org A selected.
    alice: String,
    _dir: Option<tempfile::TempDir>,
}

fn set_env() {
    static ENV: std::sync::Once = std::sync::Once::new();
    ENV.call_once(|| {
        let files = std::env::temp_dir().join(format!("pylon-push-session-{}", std::process::id()));
        std::fs::create_dir_all(&files).unwrap();
        // SAFETY: once per binary, before any server thread starts.
        unsafe {
            std::env::set_var("PYLON_DEV_MODE", "1");
            std::env::set_var("PYLON_FILES_DIR", &files);
        }
    });
}

fn serve(name: &'static str, runtime: Runtime, dir: Option<tempfile::TempDir>) -> App {
    let port = free_port();
    let runtime = Arc::new(runtime);
    let rt = Arc::clone(&runtime);
    std::thread::spawn(move || {
        let _ = pylon_runtime::server::start(rt, port);
    });
    let ready = (0..600).any(|_| {
        if TcpStream::connect(("127.0.0.1", port)).is_ok()
            && request(port, "GET", "/health", "", None).0 == 200
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
        false
    });
    assert!(
        ready,
        "{name}: server on port {port} never answered /health"
    );
    for org in [ORG_A, ORG_B] {
        runtime
            .insert("Org", &json!({"id": org, "name": org}))
            .unwrap();
        runtime
            .insert(
                "OrgMember",
                &json!({"orgId": org, "userId": "alice", "role": "member"}),
            )
            .unwrap();
    }
    let (s, body) = request(
        port,
        "POST",
        "/api/auth/session",
        r#"{"user_id":"alice"}"#,
        None,
    );
    assert!(s == 200 || s == 201, "{name}: session: {s} {body}");
    let alice = body["token"].as_str().unwrap().to_string();
    let app = App {
        name,
        port,
        runtime,
        alice,
        _dir: dir,
    };
    app.select_org(ORG_A);
    app
}

fn sqlite() -> App {
    set_env();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.db");
    let rt = Runtime::open(path.to_str().unwrap(), manifest()).unwrap();
    serve("sqlite", rt, Some(dir))
}

fn postgres(url: &str) -> App {
    set_env();
    let mut admin = postgres::Client::connect(url, postgres::NoTls).unwrap();
    admin
        .batch_execute("DROP TABLE IF EXISTS \"Org\", \"OrgMember\", \"Note\" CASCADE")
        .unwrap();
    let mut adapter =
        pylon_storage::postgres::live::LivePostgresAdapter::connect(url).expect("connect");
    let plan = adapter.plan_from_live(&manifest()).expect("plan");
    adapter.apply_plan(&plan).expect("apply schema");
    let rt = Runtime::open_postgres(url, manifest()).expect("open postgres runtime");
    serve("postgres", rt, None)
}

/// Run `scenario` on SQLite, then on Postgres when a test database is set.
fn on_both(scenario: impl Fn(&App)) {
    scenario(&sqlite());
    if let Ok(url) = std::env::var("PYLON_TEST_PG_URL") {
        scenario(&postgres(&url));
    }
}

fn row_id(n: u8) -> String {
    format!("{n:040x}")
}

impl App {
    fn select_org(&self, org: &str) {
        let (s, body) = request(
            self.port,
            "POST",
            "/api/auth/select-org",
            &json!({ "orgId": org }).to_string(),
            Some(&self.alice),
        );
        assert_eq!(s, 200, "{}: select-org: {body}", self.name);
    }

    fn push(&self, token: Option<&str>, body: Value) -> (u16, Value) {
        request(
            self.port,
            "POST",
            "/api/sync/push",
            &body.to_string(),
            token,
        )
    }

    fn note(&self, id: &str) -> Option<Value> {
        use pylon_http::DataStore;
        DataStore::get_by_id(self.runtime.as_ref(), "Note", id).unwrap()
    }
}

fn insert(id: &str, op_id: &str, title: &str) -> Value {
    json!({
        "entity": "Note", "row_id": id, "kind": "insert",
        "data": {"id": id, "title": title}, "op_id": op_id,
    })
}

fn expect(user: Option<&str>, tenant: Option<&str>) -> Value {
    json!({ "user_id": user, "tenant_id": tenant })
}

/// A push made in the request's session applies.
#[test]
fn a_push_for_the_current_session_applies() {
    on_both(|app| {
        let id = row_id(1);
        let (s, body) = app.push(
            Some(&app.alice),
            json!({
                "changes": [insert(&id, "op-1", "in a")],
                "expect": expect(Some("alice"), Some(ORG_A)),
            }),
        );
        assert_eq!(s, 200, "{}: {body}", app.name);
        assert_eq!(
            body["results"][0]["status"], "applied",
            "{}: {body}",
            app.name
        );
        assert_eq!(app.note(&id).unwrap()["title"], "in a", "{}", app.name);
    });
}

/// A push made in org A that reaches the server after the switch to org B
/// applies nothing, and claims no op id: the same op sent again for org B
/// applies.
#[test]
fn a_push_made_before_an_org_switch_is_refused_whole() {
    on_both(|app| {
        let (a, b) = (row_id(2), row_id(3));
        app.select_org(ORG_B);
        let (s, body) = app.push(
            Some(&app.alice),
            json!({
                "changes": [insert(&a, "op-2", "made in a"), insert(&b, "op-3", "made in a")],
                "expect": expect(Some("alice"), Some(ORG_A)),
            }),
        );
        assert_eq!(s, 409, "{}: {body}", app.name);
        assert_eq!(
            body["error"]["code"], "SESSION_CHANGED",
            "{}: {body}",
            app.name
        );
        assert!(app.note(&a).is_none(), "{}: first op applied", app.name);
        assert!(app.note(&b).is_none(), "{}: second op applied", app.name);

        // No op id was claimed: the same ops apply for the session they
        // name.
        let (s, body) = app.push(
            Some(&app.alice),
            json!({
                "changes": [insert(&a, "op-2", "made in b"), insert(&b, "op-3", "made in b")],
                "expect": expect(Some("alice"), Some(ORG_B)),
            }),
        );
        assert_eq!(s, 200, "{}: {body}", app.name);
        for r in body["results"].as_array().unwrap() {
            assert_eq!(r["status"], "applied", "{}: {body}", app.name);
        }
        assert_eq!(app.note(&a).unwrap()["title"], "made in b", "{}", app.name);
    });
}

/// `expect` names a user, a tenant, or none; each must match exactly.
#[test]
fn a_push_for_another_user_or_no_tenant_is_refused() {
    on_both(|app| {
        let cases = [
            (Some(app.alice.as_str()), expect(Some("bob"), Some(ORG_A))),
            (Some(app.alice.as_str()), expect(Some("alice"), None)),
            // Signed out since: the request has no user.
            (None, expect(Some("alice"), Some(ORG_A))),
        ];
        for (n, (token, expected)) in cases.into_iter().enumerate() {
            let id = row_id(10 + n as u8);
            let (s, body) = app.push(
                token,
                json!({
                    "changes": [insert(&id, &format!("op-x{n}"), "x")],
                    "expect": expected,
                }),
            );
            assert_eq!(s, 409, "{} case {n}: {body}", app.name);
            assert_eq!(
                body["error"]["code"], "SESSION_CHANGED",
                "{}: {body}",
                app.name
            );
            assert!(app.note(&id).is_none(), "{} case {n}: applied", app.name);
        }
    });
}

/// A client from before `expect` keeps today's behavior.
#[test]
fn a_push_without_expect_is_not_checked() {
    on_both(|app| {
        let id = row_id(20);
        app.select_org(ORG_B);
        let (s, body) = app.push(
            Some(&app.alice),
            json!({ "changes": [insert(&id, "op-20", "old client")] }),
        );
        assert_eq!(s, 200, "{}: {body}", app.name);
        assert_eq!(
            body["results"][0]["status"], "applied",
            "{}: {body}",
            app.name
        );
        assert!(app.note(&id).is_some(), "{}", app.name);
    });
}

/// `/api/files/init` records the file's owner (user and tenant) from the
/// request, so it checks `expect` the same way before it stores anything.
#[test]
fn a_file_upload_queued_in_another_session_is_refused() {
    on_both(|app| {
        app.select_org(ORG_B);
        let init = |expected: Option<Value>| {
            let mut body = json!({"filename": "f.txt", "mimeType": "text/plain", "size": 3});
            if let Some(e) = expected {
                body["expect"] = e;
            }
            request(
                app.port,
                "POST",
                "/api/files/init",
                &body.to_string(),
                Some(&app.alice),
            )
        };
        let (s, body) = init(Some(expect(Some("alice"), Some(ORG_A))));
        assert_eq!(s, 409, "{}: {body}", app.name);
        assert_eq!(
            body["error"]["code"], "SESSION_CHANGED",
            "{}: {body}",
            app.name
        );
        assert!(body.get("assetId").is_none(), "{}: {body}", app.name);

        let (s, body) = init(Some(expect(Some("alice"), Some(ORG_B))));
        assert_eq!(s, 200, "{}: {body}", app.name);
        assert!(body["assetId"].is_string(), "{}: {body}", app.name);

        let (s, body) = init(None);
        assert_eq!(s, 200, "{}: {body}", app.name);

        let (s, body) = init(Some(json!("org-a")));
        assert_eq!(s, 400, "{}: {body}", app.name);
    });
}
