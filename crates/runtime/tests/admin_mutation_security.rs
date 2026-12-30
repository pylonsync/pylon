//! Production-mode checks for operator authorization, CSRF, and request limits.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pylon_kernel::{AppManifest, ManifestEntity, ManifestField};
use pylon_runtime::Runtime;
use serde_json::{json, Value};

const ADMIN_TOKEN: &str = "studio-e2e-admin-token";
const STUDIO_TOKEN: &str = "review-studio-token-of-32-characters-or-more";

fn user_field(name: &str, ty: &str) -> ManifestField {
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

/// The environment all tests share. Runtimes read it when they are built.
fn set_env() {
    static ENV: std::sync::Once = std::sync::Once::new();
    ENV.call_once(|| unsafe {
        std::env::set_var("PYLON_DEV_MODE", "0");
        std::env::set_var("PYLON_JOBS_IN_MEMORY", "1");
        std::env::set_var("PYLON_SESSION_IN_MEMORY", "1");
        let functions = std::env::temp_dir().join(format!(
            "pylon-admin-security-functions-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&functions).unwrap();
        std::env::set_var("PYLON_FUNCTIONS_DIR", functions);
        std::env::set_var("PYLON_ADMIN_TOKEN", ADMIN_TOKEN);
        std::env::set_var("PYLON_METRICS_TOKEN", "review-metrics-token");
        std::env::set_var("PYLON_CANONICAL_HOST", "www.canonical.example.test");
        std::env::set_var("PYLON_STUDIO_TOKEN", STUDIO_TOKEN);
        std::env::set_var("PYLON_CORS_ORIGIN", "https://app.example.test");
        std::env::remove_var("PYLON_ADMIN_EMAILS");
        std::env::set_var("PYLON_AUTH_LOGIN_IP_PER_MIN", "1000");
    });
}

fn test_runtime() -> Arc<Runtime> {
    set_env();
    let mut manifest = AppManifest {
        manifest_version: 1,
        name: "studio-access-e2e".into(),
        version: "0.1.0".into(),
        ..Default::default()
    };
    manifest.entities = vec![ManifestEntity {
        name: "User".into(),
        fields: vec![
            user_field("isAdmin", "bool"),
            user_field("email", "string"),
            user_field("emailVerified", "bool"),
        ],
        indexes: vec![],
        relations: vec![],
        search: None,
        crdt: false,
        sync: false,
        ..Default::default()
    }];
    manifest.auth.user.entity = "User".into();
    manifest.auth.user.admin_field = Some("isAdmin".into());
    Arc::new(Runtime::in_memory(manifest).unwrap())
}

fn available_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(17_000);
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
    let port = available_port();
    let rt2 = Arc::clone(&rt);
    let boot_err: std::sync::Arc<std::sync::Mutex<Option<String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    let boot_err_thread = std::sync::Arc::clone(&boot_err);
    std::thread::spawn(move || {
        let r = pylon_runtime::server::start(rt2, port);
        if let Err(e) = r {
            *boot_err_thread.lock().unwrap() = Some(e.to_string());
        }
    });
    {
        let mut ready = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            if TcpStream::connect(format!("127.0.0.1:{port}")).is_ok() {
                ready = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            ready,
            "test server never bound {} within 15s (server error: {:?})",
            format!("127.0.0.1:{port}"),
            boot_err.lock().unwrap()
        );
    }
    port
}

fn http(
    port: u16,
    method: &str,
    path: &str,
    auth: Option<&str>,
    body: Option<&str>,
) -> (u16, String) {
    http_with(
        port,
        method,
        path,
        auth,
        body,
        "Origin: https://app.example.test\r\nContent-Type: application/json\r\n",
    )
}

fn http_with(
    port: u16,
    method: &str,
    path: &str,
    auth: Option<&str>,
    body: Option<&str>,
    extra_headers: &str,
) -> (u16, String) {
    let body_str = body.unwrap_or("");
    let mut hdrs = format!(
        "Host: 127.0.0.1:{port}\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}",
        body_str.len()
    );
    if let Some(t) = auth {
        hdrs.push_str(&format!("Authorization: Bearer {t}\r\n"));
    }
    let req = format!("{method} {path} HTTP/1.1\r\n{hdrs}\r\n{body_str}");
    let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(30))).ok();
    s.write_all(req.as_bytes()).unwrap();
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf).to_string();
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let body = match text.find("\r\n\r\n") {
        Some(i) => text[i + 4..].to_string(),
        None => String::new(),
    };
    (status, body)
}

fn studio_cookie(port: u16, token: &str) -> String {
    let (status, body) = http(port, "POST", "/admin/studio-ticket", Some(token), None);
    assert_eq!(status, 200, "{body}");
    let value: Value = serde_json::from_str(&body).unwrap();
    let path = format!("/studio/enter?ticket={}", value["ticket"].as_str().unwrap());
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    raw.lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case("set-cookie")
                .then(|| value.trim().split(';').next().unwrap().to_string())
        })
        .expect("studio cookie")
}

