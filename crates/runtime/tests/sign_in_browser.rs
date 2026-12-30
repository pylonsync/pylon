//! A redirect sign-in finishes only in the browser that started it.
//!
//! One server is both the app and its OIDC provider (same harness as
//! oidc_self_federation.rs). It registers that provider twice: `selfidp`
//! returns to Pylon's own callback, `spa` returns to a page of the app, which
//! posts the code as JSON.
//!
//! Every refusal is checked against the attack it stops: a person signs in at
//! the provider with their own account, stops before the callback, and has
//! somebody else's browser open the callback URL.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use pylon_auth::org_sso::OrgSsoStore;
use pylon_auth::saml::SamlStore;
use pylon_kernel::{AppManifest, ManifestEntity, ManifestField};
use pylon_runtime::Runtime;

const SESSION: &str = "sign-in-browser_session";
const COOKIE: &str = "sign-in-browser_session_signin";
const FORM: &str = "application/x-www-form-urlencoded";

fn string_field(name: &str, optional: bool, unique: bool) -> ManifestField {
    ManifestField {
        name: name.into(),
        field_type: "string".into(),
        optional,
        unique,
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

fn test_manifest() -> AppManifest {
    AppManifest {
        required_env: Vec::new(),
        build: Default::default(),
        shards: Vec::new(),
        services: Vec::new(),
        offline: None,
        manifest_version: 1,
        name: "sign-in-browser".into(),
        version: "0.1.0".into(),
        entities: vec![
            ManifestEntity {
                name: "User".into(),
                fields: vec![
                    string_field("email", false, true),
                    string_field("emailVerified", true, false),
                    string_field("displayName", true, false),
                ],
                indexes: vec![],
                relations: vec![],
                search: None,
                crdt: true,
                sync: true,
                ..Default::default()
            },
            ManifestEntity {
                name: "Org".into(),
                fields: vec![string_field("name", false, false)],
                ..Default::default()
            },
        ],
        routes: vec![],
        queries: vec![],
        actions: vec![],
        policies: vec![],
        auth: Default::default(),
        llm: Default::default(),
        connections: vec![],
        crons: vec![],
        fonts: vec![],
    }
}

fn free_port(lane: std::ops::Range<u16>) -> u16 {
    for p in lane.step_by(4) {
        if pylon_runtime::listen::port_is_free(p) {
            return p;
        }
    }
    panic!("no free port");
}

struct Server {
    port: u16,
    /// The provider session of the person who signs in there.
    idp_token: String,
    user_id: String,
    auth_db: String,
}

impl Server {
    fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

/// Booted once: the OIDC provider and the OAuth registry are process
/// singletons that read the environment on first use.
fn server() -> &'static Server {
    static SERVER: OnceLock<Server> = OnceLock::new();
    SERVER.get_or_init(|| {
        let port = free_port(17_200..17_600);
        let origin = format!("http://127.0.0.1:{port}");
        let dir = std::env::temp_dir();
        let key_path = dir.join(format!("pylon-sign-in-browser-{port}.pem"));
        let auth_db = dir
            .join(format!("pylon-sign-in-browser-{port}-{}.db", std::process::id()))
            .to_string_lossy()
            .to_string();
        // SAFETY: inside the OnceLock initializer, before any server thread
        // or other test reads the environment.
        unsafe {
            std::env::set_var("PYLON_DEV_MODE", "1");
            std::env::set_var("PYLON_ADMIN_TOKEN", "browser-admin-token");
            std::env::set_var("PYLON_SESSION_DB", &auth_db);
            std::env::set_var("PYLON_PUBLIC_URL", &origin);
            std::env::set_var("PYLON_SAML_ENTITY_ID", "https://app.example/saml");
            // A website that may call this API.
            std::env::set_var("PYLON_CSRF_ORIGINS", "https://spa.example");
            std::env::set_var("PYLON_OIDC_ISSUER", &origin);
            std::env::set_var(
                "PYLON_OIDC_CLIENTS",
                format!(
                    r#"[{{"client_id":"self-app","client_secret":"s3cr3t-browser","redirect_uris":["{origin}/api/auth/callback/selfidp","{origin}/signed-in"]}}]"#
                ),
            );
            std::env::set_var("PYLON_OIDC_KEY_PATH", &key_path);
            std::env::set_var("PYLON_LOGIN_URL", "/login");
            for (name, redirect) in [
                ("SELFIDP", format!("{origin}/api/auth/callback/selfidp")),
                ("SPA", format!("{origin}/signed-in")),
            ] {
                std::env::set_var(format!("PYLON_OAUTH_{name}_OIDC_ISSUER"), &origin);
                std::env::set_var(format!("PYLON_OAUTH_{name}_CLIENT_ID"), "self-app");
                std::env::set_var(format!("PYLON_OAUTH_{name}_CLIENT_SECRET"), "s3cr3t-browser");
                std::env::set_var(format!("PYLON_OAUTH_{name}_REDIRECT"), redirect);
            }
        }
        pylon_auth::oidc_provider::OidcKeyStore::load_or_generate(&key_path).unwrap();

        let rt = Arc::new(Runtime::in_memory(test_manifest()).unwrap());
        rt.insert("Org", &serde_json::json!({ "id": ORG, "name": "Acme" }))
            .unwrap();
        std::thread::spawn(move || {
            let _ = pylon_runtime::server::start(rt, port);
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while TcpStream::connect(format!("127.0.0.1:{port}")).is_err()
            || send(port, "localhost", "GET", "/health", "", &[]).status != 200
        {
            assert!(
                std::time::Instant::now() < deadline,
                "server never answered on 127.0.0.1:{port}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }

        let host = format!("127.0.0.1:{port}");
        let created = send(
            port,
            &host,
            "POST",
            "/api/entities/User",
            r#"{"email":"person@example.com","displayName":"Person","emailVerified":"2026-01-01T00:00:00Z"}"#,
            &[("Authorization", "Bearer browser-admin-token")],
        );
        assert_eq!(created.status, 201, "create user: {}", created.body);
        let user = created.json();
        let user_id = user["id"]
            .as_str()
            .or_else(|| user["data"]["id"].as_str())
            .unwrap()
            .to_string();
        let minted = send(
            port,
            &host,
            "POST",
            "/api/auth/session",
            &format!(r#"{{"user_id":"{user_id}"}}"#),
            &[],
        );
        assert_eq!(minted.status, 201, "dev session: {}", minted.body);
        let idp_token = minted.json()["token"].as_str().unwrap().to_string();
        Server {
            port,
            idp_token,
            user_id,
            auth_db,
        }
    })
}

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Resp {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn location(&self) -> &str {
        self.header("location")
            .unwrap_or_else(|| panic!("no Location: {} {}", self.status, self.body))
    }

    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.body))
    }

    fn set_cookies(&self) -> impl Iterator<Item = &str> {
        self.headers
            .iter()
            .filter(|(k, _)| k == "set-cookie")
            .map(|(_, v)| v.as_str())
    }

    fn sets_session(&self) -> bool {
        self.set_cookies()
            .any(|c| c.starts_with(&format!("{SESSION}=")) && !c.contains("Max-Age=0"))
    }
}

/// Raw HTTP, so no redirect is followed and no header is added.
fn send(
    port: u16,
    host: &str,
    method: &str,
    path: &str,
    body: &str,
    headers: &[(&str, &str)],
) -> Resp {
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if !headers.iter().any(|(k, _)| *k == "Content-Type") {
        req.push_str("Content-Type: application/json\r\n");
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    let mut stream = TcpStream::connect(format!("127.0.0.1:{port}")).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    stream.write_all(req.as_bytes()).expect("write");
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw).to_string();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    Resp {
        status: head
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0),
        headers: head
            .lines()
            .skip(1)
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect(),
        body: body.to_string(),
    }
}

/// A client with a cookie jar per host.
#[derive(Default)]
struct Browser {
    jars: BTreeMap<String, BTreeMap<String, String>>,
    /// The cookies a browser also sends on a cross-site POST.
    cross_site: BTreeSet<String>,
}

impl Browser {
    fn request(&mut self, method: &str, url: &str, body: &str, headers: &[(&str, &str)]) -> Resp {
        let s = server();
        let (host, path) = match url.split_once("://") {
            Some((_, rest)) => {
                let slash = rest.find('/').unwrap_or(rest.len());
                (rest[..slash].to_string(), rest[slash..].to_string())
            }
            None => (format!("127.0.0.1:{}", s.port), url.to_string()),
        };
        let jar = self.jars.entry(host.clone()).or_default();
        let foreign_page = headers
            .iter()
            .any(|(k, v)| *k == "Origin" && (*v == "null" || !v.ends_with(&format!("://{host}"))));
        let cookie = jar
            .iter()
            .filter(|(name, _)| !foreign_page || self.cross_site.contains(*name))
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        let mut headers = headers.to_vec();
        if !cookie.is_empty() {
            headers.push(("Cookie", &cookie));
        }
        let resp = send(s.port, &host, method, &path, body, &headers);
        for c in resp.set_cookies() {
            let (name, value) = c.split(';').next().unwrap().split_once('=').unwrap();
            if c.contains("Max-Age=0") {
                jar.remove(name);
            } else {
                jar.insert(name.to_string(), value.to_string());
                if c.contains("SameSite=None") && c.contains("Secure") {
                    self.cross_site.insert(name.to_string());
                }
            }
        }
        resp
    }

    fn get(&mut self, url: &str) -> Resp {
        self.request("GET", url, "", &[])
    }

    fn start(&mut self) -> Resp {
        let r = self.get(&format!("/api/auth/login/selfidp?{}&redirect=1", targets()));
        assert_eq!(r.status, 302, "start: {}", r.body);
        r
    }

    fn signed_in_as(&mut self) -> Option<String> {
        let me = self.get("/api/auth/me").json();
        me["user_id"].as_str().map(str::to_string)
    }
}

fn targets() -> String {
    let origin = server().origin();
    format!(
        "callback={}&error_callback={}",
        url_encode(&format!("{origin}/home")),
        url_encode(&format!("{origin}/login"))
    )
}

/// The person signs in at the provider. Returns where the provider sends the
/// browser: the callback URL with `code` and `state`.
fn sign_in_at_provider(authorize_url: &str) -> String {
    let s = server();
    let r = send(
        s.port,
        &format!("127.0.0.1:{}", s.port),
        "GET",
        authorize_url.strip_prefix(&s.origin()).unwrap(),
        "",
        &[("Authorization", &format!("Bearer {}", s.idp_token))],
    );
    assert_eq!(r.status, 302, "authorize: {}", r.body);
    r.location().to_string()
}

fn query_param(url: &str, name: &str) -> Option<String> {
    url.split_once('?')?.1.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == name).then(|| v.to_string())
    })
}

