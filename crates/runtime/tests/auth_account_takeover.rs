//! Ways one person could end up in another person's account.
//!
//! - Someone registers an address they do not own. The first sign-in that
//!   proves the address removes every credential they left on the account.
//! - An API key cannot be exchanged for a JWT or a passkey.
//! - A passkey stops working when its account is deleted.
//! - A wallet signature made for another site's domain is refused.
//! - An org admin cannot invite an owner.
//! - An org admin cannot demote or remove an owner.
//! - An invite stops working when its sender loses the right to send it.
//! - A proof of the address, and a delete of the account, remove the
//!   third-party accounts the user connected.
//! - A password change does not undo one that ran at the same time.
//! - A phone number nobody proved signs nobody in to the account that has it.
//! - A password reset, a password change and an email change remove what an
//!   intruder with a session could have added.
//! - A session alone cannot change the email address.
//! - TOTP stays on while its secret is replaced.
//! - A deactivated account keeps its credentials for a reactivation.
//! - Wrong codes from a stranger do not keep the owner of an address out.
//!
//! The auth stores are SQLite, or Postgres when `DATABASE_URL` is set.

#[path = "support/passkey.rs"]
mod passkey;
#[path = "support/totp_codes.rs"]
mod totp_codes;

use passkey::Passkey;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;
use totp_codes::next_code;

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

fn typed_field(name: &str, field_type: &str) -> ManifestField {
    ManifestField {
        field_type: field_type.into(),
        ..string_field(name, true)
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
        name: "auth-account-takeover".into(),
        version: "0.1.0".into(),
        entities: vec![
            entity(
                "User",
                vec![
                    string_field("email", true),
                    string_field("displayName", true),
                    datetime_field("emailVerified", true),
                    string_field("passwordHash", true),
                    string_field("walletAddress", true),
                    string_field("phone", true),
                    datetime_field("phoneVerified", true),
                    string_field("avatarColor", true),
                    string_field("totpSecret", true),
                    typed_field("totpVerified", "bool"),
                    typed_field("totpBackupCodes", "json"),
                    datetime_field("createdAt", true),
                    typed_field("scimActive", "bool"),
                ],
            ),
            entity(
                "Org",
                vec![
                    string_field("name", false),
                    string_field("createdBy", false),
                    string_field("createdAt", false),
                ],
            ),
            entity(
                "OrgMember",
                vec![
                    string_field("orgId", false),
                    string_field("userId", false),
                    string_field("role", false),
                    datetime_field("joinedAt", false),
                ],
            ),
            entity(
                "OrgInvite",
                vec![
                    string_field("orgId", false),
                    string_field("email", false),
                    string_field("role", false),
                    string_field("invitedBy", false),
                    string_field("tokenHash", false),
                    string_field("tokenPrefix", false),
                    string_field("createdAt", false),
                    datetime_field("expiresAt", false),
                    datetime_field("acceptedAt", true),
                    string_field("acceptedByUserId", true),
                ],
            ),
        ],
        connections: vec![ManifestConnection {
            name: "github".into(),
            provider: "github".into(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

const ADMIN_TOKEN: &str = "account-takeover-admin-token";
const MINT_SECRET: &str = "account-takeover-mint-secret-0123456789";

const BUNDLE_ID: &str = "com.example.takeover";

/// The mails the servers of this binary sent, as (to, subject, text).
static MAILS: std::sync::Mutex<Vec<(String, String, String)>> = std::sync::Mutex::new(Vec::new());

/// A mail provider that keeps what it gets in [`MAILS`]. Returns its URL.
fn start_mail_provider() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/send", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut raw = Vec::new();
            let mut chunk = [0; 4096];
            let mail = loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                raw.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&raw);
                let body = text.split_once("\r\n\r\n").map_or("", |(_, body)| body);
                if let Ok(mail) = serde_json::from_str::<serde_json::Value>(body) {
                    break mail;
                }
                assert!(n > 0, "not a mail: {text}");
            };
            let field = |name: &str| mail[name].as_str().unwrap_or("").to_string();
            MAILS
                .lock()
                .unwrap()
                .push((field("to"), field("subject"), field("text")));
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        }
    });
    url
}

/// The last mail to `to` whose subject contains `subject`.
fn mail(to: &str, subject: &str) -> Option<String> {
    let mails = MAILS.lock().unwrap();
    mails
        .iter()
        .rev()
        .find(|(address, line, _)| address == to && line.contains(subject))
        .map(|(_, _, text)| text.clone())
}

/// The token of the link in [`mail`]. Waits for it: some mails go out after
/// the answer.
fn mailed_token(to: &str, subject: &str) -> String {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let text = loop {
        if let Some(text) = mail(to, subject) {
            break text;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no \"{subject}\" mail to {to}"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let token = text.split_once("token=").expect("a link").1;
    token.split_whitespace().next().unwrap().to_string()
}

fn session_db() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("pylon-takeover-{}.db", std::process::id()))
}

/// Run a statement in the auth stores, to make something older than it is.
fn change_auth_store(sql: &str) {
    let changed = match std::env::var("DATABASE_URL") {
        Ok(url) => {
            let mut db = postgres::Client::connect(&url, postgres::NoTls).unwrap();
            db.execute(sql, &[]).expect(sql) as usize
        }
        Err(_) => {
            let db = rusqlite::Connection::open(session_db()).unwrap();
            db.busy_timeout(Duration::from_secs(5)).unwrap();
            db.execute(sql, []).expect(sql)
        }
    };
    assert!(changed > 0, "{sql}");
}

