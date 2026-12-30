//! A software authenticator. The test file has a `post` function.

use crate::post;

fn b64(bytes: &[u8]) -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    URL_SAFE_NO_PAD.encode(bytes)
}

/// A software authenticator holding one ES256 credential.
pub struct Passkey {
    /// Whether it asks for a PIN, a fingerprint or a face.
    pub verifies_user: bool,
    key: ring::signature::EcdsaKeyPair,
    id: Vec<u8>,
}

impl Passkey {
    pub fn new() -> Self {
        use ring::signature::{EcdsaKeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        Self {
            verifies_user: false,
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

    fn flags(&self) -> u8 {
        0x01 | if self.verifies_user { 0x04 } else { 0 }
    }

    pub fn register(&self, port: u16, token: &str) -> (u16, serde_json::Value) {
        self.register_as(port, token, "passkey")
    }

    pub fn register_as(&self, port: u16, token: &str, name: &str) -> (u16, serde_json::Value) {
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
        let mut data = Self::auth_data(self.flags() | 0x40);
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
                "name": name,
            }),
        )
    }

    pub fn sign_in(&self, port: u16) -> (u16, serde_json::Value) {
        use sha2::{Digest, Sha256};
        let (status, begin) = post(
            port,
            "/api/auth/passkey/login/begin",
            None,
            serde_json::json!({}),
        );
        assert_eq!(status, 200, "{begin}");
        let client_data = Self::client_data("webauthn.get", &begin["challenge"]);
        let auth_data = Self::auth_data(self.flags());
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