fn assert_refused(r: &Resp) {
    assert_eq!(r.status, 302, "{}", r.body);
    assert!(
        r.location()
            .starts_with(&format!("{}/login?", server().origin()))
            && r.location().contains("_error=SIGN_IN_OTHER_BROWSER"),
        "{}",
        r.location()
    );
    assert!(!r.sets_session());
}

fn assert_signed_in(browser: &mut Browser, r: &Resp) {
    assert_eq!(r.status, 302, "{}", r.body);
    assert_eq!(r.location(), format!("{}/home", server().origin()));
    assert_eq!(browser.signed_in_as().as_deref(), Some(&*server().user_id));
}

#[test]
fn a_web_sign_in_finishes_in_the_browser_that_started_it() {
    let mut browser = Browser::default();
    let start = browser.start();
    let cookies: Vec<&str> = start.set_cookies().collect();
    let plain = cookies
        .iter()
        .find(|c| c.starts_with(&format!("{COOKIE}=")))
        .expect("the cookie for http");
    assert!(plain.contains("HttpOnly") && !plain.contains("Domain="));
    // Without `Secure`, `SameSite=None` is dropped, and `Lax` is not sent on
    // the cross-site POST of Apple and SAML.
    assert!(!plain.contains("SameSite") && !plain.contains("Secure"));
    let secure = cookies
        .iter()
        .find(|c| c.starts_with(&format!("__Host-{COOKIE}=")))
        .expect("the cookie Chrome and Firefox keep on localhost");
    assert!(secure.contains("; Secure; SameSite=None") && secure.contains("HttpOnly"));

    let callback = sign_in_at_provider(start.location());
    let r = browser.get(&callback);
    assert_signed_in(&mut browser, &r);
}