fn start() -> (u16, Arc<Runtime>) {
    static ENV: std::sync::Once = std::sync::Once::new();
    // SAFETY: every test calls `start` first and waits here, so this runs
    // before any server thread in this binary starts.
    ENV.call_once(|| unsafe {
        std::env::set_var("PYLON_DEV_MODE", "1");
        std::env::set_var("PYLON_ADMIN_TOKEN", ADMIN_TOKEN);
        std::env::set_var("PYLON_TRUSTED_SECRET", MINT_SECRET);
        // Every test signs up from this machine.
        std::env::set_var("PYLON_AUTH_SIGN_UP_IP_PER_MIN", "1000");
        std::env::set_var("PYLON_AUTH_SEND_IP_PER_MIN", "1000");
        std::env::set_var("PYLON_AUTH_VERIFY_IP_PER_MIN", "1000");
        std::env::set_var("PYLON_AUTH_LOGIN_IP_PER_MIN", "1000");
        std::env::set_var("PYLON_AUTH_INVITE_IP_PER_MIN", "1000");
        std::env::set_var("PYLON_AUTH_CHALLENGE_IP_PER_MIN", "1000");
        std::env::set_var("PYLON_AUTH_INVITE_ACCOUNT_PER_HOUR", "5");
        std::env::set_var("PYLON_ENCRYPTION_KEY", "5".repeat(64));
        std::env::set_var("PYLON_DISABLE_HIBP", "1");
        std::env::set_var("PYLON_AUTH_LOGIN_ACCOUNT_PER_HOUR", "1000");
        std::env::set_var("PYLON_AUTH_SEND_ACCOUNT_PER_HOUR", "1000");
        std::env::set_var("PYLON_APPLE_NATIVE_CLIENT_IDS", BUNDLE_ID);
        std::env::set_var("PYLON_SESSION_DB", session_db());
        std::env::set_var("PYLON_EMAIL_PROVIDER", "webhook");
        std::env::set_var("PYLON_EMAIL_API_KEY", "k");
        std::env::set_var("PYLON_EMAIL_ENDPOINT", start_mail_provider());
    });
    let port = loop {
        let base = 20_000 + rand::random::<u16>() % 8_000;
        if (0..4).all(|o| pylon_runtime::listen::port_is_free(base + o)) {
            break base;
        }
    };
    let rt = Arc::new(Runtime::in_memory(manifest()).unwrap());
    let server_rt = Arc::clone(&rt);
    std::thread::spawn(move || {
        if let Err(e) = pylon_runtime::server::start(server_rt, port) {
            panic!("server did not start: {e:?}");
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
    body: &str,
) -> (u16, serde_json::Value) {
    call_with(
        port,
        &format!("localhost:{port}"),
        method,
        path,
        token,
        "",
        body,
    )
}

/// `call` with a chosen Host header and extra header lines.
fn call_with(
    port: u16,
    host: &str,
    method: &str,
    path: &str,
    token: Option<&str>,
    headers: &str,
    body: &str,
) -> (u16, serde_json::Value) {
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\n{auth}{headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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

const PASSWORD: &str = "an-unusual-long-passphrase-42";

fn post(
    port: u16,
    path: &str,
    token: Option<&str>,
    body: serde_json::Value,
) -> (u16, serde_json::Value) {
    call(port, "POST", path, token, &body.to_string())
}

fn token_of(reply: &serde_json::Value) -> String {
    reply["token"]
        .as_str()
        .unwrap_or_else(|| panic!("no token in {reply}"))
        .to_string()
}

fn register(port: u16, email: &str) -> String {
    register_with_code(port, email).0
}

/// A new account's session, and the code emailed to its address.
fn register_with_code(port: u16, email: &str) -> (String, String) {
    let (status, reply) = post(
        port,
        "/api/auth/password/register",
        None,
        serde_json::json!({ "email": email, "password": PASSWORD }),
    );
    assert_eq!(status, 200, "{reply}");
    let code = reply["dev_code"].as_str().expect("dev_code").to_string();
    assert_eq!(reply["codeLength"], code.len());
    (token_of(&reply), code)
}

fn password_works(port: u16, email: &str) -> bool {
    let (status, reply) = post(
        port,
        "/api/auth/password/login",
        None,
        serde_json::json!({ "email": email, "password": PASSWORD }),
    );
    assert!(status == 200 || status == 401, "{status} {reply}");
    status == 200
}

/// The user a bearer token signs in as.
fn user_of(port: u16, token: &str) -> Option<String> {
    let (_, me) = call(port, "GET", "/api/auth/me", Some(token), "");
    me["user_id"].as_str().map(String::from)
}

fn api_key(port: u16, session: &str) -> String {
    let (status, reply) = post(
        port,
        "/api/auth/api-keys",
        Some(session),
        serde_json::json!({ "name": "k" }),
    );
    assert_eq!(status, 200, "{reply}");
    reply
        .as_object()
        .unwrap()
        .values()
        .filter_map(|v| v.as_str())
        .find(|v| v.starts_with("pk."))
        .unwrap_or_else(|| panic!("no key in {reply}"))
        .to_string()
}

fn b64(bytes: &[u8]) -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    URL_SAFE_NO_PAD.encode(bytes)
}

fn magic_code_sign_in(
    port: u16,
    email: &str,
    code: &str,
    token: Option<&str>,
) -> (u16, serde_json::Value) {
    post(
        port,
        "/api/auth/magic/verify",
        token,
        serde_json::json!({ "email": email, "code": code }),
    )
}

fn magic_link_sign_in(port: u16, email: &str) -> (u16, serde_json::Value) {
    let (status, sent) = post(
        port,
        "/api/auth/magic-link/send",
        None,
        serde_json::json!({ "email": email }),
    );
    assert_eq!(status, 200, "{sent}");
    post(
        port,
        "/api/auth/magic-link/verify",
        None,
        serde_json::json!({ "token": sent["dev_token"] }),
    )
}

fn trusted_mint(port: u16, email: &str) -> (u16, serde_json::Value) {
    let body = serde_json::json!({ "email": email }).to_string();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, MINT_SECRET.as_bytes());
    let signature: String = ring::hmac::sign(&key, format!("{now}.{body}").as_bytes())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    call_with(
        port,
        &format!("localhost:{port}"),
        "POST",
        "/api/auth/sessions/trusted-mint",
        None,
        &format!("X-Pylon-Trusted-Timestamp: {now}\r\nX-Pylon-Trusted-Signature: {signature}\r\n"),
        &body,
    )
}

#[test]
fn proving_an_address_removes_the_credentials_of_whoever_registered_it() {
    let (port, rt) = start();
    type SignIn = fn(u16, &str, &str) -> (u16, serde_json::Value);
    let proofs: [(&str, SignIn); 3] = [
        ("code", |port, email, code| {
            magic_code_sign_in(port, email, code, None)
        }),
        ("link", |port, email, _| magic_link_sign_in(port, email)),
        ("mint", |port, email, _| trusted_mint(port, email)),
    ];
    for (name, sign_in) in proofs {
        let email = format!("victim-{name}@corp.test");
        let (attacker, code) = register_with_code(port, &email);
        let user_id = user_of(port, &attacker).expect("registered");
        let key = api_key(port, &attacker);
        let passkey = Passkey::new();
        let (status, reply) = passkey.register(port, &attacker);
        assert_eq!(status, 200, "{name}: {reply}");
        connect(&rt, &user_id);
        rt.update(
            "User",
            &user_id,
            &serde_json::json!({
                "phone": format!("+1555000{}", name.len()),
                "walletAddress": format!("0x{name}"),
            }),
        )
        .unwrap();

        let (status, reply) = sign_in(port, &email, &code);
        assert_eq!(status, 200, "{name}: {reply}");
        let victim = token_of(&reply);
        assert_eq!(user_of(port, &victim).as_deref(), Some(user_id.as_str()));

        assert_eq!(user_of(port, &attacker), None, "{name}: session");
        assert_eq!(user_of(port, &key), None, "{name}: API key");
        assert!(!password_works(port, &email), "{name}: password");
        assert_eq!(passkey.sign_in(port).0, 401, "{name}: passkey");
        assert_eq!(connections(&rt, &user_id), 0, "{name}: connection");
        let row = rt.get_by_id("User", &user_id).unwrap().unwrap();
        for field in ["passwordHash", "phone", "walletAddress"] {
            assert!(
                row.get(field).map_or(true, |v| v.is_null()),
                "{name}: {field}"
            );
        }
        assert!(row["emailVerified"].is_string(), "{name}: {row}");

        // The address is proven now, so later sign-ins remove nothing.
        connect(&rt, &user_id);
        let (status, reply) = trusted_mint(port, &email);
        assert_eq!(status, 200, "{name}: {reply}");
        assert!(user_of(port, &victim).is_some(), "{name}: second sign-in");
        assert_eq!(connections(&rt, &user_id), 1, "{name}: own connection");
    }
}

/// Store a third-party account `user_id` connected.
fn connect(rt: &Runtime, user_id: &str) {
    rt.insert(
        "_Connection",
        &serde_json::json!({
            "userId": user_id, "name": "github", "provider": "github",
            "accessToken": "at", "refreshToken": "rt", "updatedAt": 1,
        }),
    )
    .unwrap();
}

fn connections(rt: &Runtime, user_id: &str) -> usize {
    rt.query_filtered("_Connection", &serde_json::json!({ "userId": user_id }))
        .unwrap()
        .len()
}

/// Whatever route deletes the User row, nothing of the account signs in or
/// stays connected.
#[test]
fn every_delete_of_a_user_removes_their_credentials() {
    let (port, rt) = start();
    let routes: [(&str, fn(&str) -> serde_json::Value); 6] = [
        // What `ctx.db.delete` and a retention sweep write through.
        ("the server", |_| serde_json::Value::Null),
        ("/api/auth/account", |_| serde_json::Value::Null),
        ("/api/entities/User/", |_| serde_json::Value::Null),
        (
            "/api/batch",
            |id| serde_json::json!({ "operations": [{ "op": "delete", "entity": "User", "id": id }] }),
        ),
        (
            "/api/transact",
            |id| serde_json::json!([{ "op": "delete", "entity": "User", "id": id }]),
        ),
        ("/api/sync/push", |id| {
            serde_json::json!({
                "changes": [{ "entity": "User", "row_id": id, "kind": "delete" }],
                "client_id": "c1",
            })
        }),
    ];
    for (n, (path, body)) in routes.into_iter().enumerate() {
        let session = register(port, &format!("gone-{n}@corp.test"));
        let id = user_of(port, &session).unwrap();
        let key = api_key(port, &session);
        connect(&rt, &id);
        let (status, reply) = match path {
            "the server" => {
                pylon_http::DataStore::delete(&*rt, "User", &id).unwrap();
                (200, serde_json::Value::Null)
            }
            "/api/auth/account" => call(port, "DELETE", path, Some(&session), ""),
            "/api/entities/User/" => call(
                port,
                "DELETE",
                &format!("{path}{id}"),
                Some(ADMIN_TOKEN),
                "",
            ),
            _ => post(port, path, Some(ADMIN_TOKEN), body(&id)),
        };
        assert_eq!(status, 200, "{path}: {reply}");
        assert!(
            rt.get_by_id("User", &id).unwrap().is_none(),
            "{path}: {reply}"
        );
        assert_eq!(user_of(port, &session), None, "{path}: session");
        assert_eq!(user_of(port, &key), None, "{path}: API key");
        assert_eq!(connections(&rt, &id), 0, "{path}: connection");
    }
}

/// Another change of the password, a reset for example, that finishes while
/// this one is still hashing wins.
#[test]
fn a_password_change_does_not_undo_a_later_one() {
    let (port, rt) = start();
    let email = "racer@corp.test";
    let session = register(port, email);
    let id = user_of(port, &session).unwrap();
    let start = std::time::Instant::now();
    assert!(password_works(port, email));
    let one_hash = start.elapsed();
    let meanwhile = pylon_auth::password::hash_password("set-by-the-owner-71");
    // The change verifies the old password, then hashes the new one.
    let change = std::thread::spawn({
        let session = session.clone();
        move || {
            post(
                port,
                "/api/auth/password/change",
                Some(&session),
                serde_json::json!({
                    "currentPassword": PASSWORD, "newPassword": "set-by-the-intruder-9",
                }),
            )
        }
    });
    std::thread::sleep(one_hash / 2);
    rt.update(
        "User",
        &id,
        &serde_json::json!({ "passwordHash": meanwhile }),
    )
    .unwrap();
    let (status, reply) = change.join().unwrap();
    assert_eq!(status, 409, "{reply}");
    assert_eq!(reply["error"]["code"], "PASSWORD_CHANGED");
    let row = rt.get_by_id("User", &id).unwrap().unwrap();
    assert_eq!(row["passwordHash"], meanwhile.as_str());

    // Without one, the change works and signs this tab in again.
    let other = register(port, "calm@corp.test");
    let (status, reply) = post(
        port,
        "/api/auth/password/change",
        Some(&other),
        serde_json::json!({
            "currentPassword": PASSWORD, "newPassword": "a-quite-unusual-one-3",
        }),
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(user_of(port, &other), None);
    assert!(user_of(port, &token_of(&reply)).is_some());
    assert!(!password_works(port, "calm@corp.test"));
}

fn phone_sign_in(port: u16, phone: &str, session: Option<&str>) -> String {
    let (status, sent) = post(
        port,
        "/api/auth/phone/send-code",
        None,
        serde_json::json!({ "phone": phone }),
    );
    assert_eq!(status, 200, "{sent}");
    let (status, reply) = post(
        port,
        "/api/auth/phone/verify",
        session,
        serde_json::json!({ "phone": phone, "code": sent["dev_code"] }),
    );
    assert_eq!(status, 200, "{reply}");
    user_of(port, &token_of(&reply)).unwrap()
}

#[test]
fn a_phone_number_nobody_proved_signs_nobody_in() {
    let (port, rt) = start();
    let set = |id: &str, row: serde_json::Value| {
        rt.update("User", id, &row).unwrap();
    };
    let get = |id: &str| rt.get_by_id("User", id).unwrap().unwrap();

    // Somebody else's account has the number: it is taken off, and the
    // holder of the phone gets their own.
    let planter = register(port, "planter@corp.test");
    let planter_id = user_of(port, &planter).unwrap();
    set(&planter_id, serde_json::json!({ "phone": "+15550100001" }));
    let holder = phone_sign_in(port, "+15550100001", None);
    assert_ne!(holder, planter_id);
    assert!(get(&planter_id)["phone"].is_null());
    assert!(user_of(port, &planter).is_some());
    assert!(get(&holder)["phoneVerified"].is_string());
    // The number is proven now.
    assert_eq!(phone_sign_in(port, "+15550100001", None), holder);

    // Their own session proves the number for their account.
    set(&planter_id, serde_json::json!({ "phone": "+15550100002" }));
    assert_eq!(
        phone_sign_in(port, "+15550100002", Some(&planter)),
        planter_id
    );
    assert!(get(&planter_id)["phoneVerified"].is_string());

    // An account made for the number alone goes to whoever proves it, without
    // the credentials it had.
    let blank = register(port, "blank@corp.test");
    let blank_id = user_of(port, &blank).unwrap();
    let key = api_key(port, &blank);
    set(
        &blank_id,
        serde_json::json!({ "phone": "+15550100003", "email": null }),
    );
    assert_eq!(phone_sign_in(port, "+15550100003", None), blank_id);
    assert_eq!(user_of(port, &blank), None);
    assert_eq!(user_of(port, &key), None);
    assert!(get(&blank_id)["passwordHash"].is_null());
}

#[test]
fn a_user_who_verifies_from_their_own_session_keeps_their_password() {
    let (port, _rt) = start();
    let email = "owner@corp.test";
    let (session, code) = register_with_code(port, email);
    let (status, reply) = magic_code_sign_in(port, email, &code, Some(&session));
    assert_eq!(status, 200, "{reply}");
    assert!(user_of(port, &session).is_some());
    assert!(password_works(port, email));
}

#[test]
fn an_api_key_cannot_become_another_credential() {
    let (port, _rt) = start();
    let session = register(port, "keyholder@corp.test");
    let key = api_key(port, &session);
    assert!(user_of(port, &key).is_some());
    for (method, path) in [
        ("POST", "/api/auth/jwt"),
        ("POST", "/api/auth/passkey/register/begin"),
        ("POST", "/api/auth/passkey/register/finish"),
        ("GET", "/api/auth/passkey/keys"),
        ("DELETE", "/api/auth/passkey/keys/some-id"),
    ] {
        let (status, reply) = call(port, method, path, Some(&key), "{}");
        assert_eq!(status, 403, "{method} {path}: {reply}");
        assert_eq!(reply["error"]["code"], "API_KEY_AUTH_FORBIDDEN", "{path}");
    }
    let (status, reply) = Passkey::new().register(port, &session);
    assert_eq!(status, 200, "{reply}");
}

#[test]
fn a_passkey_does_not_outlive_its_account() {
    let (port, rt) = start();
    let deletes: [(&str, fn(u16, &Runtime, &str, &str)); 3] = [
        ("self", |port, _, _, session| {
            let (status, reply) = call(port, "DELETE", "/api/auth/account", Some(session), "");
            assert_eq!(status, 200, "{reply}");
        }),
        ("admin", |port, _, id, _| {
            let path = format!("/api/entities/User/{id}");
            let (status, reply) = call(port, "DELETE", &path, Some(ADMIN_TOKEN), "");
            assert_eq!(status, 200, "{reply}");
        }),
        // No auth cleanup runs for a delete below the HTTP layer.
        ("store", |_, rt, id, _| {
            rt.delete("User", id).unwrap();
        }),
    ];
    for (name, delete) in deletes {
        let session = register(port, &format!("leaver-{name}@corp.test"));
        let id = user_of(port, &session).unwrap();
        let passkey = Passkey::new();
        assert_eq!(passkey.register(port, &session).0, 200);
        let (status, reply) = passkey.sign_in(port);
        assert_eq!(status, 200, "{name}: {reply}");
        delete(port, &rt, &id, &session);
        let (status, reply) = passkey.sign_in(port);
        assert_eq!(status, 401, "{name}: {reply}");
    }
}

/// Signs `message` for the wallet's own address and posts it with `host`.
fn wallet_sign_in(port: u16, domain: &str, host: &str) -> (u16, serde_json::Value) {
    use k256::ecdsa::{signature::hazmat::PrehashSigner, RecoveryId, Signature, SigningKey};
    use sha3::{Digest, Keccak256};
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let key = SigningKey::from_slice(&rand::random::<[u8; 32]>()).unwrap();
    let point = key.verifying_key().to_sec1_point(false);
    let address = format!(
        "0x{}",
        hex(&Keccak256::digest(&point.as_bytes()[1..])[12..])
    );
    let (status, nonce) = call(
        port,
        "GET",
        &format!("/api/auth/siwe/nonce?address={address}"),
        None,
        "",
    );
    assert_eq!(status, 200, "{nonce}");
    let message = pylon_auth::siwe::serialize_for_signing(&pylon_auth::siwe::SiweMessage {
        domain: domain.into(),
        address,
        statement: Some("Sign in".into()),
        uri: format!("https://{domain}"),
        version: "1".into(),
        chain_id: 1,
        nonce: nonce["nonce"].as_str().unwrap().into(),
        issued_at: "2026-01-01T00:00:00Z".into(),
        expiration_time: None,
        not_before: None,
        request_id: None,
        resources: vec![],
    });
    let digest = Keccak256::digest(format!(
        "\x19Ethereum Signed Message:\n{}{message}",
        message.len()
    ));
    let (signature, recovery): (Signature, RecoveryId) = key.sign_prehash(&digest).unwrap();
    let signature = format!("0x{}{:02x}", hex(&signature.to_bytes()), recovery.to_byte());
    call_with(
        port,
        host,
        "POST",
        "/api/auth/siwe/verify",
        None,
        "",
        &serde_json::json!({ "message": message, "signature": signature }).to_string(),
    )
}

#[test]
fn a_wallet_signature_for_another_site_is_refused() {
    let (port, _rt) = start();
    let (status, reply) = wallet_sign_in(port, "evil.example", "evil.example");
    assert_eq!(status, 401, "{reply}");
    assert_eq!(reply["error"]["code"], "SIWE_VERIFY_FAILED");
    let own = format!("localhost:{port}");
    let (status, reply) = wallet_sign_in(port, &own, &own);
    assert_eq!(status, 200, "{reply}");
}

#[test]
fn an_org_admin_cannot_invite_an_owner() {
    let (port, rt) = start();
    let owner = register(port, "owner@dealer.test");
    let admin = register(port, "admin@dealer.test");
    let admin_id = user_of(port, &admin).unwrap();
    let (status, org) = post(
        port,
        "/api/auth/orgs",
        Some(&owner),
        serde_json::json!({ "name": "Plaza Motors" }),
    );
    assert!(status == 200 || status == 201, "{org}");
    let org_id = org["id"].as_str().unwrap();
    rt.insert(
        "OrgMember",
        &serde_json::json!({
            "orgId": org_id, "userId": admin_id, "role": "admin",
            "joinedAt": "2026-09-28T00:00:00Z",
        }),
    )
    .unwrap();
    let invite = |token: &str, role: &str| {
        post(
            port,
            &format!("/api/auth/orgs/{org_id}/invites"),
            Some(token),
            serde_json::json!({ "email": format!("{role}@else.test"), "role": role }),
        )
    };
    let (status, reply) = invite(&admin, "owner");
    assert_eq!(status, 403, "{reply}");
    assert!(rt
        .query_filtered("OrgInvite", &serde_json::json!({ "orgId": org_id }))
        .unwrap()
        .is_empty());
    let (status, reply) = invite(&admin, "admin");
    assert!(status == 200 || status == 201, "{reply}");
    let (status, reply) = invite(&owner, "owner");
    assert!(status == 200 || status == 201, "{reply}");
}

/// An invite mails an address the sender chose.
#[test]
fn one_user_cannot_send_invites_without_end() {
    let (port, _rt) = start();
    let owner = register(port, "host@party.test");
    let (_, org) = post(
        port,
        "/api/auth/orgs",
        Some(&owner),
        serde_json::json!({ "name": "Party" }),
    );
    let path = format!("/api/auth/orgs/{}/invites", org["id"].as_str().unwrap());
    let invite = |n: u32| {
        let body = serde_json::json!({ "email": format!("g{n}@else.test"), "role": "member" });
        post(port, &path, Some(&owner), body)
    };
    for n in 0..5 {
        let (status, reply) = invite(n);
        assert_eq!(status, 200, "{reply}");
    }
    let (status, reply) = invite(5);
    assert_eq!(status, 429, "{reply}");
    assert_eq!(reply["error"]["code"], "RATE_LIMITED");
}

/// An admin takes no owner's role away, and an invite sent before a
/// demotion or a removal gives nothing back.
#[test]
fn an_org_admin_cannot_take_over_from_an_owner() {
    let (port, rt) = start();
    let owner = register(port, "founder@dealer.test");
    let owner_id = user_of(port, &owner).unwrap();
    let admin = register(port, "manager@dealer.test");
    let admin_id = user_of(port, &admin).unwrap();
    let (_, org) = post(
        port,
        "/api/auth/orgs",
        Some(&owner),
        serde_json::json!({ "name": "Plaza Motors" }),
    );
    let org_id = org["id"].as_str().unwrap();
    let add = |user_id: &str, role: &str| {
        rt.insert(
            "OrgMember",
            &serde_json::json!({
                "orgId": org_id, "userId": user_id, "role": role,
                "joinedAt": "2026-09-28T00:00:00Z",
            }),
        )
        .unwrap()
    };
    add(&admin_id, "admin");
    let second = register(port, "partner@dealer.test");
    let second_id = user_of(port, &second).unwrap();
    add(&second_id, "owner");
    let role_of = |user_id: &str| {
        rt.query_filtered(
            "OrgMember",
            &serde_json::json!({ "orgId": org_id, "userId": user_id }),
        )
        .unwrap()
        .first()
        .map(|row| row["role"].as_str().unwrap().to_string())
    };
    let member = |method: &str, token: &str, user_id: &str, role: &str| {
        call(
            port,
            method,
            &format!("/api/auth/orgs/{org_id}/members/{user_id}"),
            Some(token),
            &serde_json::json!({ "role": role }).to_string(),
        )
    };

    for role in ["member", "admin"] {
        let (status, reply) = member("PUT", &admin, &owner_id, role);
        assert_eq!(status, 403, "{reply}");
    }
    let (status, reply) = member("DELETE", &admin, &owner_id, "");
    assert_eq!(status, 403, "{reply}");
    let (status, reply) = member("PUT", &admin, &admin_id, "owner");
    assert_eq!(status, 403, "{reply}");
    assert_eq!(role_of(&owner_id).as_deref(), Some("owner"));
    assert_eq!(role_of(&admin_id).as_deref(), Some("admin"));

    // The admin invites a second account of theirs, then is removed.
    let spare = register(port, "spare@dealer.test");
    let (status, invite) = post(
        port,
        &format!("/api/auth/orgs/{org_id}/invites"),
        Some(&admin),
        serde_json::json!({ "email": "spare@dealer.test", "role": "admin" }),
    );
    assert_eq!(status, 200, "{invite}");
    let accept_path = |invite: &serde_json::Value| {
        let url = invite["accept_url"].as_str().unwrap();
        url[url.find("/api/auth/").unwrap()..].to_string()
    };
    let (status, reply) = member("DELETE", &owner, &admin_id, "");
    assert_eq!(status, 200, "{reply}");
    let (status, reply) = post(
        port,
        &accept_path(&invite),
        Some(&spare),
        serde_json::json!({}),
    );
    assert_eq!(status, 400, "{reply}");
    assert_eq!(reply["error"]["code"], "INVITE_NOT_FOUND", "{reply}");

    // An invite whose sender lost the role outside these routes.
    let (status, invite) = post(
        port,
        &format!("/api/auth/orgs/{org_id}/invites"),
        Some(&second),
        serde_json::json!({ "email": "spare@dealer.test", "role": "owner" }),
    );
    assert_eq!(status, 200, "{invite}");
    let row = rt
        .query_filtered("OrgMember", &serde_json::json!({ "userId": second_id }))
        .unwrap();
    rt.update(
        "OrgMember",
        row[0]["id"].as_str().unwrap(),
        &serde_json::json!({ "role": "admin" }),
    )
    .unwrap();
    let (status, reply) = post(
        port,
        &accept_path(&invite),
        Some(&spare),
        serde_json::json!({}),
    );
    assert_eq!(status, 400, "{reply}");
    assert_eq!(reply["error"]["code"], "INVITE_WITHDRAWN", "{reply}");

    // The one owner left can neither leave nor step down.
    let (status, reply) = member("DELETE", &owner, &owner_id, "");
    assert_eq!(
        (status, &reply["error"]["code"]),
        (400, &"LAST_OWNER".into())
    );
    let (status, reply) = member("PUT", &owner, &owner_id, "admin");
    assert_eq!(
        (status, &reply["error"]["code"]),
        (400, &"LAST_OWNER".into())
    );
}

/// Sign in with an Apple id_token for a verified `email`.
fn apple_sign_in(port: u16, sub: &str, email: &str) -> (u16, serde_json::Value) {
    use pylon_auth::native_id_token::{seed_jwks_cache, NativeProvider};
    use rsa::traits::PublicKeyParts;
    use sha2::{Digest, Sha256};
    static KEY: std::sync::OnceLock<rsa::RsaPrivateKey> = std::sync::OnceLock::new();
    let key = KEY.get_or_init(|| {
        let key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
        let public = key.to_public_key();
        let jwks = serde_json::json!({ "keys": [{
            "kty": "RSA", "kid": "test-key", "alg": "RS256", "use": "sig",
            "n": b64(&public.n().to_bytes_be()), "e": b64(&public.e().to_bytes_be()),
        }] });
        seed_jwks_cache(NativeProvider::Apple.jwks_url(), &jwks.to_string());
        key
    });
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = serde_json::json!({
        "iss": "https://appleid.apple.com", "aud": BUNDLE_ID, "exp": now + 600, "iat": now,
        "sub": sub, "email": email, "email_verified": "true",
    });
    let input = format!(
        "{}.{}",
        b64(br#"{"alg":"RS256","kid":"test-key"}"#),
        b64(claims.to_string().as_bytes())
    );
    let signature = key
        .sign(
            rsa::Pkcs1v15Sign::new::<Sha256>(),
            &Sha256::digest(input.as_bytes()),
        )
        .unwrap();
    post(
        port,
        "/api/auth/native/apple",
        None,
        serde_json::json!({ "id_token": format!("{input}.{}", b64(&signature)) }),
    )
}

/// A session of a new account with a proven address and [`PASSWORD`].
fn verified_account(port: u16, email: &str) -> (String, String) {
    let (session, code) = register_with_code(port, email);
    let (status, reply) = post(
        port,
        "/api/auth/email/verify",
        Some(&session),
        serde_json::json!({ "code": code }),
    );
    assert_eq!(status, 200, "{reply}");
    let id = user_of(port, &session).unwrap();
    (session, id)
}

fn password_sign_in(port: u16, email: &str, password: &str) -> (u16, serde_json::Value) {
    post(
        port,
        "/api/auth/password/login",
        None,
        serde_json::json!({ "email": email, "password": password }),
    )
}

fn linked_accounts(port: u16, session: &str) -> Vec<serde_json::Value> {
    let (status, reply) = call(port, "GET", "/api/auth/accounts", Some(session), "");
    assert_eq!(status, 200, "{reply}");
    reply["accounts"].as_array().unwrap().clone()
}

/// Turn TOTP on. Returns its secret.
fn enroll_totp(port: u16, session: &str, code: Option<&str>) -> Vec<u8> {
    let (status, reply) = post(
        port,
        "/api/auth/totp/enroll",
        Some(session),
        serde_json::json!({ "code": code, "currentPassword": PASSWORD }),
    );
    assert_eq!(status, 200, "{reply}");
    pylon_auth::totp::base32_decode(reply["secret"].as_str().unwrap()).unwrap()
}

fn verify_totp(port: u16, session: &str, code: &str, trust: bool) -> (u16, serde_json::Value) {
    post(
        port,
        "/api/auth/totp/verify",
        Some(session),
        serde_json::json!({ "code": code, "trust_device": trust }),
    )
}

fn trusted_devices(port: u16, session: &str) -> usize {
    let (status, reply) = call(port, "GET", "/api/auth/trusted-devices", Some(session), "");
    assert_eq!(status, 200, "{reply}");
    reply["devices"].as_array().unwrap().len()
}

fn ask_for_email_change(
    port: u16,
    session: &str,
    new_email: &str,
    proof: serde_json::Value,
) -> (u16, serde_json::Value) {
    let mut body = proof;
    body["newEmail"] = new_email.into();
    post(port, "/api/auth/email/change/request", Some(session), body)
}

fn confirm_email_change(port: u16, session: &str, token: &str) -> (u16, serde_json::Value) {
    post(
        port,
        "/api/auth/email/change/confirm",
        Some(session),
        serde_json::json!({ "token": token }),
    )
}

fn with_password() -> serde_json::Value {
    serde_json::json!({ "currentPassword": PASSWORD })
}

/// A session with an API key, a passkey, an Apple link, a connection and a
/// trusted device next to it.
struct Intruder {
    session: String,
    key: String,
    passkey: Passkey,
}

impl Intruder {
    fn settle_in(port: u16, rt: &Runtime, email: &str, user_id: &str) -> Self {
        let (status, reply) = password_sign_in(port, email, PASSWORD);
        assert_eq!(status, 200, "{reply}");
        let session = token_of(&reply);
        let key = api_key(port, &session);
        let passkey = Passkey::new();
        let (status, reply) = passkey.register(port, &session);
        assert_eq!(status, 200, "{reply}");
        let (status, reply) = apple_sign_in(port, &format!("sub-{email}"), email);
        assert_eq!(status, 200, "{reply}");
        assert_eq!(reply["user_id"], user_id);
        connect(rt, user_id);
        let secret = enroll_totp(port, &session, None);
        let code = next_code(&secret);
        let (status, reply) = verify_totp(port, &session, &code, true);
        assert_eq!(status, 200, "{reply}");
        assert_eq!(trusted_devices(port, &session), 1);
        assert_eq!(linked_accounts(port, &session).len(), 1);
        Self {
            session,
            key,
            passkey,
        }
    }
}

const NEW_PASSWORD: &str = "a-quite-unusual-one-3";

#[test]
fn a_password_reset_removes_every_other_way_in() {
    let (port, rt) = start();
    let email = "recovers@corp.test";
    let (session, id) = verified_account(port, email);
    let request_reset = || {
        let (status, reply) = post(
            port,
            "/api/auth/password/reset/request",
            None,
            serde_json::json!({ "email": email }),
        );
        assert_eq!(status, 200, "{reply}");
        mailed_token(email, "Reset your password")
    };
    let complete = |token: &str| {
        post(
            port,
            "/api/auth/password/reset/complete",
            None,
            serde_json::json!({ "token": token, "newPassword": NEW_PASSWORD }),
        )
    };
    let (status, reply) =
        ask_for_email_change(port, &session, "intruder@evil.test", with_password());
    assert_eq!(status, 200, "{reply}");
    let change = mailed_token("intruder@evil.test", "Confirm your email change");
    let intruder = Intruder::settle_in(port, &rt, email, &id);
    let (_, link) = post(
        port,
        "/api/auth/magic-link/send",
        None,
        serde_json::json!({ "email": email }),
    );
    let other_reset = request_reset();
    // A second mail goes out a minute after the first.
    change_auth_store("DELETE FROM _pylon_code_failures");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut reset = request_reset();
    while reset == other_reset {
        assert!(std::time::Instant::now() < deadline, "no second reset mail");
        std::thread::sleep(Duration::from_millis(20));
        reset = mailed_token(email, "Reset your password");
    }

    let (status, reply) = complete(&reset);
    assert_eq!(status, 200, "{reply}");
    let owner = token_of(&reply);
    assert_eq!(reply["reset"], true);
    for (name, count) in [
        ("revoked_sessions", 3),
        ("revoked_trusted_devices", 1),
        ("revoked_api_keys", 1),
        ("revoked_passkeys", 1),
        ("unlinked_accounts", 1),
        ("removed_connections", 1),
        // The email change, the other reset and the magic link.
        ("revoked_pending_tokens", 3),
        ("revoked_oidc_grants", 0),
    ] {
        assert_eq!(reply[name], count, "{name}: {reply}");
    }
    assert_eq!(user_of(port, &owner).as_deref(), Some(id.as_str()));
    assert_eq!(user_of(port, &session), None);
    assert_eq!(user_of(port, &intruder.session), None);
    assert_eq!(user_of(port, &intruder.key), None);
    assert_eq!(intruder.passkey.sign_in(port).0, 401);
    assert_eq!(connections(&rt, &id), 0);
    assert_eq!(trusted_devices(port, &owner), 0);
    assert!(linked_accounts(port, &owner).is_empty());
    assert!(!password_works(port, email));
    assert_eq!(complete(&other_reset).0, 401);
    assert_eq!(confirm_email_change(port, &owner, &change).0, 401);
    let (status, _) = post(
        port,
        "/api/auth/magic-link/verify",
        None,
        serde_json::json!({ "token": link["dev_token"] }),
    );
    assert_eq!(status, 401);

    // Signing in with the provider again links it again: it verified the
    // address of the account.
    let (status, reply) = apple_sign_in(port, &format!("sub-{email}"), email);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["user_id"], id);
    assert_eq!(linked_accounts(port, &owner).len(), 1);
    assert_eq!(password_sign_in(port, email, NEW_PASSWORD).0, 200);
}

/// A proof of the address of a deactivated account is refused before it
/// changes anything. Its address is unproven, so the same proof removes the
/// credentials once the account is active again.
#[test]
fn a_deactivated_account_keeps_its_credentials() {
    let (port, rt) = start();
    let email = "deactivated@corp.test";
    let (session, code) = register_with_code(port, email);
    let id = user_of(port, &session).unwrap();
    let key = api_key(port, &session);
    connect(&rt, &id);
    post(
        port,
        "/api/auth/password/reset/request",
        None,
        serde_json::json!({ "email": email }),
    );
    let reset = mailed_token(email, "Reset your password");
    let complete = || {
        post(
            port,
            "/api/auth/password/reset/complete",
            None,
            serde_json::json!({ "token": reset, "newPassword": NEW_PASSWORD }),
        )
    };
    let set_active = |active: bool| {
        let active = serde_json::json!({ "scimActive": active });
        assert!(rt.update("User", &id, &active).unwrap());
    };

    set_active(false);
    for (status, reply) in [
        complete(),
        magic_code_sign_in(port, email, &code, None),
        magic_link_sign_in(port, email),
        apple_sign_in(port, "sub-deactivated", email),
    ] {
        assert_eq!(status, 403, "{reply}");
        assert_eq!(reply["error"]["code"], "ACCOUNT_DEACTIVATED", "{reply}");
    }
    set_active(true);
    assert!(password_works(port, email));
    assert_eq!(user_of(port, &key).as_deref(), Some(id.as_str()));
    assert_eq!(connections(&rt, &id), 1);

    // The link from before the deactivation was not used up.
    let (status, reply) = complete();
    assert_eq!(status, 200, "{reply}");
    assert_eq!(user_of(port, &key), None);
}

/// The account of a reset that was never verified: the counts include what
/// the first proof of the address removed.
#[test]
fn a_reset_of_an_unproven_account_counts_what_it_removed() {
    let (port, _rt) = start();
    let email = "unproven@corp.test";
    let session = register(port, email);
    api_key(port, &session);
    post(
        port,
        "/api/auth/password/reset/request",
        None,
        serde_json::json!({ "email": email }),
    );
    let (status, reply) = post(
        port,
        "/api/auth/password/reset/complete",
        None,
        serde_json::json!({
            "token": mailed_token(email, "Reset your password"), "newPassword": NEW_PASSWORD,
        }),
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["revoked_sessions"], 1, "{reply}");
    assert_eq!(reply["revoked_api_keys"], 1, "{reply}");
}

/// An intruder who keeps making credentials while the owner resets the
/// password ends up with none.
#[test]
fn nothing_an_intruder_makes_during_a_reset_survives() {
    let (port, _rt) = start();
    let email = "contested@corp.test";
    let (session, _) = verified_account(port, email);
    post(
        port,
        "/api/auth/password/reset/request",
        None,
        serde_json::json!({ "email": email }),
    );
    let reset = mailed_token(email, "Reset your password");
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let makers: Vec<_> = (0..4)
        .map(|n| {
            let (done, session) = (done.clone(), session.clone());
            std::thread::spawn(move || {
                let mut made = Vec::new();
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    let (status, reply) = if n % 2 == 0 {
                        post(
                            port,
                            "/api/auth/api-keys",
                            Some(&session),
                            serde_json::json!({ "name": "k" }),
                        )
                    } else {
                        password_sign_in(port, email, PASSWORD)
                    };
                    if status == 200 {
                        let mut values = reply.as_object().unwrap().values();
                        let token = reply["token"].as_str().or_else(|| {
                            values.find_map(|v| v.as_str().filter(|v| v.starts_with("pk.")))
                        });
                        made.push(token.expect("a credential").to_string());
                    }
                }
                made
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(300));
    let (status, reply) = post(
        port,
        "/api/auth/password/reset/complete",
        None,
        serde_json::json!({ "token": reset, "newPassword": NEW_PASSWORD }),
    );
    assert_eq!(status, 200, "{reply}");
    std::thread::sleep(Duration::from_millis(300));
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    let made: Vec<String> = makers.into_iter().flat_map(|t| t.join().unwrap()).collect();
    assert!(!made.is_empty());
    let alive = made.iter().filter(|t| user_of(port, t).is_some()).count();
    assert_eq!(alive, 0, "of {}", made.len());
}

#[test]
fn a_password_change_ends_sign_ins_and_removes_credentials_on_request() {
    let (port, rt) = start();
    let email = "changes@corp.test";
    let (session, id) = verified_account(port, email);
    let (status, reply) = ask_for_email_change(port, &session, "later@evil.test", with_password());
    assert_eq!(status, 200, "{reply}");
    let change = mailed_token("later@evil.test", "Confirm your email change");
    let intruder = Intruder::settle_in(port, &rt, email, &id);
    let (status, reply) = post(
        port,
        "/api/auth/password/change",
        Some(&session),
        serde_json::json!({ "currentPassword": PASSWORD, "newPassword": NEW_PASSWORD }),
    );
    assert_eq!(status, 200, "{reply}");
    let owner = token_of(&reply);
    for (name, count) in [
        ("revoked_sessions", 3),
        ("revoked_trusted_devices", 1),
        ("revoked_pending_tokens", 1),
        ("revoked_api_keys", 0),
        ("remaining_api_keys", 1),
        ("remaining_passkeys", 1),
        ("remaining_accounts", 1),
    ] {
        assert_eq!(reply[name], count, "{name}: {reply}");
    }
    assert_eq!(user_of(port, &intruder.session), None);
    assert_eq!(trusted_devices(port, &owner), 0);
    assert_eq!(confirm_email_change(port, &owner, &change).0, 401);
    assert_eq!(user_of(port, &intruder.key).as_deref(), Some(id.as_str()));

    let (status, reply) = post(
        port,
        "/api/auth/password/change",
        Some(&owner),
        serde_json::json!({
            "currentPassword": NEW_PASSWORD, "newPassword": PASSWORD, "revokeCredentials": true,
        }),
    );
    assert_eq!(status, 200, "{reply}");
    for (name, count) in [
        ("revoked_api_keys", 1),
        ("revoked_passkeys", 1),
        ("unlinked_accounts", 1),
        ("remaining_api_keys", 0),
        ("remaining_passkeys", 0),
        ("remaining_accounts", 0),
    ] {
        assert_eq!(reply[name], count, "{name}: {reply}");
    }
    assert_eq!(user_of(port, &intruder.key), None);
    assert_eq!(intruder.passkey.sign_in(port).0, 401);
}

#[test]
fn signing_out_everywhere_voids_pending_email_changes() {
    let (port, _rt) = start();
    let (session, _) = verified_account(port, "leaves@corp.test");
    let (status, reply) = ask_for_email_change(port, &session, "gone@evil.test", with_password());
    assert_eq!(status, 200, "{reply}");
    let change = mailed_token("gone@evil.test", "Confirm your email change");
    let (status, reply) = call(port, "DELETE", "/api/auth/sessions", Some(&session), "");
    assert_eq!(status, 200, "{reply}");
    let (_, reply) = password_sign_in(port, "leaves@corp.test", PASSWORD);
    let (status, reply) = confirm_email_change(port, &token_of(&reply), &change);
    assert_eq!(status, 401, "{reply}");
}

/// The code and `method` of a refused request.
fn refusal(reply: &serde_json::Value) -> (&str, &str) {
    (
        reply["error"]["code"].as_str().unwrap_or(""),
        reply["error"]["method"].as_str().unwrap_or(""),
    )
}

#[test]
fn a_session_alone_cannot_change_the_email_address() {
    let (port, rt) = start();
    let nothing = || serde_json::json!({});

    // Password.
    let (session, id) = verified_account(port, "with-password@corp.test");
    let ask = |proof| ask_for_email_change(port, &session, "new-1@corp.test", proof);
    let (status, reply) = ask(nothing());
    assert_eq!(
        (status, refusal(&reply)),
        (401, ("PROOF_REQUIRED", "password"))
    );
    let (status, reply) = ask(serde_json::json!({ "currentPassword": "wrong" }));
    assert_eq!(
        (status, refusal(&reply)),
        (401, ("WRONG_PASSWORD", "password"))
    );
    let (status, reply) = post(
        port,
        "/api/auth/email/change/send-code",
        Some(&session),
        nothing(),
    );
    assert_eq!(
        (status, refusal(&reply)),
        (400, ("EMAIL_CODE_NOT_ACCEPTED", "password"))
    );
    assert!(mail("new-1@corp.test", "").is_none());
    assert_eq!(ask(with_password()).0, 200);
    assert!(mail("new-1@corp.test", "Confirm your email change").is_some());

    // TOTP, or a backup code. The password is then not enough.
    let secret = enroll_totp(port, &session, None);
    let code = next_code(&secret);
    assert_eq!(verify_totp(port, &session, &code, false).0, 200);
    use sha2::{Digest, Sha256};
    let backup = format!("{:x}", Sha256::digest(b"ABCD-1234"));
    rt.update(
        "User",
        &id,
        &serde_json::json!({ "totpBackupCodes": [backup] }),
    )
    .unwrap();
    let (status, reply) = ask(with_password());
    assert_eq!((status, refusal(&reply)), (401, ("PROOF_REQUIRED", "totp")));
    let (status, reply) = ask(serde_json::json!({ "code": "not-it" }));
    assert_eq!(
        (status, refusal(&reply)),
        (401, ("INVALID_TOTP_CODE", "totp"))
    );
    let code = next_code(&secret);
    assert_eq!(ask(serde_json::json!({ "code": code })).0, 200);
    assert_eq!(ask(serde_json::json!({ "code": "ABCD-1234" })).0, 200);
    assert_eq!(ask(serde_json::json!({ "code": "ABCD-1234" })).0, 401);

    // A code sent to the current address.
    let email = "no-password@corp.test";
    let (status, reply) = apple_sign_in(port, "sub-no-password", email);
    assert_eq!(status, 200, "{reply}");
    let session = token_of(&reply);
    let ask = |proof| ask_for_email_change(port, &session, "new-2@corp.test", proof);
    let (status, reply) = ask(nothing());
    assert_eq!(
        (status, refusal(&reply)),
        (401, ("PROOF_REQUIRED", "email_code"))
    );
    let (status, sent) = post(
        port,
        "/api/auth/email/change/send-code",
        Some(&session),
        nothing(),
    );
    assert_eq!(status, 200, "{sent}");
    assert_eq!(sent["email"], email);
    assert_eq!(sent["codeLength"], 6);
    let code = sent["dev_code"].as_str().unwrap();
    assert!(mail(email, "change your email address")
        .expect("a mail to the current address")
        .contains(code));
    // It is not a sign-in code.
    assert_eq!(magic_code_sign_in(port, email, code, None).0, 401);
    let (status, reply) = ask(serde_json::json!({ "emailCode": "000" }));
    assert_eq!(
        (status, refusal(&reply)),
        (401, ("INVALID_CODE", "email_code"))
    );
    assert_eq!(ask(serde_json::json!({ "emailCode": code })).0, 200);
    assert_eq!(ask(serde_json::json!({ "emailCode": code })).0, 401);

    // Nothing to ask for: the sign-in must be recent, and a refreshed session
    // is as old as the sign-in it came from.
    let phone = "+15550107788";
    let (_, sent) = post(
        port,
        "/api/auth/phone/send-code",
        None,
        serde_json::json!({ "phone": phone }),
    );
    let (status, reply) = post(
        port,
        "/api/auth/phone/verify",
        None,
        serde_json::json!({ "phone": phone, "code": sent["dev_code"] }),
    );
    assert_eq!(status, 200, "{reply}");
    let session = token_of(&reply);
    let ask = |session: &str| ask_for_email_change(port, session, "new-3@corp.test", nothing());
    let (status, reply) = ask(&session);
    assert_eq!(status, 200, "{reply}");
    let user = user_of(port, &session).unwrap();
    change_auth_store(&format!(
        "UPDATE _pylon_sessions SET created_at = created_at - 660 WHERE user_id = '{user}'"
    ));
    let (status, reply) = ask(&session);
    assert_eq!(
        (status, refusal(&reply)),
        (401, ("PROOF_REQUIRED", "recent_sign_in"))
    );
    let (status, reply) = post(port, "/api/auth/refresh", Some(&session), nothing());
    assert_eq!(status, 200, "{reply}");
    assert_eq!(ask(&token_of(&reply)).0, 401);
}

#[test]
fn a_session_alone_cannot_add_an_authenticator_app() {
    let (port, rt) = start();
    let ask = |session: &str, path: &str, body: serde_json::Value| {
        post(
            port,
            &format!("/api/auth/totp/enroll{path}"),
            Some(session),
            body,
        )
    };
    let nothing = || serde_json::json!({});
    let no_secret = |id: &str| rt.get_by_id("User", id).unwrap().unwrap()["totpSecret"].is_null();

    let (session, id) = verified_account(port, "enrolls@corp.test");
    let (status, reply) = ask(&session, "", nothing());
    assert_eq!(
        (status, refusal(&reply)),
        (401, ("PROOF_REQUIRED", "password"))
    );
    let wrong = serde_json::json!({ "currentPassword": "wrong" });
    let (status, reply) = ask(&session, "", wrong);
    assert_eq!(
        (status, refusal(&reply)),
        (401, ("WRONG_PASSWORD", "password"))
    );
    let (status, reply) = ask(&session, "/send-code", nothing());
    assert_eq!(
        (status, refusal(&reply)),
        (400, ("EMAIL_CODE_NOT_ACCEPTED", "password"))
    );
    assert!(no_secret(&id));
    let secret = enroll_totp(port, &session, None);
    // A secret that is not confirmed is replaced only with the proof.
    assert_eq!(ask(&session, "", nothing()).0, 401);
    let code = next_code(&secret);
    assert_eq!(verify_totp(port, &session, &code, false).0, 200);

    // A code works for the action it was sent for.
    let email = "enrolls-by-mail@corp.test";
    let (_, reply) = apple_sign_in(port, "sub-enrolls", email);
    let session = token_of(&reply);
    let id = user_of(port, &session).unwrap();
    let (status, reply) = ask(&session, "", nothing());
    assert_eq!(
        (status, refusal(&reply)),
        (401, ("PROOF_REQUIRED", "email_code"))
    );
    let (status, sent) = post(
        port,
        "/api/auth/email/change/send-code",
        Some(&session),
        nothing(),
    );
    assert_eq!(status, 200, "{sent}");
    let change_code = sent["dev_code"].clone();
    let (status, sent) = ask(&session, "/send-code", nothing());
    assert_eq!(status, 200, "{sent}");
    let enroll_code = sent["dev_code"].clone();
    assert!(mail(email, "add an authenticator app")
        .expect("a mail to the current address")
        .contains(enroll_code.as_str().unwrap()));
    if change_code != enroll_code {
        let (status, reply) = ask(
            &session,
            "",
            serde_json::json!({ "emailCode": change_code }),
        );
        assert_eq!(
            (status, refusal(&reply)),
            (401, ("INVALID_CODE", "email_code"))
        );
        let (status, reply) = ask_for_email_change(
            port,
            &session,
            "elsewhere@corp.test",
            serde_json::json!({ "emailCode": enroll_code }),
        );
        assert_eq!(status, 401, "{reply}");
    }
    assert!(no_secret(&id));
    let proof = serde_json::json!({ "emailCode": enroll_code });
    let (status, reply) = ask(&session, "", proof);
    assert_eq!(status, 200, "{reply}");
    assert!(!no_secret(&id));
}

/// A session that did not enter the code cannot make a passkey, which would
/// sign in without it.
#[test]
fn a_passkey_needs_the_second_factor_of_the_account() {
    let (port, _rt) = start();
    let email = "two-factors@corp.test";
    let (session, _) = verified_account(port, email);
    let secret = enroll_totp(port, &session, None);
    let code = || next_code(&secret);
    assert_eq!(verify_totp(port, &session, &code(), false).0, 200);
    let (status, reply) = Passkey::new().register(port, &session);
    assert_eq!(status, 200, "{reply}");

    let (_, reply) = password_sign_in(port, email, PASSWORD);
    let one_factor = token_of(&reply);
    for step in ["begin", "finish"] {
        let (status, reply) = post(
            port,
            &format!("/api/auth/passkey/register/{step}"),
            Some(&one_factor),
            serde_json::json!({}),
        );
        assert_eq!(
            (status, refusal(&reply).0),
            (401, "SECOND_FACTOR_REQUIRED"),
            "{step}"
        );
    }
    assert_eq!(verify_totp(port, &one_factor, &code(), false).0, 200);
    let (status, reply) = Passkey::new().register(port, &one_factor);
    assert_eq!(status, 200, "{reply}");
}

/// A made-up reset token costs less than a password hash.
#[test]
fn a_bad_reset_token_is_refused_before_the_password_is_hashed() {
    let (port, _rt) = start();
    let fastest = |run: &dyn Fn()| {
        (0..5)
            .map(|_| {
                let start = std::time::Instant::now();
                run();
                start.elapsed()
            })
            .min()
            .unwrap()
    };
    let hash = fastest(&|| {
        pylon_auth::password::hash_password(NEW_PASSWORD);
    });
    let refused = fastest(&|| {
        let (status, reply) = post(
            port,
            "/api/auth/password/reset/complete",
            None,
            serde_json::json!({ "token": "made-up-token", "newPassword": NEW_PASSWORD }),
        );
        assert_eq!((status, refusal(&reply).0), (401, "INVALID_TOKEN"));
    });
    assert!(refused < hash / 2, "refused {refused:?}, hash {hash:?}");
}

#[test]
fn a_finished_email_change_tells_the_old_address_and_voids_earlier_ones() {
    let (port, _rt) = start();
    let old = "before@corp.test";
    let (session, id) = verified_account(port, old);
    let secret = enroll_totp(port, &session, None);
    let code = next_code(&secret);
    assert_eq!(verify_totp(port, &session, &code, true).0, 200);
    let ask = |session: &str, address: &str| {
        let code = next_code(&secret);
        let (status, reply) =
            ask_for_email_change(port, session, address, serde_json::json!({ "code": code }));
        assert_eq!(status, 200, "{reply}");
        mailed_token(address, "Confirm your email change")
    };
    let first = ask(&session, "first@corp.test");
    let second = ask(&session, "after@corp.test");
    assert_eq!(confirm_email_change(port, &session, &first).0, 401);

    let (status, reply) = confirm_email_change(port, &session, &second);
    assert_eq!(status, 200, "{reply}");
    let current = token_of(&reply);
    assert_eq!(user_of(port, &session), None);
    assert_eq!(user_of(port, &current).as_deref(), Some(id.as_str()));
    assert_eq!(trusted_devices(port, &current), 0);
    let notice = mail(old, "Your email address changed").expect("a notice");
    assert!(notice.contains("af***@corp.test"), "{notice}");
    assert!(!notice.contains("after@corp.test"), "{notice}");
    assert_eq!(confirm_email_change(port, &current, &second).0, 401);
}

#[test]
fn totp_stays_on_while_its_secret_is_replaced() {
    let (port, rt) = start();
    let (session, id) = verified_account(port, "rotates@corp.test");
    let first = enroll_totp(port, &session, None);
    let now = next_code;
    let (status, reply) = verify_totp(port, &session, &now(&first), false);
    assert_eq!((status, &reply["enrolled"]), (200, &true.into()));
    let row = || rt.get_by_id("User", &id).unwrap().unwrap();
    let stored = row()["totpSecret"].clone();

    let (status, _) = post(
        port,
        "/api/auth/totp/enroll",
        Some(&session),
        serde_json::json!({}),
    );
    assert_eq!(status, 401);
    let second = enroll_totp(port, &session, Some(&now(&first)));
    assert_eq!(row()["totpSecret"], stored);
    assert_eq!(row()["totpVerified"], true);
    let (status, reply) = verify_totp(port, &session, &now(&first), true);
    assert_eq!((status, &reply["enrolled"]), (200, &false.into()));
    assert_eq!(trusted_devices(port, &session), 1);

    let (status, reply) = verify_totp(port, &session, &now(&second), false);
    assert_eq!((status, &reply["enrolled"]), (200, &true.into()));
    assert_eq!(row()["totpVerified"], true);
    assert_eq!(trusted_devices(port, &session), 0, "trust of the old app");
    assert_eq!(verify_totp(port, &session, "000000", false).0, 401);
    let (status, reply) = verify_totp(port, &session, &now(&second), true);
    assert_eq!((status, &reply["enrolled"]), (200, &false.into()));

    // A rotation that nobody finished ends with TOTP.
    let third = enroll_totp(port, &session, Some(&now(&second)));
    assert_eq!(trusted_devices(port, &session), 1);
    let (status, reply) = post(
        port,
        "/api/auth/totp/disable",
        Some(&session),
        serde_json::json!({ "code": now(&second) }),
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(trusted_devices(port, &session), 0);
    assert_eq!(verify_totp(port, &session, &now(&third), false).0, 400);
}

/// Somebody who saw a code cannot send it again, for the same thing or for
/// another one.
#[test]
fn a_totp_code_works_once() {
    let (port, _rt) = start();
    let email = "seen-code@corp.test";
    let (session, _) = verified_account(port, email);
    let secret = enroll_totp(port, &session, None);
    let code = next_code(&secret);
    let used = |session: &str| {
        let routes = [
            ("/api/auth/totp/verify", serde_json::json!({ "code": code })),
            ("/api/auth/totp/enroll", serde_json::json!({ "code": code })),
            (
                "/api/auth/totp/disable",
                serde_json::json!({ "code": code }),
            ),
            (
                "/api/auth/totp/backup-codes/regenerate",
                serde_json::json!({ "code": code }),
            ),
        ];
        for (path, body) in routes {
            let (status, reply) = post(port, path, Some(session), body);
            assert_eq!(status, 401, "{path}: {reply}");
            let message = reply["error"]["message"].as_str().unwrap();
            assert!(message.contains("used already"), "{path}: {message}");
        }
    };
    // Of requests that arrive together, one gets in.
    let accepted: usize = std::thread::scope(|scope| {
        let tries: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| verify_totp(port, &session, &code, false).0 == 200))
            .collect();
        tries
            .into_iter()
            .map(|t| usize::from(t.join().unwrap()))
            .sum()
    });
    assert_eq!(accepted, 1);
    let (_, reply) = password_sign_in(port, email, PASSWORD);
    used(&token_of(&reply));
    assert_eq!(
        verify_totp(port, &session, &next_code(&secret), false).0,
        200
    );
}

#[test]
fn backup_codes_end_with_their_enrollment() {
    let (port, rt) = start();
    let (session, id) = verified_account(port, "backup-ends@corp.test");
    let now = next_code;
    let codes = serde_json::json!(["a-hash"]);
    let stored = || rt.get_by_id("User", &id).unwrap().unwrap()["totpBackupCodes"].clone();
    let give_codes = || {
        rt.update(
            "User",
            &id,
            &serde_json::json!({ "totpBackupCodes": codes }),
        )
        .unwrap();
    };

    let first = enroll_totp(port, &session, None);
    assert_eq!(verify_totp(port, &session, &now(&first), false).0, 200);
    give_codes();
    // A new secret for the same enrollment keeps them.
    let second = enroll_totp(port, &session, Some(&now(&first)));
    assert_eq!(verify_totp(port, &session, &now(&second), false).0, 200);
    assert_eq!(stored(), codes);
    let (status, reply) = post(
        port,
        "/api/auth/totp/disable",
        Some(&session),
        serde_json::json!({ "code": now(&second) }),
    );
    assert_eq!(status, 200, "{reply}");
    assert!(stored().is_null());

    // Codes that an earlier version left behind.
    give_codes();
    enroll_totp(port, &session, None);
    assert!(stored().is_null());
}

/// A new secret replaces only the secret whose code allowed it.
#[test]
fn a_pending_totp_secret_works_only_for_the_secret_it_replaces() {
    let (port, rt) = start();
    let (session, id) = verified_account(port, "rotates-twice@corp.test");
    let now = next_code;
    let first = enroll_totp(port, &session, None);
    assert_eq!(verify_totp(port, &session, &now(&first), false).0, 200);
    let stored = || rt.get_by_id("User", &id).unwrap().unwrap()["totpSecret"].clone();
    let refused = |secret: &[u8]| {
        let before = stored();
        let (status, reply) = verify_totp(port, &session, &now(secret), false);
        assert_eq!((status, refusal(&reply).0), (409, "TOTP_RACE"), "{reply}");
        assert_eq!(stored(), before);
    };

    // Another rotation finished on another server.
    let late = enroll_totp(port, &session, Some(&now(&first)));
    let second = pylon_auth::totp::generate_secret();
    let sealed = pylon_auth::totp::base32_encode(&second);
    rt.update("User", &id, &serde_json::json!({ "totpSecret": sealed }))
        .unwrap();
    refused(&late);
    change_auth_store(&format!(
        "DELETE FROM _pylon_verification_tokens WHERE user_id = '{id}'"
    ));

    // TOTP went off and on again.
    let survivor = enroll_totp(port, &session, Some(&now(&second)));
    let (status, reply) = post(
        port,
        "/api/auth/totp/disable",
        Some(&session),
        serde_json::json!({ "code": now(&second) }),
    );
    assert_eq!(status, 200, "{reply}");
    let third = enroll_totp(port, &session, None);
    assert_eq!(verify_totp(port, &session, &now(&third), false).0, 200);
    // Turning TOTP off voided the pending secret. One stored right after that
    // does not work either.
    assert_eq!(verify_totp(port, &session, &now(&survivor), false).0, 401);
    change_auth_store(&format!(
        "UPDATE _pylon_verification_tokens SET consumed_at = NULL WHERE user_id = '{id}'"
    ));
    refused(&survivor);
    assert_eq!(verify_totp(port, &session, &now(&third), false).0, 200);
}

/// A session that ended on another server passes nothing and costs nothing.
#[test]
fn a_backup_code_is_not_used_up_for_a_session_that_ended() {
    let (port, rt) = start();
    let email = "backup@corp.test";
    let (session, id) = verified_account(port, email);
    let secret = enroll_totp(port, &session, None);
    let code = next_code(&secret);
    assert_eq!(verify_totp(port, &session, &code, false).0, 200);
    use sha2::{Digest, Sha256};
    let hash = format!("{:x}", Sha256::digest(b"ABCD-1234"));
    let codes = serde_json::json!([hash]);
    rt.update(
        "User",
        &id,
        &serde_json::json!({ "totpBackupCodes": codes }),
    )
    .unwrap();
    // This server just read the session and still has it in memory.
    assert_eq!(user_of(port, &session).as_deref(), Some(id.as_str()));
    change_auth_store(&format!(
        "DELETE FROM _pylon_sessions WHERE user_id = '{id}'"
    ));
    let (status, reply) = verify_totp(port, &session, "ABCD-1234", false);
    assert_eq!((status, refusal(&reply).0), (401, "AUTH_REQUIRED"));
    let row = rt.get_by_id("User", &id).unwrap().unwrap();
    assert_eq!(row["totpBackupCodes"], codes);

    let (_, reply) = password_sign_in(port, email, PASSWORD);
    let session = token_of(&reply);
    assert_eq!(verify_totp(port, &session, "ABCD-1234", false).0, 200);
    assert_eq!(verify_totp(port, &session, "ABCD-1234", false).0, 401);
}

/// Somebody who guessed codes for an address makes the next one long, also
/// the one a new account gets.
#[test]
fn a_registration_tells_the_length_of_the_code() {
    let (port, _rt) = start();
    let email = "long-code@corp.test";
    register(port, "makes-the-tables@corp.test");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let guesses = vec![format!("('email:{email}', {now})"); 50].join(", ");
    change_auth_store(&format!(
        "INSERT INTO _pylon_code_failures (key, at) VALUES {guesses}"
    ));
    let (session, code) = register_with_code(port, email);
    assert_eq!(code.len(), 12);
    let (status, reply) = post(
        port,
        "/api/auth/email/verify",
        Some(&session),
        serde_json::json!({ "code": code }),
    );
    assert_eq!(status, 200, "{reply}");
}

#[test]
fn a_linked_account_can_be_removed_while_another_way_to_sign_in_is_left() {
    let (port, rt) = start();
    let email = "links@corp.test";
    let (session, id) = verified_account(port, email);
    assert_eq!(apple_sign_in(port, "sub-links", email).0, 200);
    let accounts = linked_accounts(port, &session);
    assert_eq!(accounts.len(), 1);
    let account = accounts[0].as_object().unwrap();
    let mut names: Vec<_> = account.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(names, ["account_id", "created_at", "id", "provider"]);
    assert_eq!(account["provider"], "apple");
    assert_eq!(account["account_id"], "sub-links");
    let path = format!("/api/auth/accounts/{}", account["id"].as_str().unwrap());
    let unlink = |token: &str| call(port, "DELETE", &path, Some(token), "");

    // Not with an API key, and not by another user.
    let key = api_key(port, &session);
    assert_eq!(unlink(&key).0, 403);
    assert_eq!(
        call(port, "GET", "/api/auth/accounts", Some(&key), "").0,
        403
    );
    let (other, _) = verified_account(port, "no-links@corp.test");
    assert_eq!(unlink(&other).0, 404);

    let keep = rt.get_by_id("User", &id).unwrap().unwrap();
    rt.update(
        "User",
        &id,
        &serde_json::json!({ "passwordHash": null, "emailVerified": null }),
    )
    .unwrap();
    let (status, reply) = unlink(&session);
    assert_eq!((status, refusal(&reply).0), (409, "LAST_SIGN_IN_METHOD"));
    rt.update(
        "User",
        &id,
        &serde_json::json!({ "passwordHash": keep["passwordHash"] }),
    )
    .unwrap();
    let (status, reply) = unlink(&session);
    assert_eq!((status, &reply["unlinked"]), (200, &true.into()));
    assert!(linked_accounts(port, &session).is_empty());
    assert_eq!(unlink(&session).0, 404);
}

/// A stranger who sends wrong codes all day neither gets in nor keeps the
/// owner out.
#[test]
fn wrong_codes_from_a_stranger_do_not_keep_the_owner_out() {
    let (port, _rt) = start();
    let email = "guessed@corp.test";
    let send = || {
        let (status, sent) = post(
            port,
            "/api/auth/magic/send",
            None,
            serde_json::json!({ "email": email }),
        );
        assert_eq!(status, 200, "{sent}");
        sent
    };
    let first = send();
    assert_eq!(first["codeLength"], 6);
    let code = first["dev_code"].as_str().unwrap().to_string();
    let wrong = if code == "000000" { "111111" } else { "000000" };
    for _ in 0..60 {
        let (status, reply) = magic_code_sign_in(port, email, wrong, None);
        assert!(status == 401 || status == 429, "{status} {reply}");
    }
    assert_eq!(magic_code_sign_in(port, email, &code, None).0, 429);
    // The owner asks for a code and signs in, whatever the stranger sends.
    // Two mails to one address are a minute apart.
    let a_minute_passes = || {
        change_auth_store(&format!(
            "UPDATE _pylon_code_failures SET at = at - 61 WHERE key LIKE '%{email}%'"
        ));
    };
    a_minute_passes();
    let sent = send();
    let code = sent["dev_code"].as_str().unwrap().to_string();
    assert_eq!(sent["codeLength"], code.len());
    for _ in 0..60 {
        magic_code_sign_in(port, email, wrong, None);
    }
    a_minute_passes();
    let latest = send();
    let code = latest["dev_code"].as_str().unwrap();
    let (status, reply) = magic_code_sign_in(port, email, code, None);
    assert_eq!(status, 200, "{latest} {reply}");
}
