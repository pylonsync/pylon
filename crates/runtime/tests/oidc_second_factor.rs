//! The OIDC provider and users with TOTP: a client app gets tokens only from
//! a session that passed the second factor, or from a trusted device. Also:
//! an authorization code ends when the user signs out everywhere.

use pylon_kernel::{AppManifest, ManifestEntity, ManifestField};
use pylon_runtime::Runtime;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

const LOGIN: &str = "https://app.example.test/login";
const CALLBACK: &str = "https://client.example.test/cb";
const VERIFIER: &str = "second-factor-verifier-0123456789abcdefghijklmnop";

struct Server {
    port: u16,
    rt: Arc<Runtime>,
}

/// Booted once: the OIDC provider reads the environment on first use.
fn server() -> &'static Server {
    static SERVER: OnceLock<Server> = OnceLock::new();
    SERVER.get_or_init(|| {
        let port = (20_002..21_900)
            .step_by(4)
            .find(|p| pylon_runtime::listen::port_is_free(*p))
            .unwrap();
        let key = std::env::temp_dir().join(format!("pylon-oidc-2fa-{port}.pem"));
        // SAFETY: inside the OnceLock initializer, before any server thread
        // or other test reads the environment.
        unsafe {
            std::env::set_var("PYLON_DEV_MODE", "1");
            std::env::set_var("PYLON_OIDC_ISSUER", format!("http://127.0.0.1:{port}"));
            std::env::set_var(
                "PYLON_OIDC_CLIENTS",
                format!(
                    r#"[{{"client_id":"c","redirect_uris":["{CALLBACK}"],"token_exchange":true}}]"#
                ),
            );
            std::env::set_var("PYLON_OIDC_KEY_PATH", &key);
            std::env::set_var("PYLON_LOGIN_URL", LOGIN);
        }
        let field = |name: &str, ty: &str| ManifestField {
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
        };
        let rt = Arc::new(
            Runtime::in_memory(AppManifest {
                manifest_version: 1,
                name: "oidc-2fa".into(),
                version: "0.1.0".into(),
                entities: vec![ManifestEntity {
                    name: "User".into(),
                    fields: vec![
                        field("email", "string"),
                        field("totpSecret", "string"),
                        field("totpVerified", "bool"),
                        field("totpBackupCodes", "json"),
                    ],
                    ..Default::default()
                }],
                ..Default::default()
            })
            .unwrap(),
        );
        let served = rt.clone();
        std::thread::spawn(move || pylon_runtime::server::start(served, port).unwrap());
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(std::time::Instant::now() < deadline, "server did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        Server { port, rt }
    })
}

struct Reply {
    status: u16,
    location: String,
    set_cookie: Vec<String>,
    body: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.body))
    }
}

fn call(method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Reply {
    let port = server().port;
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(20))).ok();
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).ok();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let all = |name: &str| -> Vec<String> {
        head.lines()
            .filter_map(|l| l.split_once(':'))
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim().to_string())
            .collect()
    };
    Reply {
        status: head.split_whitespace().nth(1).unwrap().parse().unwrap(),
        location: all("location").pop().unwrap_or_default(),
        set_cookie: all("set-cookie"),
        body: body.to_string(),
    }
}

struct Person {
    id: String,
    secret: Vec<u8>,
}

impl Person {
    fn new(email: &str, totp: bool) -> Self {
        let secret = pylon_auth::totp::generate_secret();
        let sealed = pylon_auth::totp::seal_secret(&pylon_auth::totp::base32_encode(&secret));
        let row = if totp {
            json!({ "email": email, "totpSecret": sealed, "totpVerified": true })
        } else {
            json!({ "email": email })
        };
        Self {
            id: server().rt.insert("User", &row).unwrap(),
            secret: secret.to_vec(),
        }
    }

    /// A session that proved only the first factor.
    fn sign_in(&self) -> String {
        let r = call(
            "POST",
            "/api/auth/session",
            &[("Content-Type", "application/json")],
            &json!({ "user_id": self.id }).to_string(),
        );
        assert_eq!(r.status, 201, "{}", r.body);
        r.json()["token"].as_str().unwrap().to_string()
    }

