//! With `PYLON_REQUIRE_EMAIL_VERIFICATION=1`, a user who has not proved
//! their email address reaches no data, on any transport. And a page or
//! form route with `auth: "user"` is closed to visitors.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_functions::protocol::{AuthInfo, FnType};
use pylon_functions::registry::{FnAuthMode, FnDef};
use pylon_functions::runner::{ByteStreamCallback, FnCallError, ResponseStartCallback};
use pylon_kernel::{AppManifest, ManifestEntity, ManifestField, ManifestPolicy, ManifestRoute};
use pylon_runtime::Runtime;
use tungstenite::client::IntoClientRequest;

const PASSWORD: &str = "an-unusual-long-passphrase-42";

/// Answers every function, form and page that the server lets through.
struct StubFnOps;

fn answer(start: Option<ResponseStartCallback>, mut chunk: ByteStreamCallback) {
    if let Some(mut start) = start {
        start(
            200,
            HashMap::from([("content-type".into(), "text/html; charset=utf-8".into())]),
        );
    }
    chunk(b"<!DOCTYPE html><html><body>reached</body></html>");
}

impl pylon_router::FnOps for StubFnOps {
    fn get_fn(&self, name: &str) -> Option<FnDef> {
        Some(FnDef {
            name: name.into(),
            fn_type: FnType::Action,
            args_schema: None,
            internal: false,
            auth: FnAuthMode::User,
            timeout_secs: None,
        })
    }

    fn list_fns(&self) -> Vec<FnDef> {
        vec![]
    }

