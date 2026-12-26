//! What a new or unproven account cannot do, in production mode.
//!
//! - An app can turn off password sign-up.
//! - A throwaway address cannot sign up; an account that exists signs in.
//! - An unproven address cannot get an API key.
//! - The manifest is for admins.
//! - Purging a user removes their API keys.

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

fn manifest(sign_up_disabled: bool) -> AppManifest {
    AppManifest {
        manifest_version: MANIFEST_VERSION,
        name: "auth-sign-up-limits".into(),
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
        auth: ManifestAuthConfig {
            password: ManifestAuthPasswordConfig { sign_up_disabled },
            ..Default::default()
        },
        ..Default::default()
    }
}

const ADMIN_TOKEN: &str = "sign-up-limits-admin-token";
const PASSWORD: &str = "an-unusual-long-passphrase-42";

fn start(sign_up_disabled: bool) -> (u16, Arc<Runtime>) {
    static ENV: std::sync::Once = std::sync::Once::new();
    // SAFETY: every test calls `start` first and waits here, so this runs
    // before any server thread in this binary starts.
    ENV.call_once(|| unsafe {
        std::env::set_var("PYLON_DEV_MODE", "0");
        std::env::set_var("PYLON_ADMIN_TOKEN", ADMIN_TOKEN);
        std::env::set_var("PYLON_CORS_ORIGIN", "https://app.test");
        std::env::set_var("PYLON_REQUIRE_EMAIL_VERIFICATION", "1");
        std::env::set_var("PYLON_SESSION_IN_MEMORY", "1");
        std::env::set_var("PYLON_DISABLE_HIBP", "1");
        std::env::set_var("PYLON_AUTH_SIGN_UP_IP_PER_MIN", "1000");
        std::env::set_var("PYLON_AUTH_LOGIN_IP_PER_MIN", "1000");
        std::env::remove_var("PYLON_OPENAPI_PUBLIC");
    });
    let port = loop {
        let base = 20_000 + rand::random::<u16>() % 8_000;
        if (0..4).all(|o| pylon_runtime::listen::port_is_free(base + o)) {
            break base;
        }
    };
    let rt = Arc::new(Runtime::in_memory(manifest(sign_up_disabled)).unwrap());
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

/// A stored account. Returns its id and a session.
fn account(port: u16, rt: &Runtime, email: &str, verified: bool) -> (String, String) {
    let mut row = serde_json::json!({
        "email": email,
        "displayName": email,
        "passwordHash": pylon_auth::password::hash_password(PASSWORD),
        "createdAt": "2026-01-01T00:00:00Z",
    });
    if verified {
        row["emailVerified"] = "2026-01-01T00:00:00Z".into();
    }
    let id = rt.insert("User", &row).unwrap();
    let (status, reply) = call(
        port,
        "POST",
        "/api/auth/password/login",
        None,
        serde_json::json!({ "email": email, "password": PASSWORD }),
    );
    assert_eq!(status, 200, "{reply}");
    (id, reply["token"].as_str().unwrap().to_string())
}

#[test]
fn password_sign_up_can_be_turned_off() {
    let credentials = serde_json::json!({ "email": "new@company.test", "password": PASSWORD });
    let register = |port| {
        call(
            port,
            "POST",
            "/api/auth/password/register",
            None,
            credentials.clone(),
        )
    };
    let (port, rt) = start(true);
    let (status, reply) = register(port);
    assert_eq!(
        (status, code(&reply)),
        (403, "PASSWORD_SIGN_UP_DISABLED"),
        "{reply}"
    );
    assert!(rt
        .lookup("User", "email", "new@company.test")
        .unwrap()
        .is_none());
    // `account` signs in with a password.
    account(port, &rt, "old@company.test", true);

    let (port, _rt) = start(false);
    assert_eq!(register(port).0, 200);
}

#[test]
fn a_throwaway_address_cannot_sign_up_and_an_account_still_signs_in() {
    let (port, rt) = start(false);
    let send = |path: &str, email: &str| {
        let (_, reply) = call(
            port,
            "POST",
            path,
            None,
            serde_json::json!({ "email": email }),
        );
        code(&reply).to_string()
    };
    let disposable = "DISPOSABLE_EMAIL";
    for path in ["/api/auth/magic/send", "/api/auth/magic-link/send"] {
        assert_eq!(send(path, "x@inbox.mailinator.com"), disposable, "{path}");
    }
    let (status, reply) = call(
        port,
        "POST",
        "/api/auth/password/register",
        None,
        serde_json::json!({ "email": "x@mailinator.com", "password": PASSWORD }),
    );
    assert_eq!((status, code(&reply)), (400, disposable));

    account(port, &rt, "early@mailinator.com", true);
    for path in ["/api/auth/magic/send", "/api/auth/magic-link/send"] {
        assert_ne!(send(path, "early@mailinator.com"), disposable, "{path}");
    }

    // An address no server accepts is refused before the domain check.
    let long = format!("x@{}com", "a.".repeat(200_000));
    assert_eq!(send("/api/auth/magic-link/send", &long), "INVALID_EMAIL");
}

#[test]
fn an_unproven_address_cannot_get_an_api_key() {
    let (port, rt) = start(false);
    let create = |token: &str| {
        call(
            port,
            "POST",
            "/api/auth/api-keys",
            Some(token),
            serde_json::json!({ "name": "k" }),
        )
    };
    let (_, unproven) = account(port, &rt, "unproven@company.test", false);
    let (status, reply) = create(&unproven);
    assert_eq!(
        (status, code(&reply)),
        (403, "EMAIL_NOT_VERIFIED"),
        "{reply}"
    );
    // The list stays open.
    let (status, _) = call(
        port,
        "GET",
        "/api/auth/api-keys",
        Some(&unproven),
        serde_json::json!({}),
    );
    assert_eq!(status, 200);

    let (id, proven) = account(port, &rt, "proven@company.test", true);
    let (status, reply) = create(&proven);
    assert_eq!(status, 200, "{reply}");
    let key = reply["key"].as_str().unwrap().to_string();
    let user_of = |token: &str| {
        let (_, me) = call(
            port,
            "GET",
            "/api/auth/me",
            Some(token),
            serde_json::json!({}),
        );
        me["user_id"].as_str().map(String::from)
    };
    assert_eq!(user_of(&key), Some(id.clone()));

    let (status, reply) = call(
        port,
        "DELETE",
        &format!("/api/admin/users/{id}/purge"),
        Some(ADMIN_TOKEN),
        serde_json::json!({}),
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["api_keys_revoked"], 1, "{reply}");
    assert_eq!(user_of(&key), None);
    assert_eq!(user_of(&proven), None);
}

#[test]
fn the_manifest_is_for_admins() {
    let (port, rt) = start(false);
    let get =
        |token: Option<&str>| call(port, "GET", "/api/manifest", token, serde_json::json!({}));
    let (_, session) = account(port, &rt, "someone@company.test", true);
    for token in [None, Some(session.as_str())] {
        let (status, reply) = get(token);
        assert_eq!(status, 404, "{reply}");
        assert!(reply.get("entities").is_none());
    }
    let (status, reply) = get(Some(ADMIN_TOKEN));
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["entities"][0]["name"], "User");
}

