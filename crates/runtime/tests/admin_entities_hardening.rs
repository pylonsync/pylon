//! End-to-end HTTP regression tests for `GET /admin/entities/<E>` hardening:
//! - Preserves `PYLON_METRICS_TOKEN` and `PYLON_ADMIN_TOKEN` access with `Cache-Control: no-store`.
//! - Rejects tenant-scoped admin sessions while allowing unscoped global admin sessions.
//! - Rejects `_`-prefixed internal tables and undeclared entity names with `404 ENTITY_NOT_FOUND`.
//! - Redacts `serverOnly`, `User` secrets, and `encrypted` columns (`"[encrypted]"`).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pylon_kernel::{AppManifest, ManifestEntity, ManifestField};
use pylon_runtime::Runtime;
use serde_json::{json, Value};

const ADMIN_TOKEN: &str = "admin-entities-hardening-admin-token";
const METRICS_TOKEN: &str = "admin-entities-hardening-metrics-token";
const ENCRYPTION_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn init_env() {
    static ENV: std::sync::Once = std::sync::Once::new();
    ENV.call_once(|| {
        // SAFETY: called once per test binary before any server thread starts.
        unsafe {
            // Dev mode allows minting test sessions via POST /api/auth/session,
            // while setting ADMIN_TOKEN and METRICS_TOKEN keeps dev_admin_open == false
            // so /admin/entities/<E> strictly enforces auth.
            std::env::set_var("PYLON_DEV_MODE", "1");
            std::env::set_var("PYLON_ADMIN_TOKEN", ADMIN_TOKEN);
            std::env::set_var("PYLON_METRICS_TOKEN", METRICS_TOKEN);
            std::env::set_var("PYLON_ENCRYPTION_KEY", ENCRYPTION_KEY);
            std::env::set_var("PYLON_JOBS_IN_MEMORY", "1");
            std::env::set_var("PYLON_SESSION_IN_MEMORY", "1");
            std::env::remove_var("PYLON_ADMIN_EMAILS");
            std::env::set_var("PYLON_AUTH_LOGIN_IP_PER_MIN", "1000");
        }
    });
}

fn field(name: &str, ty: &str) -> ManifestField {
    ManifestField {
        name: name.into(),
        field_type: ty.into(),
        optional: true,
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
    }
}

fn test_runtime() -> Arc<Runtime> {
    init_env();
    let mut manifest = AppManifest {
        manifest_version: 1,
        name: "admin-entities-hardening".into(),
        version: "0.1.0".into(),
        ..Default::default()
    };
    manifest.entities = vec![
        ManifestEntity {
            name: "User".into(),
            fields: vec![
                field("isAdmin", "bool"),
                field("email", "string"),
                field("emailVerified", "bool"),
                field("passwordHash", "string"),
                field("totpSecret", "string"),
            ],
            ..Default::default()
        },
        ManifestEntity {
            name: "Org".into(),
            fields: vec![field("name", "string")],
            ..Default::default()
        },
        ManifestEntity {
            name: "OrgMember".into(),
            fields: vec![
                field("orgId", "string"),
                field("userId", "string"),
                field("role", "string"),
            ],
            ..Default::default()
        },
        ManifestEntity {
            name: "Note".into(),
            fields: vec![
                field("name", "string"),
                ManifestField {
                    server_only: true,
                    ..field("internalFlag", "string")
                },
                ManifestField {
                    encrypted: true,
                    server_only: true,
                    ..field("secret", "string")
                },
            ],
            ..Default::default()
        },
    ];
    manifest.auth.user.entity = "User".into();
    manifest.auth.user.admin_field = Some("isAdmin".into());
    Arc::new(Runtime::in_memory(manifest).unwrap())
}

fn available_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(16_500);
    for _ in 0..200 {
        let base = NEXT.fetch_add(4, Ordering::Relaxed);
        let ok = (0..4).all(|off| pylon_runtime::listen::port_is_free(base + off));
        if ok {
            return base;
        }
    }
    panic!("no free 4-port block");
}

