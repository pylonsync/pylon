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
                    datetime_field("createdAt", true),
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

const ADMIN_TOKEN: &str = "account-takeover-admin-token";
const MINT_SECRET: &str = "account-takeover-mint-secret-0123456789";

fn start() -> (u16, Arc<Runtime>) {
    static ENV: std::sync::Once = std::sync::Once::new();
    // SAFETY: every test calls `start` first and waits here, so this runs
    // before any server thread in this binary starts.
    ENV.call_once(|| unsafe {
        std::env::set_var("PYLON_DEV_MODE", "1");
        std::env::set_var("PYLON_ADMIN_TOKEN", ADMIN_TOKEN);
        std::env::set_var("PYLON_TRUSTED_SECRET", MINT_SECRET);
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

/// A software authenticator holding one ES256 credential.
struct Passkey {
    key: ring::signature::EcdsaKeyPair,
    id: Vec<u8>,
}

impl Passkey {
    fn new() -> Self {
        use ring::signature::{EcdsaKeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        Self {
            key: EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
                .unwrap(),
            id: rand::random::<[u8; 16]>().to_vec(),
        }
    }

    fn client_data(kind: &str, challenge: &serde_json::Value) -> Vec<u8> {
        serde_json::json!({
            "type": kind, "challenge": challenge, "origin": "https://localhost",
        })
        .to_string()
        .into_bytes()
    }

    /// rpIdHash, flags, and a zero signature counter.
    fn auth_data(flags: u8) -> Vec<u8> {
        use sha2::{Digest, Sha256};
        let mut out = Sha256::digest(b"localhost").to_vec();
        out.push(flags);
        out.extend_from_slice(&[0; 4]);
        out
    }

    fn register(&self, port: u16, token: &str) -> (u16, serde_json::Value) {
        use ring::signature::KeyPair;
        let (status, begin) = post(
            port,
            "/api/auth/passkey/register/begin",
            Some(token),
            serde_json::json!({}),
        );
        if status != 200 {
            return (status, begin);
        }
        let point = self.key.public_key().as_ref();
        let mut data = Self::auth_data(0x01 | 0x40);
        data.extend_from_slice(&[0; 16]);
        data.extend_from_slice(&(self.id.len() as u16).to_be_bytes());
        data.extend_from_slice(&self.id);
        data.extend_from_slice(&[0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20]);
        data.extend_from_slice(&point[1..33]);
        data.extend_from_slice(&[0x22, 0x58, 0x20]);
        data.extend_from_slice(&point[33..65]);
        // CBOR {"fmt": "none", "attStmt": {}, "authData": <bytes>}
        let mut attestation = b"\xa3\x63fmt\x64none\x67attStmt\xa0\x68authData\x58".to_vec();
        attestation.push(u8::try_from(data.len()).unwrap());
        attestation.extend_from_slice(&data);
        post(
            port,
            "/api/auth/passkey/register/finish",
            Some(token),
            serde_json::json!({
                "clientDataJSON": b64(&Self::client_data("webauthn.create", &begin["challenge"])),
                "attestationObject": b64(&attestation),
            }),
        )
    }

    fn sign_in(&self, port: u16) -> (u16, serde_json::Value) {
        use sha2::{Digest, Sha256};
        let (status, begin) = post(
            port,
            "/api/auth/passkey/login/begin",
            None,
            serde_json::json!({}),
        );
        assert_eq!(status, 200, "{begin}");
        let client_data = Self::client_data("webauthn.get", &begin["challenge"]);
        let auth_data = Self::auth_data(0x01);
        let mut signed = auth_data.clone();
        signed.extend_from_slice(&Sha256::digest(&client_data));
        let signature = self
            .key
            .sign(&ring::rand::SystemRandom::new(), &signed)
            .unwrap();
        post(
            port,
            "/api/auth/passkey/login/finish",
            None,
            serde_json::json!({
                "credentialId": b64(&self.id),
                "authenticatorData": b64(&auth_data),
                "clientDataJSON": b64(&client_data),
                "signature": b64(signature.as_ref()),
            }),
        )
    }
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
        let row = rt.get_by_id("User", &user_id).unwrap().unwrap();
        for field in ["passwordHash", "phone", "walletAddress"] {
            assert!(
                row.get(field).map_or(true, |v| v.is_null()),
                "{name}: {field}"
            );
        }
        assert!(row["emailVerified"].is_string(), "{name}: {row}");

        // The address is proven now, so later sign-ins remove nothing.
        let (status, reply) = trusted_mint(port, &email);
        assert_eq!(status, 200, "{name}: {reply}");
        assert!(user_of(port, &victim).is_some(), "{name}: second sign-in");
    }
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
