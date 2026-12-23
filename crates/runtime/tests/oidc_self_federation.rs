//! One pylon server federating against ITSELF: the OIDC provider
//! (`PYLON_OIDC_ISSUER`) and a discovery-configured OIDC client
//! (`PYLON_OAUTH_SELFIDP_OIDC_ISSUER`) in the same process.
//!
//! This is the loop Stack0 runs in production — Cloud as the IdP,
//! Analytics/Mast as Pylon-app clients — collapsed to one server so
//! it can run in CI. It exists because the two halves were shipped
//! and tested separately, and separately they were incompatible:
//! the IdP rejects every authorize request without PKCE S256, while
//! the discovery-client path never minted PKCE (`requires_pkce()`
//! returned false for `ResolvedSpec::Oidc`). Either half's own tests
//! pass; the handshake between them is what breaks. So this test
//! drives the handshake:
//!
//!   1. `/api/auth/login/selfidp` → 302 to `/oidc/authorize` — and the
//!      URL MUST carry `code_challenge` + `code_challenge_method=S256`
//!      (the regression assertion).
//!   2. `/oidc/authorize` with an authenticated IdP session → 302 back
//!      to the registered redirect_uri with `code` + `state`.
//!   3. `/api/auth/callback/selfidp?code=...&state=...` → the client
//!      exchanges the code at `/oidc/token` (client_secret_post +
//!      code_verifier), pulls `/oidc/userinfo`, links the user by
//!      email, and establishes an app session.
//!   4. `/api/auth/me` with that session resolves to the same user.
//!
//! Self-calls are safe: the HTTP server is thread-per-connection, so
//! the token exchange the callback performs against its own origin
//! runs on a second thread while the callback request is in flight.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use pylon_kernel::{AppManifest, ManifestEntity, ManifestField};
use pylon_runtime::Runtime;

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

fn entity(name: &str, fields: Vec<ManifestField>) -> ManifestEntity {
    ManifestEntity {
        name: name.into(),
        fields,
        indexes: vec![],
        relations: vec![],
        search: None,
        crdt: true,
        sync: true,
        ..Default::default()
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
        name: "oidc-self-federation".into(),
        version: "0.1.0".into(),
        entities: vec![
            entity(
                "User",
                vec![
                    string_field("email", false, true),
                    string_field("displayName", true, false),
                    string_field("emailVerified", true, false),
                ],
            ),
            // Org/OrgMember/OrgInvite in the framework-required shapes
            // (org.rs "Required entity shapes") — the `orgs` claim reads
            // through the same OrgStore as /api/auth/orgs.
            entity(
                "Org",
                vec![
                    string_field("name", false, false),
                    string_field("createdBy", false, false),
                    string_field("createdAt", false, false),
                    // Federation: the mirror of an upstream org is keyed here.
                    string_field("externalId", true, true),
                ],
            ),
            entity(
                "OrgMember",
                vec![
                    string_field("orgId", false, false),
                    string_field("userId", false, false),
                    string_field("role", false, false),
                    string_field("joinedAt", false, false),
                ],
            ),
            entity(
                "OrgInvite",
                vec![
                    string_field("orgId", false, false),
                    string_field("email", false, false),
                    string_field("role", false, false),
                    string_field("invitedBy", false, false),
                    string_field("tokenHash", false, false),
                    string_field("tokenPrefix", false, false),
                    string_field("createdAt", false, false),
                    string_field("expiresAt", false, false),
                    string_field("acceptedAt", true, false),
                ],
            ),
        ],
        routes: vec![],
        queries: vec![],
        actions: vec![],
        policies: vec![],
        auth: {
            let mut auth = pylon_kernel::ManifestAuthConfig::default();
            // The client half mirrors orgs from the `selfidp` provider — in
            // this self-federated loop, from its own IdP. The IdP's org and
            // its local mirror are DIFFERENT rows in the same table; the
            // mirror is the one with `externalId` set.
            auth.org.federation = Some(pylon_kernel::ManifestAuthOrgFederation {
                provider: "selfidp".into(),
                external_id_field: "externalId".into(),
                remove_missing: true,
                role_map: Default::default(),
                // The test creates the IdP-side org through POST /api/auth/orgs,
                // which the guard would refuse; leave local create enabled.
                disable_local_create: false,
                slug_field: None,
            });
            auth
        },
        llm: Default::default(),
        connections: vec![],
        crons: vec![],
        fonts: vec![],
    }
}