#[test]
fn a_callback_url_signs_in_no_other_browser() {
    // One browser that never signed in, one with a sign-in of its own.
    for pending in [false, true] {
        let callback = sign_in_at_provider(Browser::default().start().location());
        let mut victim = Browser::default();
        if pending {
            victim.start();
        }
        assert_refused(&victim.get(&callback));
        assert_eq!(victim.signed_in_as(), None);
    }
}

/// Apple answers with a form that its own page posts here. No setting trusts
/// that origin, and the browser sends only `SameSite=None` cookies with it.
#[test]
fn a_form_post_callback_is_tied_to_the_browser_too() {
    for origin in ["https://appleid.apple.com", "null"] {
        let post = |browser: &mut Browser, callback: &str| {
            let (path, form) = callback.split_once('?').unwrap();
            let headers = [("Content-Type", FORM), ("Origin", origin)];
            browser.request("POST", path, form, &headers)
        };
        let callback = sign_in_at_provider(Browser::default().start().location());
        assert_refused(&post(&mut Browser::default(), &callback));

        let mut browser = Browser::default();
        let start = browser.start();
        let callback = sign_in_at_provider(start.location());
        let r = post(&mut browser, &callback);
        assert_signed_in(&mut browser, &r);
    }
}

/// Only those form posts may come from an unknown origin.
#[test]
fn other_posts_from_an_unknown_origin_are_refused() {
    let json = "application/json";
    for (path, content_type) in [
        ("/api/auth/callback/selfidp", json),
        ("/api/auth/callback/selfidp", "text/plain"),
        ("/api/auth/callback/selfidp/more", FORM),
        ("/api/auth/orgs/org_browser/saml/acs", json),
        ("/api/auth/orgs/org_browser/saml", FORM),
        ("/api/auth/password/login", FORM),
        ("/api/auth/logout", FORM),
    ] {
        let headers = [
            ("Content-Type", content_type),
            ("Origin", "https://appleid.apple.com"),
        ];
        let r = Browser::default().request("POST", path, "{}", &headers);
        assert_eq!(r.status, 403, "{path} {content_type}: {}", r.body);
        assert!(r.body.contains("CSRF_REJECTED"), "{path}: {}", r.body);
    }
}

