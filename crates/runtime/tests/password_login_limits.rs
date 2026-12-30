//! Wrong passwords block a client network for one account, and not a browser
//! that signed in to the account before. Studio operators have their own
//! counters.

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

fn datetime_field(name: &str, optional: bool) -> ManifestField {
    ManifestField {
        field_type: "datetime".into(),
        ..string_field(name, optional)
    }
}

fn entity(name: &str, fields: Vec<ManifestField>) -> ManifestEntity {
    ManifestEntity {
        name: name.into(),
        fields,
        crdt: false,
        ..Default::default()
    }
}

fn manifest() -> AppManifest {
    AppManifest {
        manifest_version: MANIFEST_VERSION,
        name: "password-login-limits".into(),
        version: "0.1.0".into(),
        entities: vec![entity(
            "User",
            vec![
                string_field("email", false),
                string_field("displayName", true),
                string_field("passwordHash", true),
                string_field("totpSecret", true),
                string_field("totpBackupCodes", true),
                string_field("avatarColor", true),
                datetime_field("createdAt", true),
                datetime_field("emailVerified", true),
            ],
        )],
        ..Default::default()
    }
}

const ADMIN_TOKEN: &str = "password-limits-admin-token";

fn start() -> (u16, Arc<Runtime>) {
    // SAFETY: set before any server thread in this binary starts.
    unsafe {
        std::env::set_var("PYLON_DEV_MODE", "1");
        // Every request here comes from one address.
        std::env::set_var("PYLON_AUTH_LOGIN_IP_PER_MIN", "1000");
        std::env::set_var("PYLON_ADMIN_TOKEN", ADMIN_TOKEN);
    }
    let port = loop {
        let base = 20_000 + rand::random::<u16>() % 8_000;
        if (0..4).all(|o| pylon_runtime::listen::port_is_free(base + o)) {
            break base;
        }
    };
    let rt = Arc::new(Runtime::in_memory(manifest()).unwrap());
    let server_rt = Arc::clone(&rt);
    std::thread::spawn(move || {
        let _ = pylon_runtime::server::start(server_rt, port);
    });
    for _ in 0..100 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return (port, rt);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("server did not start");
}

/// One request. Answers the status, the `name=value` of each cookie, and the
/// body.
fn send(
    port: u16,
    path: &str,
    content_type: &str,
    headers: &str,
    body: &str,
) -> (u16, Vec<String>, String) {
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost:{port}\r\nOrigin: http://localhost:{port}\r\n{headers}Content-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).ok();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw.as_str(), ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let cookies = head
        .lines()
        .filter_map(|l| l.split_once(": "))
        .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
        .map(|(_, v)| v.split(';').next().unwrap().to_string())
        .collect();
    (status, cookies, body.to_string())
}

fn named(cookies: &[String], name: &str) -> String {
    cookies
        .iter()
        .find(|c| c.starts_with(&format!("{name}=")))
        .unwrap_or_else(|| panic!("no {name} cookie in {cookies:?}"))
        .clone()
}

const PASSWORD: &str = "correct-horse-battery-9";
const JSON: &str = "application/json";
const FORM: &str = "application/x-www-form-urlencoded";

#[test]
fn wrong_passwords_do_not_block_a_known_browser() {
    let (port, _rt) = start();
    let login = |email: &str, password: &str, cookie: &str| {
        let headers = match cookie {
            "" => String::new(),
            cookie => format!("Cookie: {cookie}\r\n"),
        };
        send(
            port,
            "/api/auth/password/login",
            JSON,
            &headers,
            &format!(r#"{{"email":"{email}","password":"{password}"}}"#),
        )
    };
    for email in ["ada@example.com", "bea@example.com"] {
        let (status, _, body) = send(
            port,
            "/api/auth/password/register",
            JSON,
            "",
            &format!(r#"{{"email":"{email}","password":"{PASSWORD}"}}"#),
        );
        assert_eq!(status, 200, "{body}");
    }
    let (status, _, body) = send(
        port,
        "/admin/operators",
        JSON,
        &format!("Authorization: Bearer {ADMIN_TOKEN}\r\n"),
        &format!(r#"{{"username":"ada","password":"{PASSWORD}"}}"#),
    );
    assert_eq!(status, 201, "{body}");

    let (status, cookies, body) = login("ada@example.com", PASSWORD, "");
    assert_eq!(status, 200, "{body}");
    let known = named(&cookies, "pylon_known_browser");
    let (_, cookies, _) = login("bea@example.com", PASSWORD, "");
    let known_by_bea = named(&cookies, "pylon_known_browser");

    // An address that cannot exist is refused like a wrong password.
    let (status, _, body) = login("not an address", PASSWORD, "");
    assert_eq!(status, 401, "{body}");
    assert!(body.contains("INVALID_CREDENTIALS"), "{body}");

    // Correct passwords do not count.
    for _ in 0..31 {
        assert_eq!(login("ada@example.com", PASSWORD, "").0, 200);
    }
    for _ in 0..30 {
        assert_eq!(login("ada@example.com", "wrong-password", "").0, 401);
    }
    let (status, _, body) = login("ada@example.com", PASSWORD, "");
    assert_eq!(status, 429, "{body}");
    // The cookie of another account does not help; the own one does.
    assert_eq!(login("ada@example.com", PASSWORD, &known_by_bea).0, 429);
    assert_eq!(login("ada@example.com", PASSWORD, &known).0, 200);
    assert_eq!(login("bea@example.com", PASSWORD, "").0, 200);

    // The same for an operator, with separate counters.
    let studio = |password: &str, headers: &str| {
        let form = format!("username=ada&password={password}");
        send(port, "/studio/login", FORM, headers, &form)
    };
    let (status, cookies, _) = studio(PASSWORD, "");
    assert_eq!(status, 303);
    let known = named(&cookies, "pylon_studio_known_browser");
    for _ in 0..30 {
        assert_eq!(studio("wrong-password", "").0, 401);
    }
    assert_eq!(studio(PASSWORD, "").0, 429);
    let (status, _, _) = studio(PASSWORD, &format!("Cookie: {known}\r\n"));
    assert_eq!(status, 303);
}
