//! Who can spend the app's LLM budget through `/api/llm/complete` and
//! `/api/ai/stream`: admins, and users with a proven email when the app sets
//! `llm({ clientAccess: true })`. Never a guest.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use pylon_kernel::*;
use pylon_runtime::Runtime;

fn string_field(name: &str, optional: bool) -> ManifestField {
    ManifestField {
        name: name.into(),
        field_type: "string".into(),
        optional,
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

fn manifest(client_access: bool) -> AppManifest {
    AppManifest {
        manifest_version: MANIFEST_VERSION,
        name: "llm-client-access".into(),
        version: "0.1.0".into(),
        entities: vec![ManifestEntity {
            name: "User".into(),
            fields: [
                "email",
                "displayName",
                "emailVerified",
                "passwordHash",
                "avatarColor",
                "createdAt",
            ]
            .map(|name| string_field(name, true))
            .to_vec(),
            crdt: false,
            ..Default::default()
        }],
        llm: ManifestLlmConfig {
            client_access,
            ..Default::default()
        },
        ..Default::default()
    }
}

const ADMIN_TOKEN: &str = "llm-client-access-admin-token";
const PASSWORD: &str = "an-unusual-long-passphrase-42";

fn start(client_access: bool) -> (u16, Arc<Runtime>) {
    static ENV: std::sync::Once = std::sync::Once::new();
    // SAFETY: every test calls `start` first and waits here, so this runs
    // before any server thread in this binary starts.
    ENV.call_once(|| unsafe {
        std::env::set_var("PYLON_DEV_MODE", "0");
        std::env::set_var("PYLON_ADMIN_TOKEN", ADMIN_TOKEN);
        std::env::set_var("PYLON_CORS_ORIGIN", "https://app.test");
        std::env::set_var("PYLON_SESSION_IN_MEMORY", "1");
        std::env::set_var("PYLON_DISABLE_HIBP", "1");
        for name in [
            "PYLON_LLM_PROVIDER",
            "PYLON_AI_PROVIDER",
            "PYLON_AI_API_KEY",
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
        ] {
            std::env::remove_var(name);
        }
        std::env::set_var("PYLON_AI_RATE_LIMIT_MAX", "2");
    });
    let port = loop {
        let base = 20_000 + rand::random::<u16>() % 8_000;
        if (0..4).all(|o| pylon_runtime::listen::port_is_free(base + o)) {
            break base;
        }
    };
    let rt = Arc::new(Runtime::in_memory(manifest(client_access)).unwrap());
    let server_rt = Arc::clone(&rt);
    std::thread::spawn(move || {
        if let Err(e) = pylon_runtime::server::start(server_rt, port) {
            eprintln!("server: {e}");
        }
    });
    for _ in 0..100 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return (port, rt);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("server did not start");
}

fn call(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: serde_json::Value,
) -> (u16, serde_json::Value) {
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let body = body.to_string();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost:{port}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).ok();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw.as_str(), ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (
        status,
        serde_json::from_str(body).unwrap_or(serde_json::Value::Null),
    )
}

fn code(reply: &serde_json::Value) -> &str {
    reply["error"]["code"].as_str().unwrap_or("")
}

/// A session of a stored account.
fn account(port: u16, rt: &Runtime, email: &str, verified: bool) -> String {
    let mut row = serde_json::json!({
        "email": email,
        "displayName": email,
        "passwordHash": pylon_auth::password::hash_password(PASSWORD),
        "createdAt": "2026-01-01T00:00:00Z",
    });
    if verified {
        row["emailVerified"] = "2026-01-01T00:00:00Z".into();
    }
    rt.insert("User", &row).unwrap();
    let (status, reply) = call(
        port,
        "POST",
        "/api/auth/password/login",
        None,
        serde_json::json!({ "email": email, "password": PASSWORD }),
    );
    assert_eq!(status, 200, "{reply}");
    reply["token"].as_str().unwrap().to_string()
}

#[test]
fn only_a_proven_account_in_an_app_that_allows_it_can_call_the_llm_routes() {
    let routes = ["/api/llm/complete", "/api/ai/stream"];
    fn ask(port: u16, path: &str, token: Option<&str>) -> (u16, String) {
        let body = serde_json::json!({ "messages": [{ "role": "user", "content": "hi" }] });
        let (status, reply) = call(port, "POST", path, token, body);
        (status, code(&reply).to_string())
    }
    let refused = |status, code: &str| (status, code.to_string());

    for client_access in [false, true] {
        let (port, rt) = start(client_access);
        let (_, guest) = call(port, "POST", "/api/auth/guest", None, serde_json::json!({}));
        let guest = guest["token"].as_str().expect("a guest session");
        let unproven = account(port, &rt, "unproven@company.test", false);
        let proven = account(port, &rt, "proven@company.test", true);

        for path in routes {
            for token in [None, Some(guest)] {
                assert_eq!(ask(port, path, token), refused(401, "AUTH_REQUIRED"));
            }
            // No provider is configured, so 503 means the call was let in.
            assert_eq!(ask(port, path, Some(ADMIN_TOKEN)).0, 503);
            if client_access {
                let unproven = ask(port, path, Some(&unproven));
                assert_eq!(unproven, refused(403, "EMAIL_NOT_VERIFIED"));
                assert_eq!(ask(port, path, Some(&proven)).0, 503);
            } else {
                for token in [&unproven, &proven] {
                    let reply = ask(port, path, Some(token));
                    assert_eq!(reply, refused(403, "LLM_CLIENT_ACCESS_DISABLED"));
                }
            }
        }
        if client_access {
            let third = ask(port, routes[0], Some(&proven));
            assert_eq!(third, refused(429, "RATE_LIMITED"));
        }
    }
}