#[test]
fn two_tabs_can_sign_in_at_once() {
    let mut browser = Browser::default();
    let first = browser.start();
    let second = browser.start();
    for start in [first, second] {
        let callback = sign_in_at_provider(start.location());
        let r = browser.get(&callback);
        assert_signed_in(&mut browser, &r);
    }
}

#[test]
fn a_start_on_another_host_moves_to_the_callbacks_host_first() {
    let s = server();
    let mut browser = Browser::default();
    let r = browser.get(&format!(
        "http://localhost:{}/api/auth/login/selfidp?{}&redirect=1",
        s.port,
        targets()
    ));
    assert_eq!(r.status, 302, "{}", r.body);
    assert!(
        r.location()
            .starts_with(&format!("{}/api/auth/login/selfidp?", s.origin())),
        "{}",
        r.location()
    );
    let r = browser.get(&r.location().to_string());
    let callback = sign_in_at_provider(r.location());
    let r = browser.get(&callback);
    assert_signed_in(&mut browser, &r);

    // A proxy that rewrites Host cannot make this loop.
    let r = browser.get(&format!(
        "http://localhost:{}/api/auth/login/selfidp?{}&redirect=1&on_callback_host=1",
        s.port,
        targets()
    ));
    assert!(r.location().contains("/oidc/authorize"), "{}", r.location());
}

/// An app that asks for the start URL as JSON and opens it in the system
/// browser, which has none of the app's cookies.
#[test]
fn a_json_start_opened_in_another_browser_signs_in_again_there() {
    let mut app = Browser::default();
    let start = app.get(&format!("/api/auth/login/selfidp?{}", targets()));
    assert_eq!(start.status, 200, "{}", start.body);
    let start = start.json();
    let authorize = start["redirect"].as_str().unwrap();
    assert_eq!(
        query_param(authorize, "state").as_deref(),
        start["state"].as_str()
    );

    let mut system = Browser::default();
    let r = system.get(&sign_in_at_provider(authorize));
    assert_eq!(r.status, 302, "{}", r.body);
    assert!(!r.sets_session(), "the first code signs nobody in");
    assert_eq!(system.signed_in_as(), None);
    let r = system.get(&r.location().to_string());
    assert!(r.location().contains("/oidc/authorize"), "{}", r.location());
    assert_ne!(
        query_param(r.location(), "state").as_deref(),
        start["state"].as_str(),
        "a state only this browser has seen"
    );
    let r = system.get(&sign_in_at_provider(r.location()));
    assert_signed_in(&mut system, &r);
}

