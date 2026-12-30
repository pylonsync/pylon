//! The audit log records sign-ups, sign-outs, org changes and API keys, with
//! who did it. A sign-in event does not carry the org or the user of the
//! session that the browser had before.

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
        name: "auth-audit-events".into(),
        version: "0.1.0".into(),
        entities: vec![
            entity(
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
        ..Default::default()
    }
}

const ADMIN_TOKEN: &str = "audit-events-admin-token";

fn start() -> (u16, Arc<Runtime>) {
    // SAFETY: set before any server thread in this binary starts.
    unsafe {
        std::env::set_var("PYLON_DEV_MODE", "1");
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

fn call(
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
        "{method} {path} HTTP/1.1\r\nHost: localhost:{port}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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

const PASSWORD: &str = "correct-horse-battery-9";

/// Register a user. Answers the user id and the session token.
fn register(port: u16, email: &str) -> (String, String) {
    let (status, v) = call(
        port,
        "POST",
        "/api/auth/password/register",
        None,
        &format!(r#"{{"email":"{email}","password":"{PASSWORD}"}}"#),
    );
    assert_eq!(status, 200, "{v}");
    (
        v["user_id"].as_str().unwrap().to_string(),
        v["token"].as_str().unwrap().to_string(),
    )
}

/// The events of `action`, newest first.
fn events(port: u16, action: &str) -> Vec<serde_json::Value> {
    let (status, v) = call(
        port,
        "GET",
        &format!("/api/admin/audit?action={action}"),
        Some(ADMIN_TOKEN),
        "",
    );
    assert_eq!(status, 200, "{v}");
    v.as_array().unwrap().clone()
}

#[test]
fn auth_changes_are_in_the_audit_log() {
    let (port, rt) = start();
    let (ada, ada_token) = register(port, "ada@dealer.test");
    let (bea, bea_token) = register(port, "bea@dealer.test");
    let sign_ups = events(port, "sign_up");
    assert_eq!(sign_ups.len(), 2, "{sign_ups:?}");
    assert_eq!(sign_ups[0]["subject"], bea.as_str());
    assert_eq!(sign_ups[0]["meta"]["method"], "password");

    let (status, org) = call(
        port,
        "POST",
        "/api/auth/orgs",
        Some(&ada_token),
        r#"{"name":"Plaza Motors"}"#,
    );
    assert!(status == 200 || status == 201, "{org}");
    let org_id = org["id"].as_str().unwrap().to_string();
    assert_eq!(events(port, "org_create")[0]["tenant"], org_id.as_str());
    let (status, v) = call(
        port,
        "POST",
        &format!("/api/auth/orgs/{org_id}/invites"),
        Some(&ada_token),
        r#"{"email":"cy@dealer.test","role":"member"}"#,
    );
    assert!(status == 200 || status == 201, "{v}");
    assert_eq!(
        events(port, "org_invite_send")[0]["tenant"],
        org_id.as_str()
    );

    rt.insert(
        "OrgMember",
        &serde_json::json!({
            "orgId": org_id, "userId": bea, "role": "member",
            "joinedAt": "2026-12-01T00:00:00Z",
        }),
    )
    .unwrap();
    let member = format!("/api/auth/orgs/{org_id}/members/{bea}");
    let (status, v) = call(
        port,
        "PUT",
        &member,
        Some(&ada_token),
        r#"{"role":"admin"}"#,
    );
    assert_eq!(status, 200, "{v}");
    let change = &events(port, "org_role_change")[0];
    assert_eq!(change["actor"], ada.as_str());
    assert_eq!(change["subject"], bea.as_str());
    assert_eq!(change["meta"]["old_role"], "member");
    assert_eq!(change["meta"]["new_role"], "admin");
    let (status, v) = call(port, "DELETE", &member, Some(&ada_token), "");
    assert_eq!(status, 200, "{v}");
    assert_eq!(
        events(port, "org_member_remove")[0]["subject"],
        bea.as_str()
    );

    // Ada works in the org. Bea signs in from the same browser, first with a
    // wrong password.
    let (status, v) = call(
        port,
        "POST",
        "/api/auth/select-org",
        Some(&ada_token),
        &format!(r#"{{"orgId":"{org_id}"}}"#),
    );
    assert_eq!(status, 200, "{v}");
    for (password, expected) in [("wrong-password-1", 401), (PASSWORD, 200)] {
        let (status, v) = call(
            port,
            "POST",
            "/api/auth/password/login",
            Some(&ada_token),
            &format!(r#"{{"email":"bea@dealer.test","password":"{password}"}}"#),
        );
        assert_eq!(status, expected, "{v}");
    }
    for action in ["sign_in_failed", "sign_in"] {
        let event = &events(port, action)[0];
        assert_eq!(event["subject"], bea.as_str(), "{event}");
        assert!(event["tenant"].is_null(), "{event}");
        assert_ne!(event["actor"], ada.as_str(), "{event}");
    }

    let (status, key) = call(
        port,
        "POST",
        "/api/auth/api-keys",
        Some(&bea_token),
        r#"{"name":"ci"}"#,
    );
    assert!(status == 200 || status == 201, "{key}");
    let key_id = key["id"].as_str().unwrap().to_string();
    let (status, v) = call(
        port,
        "DELETE",
        &format!("/api/auth/api-keys/{key_id}"),
        Some(&bea_token),
        "",
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(events(port, "api_key_create").len(), 1);
    assert_eq!(events(port, "api_key_revoke")[0]["subject"], bea.as_str());

    let (status, v) = call(
        port,
        "DELETE",
        &format!("/api/auth/orgs/{org_id}"),
        Some(&ada_token),
        "",
    );
    assert_eq!(status, 200, "{v}");
    let deleted = &events(port, "org_delete")[0];
    assert_eq!(deleted["tenant"], org_id.as_str());
    assert_eq!(deleted["actor"], ada.as_str());

    // A sign-out counts once, also when the client sends it twice.
    for _ in 0..2 {
        call(port, "DELETE", "/api/auth/session", Some(&bea_token), "");
    }
    let (status, v) = call(port, "DELETE", "/api/auth/sessions", Some(&ada_token), "");
    assert_eq!(status, 200, "{v}");
    let sign_outs = events(port, "sign_out");
    assert_eq!(sign_outs.len(), 2, "{sign_outs:?}");
    assert_eq!(sign_outs[0]["subject"], ada.as_str());
    assert_eq!(sign_outs[0]["meta"]["sessions"], "all");
    assert_eq!(sign_outs[1]["subject"], bea.as_str());
}