fn available_port() -> u16 {
    // Own lane (25_000+) so parallel test binaries can't collide — see
    // oidc_provider.rs for the rationale.
    for base in (25_000..26_000).step_by(4) {
        if pylon_runtime::listen::port_is_free(base) {
            return base;
        }
    }
    panic!("no free port in the 25000-26000 lane");
}

/// Minimal raw-TCP request helper. Returns (status, set_cookies, headers-as-
/// lowercased-pairs, body). Raw TCP rather than a client lib so redirects are
/// NEVER followed — every 302 in this flow is an assertion target.
fn http_request(
    method: &str,
    url: &str,
    body: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> (u16, Vec<String>, Vec<(String, String)>, String) {
    let host = url.strip_prefix("http://").unwrap_or(url);
    let (host_port, path) = match host.find('/') {
        Some(i) => (&host[..i], &host[i..]),
        None => (host, "/"),
    };
    let body_str = body.unwrap_or("");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host_port}\r\nOrigin: http://{host_port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body_str.len()
    );
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body_str);

    let mut stream = TcpStream::connect(host_port).expect("connect");
    // Generous: the callback request performs a discovery fetch + token
    // exchange + userinfo against this same server before answering.
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    stream.write_all(req.as_bytes()).expect("write");
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response);
    let text = String::from_utf8_lossy(&response).to_string();

    let status: u16 = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut set_cookies = Vec::new();
    let mut headers = Vec::new();
    for line in text.lines().skip(1) {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if key == "set-cookie" {
                set_cookies.push(val.clone());
            }
            headers.push((key, val));
        }
    }
    let body_out = match text.find("\r\n\r\n") {
        Some(i) => text[i + 4..].to_string(),
        None => String::new(),
    };
    (status, set_cookies, headers, body_out)
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// `name=value` pairs from Set-Cookie lines, joined for a Cookie header.
fn cookie_jar(set_cookies: &[String]) -> String {
    set_cookies
        .iter()
        .filter_map(|c| c.split(';').next())
        .collect::<Vec<_>>()
        .join("; ")
}

fn query_param(url: &str, name: &str) -> Option<String> {
    let q = url.split_once('?')?.1;
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == name).then(|| v.to_string())
    })
}