/// A page that fetches the start URL and then navigates to the provider.
#[test]
fn a_json_start_finishes_directly_in_the_same_browser() {
    let mut browser = Browser::default();
    let start = browser
        .get(&format!("/api/auth/login/selfidp?{}", targets()))
        .json();
    let callback = sign_in_at_provider(start["redirect"].as_str().unwrap());
    let r = browser.get(&callback);
    assert_signed_in(&mut browser, &r);
}

/// A client whose cookies do not reach the callback must not be sent around
/// again and again.
#[test]
fn a_browser_without_cookies_gets_an_error_not_a_loop() {
    let start = Browser::default()
        .get(&format!("/api/auth/login/selfidp?{}", targets()))
        .json();
    let r = Browser::default().get(&sign_in_at_provider(start["redirect"].as_str().unwrap()));
    let again = Browser::default().get(&r.location().to_string());
    assert_refused(&Browser::default().get(&sign_in_at_provider(again.location())));
}

#[test]
fn a_posted_code_is_tied_to_the_client_that_started() {
    let s = server();
    // Start as JSON, sign in at the provider, and build the callback's body.
    let start = |client: &mut Browser| {
        let start = client
            .get(&format!("/api/auth/login/spa?{}", targets()))
            .json();
        let page = sign_in_at_provider(start["redirect"].as_str().unwrap());
        assert!(page.starts_with(&format!("{}/signed-in?", s.origin())));
        serde_json::json!({
            "code": query_param(&page, "code").unwrap(),
            "state": query_param(&page, "state").unwrap(),
            "binding": start["binding"].as_str().unwrap(),
        })
    };
    let post = |client: &mut Browser, body: &serde_json::Value, headers: &[(&str, &str)]| {
        client.request("POST", "/api/auth/callback/spa", &body.to_string(), headers)
    };
    let website = [("Origin", "https://spa.example")];
    let no_binding = |mut body: serde_json::Value| {
        body.as_object_mut().unwrap().remove("binding");
        body
    };

    // The same browser: the cookie is enough, and the session cookie is set.
    let mut page = Browser::default();
    let body = no_binding(start(&mut page));
    let r = post(&mut page, &body, &website);
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.sets_session());
    assert_eq!(page.signed_in_as().as_deref(), Some(&*s.user_id));

    // A website that gets somebody else's code and state.
    let body = no_binding(start(&mut Browser::default()));
    let r = post(&mut Browser::default(), &body, &website);
    assert_eq!(r.status, 403, "{}", r.body);
    assert!(r.body.contains("SIGN_IN_OTHER_BROWSER"), "{}", r.body);
    assert!(!r.sets_session());

    // A website whose cookies are blocked shows the `binding` value.
    let body = start(&mut Browser::default());
    let r = post(&mut Browser::default(), &body, &website);
    assert_eq!(r.status, 200, "{}", r.body);
    let mut wrong = start(&mut Browser::default());
    wrong["binding"] = body["binding"].clone();
    assert_eq!(post(&mut Browser::default(), &wrong, &website).status, 403);

    // An installed native app: no cookie, no `binding`. It gets the token,
    // and no browser gets a session.
    for headers in [&[][..], &[("Origin", "http://localhost")][..]] {
        let body = no_binding(start(&mut Browser::default()));
        let r = post(&mut Browser::default(), &body, headers);
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.json()["user_id"].as_str(), Some(&*s.user_id));
        assert!(!r.sets_session());
    }
}

/// A sign-in in progress when the server is updated has no recorded browser.
#[test]
fn a_sign_in_from_before_the_update_starts_again() {
    use pylon_auth::OAuthStateBackend;
    let s = server();
    let start = Browser::default()
        .get(&format!("/api/auth/login/selfidp?{}", targets()))
        .json();
    let callback = sign_in_at_provider(start["redirect"].as_str().unwrap());
    let states = pylon_runtime::oauth_backend::SqliteOAuthBackend::open(&s.auth_db).unwrap();
    let state = start["state"].as_str().unwrap();
    let mut old = states.take(state, 0).unwrap();
    old.client_binding = None;
    states.put(state, &old).unwrap();

    let mut browser = Browser::default();
    let r = browser.get(&callback);
    assert!(!r.sets_session());
    let r = browser.get(&r.location().to_string());
    let r = browser.get(&sign_in_at_provider(r.location()));
    assert_signed_in(&mut browser, &r);
}