#[test]
fn admin_mutations_enforce_credentials_origin_and_body_limits() {
    let port = start_server(test_runtime());
    let payload = json!({"username":"operator", "password":"review-password-12345"}).to_string();
    for token in [None, Some("review-metrics-token")] {
        for (method, path) in [
            ("POST", "/admin/operators"),
            ("POST", "/admin/operators/operator/password"),
            ("DELETE", "/admin/operators/operator"),
            ("POST", "/admin/studio-ticket"),
        ] {
            assert_eq!(
                http(port, method, path, token, Some(&payload)).0,
                401,
                "{method} {path}"
            );
        }
    }
    assert_eq!(
        http(port, "GET", "/metrics", Some("review-metrics-token"), None).0,
        200
    );
    assert_eq!(
        http(
            port,
            "POST",
            "/admin/operators",
            Some(ADMIN_TOKEN),
            Some(&payload)
        )
        .0,
        201
    );
    let cookie = studio_cookie(port, ADMIN_TOKEN);
    let app_cookie = cookie.replacen("_studio=", "=", 1);
    let legacy_headers = format!("Cookie: {app_cookie}\r\nOrigin: https://evil.example.test\r\nContent-Type: application/json\r\n");
    assert_eq!(
        http_with(
            port,
            "POST",
            "/admin/studio-ticket",
            None,
            None,
            &legacy_headers
        )
        .0,
        403
    );
    let forged = json!({"username":"forged", "password":"forged-password-12345"}).to_string();
    for origin in ["Origin: null\r\n", "Origin: https://evil.example.test\r\n"] {
        let headers = format!("Cookie: {cookie}\r\n{origin}Content-Type: text/plain\r\n");
        for (method, path, body) in [
            ("POST", "/admin/operators", forged.as_str()),
            (
                "POST",
                "/admin/operators/operator/password",
                r#"{"password":"changed-password-12345"}"#,
            ),
            ("DELETE", "/admin/operators/operator", ""),
            ("POST", "/admin/studio-ticket", ""),
        ] {
            for bearer in [None, Some("invalid"), Some("review-metrics-token")] {
                assert_eq!(
                    http_with(port, method, path, bearer, Some(body), &headers).0,
                    403,
                    "{method} {path}"
                );
            }
        }
    }
    let (_, operators) = http(port, "GET", "/admin/operators", Some(ADMIN_TOKEN), None);
    let operators: Value = serde_json::from_str(&operators).unwrap();
    assert!(operators["operators"]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| o["username"] == "operator"));
    assert!(!operators["operators"]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| o["username"] == "forged"));
    let (login, _) = http_with(
        port,
        "POST",
        "/studio/login",
        None,
        Some("username=operator&password=review-password-12345"),
        "Origin: https://app.example.test\r\nContent-Type: application/x-www-form-urlencoded\r\n",
    );
    assert_eq!(login, 303);
    let trusted = format!("Cookie: {cookie}\r\nOrigin: https://app.example.test\r\nContent-Type: application/json\r\n");
    assert_eq!(
        http_with(
            port,
            "POST",
            "/admin/operators",
            None,
            Some(&forged),
            &trusted
        )
        .0,
        201
    );
    let session = cookie.split_once('=').unwrap().1;
    // What this operator signs users in with ends when they are removed.
    let sign_in = |token: &str, user: &str| {
        let body = json!({ "user_id": user }).to_string();
        let (status, reply) = http_with(
            port,
            "POST",
            "/api/auth/session",
            Some(token),
            Some(&body),
            "X-Pylon-Studio: 1\r\nContent-Type: application/json\r\n",
        );
        let reply: Value = serde_json::from_str(&reply).unwrap();
        (
            status,
            reply["token"].as_str().unwrap_or_default().to_string(),
        )
    };
    let signed_in = |token: &str| {
        let (_, me) = http(port, "GET", "/api/auth/me", Some(token), None);
        serde_json::from_str::<Value>(&me).unwrap()["user_id"] == "ada"
    };
    let (status, second_operator) = {
        let body = json!({"username":"leaver", "password":"review-password-12345"}).to_string();
        http(
            port,
            "POST",
            "/admin/operators",
            Some(ADMIN_TOKEN),
            Some(&body),
        )
    };
    assert_eq!(status, 201);
    let second_operator: Value = serde_json::from_str(&second_operator).unwrap();
    let operator_id = second_operator["userId"].as_str().unwrap();
    assert_eq!(sign_in(ADMIN_TOKEN, operator_id).0, 403);
    let login = "username=leaver&password=review-password-12345";
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        stream,
        "POST /studio/login HTTP/1.1\r\nHost: www.canonical.example.test\r\nOrigin: https://app.example.test\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{login}",
        login.len()
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let leaver = answer
        .lines()
        .find_map(|l| l.strip_prefix("Set-Cookie: "))
        .and_then(|c| c.split(';').next()?.split_once('='))
        .unwrap_or_else(|| panic!("{answer}"))
        .1;
    let (status, by_leaver) = sign_in(leaver, "ada");
    assert_eq!(status, 201);
    let (_, by_token) = sign_in(ADMIN_TOKEN, "ada");
    assert!(signed_in(&by_leaver) && signed_in(&by_token));
    let removed = http(
        port,
        "DELETE",
        "/admin/operators/leaver",
        Some(ADMIN_TOKEN),
        None,
    );
    assert_eq!(removed.0, 200, "{}", removed.1);
    assert!(!signed_in(&by_leaver));
    assert!(signed_in(&by_token));
    assert_eq!(
        http_with(
            port,
            "POST",
            "/admin/studio-ticket",
            Some(session),
            None,
            "Origin: https://evil.example.test\r\n"
        )
        .0,
        200
    );
    assert_eq!(
        http_with(
            port,
            "POST",
            "/admin/operators",
            Some(ADMIN_TOKEN),
            Some(&payload),
            "Content-Type: text/plain\r\n"
        )
        .0,
        415
    );
    assert_eq!(
        http(
            port,
            "POST",
            "/admin/operators",
            Some(ADMIN_TOKEN),
            Some("{")
        )
        .0,
        400
    );
    let oversized = json!({"username":"oversized", "password":"review-password-12345", "padding":"x".repeat(65536)}).to_string();
    assert_eq!(
        http(
            port,
            "POST",
            "/admin/operators",
            Some(ADMIN_TOKEN),
            Some(&oversized)
        )
        .0,
        413
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    write!(stream, "POST /admin/operators HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {ADMIN_TOKEN}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{oversized}\r\n0\r\n\r\n", oversized.len()).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 413"), "{reply}");
    assert_eq!(
        http_with(
            port,
            "DELETE",
            "/admin/operators/forged",
            None,
            None,
            &trusted
        )
        .0,
        200
    );
    assert_eq!(
        http(
            port,
            "POST",
            "/admin/operators/operator/password",
            Some(ADMIN_TOKEN),
            Some(r#"{"password":"changed-password-12345"}"#)
        )
        .0,
        200
    );
    assert_eq!(
        http(
            port,
            "DELETE",
            "/admin/operators/operator",
            Some(ADMIN_TOKEN),
            None
        )
        .0,
        200
    );
}

/// The hosting platform's token signs an owner in to Studio and does nothing
/// else with the admin API.
#[test]
fn the_studio_token_issues_a_ticket_and_opens_no_other_route() {
    let port = start_server(test_runtime());
    let cookie = studio_cookie(port, STUDIO_TOKEN);
    let headers = format!("Cookie: {cookie}\r\n");
    let (status, _) = http_with(port, "GET", "/admin/operators", None, None, &headers);
    assert_eq!(status, 200, "the ticket's session is an operator");

    let payload = json!({"username":"x", "password":"review-password-12345"}).to_string();
    for (method, path) in [
        ("GET", "/admin/operators"),
        ("POST", "/admin/operators"),
        ("GET", "/admin/entities"),
        ("GET", "/metrics"),
        ("GET", "/api/entities/User"),
        ("DELETE", "/api/entities/User/none"),
    ] {
        let (status, body) = http(port, method, path, Some(STUDIO_TOKEN), Some(&payload));
        assert!(
            [401, 403].contains(&status),
            "{method} {path}: {status} {body}"
        );
    }
}

/// The whole response to a GET, with its head.
fn get_raw(port: u16, path: &str, host: &str, token: Option<&str>) -> String {
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let mut socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    write!(
        socket,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{auth}\r\n"
    )
    .unwrap();
    let mut reply = Vec::new();
    let _ = socket.read_to_end(&mut reply);
    String::from_utf8_lossy(&reply).into_owned()
}

#[test]
fn the_metrics_token_reads_jobs_without_their_data() {
    let port = start_server(test_runtime());
    let job = json!({"name": "send-report", "payload": {"email": "person@example.test"}});
    let (status, body) = http(
        port,
        "POST",
        "/api/jobs",
        Some(ADMIN_TOKEN),
        Some(&job.to_string()),
    );
    assert!((200..300).contains(&status), "{status} {body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    for path in ["/admin/jobs".to_string(), format!("/admin/jobs/{id}")] {
        let host = format!("127.0.0.1:{port}");
        let metrics = get_raw(port, &path, &host, Some("review-metrics-token"));
        assert!(metrics.contains("send-report"), "{metrics}");
        assert!(!metrics.contains("person@example.test"), "{metrics}");
        assert!(!metrics.contains("payload"), "{metrics}");
        let admin = get_raw(port, &path, &host, Some(ADMIN_TOKEN));
        assert!(admin.contains("person@example.test"), "{admin}");
        for reply in [metrics, admin] {
            assert!(
                reply.to_lowercase().contains("cache-control: no-store"),
                "{reply}"
            );
        }
    }
}

#[test]
fn no_cache_stores_the_canonical_host_redirect() {
    let port = start_server(test_runtime());
    let reply = get_raw(port, "/a?b=1", "canonical.example.test", None).to_lowercase();
    assert!(reply.starts_with("http/1.1 308"), "{reply}");
    assert!(reply.contains("cache-control: no-store"), "{reply}");
    assert!(reply.contains("vary: host, x-forwarded-host"), "{reply}");
}
