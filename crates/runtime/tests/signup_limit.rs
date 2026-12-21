//! `auth({ signup })` limits who may create an account.
//!
//! A team-only app sets it so that a stranger who finds the URL cannot
//! create an account, and cannot open a guest session either: a guest has
//! an `auth.userId`, so a policy such as `auth.userId != null` would let a
//! guest read the team's data.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use pylon_kernel::*;
use pylon_runtime::Runtime;

fn field(name: &str, optional: bool, server_only: bool) -> ManifestField {
    ManifestField {
        name: name.into(),
        field_type: "string".into(),
        optional,
        server_only,
        ..Default::default()
    }
}

fn manifest(signup: Option<ManifestSignupConfig>) -> AppManifest {
    AppManifest {
        manifest_version: MANIFEST_VERSION,
        name: "signup-limit".into(),
        version: "0.1.0".into(),
        entities: vec![
            ManifestEntity {
                name: "User".into(),
                fields: vec![
                    field("email", false, false),
                    field("displayName", true, false),
                    field("passwordHash", true, true),
                    ManifestField {
                        name: "emailVerified".into(),
                        field_type: "datetime".into(),
                        optional: true,
                        ..Default::default()
                    },
                ],
                indexes: vec![ManifestIndex {
                    name: "by_email".into(),
                    fields: vec!["email".into()],
                    unique: true,
                    where_clause: None,
                }],
                crdt: false,
                ..Default::default()
            },
            ManifestEntity {
                name: "Invite".into(),
                fields: vec![field("email", false, false)],
                crdt: false,
                ..Default::default()
            },
            ManifestEntity {
                name: "Note".into(),
                fields: vec![field("body", false, false)],
                crdt: false,
                ..Default::default()
            },
        ],
        policies: vec![ManifestPolicy {
            name: "team".into(),
            entity: Some("Note".into()),
            allow_read: Some("auth.userId != null".into()),
            allow_insert: Some("auth.userId != null".into()),
            ..Default::default()
        }],
        auth: ManifestAuthConfig {
            signup,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn limited() -> ManifestSignupConfig {
    ManifestSignupConfig {
        allow: vec!["owner@team.test".into(), "@acme.test".into()],
        invite_entity: Some("Invite".into()),
    }
}

/// Set the environment once, before the first server in this binary
/// starts. Every test reads the same values, and later tests wait on the
/// `Once` instead of writing the environment while a server reads it.
fn env() {
    static ENV: std::sync::Once = std::sync::Once::new();
    ENV.call_once(|| {
        // SAFETY: `call_once` runs this before any test starts a server,
        // and no test thread reads these variables before then.
        unsafe {
            std::env::set_var("PYLON_DEV_MODE", "1");
            std::env::set_var("PYLON_DISABLE_HIBP", "1");
            // Every test sends codes from 127.0.0.1 in one process.
            std::env::set_var("PYLON_AUTH_SEND_IP_PER_MIN", "1000");
        }
    });
}

fn start(signup: Option<ManifestSignupConfig>) -> (u16, Arc<Runtime>) {
    serve(Runtime::in_memory(manifest(signup)).unwrap())
}

fn serve(rt: Runtime) -> (u16, Arc<Runtime>) {
    env();
    let port = loop {
        let base = 20_000 + rand::random::<u16>() % 8_000;
        if (0..4).all(|o| pylon_runtime::listen::port_is_free(base + o)) {
            break base;
        }
    };
    let rt = Arc::new(rt);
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

fn request(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &str,
) -> (u16, serde_json::Value) {
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost:{port}\r\nContent-Type: application/json\r\n{auth}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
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

fn post(port: u16, path: &str, body: &str) -> (u16, serde_json::Value) {
    request(port, "POST", path, None, body)
}

fn error_code(body: &serde_json::Value) -> &str {
    body["error"]["code"].as_str().unwrap_or("")
}

fn sign_in_with_code(port: u16, email: &str) -> String {
    let (status, sent) = post(
        port,
        "/api/auth/magic/send",
        &format!(r#"{{"email":"{email}"}}"#),
    );
    assert_eq!(status, 200, "{sent}");
    let code = sent["dev_code"].as_str().expect("dev_code in dev mode");
    let (status, verified) = post(
        port,
        "/api/auth/magic/verify",
        &format!(r#"{{"email":"{email}","code":"{code}"}}"#),
    );
    assert_eq!(status, 200, "{verified}");
    verified["token"].as_str().expect("token").to_string()
}

#[test]
fn a_limited_sign_up_refuses_guest_sessions() {
    let (port, _rt) = start(Some(limited()));
    for path in ["/api/auth/guest", "/api/auth/anonymous"] {
        let (status, body) = post(port, path, "{}");
        assert_eq!(status, 403, "{path}: {body}");
        assert_eq!(error_code(&body), "GUESTS_DISABLED", "{path}");
    }
}

#[test]
fn a_stranger_gets_no_code_and_no_account() {
    let (port, rt) = start(Some(limited()));
    let (status, body) = post(
        port,
        "/api/auth/magic/send",
        r#"{"email":"stranger@else.test"}"#,
    );
    assert_eq!(status, 403, "{body}");
    assert_eq!(error_code(&body), "SIGNUP_RESTRICTED");
    assert!(body.get("dev_code").is_none());

    let (status, body) = post(
        port,
        "/api/auth/password/register",
        r#"{"email":"stranger@else.test","password":"Correct-Horse-Battery-71"}"#,
    );
    assert_eq!(status, 403, "{body}");
    assert_eq!(error_code(&body), "SIGNUP_RESTRICTED");
    assert!(rt
        .lookup("User", "email", "stranger@else.test")
        .unwrap()
        .is_none());
}

#[test]
fn allowed_and_invited_emails_sign_up_with_a_code_and_read_team_data() {
    let (port, rt) = start(Some(limited()));

    // An allowed address, in any letter case.
    let owner = sign_in_with_code(port, "Owner@Team.test");
    // An address at an allowed domain.
    sign_in_with_code(port, "dev@acme.test");
    // An address with a row in the invite entity.
    // Two invites for one address: creating the account deletes both.
    for _ in 0..2 {
        rt.insert(
            "Invite",
            &serde_json::json!({ "email": "friend@gmail.test" }),
        )
        .unwrap();
    }
    sign_in_with_code(port, "friend@gmail.test");
    // The invite is used up: the account is the access from now on.
    let left = rt
        .query_filtered(
            "Invite",
            &serde_json::json!({ "email": "friend@gmail.test" }),
        )
        .unwrap();
    assert!(left.is_empty(), "{left:?}");

    let (status, body) = request(
        port,
        "POST",
        "/api/entities/Note",
        Some(&owner),
        r#"{"body":"plan"}"#,
    );
    assert!(status == 200 || status == 201, "{status}: {body}");
    let (status, body) = request(port, "GET", "/api/entities/Note", Some(&owner), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["count"], 1, "{body}");

    // Without a session, the team's notes stay hidden.
    let (status, body) = request(port, "GET", "/api/entities/Note", None, "");
    assert!(
        status == 401 || status == 403 || body["count"] == 0,
        "{status}: {body}"
    );
}

#[test]
fn a_limited_password_sign_up_needs_the_emailed_code() {
    let (port, rt) = start(Some(limited()));
    let password = format!("Pw-{}-{}", rand::random::<u64>(), rand::random::<u64>());
    let register = |code: Option<&str>| {
        let code = code
            .map(|c| format!(r#","code":"{c}""#))
            .unwrap_or_default();
        post(
            port,
            "/api/auth/password/register",
            &format!(
                r#"{{"email":"pw@acme.test","password":"{password}","displayName":"PW"{code}}}"#
            ),
        )
    };

    let (status, body) = register(None);
    assert_eq!(status, 202, "{body}");
    assert_eq!(body["code_required"], true, "{body}");
    assert!(body.get("token").is_none(), "{body}");
    let code = body["dev_code"]
        .as_str()
        .expect("dev_code in dev mode")
        .to_string();
    assert!(rt
        .lookup("User", "email", "pw@acme.test")
        .unwrap()
        .is_none());

    let wrong = if code == "000000" { "111111" } else { "000000" };
    let (status, body) = register(Some(wrong));
    assert_eq!(status, 401, "{body}");
    assert!(rt
        .lookup("User", "email", "pw@acme.test")
        .unwrap()
        .is_none());

    let (status, body) = register(Some(&code));
    assert_eq!(status, 200, "{body}");
    assert!(body["token"].as_str().is_some(), "{body}");
    let row = rt
        .lookup("User", "email", "pw@acme.test")
        .unwrap()
        .expect("user row");
    assert!(row["emailVerified"].as_str().is_some(), "{row}");

    let (status, body) = post(
        port,
        "/api/auth/password/login",
        &format!(r#"{{"email":"pw@acme.test","password":"{password}"}}"#),
    );
    assert_eq!(status, 200, "{body}");
}

#[test]
fn open_sign_up_keeps_guests_and_one_step_password_sign_up() {
    let (port, rt) = start(None);
    let (status, body) = post(port, "/api/auth/guest", "{}");
    assert_eq!(status, 201, "{body}");
    let password = format!("Pw-{}-{}", rand::random::<u64>(), rand::random::<u64>());
    let (status, body) = post(
        port,
        "/api/auth/password/register",
        &format!(r#"{{"email":"anyone@else.test","password":"{password}"}}"#),
    );
    assert_eq!(status, 200, "{body}");
    assert!(rt
        .lookup("User", "email", "anyone@else.test")
        .unwrap()
        .is_some());
}

#[test]
fn deleting_a_user_row_ends_that_users_sessions() {
    let (port, rt) = start(Some(limited()));
    let token = sign_in_with_code(port, "leaver@acme.test");
    let stays = sign_in_with_code(port, "stays@acme.test");
    let (status, me) = request(port, "GET", "/api/auth/me", Some(&token), "");
    assert_eq!(status, 200, "{me}");
    let user_id = me["user_id"].as_str().expect("user_id").to_string();

    assert!(rt.delete("User", &user_id).unwrap());

    // Revocation runs on the live dispatcher thread, after the commit.
    let mut signed_out = false;
    for _ in 0..100 {
        let (_, me) = request(port, "GET", "/api/auth/me", Some(&token), "");
        if me["user_id"].is_null() {
            signed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(signed_out, "the deleted user's token still resolves");
    let (status, body) = request(port, "GET", "/api/entities/Note", Some(&token), "");
    assert!(
        status == 401 || status == 403 || body["count"] == 0,
        "{status}: {body}"
    );
    // Other members keep their sessions.
    let (_, me) = request(port, "GET", "/api/auth/me", Some(&stays), "");
    assert!(me["user_id"].is_string(), "{me}");
}

// Postgres runs the user insert and the invite delete in one transaction
// and locks each invite row before deleting it.
#[test]
fn postgres_sign_up_deletes_every_invite_for_the_email() {
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        eprintln!("skipping: PYLON_TEST_PG_URL not set");
        return;
    };
    let manifest = manifest(Some(limited()));
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    for table in ["\"User\"", "\"Invite\"", "\"Note\""] {
        let _ = adapter.exec_raw(&format!("DROP TABLE IF EXISTS {table} CASCADE"));
    }
    let plan = adapter.plan_from_live(&manifest).unwrap();
    adapter.apply_plan(&plan).unwrap();
    let (port, rt) = serve(Runtime::open_postgres(&url, manifest).unwrap());

    for _ in 0..3 {
        rt.insert("Invite", &serde_json::json!({ "email": "pg@gmail.test" }))
            .unwrap();
    }
    rt.insert(
        "Invite",
        &serde_json::json!({ "email": "other@gmail.test" }),
    )
    .unwrap();
    sign_in_with_code(port, "pg@gmail.test");

    let left = rt
        .query_filtered("Invite", &serde_json::json!({ "email": "pg@gmail.test" }))
        .unwrap();
    assert!(left.is_empty(), "{left:?}");
    let other = rt
        .query_filtered(
            "Invite",
            &serde_json::json!({ "email": "other@gmail.test" }),
        )
        .unwrap();
    assert_eq!(other.len(), 1, "{other:?}");
}
