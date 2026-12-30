//! Auth settings from the environment: a wrong value stops the start, and each
//! setting applies to the routes it is for.

#[path = "support/passkey.rs"]
mod passkey;

use passkey::Passkey;
use pylon_kernel::*;
use pylon_runtime::Runtime;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

fn post(port: u16, path: &str, token: Option<&str>, body: Value) -> (u16, Value) {
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let body = body.to_string();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    write!(
        stream,
        "POST {path} HTTP/1.1\r\nHost: localhost:{port}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).ok();
    let (head, body) = raw.split_once("\r\n\r\n").expect("an answer");
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

/// One test, because the settings are for the whole process.
#[test]
fn auth_settings_are_checked_at_start_and_applied() {
    const SETTING: &str = "PYLON_PASSKEY_REQUIRE_USER_VERIFICATION";
    // SAFETY: the only test of this binary, before any server thread starts.
    unsafe {
        std::env::set_var("PYLON_DEV_MODE", "1");
        std::env::set_var("PYLON_ADMIN_TOKEN", "passkey-test-admin");
        std::env::set_var("PYLON_SESSION_IN_MEMORY", "1");
    }
    let manifest = || AppManifest {
        manifest_version: MANIFEST_VERSION,
        name: "auth-settings".into(),
        version: "0.1.0".into(),
        entities: vec![ManifestEntity {
            name: "User".into(),
            fields: vec![ManifestField {
                name: "email".into(),
                field_type: "string".into(),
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
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let free_port = || loop {
        let base = 20_000 + rand::random::<u16>() % 8_000;
        if (0..4).all(|o| pylon_runtime::listen::port_is_free(base + o)) {
            return base;
        }
    };
    // Wrong and half-set values stop the start, and the error names the setting.
    for (set, value, named) in [
        (SETTING, "yes", SETTING),
        (
            "PYLON_CAPTCHA_PROVIDER",
            "turnstile",
            "PYLON_CAPTCHA_SECRET",
        ),
        ("PYLON_CAPTCHA_SECRET", "s", "PYLON_CAPTCHA_PROVIDER"),
        (
            "PYLON_AUDIT_RETENTION_DAYS",
            "1y",
            "PYLON_AUDIT_RETENTION_DAYS",
        ),
    ] {
        std::env::set_var(set, value);
        let rt = Arc::new(Runtime::in_memory(manifest()).unwrap());
        let refused = pylon_runtime::server::start(rt, free_port())
            .unwrap_err()
            .to_string();
        assert!(refused.contains(named), "{set}={value}: {refused}");
        std::env::remove_var(set);
    }

    let port = free_port();
    let rt = Arc::new(Runtime::in_memory(manifest()).unwrap());
    let user = rt
        .insert("User", &json!({ "email": "ada@corp.test" }))
        .unwrap();
    std::thread::spawn(move || pylon_runtime::server::start(rt, port).unwrap());
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(std::time::Instant::now() < deadline, "server did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let (status, session) = post(
        port,
        "/api/auth/session",
        Some("passkey-test-admin"),
        json!({ "user_id": user }),
    );
    assert_eq!(status, 201, "{session}");
    let session = session["token"].as_str().unwrap();
    let code = |reply: &Value| reply["error"]["code"].as_str().unwrap().to_string();

    // Without the setting, both answers say what the device checked.
    let touched = Passkey::new();
    let mut checked = Passkey::new();
    checked.verifies_user = true;
    for (passkey, verified) in [(&touched, false), (&checked, true)] {
        let (status, reply) = passkey.register(port, session);
        assert_eq!((status, &reply["userVerified"]), (200, &json!(verified)));
        let (status, reply) = passkey.sign_in(port);
        assert_eq!((status, &reply["userVerified"]), (200, &json!(verified)));
    }
    let (status, reply) = Passkey::new().register_as(port, session, &"x".repeat(201));
    assert_eq!((status, code(&reply).as_str()), (400, "INVALID_NAME"));

    std::env::set_var(SETTING, "true");
    for (passkey, expected) in [(&touched, 401), (&checked, 200)] {
        let (status, reply) = passkey.sign_in(port);
        assert_eq!(status, expected, "{reply}");
        if status == 401 {
            assert_eq!(code(&reply), "USER_VERIFICATION_REQUIRED");
        }
        assert_eq!(passkey.register(port, session).0, expected);
    }
    let (_, begin) = post(port, "/api/auth/passkey/login/begin", None, json!({}));
    assert_eq!(begin["userVerification"], "required");

    // One client cannot open registrations without end.
    let refused = (0..40).find_map(|_| {
        let begin = "/api/auth/passkey/register/begin";
        let (status, reply) = post(port, begin, Some(session), json!({}));
        (status == 429).then(|| code(&reply))
    });
    assert_eq!(refused.as_deref(), Some("RATE_LIMITED"));

    // With a CAPTCHA, every route that sends mail or texts, or makes an
    // account, needs a token.
    std::env::set_var("PYLON_AUTH_SEND_IP_PER_MIN", "100");
    std::env::set_var("PYLON_CAPTCHA_PROVIDER", "turnstile");
    std::env::set_var("PYLON_CAPTCHA_SECRET", "s");
    for (route, body) in [
        ("magic/send", json!({ "email": "a@corp.test" })),
        ("magic-link/send", json!({ "email": "a@corp.test" })),
        ("password/reset/request", json!({ "email": "a@corp.test" })),
        ("phone/send-code", json!({ "phone": "+15550100" })),
        (
            "password/register",
            json!({ "email": "a@corp.test", "password": "correct horse battery" }),
        ),
    ] {
        let (status, reply) = post(port, &format!("/api/auth/{route}"), None, body);
        assert_eq!(
            (status, code(&reply).as_str()),
            (400, "CAPTCHA_FAILED"),
            "{route}"
        );
    }
}