#[test]
fn pylon_client_signs_in_against_pylon_idp() {
    let port = available_port();
    let origin = format!("http://127.0.0.1:{port}");
    let redirect_uri = format!("{origin}/api/auth/callback/selfidp");
    let key_path = std::env::temp_dir().join(format!("pylon-oidc-selffed-{port}.pem"));

    // Env BEFORE boot: the OIDC keystore, the client registry, and the OAuth
    // provider registry are all process-wide lazy singletons that read env on
    // first use. This test binary holds exactly one test, so no set_var race.
    unsafe {
        std::env::set_var("PYLON_DEV_MODE", "1");
        std::env::set_var("PYLON_ADMIN_TOKEN", "selffed-admin-token");
        // IdP half.
        std::env::set_var("PYLON_OIDC_ISSUER", &origin);
        std::env::set_var(
            "PYLON_OIDC_CLIENTS",
            format!(
                r#"[{{"client_id":"self-app","client_secret":"s3cr3t-selffed","redirect_uris":["{redirect_uri}"]}}]"#
            ),
        );
        std::env::set_var("PYLON_OIDC_KEY_PATH", &key_path);
        std::env::set_var("PYLON_LOGIN_URL", "/login");
        // Client half — generic OIDC via discovery, pointing at ourselves.
        std::env::set_var("PYLON_OAUTH_SELFIDP_OIDC_ISSUER", &origin);
        std::env::set_var("PYLON_OAUTH_SELFIDP_CLIENT_ID", "self-app");
        std::env::set_var("PYLON_OAUTH_SELFIDP_CLIENT_SECRET", "s3cr3t-selffed");
        std::env::set_var("PYLON_OAUTH_SELFIDP_REDIRECT", &redirect_uri);
    }
    // Pre-generate the signing key — keygen inside a request is long-tailed.
    pylon_auth::oidc_provider::OidcKeyStore::load_or_generate(&key_path)
        .expect("pre-generate OIDC signing key");

    let rt = Arc::new(Runtime::in_memory(test_manifest()).unwrap());
    let rt2 = Arc::clone(&rt);
    std::thread::spawn(move || {
        let _ = pylon_runtime::server::start(rt2, port);
    });
    {
        let mut ready = false;
        // Bound the wall clock, not the attempt count: a failed connect is
        // not instant on every platform (see csrf_form_route.rs).
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            if TcpStream::connect(format!("127.0.0.1:{port}")).is_ok() {
                ready = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(ready, "server never bound 127.0.0.1:{port}");
    }

    // ── The user who will sign in, and their IdP-side session. ──────────
    let (status, _, _, body) = http_request(
        "POST",
        &format!("{origin}/api/entities/User"),
        Some(r#"{"email":"fed@example.com","displayName":"Fed E. Rated"}"#),
        &[("Authorization", "Bearer selffed-admin-token")],
    );
    assert_eq!(status, 201, "create User failed: {body}");
    let user: serde_json::Value = serde_json::from_str(&body).expect("user json");
    let user_id = user
        .get("id")
        .or_else(|| user.get("data").and_then(|d| d.get("id")))
        .and_then(|v| v.as_str())
        .expect("user id in create response")
        .to_string();

    let (status, _, _, body) = http_request(
        "POST",
        &format!("{origin}/api/auth/session"),
        Some(&format!(r#"{{"user_id":"{user_id}"}}"#)),
        &[],
    );
    assert_eq!(status, 201, "dev session mint failed: {body}");
    let session: serde_json::Value = serde_json::from_str(&body).expect("session json");
    let idp_token = session["token"]
        .as_str()
        .expect("session token")
        .to_string();
    let idp_auth = [
        ("Authorization", format!("Bearer {idp_token}")),
        ("Cookie", format!("pylon_session={idp_token}")),
    ];
    let idp_auth_ref: Vec<(&str, &str)> = idp_auth.iter().map(|(k, v)| (*k, v.as_str())).collect();

    // ── 0. The IdP-side org the user belongs to. ─────────────────────────
    // Created before the client login so the `orgs` claim carries it and
    // the client half has something to mirror.
    let (status, _, _, body) = http_request(
        "POST",
        &format!("{origin}/api/auth/orgs"),
        Some(r#"{"name":"Fed Org"}"#),
        &idp_auth_ref,
    );
    assert_eq!(status, 200, "org create failed: {body}");
    let org: serde_json::Value = serde_json::from_str(&body).expect("org json");
    let org_id = org["id"].as_str().expect("org id").to_string();

    // ── 0b. The IdP says that the address is unverified. ────────────────
    // Anyone can register at the IdP with somebody else's address, so this
    // sign-in must not reach the account that has the address.
    let kickoff_url =
        format!("{origin}/api/auth/login/selfidp?callback={origin}/&error_callback={origin}/login");
    let (_, unverified_cookies, _, body) = http_request("GET", &kickoff_url, None, &[]);
    let kickoff: serde_json::Value = serde_json::from_str(&body).expect("kickoff json");
    let authorize_url = kickoff["redirect"].as_str().expect("redirect").to_string();
    let (_, _, headers, _) = http_request("GET", &authorize_url, None, &idp_auth_ref);
    let callback_url = header(&headers, "location")
        .expect("code redirect")
        .to_string();
    let jar = cookie_jar(&unverified_cookies);
    let (status, cookies, headers, body) =
        http_request("GET", &callback_url, None, &[("Cookie", jar.as_str())]);
    let target = header(&headers, "location").unwrap_or_default().to_string();
    assert!(
        target.starts_with(&format!("{origin}/login")) && target.contains("EMAIL_NOT_VERIFIED"),
        "an unverified address must be refused, got {status} {target}: {body}"
    );
    let (_, _, _, body) = http_request(
        "GET",
        &format!("{origin}/api/auth/me"),
        None,
        &[("Cookie", cookie_jar(&cookies).as_str())],
    );
    let me: serde_json::Value = serde_json::from_str(&body).expect("me json");
    assert_ne!(me["user_id"].as_str(), Some(user_id.as_str()), "{body}");

    let (status, _, _, body) = http_request(
        "PATCH",
        &format!("{origin}/api/entities/User/{user_id}"),
        Some(r#"{"emailVerified":"2026-01-01T00:00:00Z"}"#),
        &[("Authorization", "Bearer selffed-admin-token")],
    );
    assert_eq!(status, 200, "verify the address: {body}");

    // ── 1. Client login kickoff — the PKCE regression assertion. ────────
    // callback/error_callback are where the app sends the browser AFTER the
    // whole dance; loopback origins are always trusted so no env needed.
    let (status, login_cookies, headers, body) = http_request(
        "GET",
        &format!(
            "{origin}/api/auth/login/selfidp?callback={origin}/&error_callback={origin}/login"
        ),
        None,
        &[],
    );
    // The kickoff answers 200 {"redirect","state"} — the app's own login page
    // performs the hop, so the URL comes back as JSON rather than a Location.
    assert_eq!(status, 200, "login kickoff failed: {body}");
    let _ = &headers;
    let kickoff: serde_json::Value = serde_json::from_str(&body).expect("kickoff json");
    let authorize_url = kickoff["redirect"]
        .as_str()
        .expect("kickoff redirect URL")
        .to_string();
    assert!(
        authorize_url.contains("/oidc/authorize"),
        "login should aim at the IdP authorize endpoint, got {authorize_url}"
    );
    assert!(
        authorize_url.contains("code_challenge=")
            && authorize_url.contains("code_challenge_method=S256"),
        "discovery-configured client MUST volunteer PKCE S256 — pylon's own \
         IdP rejects authorize without it. URL: {authorize_url}"
    );
    let state = query_param(&authorize_url, "state").expect("state in authorize URL");
    // Scope negotiation: the IdP advertises the Pylon-convention "orgs"
    // scope in its discovery doc, so the discovery-configured client must
    // have asked for it without any per-app configuration.
    assert!(
        query_param(&authorize_url, "scope")
            .unwrap_or_default()
            .split('+')
            .flat_map(|s| s.split("%20"))
            .any(|s| s == "orgs"),
        "client should request the advertised orgs scope, got {authorize_url}"
    );

    // ── 2. Authorize with the IdP session → code lands on redirect_uri. ─
    let (status, _, headers, body) = http_request("GET", &authorize_url, None, &idp_auth_ref);
    assert_eq!(
        status, 302,
        "authorize should 302 back to the client: {body}"
    );
    let callback_url = header(&headers, "location")
        .expect("authorize 302 without Location")
        .to_string();
    assert!(
        callback_url.starts_with(&redirect_uri),
        "authorize must redirect to the registered redirect_uri, got {callback_url}"
    );
    let code = query_param(&callback_url, "code").expect("code in callback URL");
    assert!(!code.is_empty());
    assert_eq!(
        query_param(&callback_url, "state").as_deref(),
        Some(state.as_str()),
        "state must round-trip"
    );

    // ── 3. Callback: token exchange + userinfo + app session. ───────────
    // Replay the login kickoff's cookies (OAuth state may be cookie-bound);
    // NOT the IdP session — the client leg must stand on its own.
    let login_jar = cookie_jar(&login_cookies);
    let cb_headers: Vec<(&str, &str)> = if login_jar.is_empty() {
        vec![]
    } else {
        vec![("Cookie", login_jar.as_str())]
    };
    let (status, cb_cookies, headers, body) = http_request("GET", &callback_url, None, &cb_headers);
    assert!(
        status == 302 || status == 200,
        "callback should complete the login, got {status}: {body} \
         (Location: {:?})",
        header(&headers, "location")
    );
    let app_jar = cookie_jar(&cb_cookies);
    assert!(
        !app_jar.is_empty(),
        "callback must establish an app session cookie"
    );

    // ── 4. The app session resolves to the same identity. ───────────────
    let (status, _, _, body) = http_request(
        "GET",
        &format!("{origin}/api/auth/me"),
        None,
        &[("Cookie", app_jar.as_str())],
    );
    assert_eq!(status, 200, "/api/auth/me with the new session: {body}");
    let me: serde_json::Value = serde_json::from_str(&body).expect("me json");
    let me_user = me["user_id"].as_str().unwrap_or_default();
    assert!(
        !me_user.is_empty(),
        "session must resolve to a user: {body}"
    );
    assert_eq!(
        me_user, user_id,
        "OIDC round-trip must land on the SAME user (linked by email), \
         not mint a duplicate"
    );

    // ── 4b. Federation: the login mirrored the upstream org locally. ────
    // The client half reconciled the `orgs` claim: a second Org row exists
    // with `externalId` = the IdP org's id, the user is its owner, and the
    // new session landed in it as the active tenant.
    let (status, _, _, body) = http_request(
        "GET",
        &format!("{origin}/api/auth/orgs"),
        None,
        &[("Cookie", app_jar.as_str())],
    );
    assert_eq!(status, 200, "list orgs with the app session: {body}");
    let listed: serde_json::Value = serde_json::from_str(&body).expect("orgs json");
    let list = listed
        .as_array()
        .or_else(|| listed.get("orgs").and_then(|v| v.as_array()))
        .expect("orgs array");
    // The user is a member of the IdP org (created above) AND of its mirror.
    assert_eq!(list.len(), 2, "IdP org + its local mirror: {listed}");
    let mirror = list
        .iter()
        .find(|o| o["id"].as_str() != Some(org_id.as_str()))
        .expect("a mirrored org distinct from the IdP org");
    assert_eq!(mirror["name"].as_str(), Some("Fed Org"));
    assert_eq!(
        mirror["role"].as_str(),
        Some("owner"),
        "role comes from the claim: {mirror}"
    );
    let mirror_id = mirror["id"].as_str().unwrap().to_string();
    let (status, _, _, body) = http_request(
        "GET",
        &format!("{origin}/api/entities/Org/{mirror_id}"),
        None,
        &[("Authorization", "Bearer selffed-admin-token")],
    );
    assert_eq!(status, 200, "read mirror row: {body}");
    let row: serde_json::Value = serde_json::from_str(&body).expect("org row");
    let ext = row["externalId"]
        .as_str()
        .or_else(|| row["data"]["externalId"].as_str());
    assert_eq!(
        ext,
        Some(org_id.as_str()),
        "mirror keyed by the upstream org id: {row}"
    );
    assert_eq!(
        me["tenant_id"].as_str().or_else(|| me["tenantId"].as_str()),
        Some(mirror_id.as_str()),
        "first login lands in the first mirrored org: {me}"
    );

    // ── 5. The orgs claim, end to end, as a RAW client. ─────────────────
    // The app-level flow above never shows us the id_token (the exchange is
    // server-side), so drive the IdP directly: our own PKCE pair, authorize
    // with the IdP session, exchange the code ourselves, decode the token.

    // PKCE pair: verifier is any 43-128 char string; challenge is
    // b64url(sha256(verifier)) — matching verify_pkce on the IdP side.
    let verifier = "raw-client-verifier-0123456789abcdefghijklmnopqrstuv";
    let challenge = {
        use sha2::{Digest, Sha256};
        let d = Sha256::digest(verifier.as_bytes());
        base64_url(&d)
    };
    let authorize = format!(
        "{origin}/oidc/authorize?client_id=self-app&redirect_uri={}&response_type=code&scope=openid%20email%20orgs&code_challenge={challenge}&code_challenge_method=S256&state=rawstate",
        url_encode(&redirect_uri)
    );
    let (status, _, headers, body) = http_request("GET", &authorize, None, &idp_auth_ref);
    assert_eq!(status, 302, "raw authorize: {body}");
    let cb = header(&headers, "location").expect("raw authorize Location");
    let code = query_param(cb, "code").expect("raw code");

    let token_body = format!(
        "grant_type=authorization_code&code={code}&client_id=self-app&client_secret=s3cr3t-selffed&redirect_uri={}&code_verifier={verifier}",
        url_encode(&redirect_uri)
    );
    let (status, _, _, body) = http_request(
        "POST",
        &format!("{origin}/oidc/token"),
        Some(&token_body),
        &[("Content-Type", "application/x-www-form-urlencoded")],
    );
    assert_eq!(status, 200, "token exchange: {body}");
    let tokens: serde_json::Value = serde_json::from_str(&body).expect("token json");
    let id_token = tokens["id_token"].as_str().expect("id_token");
    let payload = id_token.split('.').nth(1).expect("jwt payload");
    let claims: serde_json::Value =
        serde_json::from_slice(&b64url_decode(payload)).expect("claims json");
    let orgs = claims["orgs"].as_array().expect("orgs claim in id_token");
    // Two: the IdP org and its local mirror (this server is both halves, so
    // the mirror is a member org too). The IdP org is what matters here.
    assert_eq!(orgs.len(), 2, "IdP org + mirror: {claims}");
    let idp_org = orgs
        .iter()
        .find(|o| o["id"].as_str() == Some(org_id.as_str()))
        .expect("IdP org in the claim");
    assert_eq!(idp_org["name"].as_str(), Some("Fed Org"));
    assert_eq!(idp_org["role"].as_str(), Some("owner"));

    // userinfo carries the same claim.
    let access = tokens["access_token"].as_str().expect("access_token");
    let bearer = format!("Bearer {access}");
    let (status, _, _, body) = http_request(
        "GET",
        &format!("{origin}/oidc/userinfo"),
        None,
        &[("Authorization", bearer.as_str())],
    );
    assert_eq!(status, 200, "userinfo: {body}");
    let info: serde_json::Value = serde_json::from_str(&body).expect("userinfo json");
    assert!(
        info["orgs"]
            .as_array()
            .map(|a| a.iter().any(|o| o["id"].as_str() == Some(org_id.as_str())))
            .unwrap_or(false),
        "userinfo orgs claim: {info}"
    );

    // ── 6. An org created upstream after sign-in, no new login. ─────────
    let (status, _, _, body) = http_request(
        "POST",
        &format!("{origin}/api/auth/orgs"),
        Some(r#"{"name":"Second Org"}"#),
        &idp_auth_ref,
    );
    assert_eq!(status, 200, "second upstream org: {body}");
    let second: serde_json::Value = serde_json::from_str(&body).expect("org json");
    let second_id = second["id"].as_str().expect("org id").to_string();

    let app_cookie = [("Cookie", app_jar.as_str())];
    let (status, _, _, body) = http_request(
        "POST",
        &format!("{origin}/api/auth/orgs/refresh"),
        Some("{}"),
        &app_cookie,
    );
    assert_eq!(status, 200, "org refresh with the app session: {body}");
    let report: serde_json::Value = serde_json::from_str(&body).expect("refresh json");
    assert_eq!(report["ok"], true, "{report}");
    // Two mirrors are created: Second Org, and the mirror of Fed Org
    // (this server is both halves, so the user's local mirror is also an
    // org in the IdP's claim). Nothing is removed.
    assert_eq!(report["created"], 2, "{report}");
    assert_eq!(report["removed"], 0, "{report}");

    let (status, _, _, body) =
        http_request("GET", &format!("{origin}/api/auth/orgs"), None, &app_cookie);
    assert_eq!(status, 200, "list orgs after refresh: {body}");
    let listed: serde_json::Value = serde_json::from_str(&body).expect("orgs json");
    let second_mirror = listed
        .as_array()
        .expect("orgs array")
        .iter()
        .find(|o| o["name"] == "Second Org" && o["id"].as_str() != Some(second_id.as_str()))
        .unwrap_or_else(|| panic!("mirror of the new upstream org: {listed}"));
    assert_eq!(second_mirror["role"], "owner", "{second_mirror}");
    let second_mirror_id = second_mirror["id"].as_str().unwrap();
    let (status, _, _, body) = http_request(
        "GET",
        &format!("{origin}/api/entities/Org/{second_mirror_id}"),
        None,
        &[("Authorization", "Bearer selffed-admin-token")],
    );
    assert_eq!(status, 200, "read second mirror row: {body}");
    let row: serde_json::Value = serde_json::from_str(&body).expect("org row");
    let ext = row["externalId"]
        .as_str()
        .or_else(|| row["data"]["externalId"].as_str());
    assert_eq!(ext, Some(second_id.as_str()), "keyed by upstream id: {row}");

    // A second explicit refresh inside 10s is refused.
    let (status, _, _, body) = http_request(
        "POST",
        &format!("{origin}/api/auth/orgs/refresh"),
        Some("{}"),
        &app_cookie,
    );
    assert_eq!(status, 429, "refresh is rate limited: {body}");
    assert!(body.contains("RATE_LIMITED"), "{body}");

    // Guests and anonymous callers cannot refresh.
    let (status, _, _, body) = http_request(
        "POST",
        &format!("{origin}/api/auth/orgs/refresh"),
        Some("{}"),
        &[],
    );
    assert_eq!(status, 401, "anonymous refresh: {body}");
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

fn base64_url(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn b64url_decode(s: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s)
        .expect("b64url")
}