fn start_server(rt: Arc<Runtime>) -> u16 {
    init_env();
    let port = available_port();
    let rt2 = Arc::clone(&rt);
    let boot_err: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));
    let boot_err_thread = Arc::clone(&boot_err);
    std::thread::spawn(move || {
        if let Err(e) = pylon_runtime::server::start(rt2, port) {
            *boot_err_thread.lock().unwrap() = Some(e.to_string());
        }
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut ready = false;
    while std::time::Instant::now() < deadline {
        if TcpStream::connect(format!("127.0.0.1:{port}")).is_ok() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        ready,
        "test server never bound 127.0.0.1:{port} within 15s (server error: {:?})",
        boot_err.lock().unwrap()
    );
    port
}

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|e| panic!("invalid JSON body ({e}): {}", self.body))
    }
}

fn http(
    port: u16,
    method: &str,
    path: &str,
    auth: Option<&str>,
    body: Option<&str>,
) -> HttpResponse {
    let body_str = body.unwrap_or("");
    let mut hdrs = format!(
        "Host: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body_str.len()
    );
    if let Some(t) = auth {
        hdrs.push_str(&format!("Authorization: Bearer {t}\r\n"));
    }
    let req = format!("{method} {path} HTTP/1.1\r\n{hdrs}\r\n{body_str}");
    let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(15))).ok();
    s.write_all(req.as_bytes()).unwrap();
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf).to_string();
    let (head, resp_body) = match text.find("\r\n\r\n") {
        Some(i) => (&text[..i], text[i + 4..].to_string()),
        None => (text.as_str(), String::new()),
    };
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let headers = lines
        .filter_map(|line| {
            let (k, v) = line.split_once(':')?;
            Some((k.trim().to_string(), v.trim().to_string()))
        })
        .collect();
    HttpResponse {
        status,
        headers,
        body: resp_body,
    }
}

fn mint_session(port: u16, user_id: &str) -> String {
    let resp = http(
        port,
        "POST",
        "/api/auth/session",
        None,
        Some(&json!({ "user_id": user_id }).to_string()),
    );
    assert_eq!(resp.status, 201, "session mint failed: {}", resp.body);
    resp.json()["token"]
        .as_str()
        .expect("session token")
        .to_string()
}

#[test]
fn admin_entities_accepts_metrics_and_admin_tokens_with_no_store() {
    let rt = test_runtime();
    rt.insert("Note", &json!({ "name": "hello" })).unwrap();
    let port = start_server(Arc::clone(&rt));

    for token in [METRICS_TOKEN, ADMIN_TOKEN] {
        let resp = http(port, "GET", "/admin/entities/Note", Some(token), None);
        assert_eq!(resp.status, 200, "token failed: {}", resp.body);
        let cache_control = resp
            .header("Cache-Control")
            .unwrap_or_else(|| panic!("missing Cache-Control header: {:?}", resp.headers));
        assert!(
            cache_control.eq_ignore_ascii_case("no-store"),
            "expected Cache-Control: no-store, got {cache_control}"
        );
        let rows = resp.json()["data"].as_array().unwrap().clone();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["name"], "hello");
    }
}