const ORG: &str = "00000000000000000000000000000000000000a1";

/// The callback runs the provider's checks only after the browser check, so
/// what the redirect reports shows which one refused.
#[test]
fn an_org_sso_callback_is_tied_to_the_browser() {
    let s = server();
    let sso = pylon_runtime::org_sso_backend::SqliteOrgSsoBackend::open(&s.auth_db).unwrap();
    let endpoint = |path: &str| format!("http://127.0.0.1:1/{path}");
    sso.upsert(pylon_auth::org_sso::OrgSsoConfig {
        org_id: ORG.into(),
        issuer_url: endpoint(""),
        client_id: "c".into(),
        client_secret_sealed: "plain:secret".into(),
        default_role: "member".into(),
        email_domains: vec![],
        authorization_endpoint: endpoint("authorize"),
        token_endpoint: endpoint("token"),
        userinfo_endpoint: endpoint("userinfo"),
        jwks_uri: endpoint("jwks"),
        created_at: 0,
        updated_at: 0,
    })
    .unwrap();
    let start = |browser: &mut Browser, origin: &str| {
        let r = browser.get(&format!(
            "{origin}/api/auth/orgs/{ORG}/sso/start?{}",
            targets()
        ));
        assert_eq!(r.status, 302, "{}", r.body);
        r.location().to_string()
    };
    let callback = |authorize: &str| {
        let state = query_param(authorize, "state").unwrap();
        format!("/api/auth/orgs/{ORG}/sso/callback?code=abc&state={state}")
    };

    let url = callback(&start(&mut Browser::default(), &s.origin()));
    assert_refused(&Browser::default().get(&url));

    let mut browser = Browser::default();
    let first = callback(&start(&mut browser, &s.origin()));
    let second = callback(&start(&mut browser, &s.origin()));
    for url in [first, second] {
        let r = browser.get(&url);
        assert!(r.location().contains("sso_error="), "{}", r.location());
        assert!(!r.location().contains("OTHER_BROWSER"), "{}", r.location());
    }

    // A start on another host moves to the callback's host.
    let moved = start(
        &mut Browser::default(),
        &format!("http://localhost:{}", s.port),
    );
    assert!(
        moved.starts_with(&format!("{}/api/auth/orgs/{ORG}/sso/start?", s.origin())),
        "{moved}"
    );
}

#[test]
fn a_saml_response_is_tied_to_the_browser() {
    let s = server();
    let saml = pylon_runtime::saml_backend::SqliteSamlBackend::open(&s.auth_db).unwrap();
    saml.upsert(pylon_auth::saml::SamlConfig {
        org_id: ORG.into(),
        idp_entity_id: "https://idp.example".into(),
        idp_sso_url: "https://idp.example/sso".into(),
        idp_x509_cert_pem: "none".into(),
        default_role: "member".into(),
        email_domains: vec![],
        email_attribute: "email".into(),
        name_attribute: None,
        created_at: 0,
        updated_at: 0,
    })
    .unwrap();
    let start = |browser: &mut Browser, origin: &str| {
        let r = browser.get(&format!(
            "{origin}/api/auth/orgs/{ORG}/saml/start?{}",
            targets()
        ));
        assert_eq!(r.status, 302, "{}", r.body);
        r.location().to_string()
    };
    // The identity provider's page posts the response, from its own origin.
    let respond = |browser: &mut Browser, redirect: &str| {
        let relay_state = query_param(redirect, "RelayState").unwrap();
        browser.request(
            "POST",
            &format!("/api/auth/orgs/{ORG}/saml/acs"),
            &format!("SAMLResponse=abc&RelayState={relay_state}"),
            &[("Content-Type", FORM), ("Origin", "https://idp.example")],
        )
    };

    let redirect = start(&mut Browser::default(), &s.origin());
    assert_refused(&respond(&mut Browser::default(), &redirect));

    let mut browser = Browser::default();
    let redirect = start(&mut browser, &s.origin());
    let r = respond(&mut browser, &redirect);
    assert!(
        r.location().contains("saml_error=SAML_RESPONSE_INVALID"),
        "{}",
        r.location()
    );

    let moved = start(
        &mut Browser::default(),
        &format!("http://localhost:{}", s.port),
    );
    assert!(
        moved.starts_with(&format!("{}/api/auth/orgs/{ORG}/saml/start?", s.origin())),
        "{moved}"
    );
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
