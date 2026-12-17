//! Backup-code rotation requires the existing second factor.
use pylon_kernel::{AppManifest, ManifestEntity, ManifestField};
use pylon_runtime::Runtime;
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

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
        nullable: false,
    }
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

#[test]
fn backup_code_rotation_requires_current_totp() {
    // SAFETY: this binary has one test; no server thread exists yet.
    unsafe {
        std::env::set_var("PYLON_DEV_MODE", "0");
        std::env::remove_var("PYLON_TOTP_ENCRYPTION_KEY");
        std::env::set_var("PYLON_ADMIN_TOKEN", "totp-test-admin");
        std::env::set_var("PYLON_CORS_ORIGIN", "https://app.example.test");
        std::env::set_var("PYLON_JOBS_IN_MEMORY", "1");
        std::env::set_var("PYLON_SESSION_IN_MEMORY", "1");
        std::env::set_var("PYLON_AUTH_LOGIN_IP_PER_MIN", "1000");
        std::env::set_var("PYLON_AUTH_LOGIN_ACCOUNT_PER_HOUR", "5");
        let functions =
            std::env::temp_dir().join(format!("pylon-totp-test-{}", std::process::id()));
        std::fs::create_dir_all(&functions).unwrap();
        std::env::set_var("PYLON_FUNCTIONS_DIR", functions);
    }
    let rt = Arc::new(
        Runtime::in_memory(AppManifest {
            manifest_version: 1,
            name: "totp-security".into(),
            version: "0.1.0".into(),
            entities: vec![ManifestEntity {
                name: "User".into(),
                fields: vec![
                    user_field("email", "string"),
                    user_field("totpSecret", "string"),
                    user_field("totpVerified", "bool"),
                    user_field("totpBackupCodes", "json"),
                ],
                crdt: false,
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap(),
    );
    let port = (22000..26000)
        .step_by(4)
        .find(|p| (0..4).all(|n| pylon_runtime::listen::port_is_free(p + n)))
        .unwrap();
    let server = rt.clone();
    std::thread::spawn(move || pylon_runtime::server::start(server, port).unwrap());
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(std::time::Instant::now() < deadline, "server did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let secret = pylon_auth::totp::generate_secret();
    let uid = rt.insert("User", &json!({"email":"test@example.test", "totpSecret":pylon_auth::totp::seal_secret(&pylon_auth::totp::base32_encode(&secret)), "totpVerified":true, "totpBackupCodes":["old-hash"]})).unwrap();
    let (status, session) = call(
        port,
        "POST",
        "/api/auth/session",
        Some("totp-test-admin"),
        &json!({"user_id":uid}).to_string(),
    );
    assert_eq!(status, 201);
    let token = session["token"].as_str().unwrap();
    let route = "/api/auth/totp/backup-codes/regenerate";
    assert_eq!(call(port, "POST", route, None, "{}").0, 401);
    for body in ["{}", r#"{"code":"not-a-code"}"#] {
        assert_eq!(call(port, "POST", route, Some(token), body).0, 401);
        assert_eq!(
            rt.get_by_id("User", &uid).unwrap().unwrap()["totpBackupCodes"],
            json!(["old-hash"])
        );
    }
    let current = pylon_auth::totp::compute_now(&secret);
    let (status, rotated) = call(
        port,
        "POST",
        route,
        Some(token),
        &json!({"code":current}).to_string(),
    );
    assert_eq!(status, 200);
    assert_eq!(rotated["codes"].as_array().unwrap().len(), 10);
    assert_ne!(
        rt.get_by_id("User", &uid).unwrap().unwrap()["totpBackupCodes"],
        json!(["old-hash"])
    );
    let backup = rotated["codes"][0].as_str().unwrap();
    assert_eq!(
        call(
            port,
            "POST",
            "/api/auth/totp/verify",
            Some(token),
            &json!({"code":backup}).to_string()
        )
        .0,
        200
    );
    assert_eq!(call(port, "POST", route, Some(token), "{}").0, 401);
    assert_eq!(
        call(
            port,
            "POST",
            route,
            Some(token),
            &json!({"code":pylon_auth::totp::compute_now(&secret)}).to_string()
        )
        .0,
        429
    );
    // Concurrent backup verification grants device trust to only one caller.
    use sha2::{Digest, Sha256};
    let hash = format!("{:x}", Sha256::digest(b"TEST-CODE"));
    let concurrent_id = rt.insert("User", &json!({
        "email":"concurrent@example.test",
        "totpSecret":pylon_auth::totp::seal_secret(&pylon_auth::totp::base32_encode(&secret)),
        "totpVerified":true, "totpBackupCodes":[hash, "other-hash"],
    })).unwrap();
    let (status, session) = call(
        port,
        "POST",
        "/api/auth/session",
        Some("totp-test-admin"),
        &json!({"user_id":concurrent_id}).to_string(),
    );
    assert_eq!(status, 201);
    let barrier = Arc::new(std::sync::Barrier::new(4));
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let token = session["token"].as_str().unwrap().to_owned();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                call(
                    port,
                    "POST",
                    "/api/auth/totp/verify",
                    Some(&token),
                    r#"{"code":"TEST-CODE","trust_device":true}"#,
                )
            })
        })
        .collect();
    let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(
        results.iter().filter(|(status, _)| *status == 200).count(),
        1
    );
    assert!(results
        .iter()
        .all(|(status, _)| [200, 401, 409].contains(status)));
    assert_eq!(
        results
            .iter()
            .filter(|(_, body)| body["trust_device"] == true)
            .count(),
        1
    );
    assert_eq!(
        rt.get_by_id("User", &concurrent_id).unwrap().unwrap()["totpBackupCodes"],
        json!(["other-hash"])
    );

    // Pending enrollment and unreadable secrets must not replace existing codes.
    for (email, enrolled, seed, expected) in [
        (
            "pending@example.test",
            false,
            pylon_auth::totp::base32_encode(&secret),
            400,
        ),
        ("broken@example.test", true, "!invalid!".to_string(), 500),
        ("empty@example.test", true, String::new(), 500),
    ] {
        let id = rt
            .insert(
                "User",
                &json!({"email":email, "totpVerified":enrolled,
            "totpSecret":seed, "totpBackupCodes":["keep-hash"]}),
            )
            .unwrap();
        let (status, session) = call(
            port,
            "POST",
            "/api/auth/session",
            Some("totp-test-admin"),
            &json!({"user_id":id}).to_string(),
        );
        assert_eq!(status, 201);
        assert_eq!(
            call(
                port,
                "POST",
                route,
                session["token"].as_str(),
                &json!({"code":pylon_auth::totp::compute_now(&secret)}).to_string()
            )
            .0,
            expected
        );
        assert_eq!(
            rt.get_by_id("User", &id).unwrap().unwrap()["totpBackupCodes"],
            json!(["keep-hash"])
        );
    }

    // In production mode (PYLON_DEV_MODE=0), TOTP enrollment must fail closed
    // when PYLON_TOTP_ENCRYPTION_KEY is unset rather than persisting plaintext.
    let enroll_uid = rt
        .insert("User", &json!({"email": "enroll@example.test"}))
        .unwrap();
    let (status, enroll_session) = call(
        port,
        "POST",
        "/api/auth/session",
        Some("totp-test-admin"),
        &json!({"user_id": enroll_uid}).to_string(),
    );
    assert_eq!(status, 201);
    let enroll_token = enroll_session["token"].as_str().unwrap();
    let (enroll_status, enroll_body) = call(
        port,
        "POST",
        "/api/auth/totp/enroll",
        Some(enroll_token),
        "{}",
    );
    assert_eq!(enroll_status, 503);
    assert_eq!(enroll_body["error"]["code"], "TOTP_ENCRYPTION_KEY_REQUIRED");
    assert!(
        rt.get_by_id("User", &enroll_uid)
            .unwrap()
            .unwrap()
            .get("totpSecret")
            .is_none_or(|v| v.is_null()),
        "totpSecret must not be persisted when encryption key is missing in prod"
    );

    // Once PYLON_TOTP_ENCRYPTION_KEY is configured, enrollment succeeds and
    // persists an authenticated enc:v2 ciphertext (never plaintext).
    // SAFETY: single-test binary; server thread only reads env var on request.
    unsafe {
        std::env::set_var(
            "PYLON_TOTP_ENCRYPTION_KEY",
            "totp-security-integration-test-key",
        );
    }
    let (enroll_ok_status, enroll_ok_body) = call(
        port,
        "POST",
        "/api/auth/totp/enroll",
        Some(enroll_token),
        "{}",
    );
    assert_eq!(enroll_ok_status, 200);
    let returned_secret = enroll_ok_body["secret"].as_str().unwrap();
    let stored_secret = rt.get_by_id("User", &enroll_uid).unwrap().unwrap()["totpSecret"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        stored_secret.starts_with("enc:v2:"),
        "expected authenticated enc:v2 ciphertext, got: {stored_secret}"
    );
    assert_ne!(stored_secret, returned_secret);
    assert_eq!(
        pylon_auth::totp::unseal_secret(&stored_secret).unwrap(),
        returned_secret
    );
}