#[test]
fn admin_entities_rejects_tenant_scoped_admin_session() {
    let rt = test_runtime();
    let admin_id = rt
        .insert(
            "User",
            &json!({
                "email": "admin@example.test",
                "emailVerified": true,
                "isAdmin": true
            }),
        )
        .unwrap();
    let org_id = rt.insert("Org", &json!({ "name": "Org One" })).unwrap();
    rt.insert(
        "OrgMember",
        &json!({ "orgId": org_id, "userId": admin_id, "role": "admin" }),
    )
    .unwrap();
    rt.insert("Note", &json!({ "name": "row-1" })).unwrap();

    let port = start_server(Arc::clone(&rt));

    let unscoped_token = mint_session(port, &admin_id);
    let scoped_token = mint_session(port, &admin_id);
    let select = http(
        port,
        "POST",
        "/api/auth/select-org",
        Some(&scoped_token),
        Some(&json!({ "orgId": org_id }).to_string()),
    );
    assert_eq!(select.status, 200, "select-org failed: {}", select.body);

    let scoped_resp = http(
        port,
        "GET",
        "/admin/entities/Note",
        Some(&scoped_token),
        None,
    );
    assert_eq!(
        scoped_resp.status, 401,
        "tenant-scoped admin session must be rejected: {}",
        scoped_resp.body
    );
    for (method, path) in [
        ("GET", "/api/admin/encryption"),
        ("POST", "/api/admin/encryption/rotate"),
    ] {
        let scoped = http(port, method, path, Some(&scoped_token), Some("{}"));
        assert_eq!(scoped.status, 403, "{method} {path}: {}", scoped.body);
        let global = http(port, method, path, Some(&unscoped_token), Some("{}"));
        assert_eq!(global.status, 200, "{method} {path}: {}", global.body);
    }

    let unscoped_resp = http(
        port,
        "GET",
        "/admin/entities/Note",
        Some(&unscoped_token),
        None,
    );
    assert_eq!(
        unscoped_resp.status, 200,
        "unscoped global admin session must be accepted: {}",
        unscoped_resp.body
    );
}

#[test]
fn admin_entities_rejects_internal_and_undeclared_tables() {
    let rt = test_runtime();
    let port = start_server(Arc::clone(&rt));

    for entity in ["_Connection", "NonExistent"] {
        let resp = http(
            port,
            "GET",
            &format!("/admin/entities/{entity}"),
            Some(ADMIN_TOKEN),
            None,
        );
        assert_eq!(
            resp.status, 404,
            "expected 404 for {entity}, got {}: {}",
            resp.status, resp.body
        );
        assert!(
            resp.body.contains("ENTITY_NOT_FOUND"),
            "expected ENTITY_NOT_FOUND for {entity}, got: {}",
            resp.body
        );
    }
}

#[test]
fn admin_entities_redacts_server_only_user_secrets_and_encrypted_fields() {
    let rt = test_runtime();
    rt.insert(
        "User",
        &json!({
            "email": "operator@example.test",
            "emailVerified": true,
            "isAdmin": true,
            "passwordHash": "$argon2id$v=19$super-secret-hash",
            "totpSecret": "JBSWY3DPEHPK3PXP"
        }),
    )
    .unwrap();
    let plaintext_secret = "sk_live_plaintext_never_emit";
    rt.insert(
        "Note",
        &json!({
            "name": "public-note",
            "internalFlag": "internal-only-value",
            "secret": plaintext_secret
        }),
    )
    .unwrap();

    let port = start_server(Arc::clone(&rt));

    let user_resp = http(port, "GET", "/admin/entities/User", Some(ADMIN_TOKEN), None);
    assert_eq!(user_resp.status, 200, "{}", user_resp.body);
    let users = user_resp.json()["data"].as_array().unwrap().clone();
    assert_eq!(users.len(), 1);
    assert_eq!(users[0]["email"], "operator@example.test");
    assert!(
        users[0].get("passwordHash").is_none(),
        "passwordHash leaked: {}",
        users[0]
    );
    assert!(
        users[0].get("totpSecret").is_none(),
        "totpSecret leaked: {}",
        users[0]
    );

    let note_resp = http(port, "GET", "/admin/entities/Note", Some(ADMIN_TOKEN), None);
    assert_eq!(note_resp.status, 200, "{}", note_resp.body);
    assert!(
        !note_resp.body.contains(plaintext_secret),
        "encrypted plaintext leaked in response body: {}",
        note_resp.body
    );
    let notes = note_resp.json()["data"].as_array().unwrap().clone();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["name"], "public-note");
    assert!(
        notes[0].get("internalFlag").is_none(),
        "server_only internalFlag leaked: {}",
        notes[0]
    );
    assert_eq!(
        notes[0]["secret"], "[encrypted]",
        "encrypted field should be masked as [encrypted]: {}",
        notes[0]
    );
}