    fn verify(&self, session: &str, trust_device: bool) -> Reply {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let code = pylon_auth::totp::compute_at(&self.secret, now);
        let r = call(
            "POST",
            "/api/auth/totp/verify",
            &[
                ("Authorization", &format!("Bearer {session}")),
                ("Content-Type", "application/json"),
            ],
            &json!({ "code": code, "trust_device": trust_device }).to_string(),
        );
        assert_eq!(r.status, 200, "{}", r.body);
        r
    }
}

fn authorize_path() -> String {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let challenge =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER));
    format!(
        "/oidc/authorize?client_id=c&redirect_uri={}&response_type=code&scope=openid%20offline_access&state=s1&code_challenge={challenge}&code_challenge_method=S256",
        CALLBACK.replace(':', "%3A").replace('/', "%2F")
    )
}

fn open(path: &str, session: &str, cookie: &str) -> Reply {
    let r = call(
        "GET",
        path,
        &[
            ("Authorization", &format!("Bearer {session}")),
            ("Cookie", cookie),
        ],
        "",
    );
    assert_eq!(r.status, 302, "{}", r.body);
    r
}

fn param(url: &str, name: &str) -> Option<String> {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

fn redeem(code: &str) -> Reply {
    let body = format!(
        "grant_type=authorization_code&code={code}&client_id=c&redirect_uri={CALLBACK}&code_verifier={VERIFIER}"
    );
    token(&body)
}

fn exchange(session: &str) -> Reply {
    token(&format!(
        "grant_type=urn:ietf:params:oauth:grant-type:token-exchange&client_id=c&subject_token={session}&subject_token_type=urn:ietf:params:oauth:token-type:access_token"
    ))
}

fn token(body: &str) -> Reply {
    let form = [("Content-Type", "application/x-www-form-urlencoded")];
    call("POST", "/oidc/token", &form, body)
}

#[test]
fn a_user_with_totp_needs_the_second_factor_for_a_code() {
    let person = Person::new("totp@example.test", true);
    let session = person.sign_in();

    // Only the first factor: the app's page for the code, and back.
    let r = open(&authorize_path(), &session, "");
    assert!(r.location.starts_with(LOGIN), "{}", r.location);
    assert_eq!(param(&r.location, "step").as_deref(), Some("totp"));
    let next = param(&r.location, "next").unwrap();
    assert!(next.starts_with(&authorize_path()), "{next}");

    // A page that sends the user straight back does not loop.
    let r = open(&next, &session, "");
    assert!(r.location.starts_with(CALLBACK), "{}", r.location);
    assert_eq!(
        param(&r.location, "error").as_deref(),
        Some("access_denied")
    );
    assert_eq!(param(&r.location, "state").as_deref(), Some("s1"));

    let r = exchange(&session);
    assert_eq!(r.status, 400, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "invalid_grant");

    // The same session after the code.
    person.verify(&session, false);
    let r = open(&next, &session, "");
    let code = param(&r.location, "code").expect("a code");
    assert_eq!(redeem(&code).status, 200);
    assert_eq!(exchange(&session).status, 200);

    // Another sign-in starts again, unless the device is trusted.
    let second = person.sign_in();
    let r = open(&authorize_path(), &second, "");
    assert!(r.location.starts_with(LOGIN), "{}", r.location);
    let trusted = person.verify(&session, true);
    let cookie = trusted
        .set_cookie
        .iter()
        .find(|c| c.starts_with("pylon_trusted_device="))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let r = open(&authorize_path(), &second, &cookie);
    assert!(param(&r.location, "code").is_some(), "{}", r.location);

    // The cookie of another person's device does not count.
    let other = Person::new("totp2@example.test", true).sign_in();
    let r = open(&authorize_path(), &other, &cookie);
    assert!(r.location.starts_with(LOGIN), "{}", r.location);
}

#[test]
fn a_user_without_totp_gets_a_code_at_once() {
    let session = Person::new("plain@example.test", false).sign_in();
    let r = open(&authorize_path(), &session, "");
    let r = redeem(&param(&r.location, "code").expect("a code"));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(exchange(&session).status, 200);
}

#[test]
fn signing_out_everywhere_ends_an_unused_code() {
    let session = Person::new("leaving@example.test", false).sign_in();
    let r = open(&authorize_path(), &session, "");
    let code = param(&r.location, "code").expect("a code");
    let bearer = format!("Bearer {session}");
    let r = call(
        "DELETE",
        "/api/auth/sessions",
        &[("Authorization", &bearer)],
        "",
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let r = redeem(&code);
    assert_eq!(r.status, 400, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "invalid_grant");
}