#[test]
fn a_user_can_end_one_of_their_sessions() {
    let (port, rt) = start(false);
    let (_, first) = account(port, &rt, "two-devices@company.test", true);
    let (_, stranger) = account(port, &rt, "stranger@company.test", true);
    let none = serde_json::json!({});
    let (_, reply) = call(
        port,
        "POST",
        "/api/auth/password/login",
        None,
        serde_json::json!({ "email": "two-devices@company.test", "password": PASSWORD }),
    );
    let second = reply["token"].as_str().unwrap().to_string();

    let list = |token: &str| call(port, "GET", "/api/auth/sessions", Some(token), none.clone()).1;
    let sessions = list(&first);
    let sessions = sessions.as_array().unwrap();
    assert_eq!(sessions.len(), 2);
    let id_of = |current: bool| {
        let s = sessions.iter().find(|s| s["current"] == current).unwrap();
        s["id"].as_str().unwrap().to_string()
    };
    let end = |token: &str, id: &str| {
        let path = format!("/api/auth/sessions/{id}");
        call(port, "DELETE", &path, Some(token), none.clone())
    };

    let (status, reply) = end(&stranger, &id_of(false));
    assert_eq!((status, code(&reply)), (404, "SESSION_NOT_FOUND"));
    let (_, reply) = call(
        port,
        "POST",
        "/api/auth/api-keys",
        Some(&first),
        serde_json::json!({ "name": "k" }),
    );
    let (status, _) = end(reply["key"].as_str().unwrap(), &id_of(false));
    assert!(matches!(status, 401 | 403), "an API key got {status}");
    assert_eq!(list(&first).as_array().unwrap().len(), 2);

    assert_eq!(end(&first, &id_of(false)).0, 200);
    assert_eq!(list(&second)["error"]["code"], "AUTH_REQUIRED");
    assert_eq!(list(&first).as_array().unwrap().len(), 1);
    assert_eq!(end(&first, &id_of(true)).0, 200);
    assert_eq!(list(&first)["error"]["code"], "AUTH_REQUIRED");
}