    fn call(
        &self,
        _fn_name: &str,
        _args: serde_json::Value,
        _auth: AuthInfo,
        _on_stream: Option<pylon_functions::runner::StreamCallback>,
        _request: Option<pylon_functions::protocol::RequestInfo>,
        _stream_id: Option<String>,
    ) -> Result<(serde_json::Value, pylon_functions::trace::FnTrace), FnCallError> {
        Err(FnCallError {
            code: "REACHED".into(),
            message: "the function was called".into(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn render_route(
        &self,
        _component: &str,
        _layouts: Vec<String>,
        _route_path: &str,
        _url: &str,
        _host: &str,
        _params: serde_json::Value,
        _search_params: serde_json::Value,
        _headers: HashMap<String, String>,
        _cookies: HashMap<String, String>,
        _auth: AuthInfo,
        _session_present: bool,
        _initial_status: Option<u16>,
        _design: bool,
        on_response_start: Option<ResponseStartCallback>,
        on_chunk: ByteStreamCallback,
    ) -> Result<(), FnCallError> {
        answer(on_response_start, on_chunk);
        Ok(())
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
        _auth: AuthInfo,
        on_response_start: Option<ResponseStartCallback>,
        on_chunk: ByteStreamCallback,
    ) -> Result<(), FnCallError> {
        answer(on_response_start, on_chunk);
        Ok(())
    }

    fn recent_traces(&self, _limit: usize) -> Vec<pylon_functions::trace::FnTrace> {
        vec![]
    }
}

fn entity(name: &str, fields: &[&str]) -> ManifestEntity {
    ManifestEntity {
        name: name.into(),
        fields: fields
            .iter()
            .map(|name| ManifestField {
                name: (*name).into(),
                field_type: "string".into(),
                optional: true,
                ..Default::default()
            })
            .collect(),
        crdt: false,
        sync: true,
        ..Default::default()
    }
}

fn route(path: &str, component: &str, auth: Option<&str>, kind: Option<&str>) -> ManifestRoute {
    ManifestRoute {
        path: path.into(),
        mode: "ssr".into(),
        auth: auth.map(Into::into),
        component: Some(component.into()),
        kind: kind.map(Into::into),
        ..Default::default()
    }
}

fn manifest() -> AppManifest {
    AppManifest {
        manifest_version: 1,
        name: "email-verification-surfaces".into(),
        version: "0.1.0".into(),
        entities: vec![
            entity(
                "User",
                &["email", "displayName", "emailVerified", "passwordHash"],
            ),
            entity("Note", &["title"]),
        ],
        policies: vec![ManifestPolicy {
            name: "note_signed_in".into(),
            entity: Some("Note".into()),
            allow_read: Some("auth.userId != null".into()),
            ..Default::default()
        }],
        routes: vec![
            route("/", "app/page", None, None),
            route("/account", "app/account/page", Some("user"), None),
            route("/save", "app/save/route", None, Some("route")),
            route("/export", "app/export/route", Some("user"), Some("route")),
        ],
        ..Default::default()
    }
}

fn start() -> (u16, Arc<Runtime>) {
    let port = (0..200u16)
        .map(|i| 34_000 + i * 4)
        .find(|base| (0..4).all(|o| pylon_runtime::listen::port_is_free(base + o)))
        .expect("a free block of 4 ports");
    let rt = Arc::new(Runtime::in_memory(manifest()).unwrap());
    let server_rt = Arc::clone(&rt);
    std::thread::spawn(move || {
        let ops: Arc<dyn pylon_router::FnOps> = Arc::new(StubFnOps);
        if let Err(e) =
            pylon_runtime::server::start_server_for_test_with_fn_ops(server_rt, port, ops)
        {
            eprintln!("server: {e}");
        }
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if send(port, "GET", "/health", "", "").0 == 200 {
            return (port, rt);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("the server did not start");
}

fn send(port: u16, method: &str, path: &str, headers: &str, body: &str) -> (u16, String) {
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else {
        return (0, String::new());
    };
    // The first token request makes an RSA key, which takes long without
    // optimizations.
    stream.set_read_timeout(Some(Duration::from_secs(60))).ok();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost:{port}\r\nOrigin: http://localhost:{port}\r\n\
         {headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, text)
}

/// A session of a stored account.
fn sign_in(port: u16, rt: &Runtime, email: &str, verified: bool) -> String {
    let mut row = serde_json::json!({
        "email": email,
        "displayName": email,
        "passwordHash": pylon_auth::password::hash_password(PASSWORD),
    });
    if verified {
        row["emailVerified"] = "2026-01-01T00:00:00Z".into();
    }
    rt.insert("User", &row).unwrap();
    let body = serde_json::json!({ "email": email, "password": PASSWORD }).to_string();
    let (status, reply) = send(
        port,
        "POST",
        "/api/auth/password/login",
        "Content-Type: application/json\r\n",
        &body,
    );
    assert_eq!(status, 200, "{reply}");
    let json = reply.split("\r\n\r\n").nth(1).unwrap();
    let start = json.find('{').unwrap();
    let end = json.rfind('}').unwrap();
    let reply: serde_json::Value = serde_json::from_str(&json[start..=end]).unwrap();
    reply["token"].as_str().unwrap().to_string()
}

/// Whether a socket opened with `token` gets the insert of a new note.
fn socket_gets_a_note(port: u16, token: &str) -> bool {
    let mut request = format!("ws://127.0.0.1:{}/", port + 1)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let (mut ws, _) = tungstenite::client::connect(request).unwrap();
    if let tungstenite::stream::MaybeTlsStream::Plain(s) = ws.get_ref() {
        s.set_read_timeout(Some(Duration::from_millis(200))).ok();
    }
    std::thread::sleep(Duration::from_millis(300));
    let (status, reply) = send(
        port,
        "POST",
        "/api/entities/Note",
        "Authorization: Bearer verification-surfaces-admin\r\nContent-Type: application/json\r\n",
        r#"{"title":"private"}"#,
    );
    assert_eq!(status, 201, "{reply}");
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Ok(message) = ws.read() {
            if message.to_text().is_ok_and(|t| t.contains("private")) {
                return true;
            }
        }
    }
    false
}

#[test]
fn an_unverified_user_and_a_visitor_are_kept_out_on_every_surface() {
    let keys = tempfile::tempdir().unwrap();
    // SAFETY: set before the server thread starts; this binary has one test.
    unsafe {
        std::env::remove_var("PYLON_DEV_MODE");
        std::env::set_var("PYLON_ADMIN_TOKEN", "verification-surfaces-admin");
        std::env::set_var("PYLON_CORS_ORIGIN", "http://localhost");
        std::env::set_var("PYLON_REQUIRE_EMAIL_VERIFICATION", "1");
        std::env::set_var("PYLON_SESSION_IN_MEMORY", "1");
        std::env::set_var("PYLON_DISABLE_HIBP", "1");
        std::env::set_var("PYLON_OIDC_ISSUER", "https://idp.company.test");
        std::env::set_var("PYLON_OIDC_KEY_PATH", keys.path().join("oidc.json"));
        std::env::set_var(
            "PYLON_OIDC_CLIENTS",
            r#"[{"client_id":"desk","client_secret":"s","redirect_uris":[],"token_exchange":true}]"#,
        );
    }
    let (port, rt) = start();
    let new_user = sign_in(port, &rt, "new@company.test", false);
    let member = sign_in(port, &rt, "member@company.test", true);
    let bearer = |token: &str| format!("Authorization: Bearer {token}\r\n");

    // API routes, with and without a fast path of their own.
    for (method, path, headers) in [
        ("POST", "/api/fn/anything", ""),
        ("POST", "/api/fn/anything", "Accept: text/event-stream\r\n"),
        ("POST", "/api/files/upload", "X-Filename: a.txt\r\n"),
        ("GET", "/api/connections/any/auth-url", ""),
        ("GET", "/api/entities/Note", ""),
    ] {
        let (status, reply) = send(
            port,
            method,
            path,
            &format!("{}{headers}", bearer(&new_user)),
            "{}",
        );
        assert_eq!(status, 403, "{method} {path} {headers}: {reply}");
        assert!(reply.contains("EMAIL_NOT_VERIFIED"), "{path}: {reply}");
        let (_, reply) = send(
            port,
            method,
            path,
            &format!("{}{headers}", bearer(&member)),
            "{}",
        );
        assert!(!reply.contains("EMAIL_NOT_VERIFIED"), "{path}: {reply}");
    }
    // The user can still see who they are, to ask for a new code.
    assert_eq!(
        send(port, "GET", "/api/auth/me", &bearer(&new_user), "").0,
        200
    );

    // A token exchange would vouch for the address at another app.
    let exchange = |token: &str| {
        let form = format!(
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Atoken-exchange&client_id=desk&client_secret=s&subject_token={token}&subject_token_type=urn%3Aietf%3Aparams%3Aoauth%3Atoken-type%3Aaccess_token"
        );
        let headers = "Content-Type: application/x-www-form-urlencoded\r\n";
        send(port, "POST", "/oidc/token", headers, &form)
    };
    let (status, reply) = exchange(&new_user);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("invalid_grant"), "{reply}");
    let (status, reply) = exchange(&member);
    assert_eq!(status, 200, "{reply}");

    // The live socket: an unverified user is signed out on it.
    assert!(!socket_gets_a_note(port, &new_user));
    assert!(socket_gets_a_note(port, &member));

    // Form routes and pages read the session cookie.
    let cookie_name = pylon_auth::CookieConfig::from_env(
        &pylon_auth::CookieConfig::default_name_for("email-verification-surfaces"),
    )
    .name;
    let cookie = |token: &str| format!("Cookie: {cookie_name}={token}\r\n");
    let page = |method: &str, path: &str, headers: &str| send(port, method, path, headers, "").0;
    assert_eq!(page("POST", "/save", &cookie(&new_user)), 403);
    assert_eq!(page("POST", "/save", &cookie(&member)), 200);

    assert_eq!(page("GET", "/", ""), 200);
    for path in ["/account", "/export"] {
        assert_eq!(page("GET", path, ""), 401, "{path}");
        assert_eq!(page("GET", path, &cookie(&member)), 200, "{path}");
    }
    assert_eq!(page("POST", "/export", ""), 401);
    // A client navigation asks for the same page in another shape.
    assert_eq!(page("GET", "/account", "X-Pylon-Nav: 1\r\n"), 401);
    assert_eq!(page("GET", "/account.md", ""), 401);
}
