//! A connect flow finishes only in the browser that started it, or in one
//! signed in as the user who did. Runs over HTTP against a real server.
//!
//! The provider's credentials are removed once the flows have started, so a
//! callback that passes the browser check answers `PROVIDER_NOT_CONFIGURED`
//! instead of calling the provider.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use pylon_kernel::{AppManifest, ManifestConnection};
use pylon_runtime::Runtime;
use serde_json::{json, Value};

struct Reply {
    status: u16,
    head: String,
    body: Value,
}

impl Reply {
    fn code(&self) -> &str {
        self.body["error"]["code"].as_str().unwrap_or_default()
    }

    /// The `name=value` of the cookie this response sets.
    fn cookie(&self) -> String {
        self.head
            .lines()
            .find_map(|l| l.strip_prefix("Set-Cookie: "))
            .and_then(|c| c.split(';').next())
            .expect("no Set-Cookie")
            .to_string()
    }
}

fn http(port: u16, method: &str, path: &str, headers: &[String], body: &str) -> Reply {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    let extra: String = headers.iter().map(|h| format!("{h}\r\n")).collect();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    Reply {
        status: head.split(' ').nth(1).unwrap().parse().unwrap(),
        body: serde_json::from_str(body).unwrap_or_default(),
        head: head.replace("set-cookie: ", "Set-Cookie: "),
    }
}

#[test]
fn a_connect_flow_does_not_finish_in_another_persons_browser() {
    // SAFETY: the only test in this binary; set before the server starts.
    unsafe {
        for (name, value) in [
            ("PYLON_DEV_MODE", "1"),
            ("PYLON_COOKIE_NAME", "sess"),
            ("PYLON_PUBLIC_URL", "http://127.0.0.1"),
            ("PYLON_OAUTH_GITHUB_CLIENT_ID", "id"),
            ("PYLON_OAUTH_GITHUB_CLIENT_SECRET", "secret"),
            (
                "PYLON_ENCRYPTION_KEY",
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            ),
        ] {
            std::env::set_var(name, value);
        }
    }
    let port = (25_000..26_000)
        .step_by(4)
        .find(|base| (0..4).all(|off| pylon_runtime::listen::port_is_free(base + off)))
        .expect("no free 4-port block");
    let runtime = Arc::new(
        Runtime::in_memory(AppManifest {
            manifest_version: 1,
            name: "connect-binding".into(),
            version: "0.1.0".into(),
            connections: vec![ManifestConnection {
                name: "github".into(),
                provider: "github".into(),
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap(),
    );
    std::thread::spawn(move || {
        let _ = pylon_runtime::server::start(runtime, port);
    });
    let ready = (0..600).any(|_| {
        std::thread::sleep(Duration::from_millis(50));
        TcpStream::connect(("127.0.0.1", port)).is_ok()
    });
    assert!(ready, "the server never opened its port");

    let sign_in = |user: &str| {
        let body = json!({ "user_id": user }).to_string();
        let reply = http(port, "POST", "/api/auth/session", &[], &body);
        assert_eq!(reply.status, 201, "{}", reply.body);
        reply.body["token"].as_str().unwrap().to_string()
    };
    let bearer = |token: &str| vec![format!("Authorization: Bearer {token}")];
    // The callback path of a new flow, and the cookie its browser got.
    let start = |token: &str| {
        let reply = http(
            port,
            "POST",
            "/api/connections/github/auth-url",
            &bearer(token),
            "{}",
        );
        assert_eq!(reply.status, 200, "{}", reply.body);
        let url = reply.body["url"].as_str().unwrap();
        let state = url.split("state=").nth(1).unwrap();
        let state = state.split('&').next().unwrap();
        (
            format!("/api/connections/github/callback?code=c&state={state}"),
            reply.cookie(),
        )
    };
    let finish = |path: &str, cookies: &[&str]| {
        let headers = [format!("Cookie: {}", cookies.join("; "))];
        let reply = http(port, "GET", path, &headers, "");
        (reply.status, reply.code().to_string())
    };

    let (attacker, victim) = (sign_in("attacker"), sign_in("victim"));

    // An API key acts for its user, but it cannot start a connect flow.
    let key = http(
        port,
        "POST",
        "/api/auth/api-keys",
        &bearer(&attacker),
        r#"{"name":"ci"}"#,
    );
    let key = key.body["key"].as_str().expect("an API key").to_string();
    let r = http(
        port,
        "POST",
        "/api/connections/github/auth-url",
        &bearer(&key),
        "{}",
    );
    assert_eq!((r.status, r.code()), (401, "CONNECTION_FORBIDDEN"));

    let (attacker_session, victim_session) = (format!("sess={attacker}"), format!("sess={victim}"));
    let (for_victim, _) = start(&attacker);
    let (for_stranger, _) = start(&attacker);
    let (same_browser, cookie) = start(&attacker);
    let (same_user, _) = start(&attacker);
    let (after_sign_out, late_cookie) = start(&attacker);
    unsafe {
        std::env::remove_var("PYLON_OAUTH_GITHUB_CLIENT_ID");
        std::env::remove_var("PYLON_OAUTH_GITHUB_CLIENT_SECRET");
    }
    let refused = (403, "CONNECTION_OTHER_BROWSER".to_string());
    let allowed = (503, "PROVIDER_NOT_CONFIGURED".to_string());

    assert_eq!(finish(&for_victim, &[&victim_session]), refused);
    assert_eq!(finish(&for_stranger, &["other=1"]), refused);
    assert_eq!(finish(&same_browser, &[&cookie]), allowed);
    assert_eq!(finish(&same_user, &[&attacker_session]), allowed);
    // A flow that was refused is gone.
    assert_eq!(
        finish(&for_victim, &[&attacker_session]),
        (400, "AUTH_FAILED".to_string())
    );

    let out = http(
        port,
        "DELETE",
        "/api/auth/session",
        &[
            format!("Authorization: Bearer {attacker}"),
            format!("Origin: http://127.0.0.1:{port}"),
        ],
        "",
    );
    assert_eq!(out.status, 200, "{}", out.body);
    assert_eq!(
        finish(&after_sign_out, &[&attacker_session, &late_cookie]),
        refused
    );
}
