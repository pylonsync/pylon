//! WebAuthn / passkeys — minimal subset focused on getting passkey
//! sign-in working with the platforms users actually use (iOS,
//! macOS, Android, Windows Hello, 1Password, hardware keys).
//!
//! **Status: library + HTTP endpoints.** `verify_assertion` +
//! `verify_registration` + `PasskeyStore` are production-quality;
//! the pylon-shipped `/api/auth/passkey/{register,login}/{begin,
//! finish}` + `/api/auth/passkey/keys` routes wire them up
//! end-to-end. `PYLON_WEBAUTHN_RP_ID` and `PYLON_WEBAUTHN_ORIGIN`
//! must be set in production (the route handlers refuse to run
//! the registration / assertion finish steps with the localhost
//! defaults unless `PYLON_DEV_MODE=true`).
//!
//! This implementation supports:
//!   - Registration with `none` attestation (passkeys generally use
//!     `none` to avoid the privacy issues of platform attestation)
//!   - Public key in COSE_Key form: ES256 (alg=-7), Ed25519 (alg=-8).
//!     RS256 omitted to keep the COSE parser small — every passkey
//!     authenticator in the wild does ES256 or Ed25519.
//!   - Assertion verification against a stored public key + counter
//!   - Origin / RP ID validation
//!
//! Out of scope (Wave 5 may extend):
//!   - Attestation statement verification (we accept `none` only)
//!   - Conditional UI / discoverable credentials list (frontend
//!     handles; pylon stores `userHandle` so it works)
//!   - Resident-key enforcement / extensions
//!   - RS256 / RS1 / EdDSA curve negotiation beyond Ed25519
//!
//! Storage shape — pylon stores one row per credential (not per
//! user; users can have multiple passkeys):
//!
//! ```text
//! Passkey {
//!   id (= credentialId base64url),
//!   user_id,
//!   public_key (COSE_Key bytes),
//!   sign_count (u32),
//!   created_at,
//!   last_used_at,
//! }
//! ```
//!
//! The runtime persists this in SQLite + Postgres via the
//! `crate::passkey_backend` module (in `pylon-runtime`).

use crate::apple_jwt::base64_url;
use ring::signature;
use std::collections::HashMap;
use std::sync::Mutex;

/// Per-user, per-credential passkey record. `id` is the credentialId
/// the authenticator returns at registration; the relying party
/// (= pylon) hands it back in the `allowCredentials` list at
/// assertion time so the authenticator knows which key to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passkey {
    /// Base64url-encoded credentialId — what the authenticator
    /// returns as `rawId` and the RP echoes in `allowCredentials`.
    pub id: String,
    pub user_id: String,
    /// COSE_Key bytes. Format depends on the chosen algorithm —
    /// we extract `x`+`y`+`alg` at verify time.
    pub public_key: Vec<u8>,
    /// Authenticator's sign counter — increments on every successful
    /// assertion. RP MUST reject assertions where the new counter
    /// is `<=` the stored one (cloned-credential detection per
    /// WebAuthn §6.1.1). `0` means the authenticator doesn't
    /// implement counters (Touch ID, Face ID — they use secure
    /// enclave isolation instead).
    pub sign_count: u32,
    /// Optional friendly name set by the user ("iPhone", "Yubikey 5").
    pub name: String,
    pub created_at: u64,
    pub last_used_at: Option<u64>,
}

/// Pending registration challenge — pylon hands a random 32-byte
/// challenge to the frontend, the authenticator signs it, we verify
/// the signature against the stored challenge. Single-use, 5-minute
/// expiry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasskeyChallenge {
    /// 32 random bytes, base64url-encoded — what we sent.
    pub challenge: String,
    pub user_id: String,
    pub kind: ChallengeKind,
    pub expires_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChallengeKind {
    /// `navigator.credentials.create()` flow.
    Registration,
    /// `navigator.credentials.get()` flow.
    Assertion,
}

/// The error of [`PasskeyBackend::put`] for a credential id that another user
/// registered.
pub const CREDENTIAL_TAKEN: &str = "another account has a passkey with this credential id";

/// How many passkeys one user can have.
pub const MAX_PASSKEYS_PER_USER: usize = 100;

/// The error of [`PasskeyBackend::put`] for a user with
/// [`MAX_PASSKEYS_PER_USER`] other passkeys.
pub const TOO_MANY_PASSKEYS: &str = "the user has the most passkeys a user can have";

/// The longest name of a passkey, in bytes.
pub const MAX_PASSKEY_NAME_BYTES: usize = 200;

/// How many registrations of one user can be open at once. A new one ends the
/// oldest.
pub const MAX_PENDING_REGISTRATIONS_PER_USER: usize = 5;

/// `PYLON_PASSKEY_REQUIRE_USER_VERIFICATION`: whether a passkey counts only
/// after the device checked the person with a PIN, a fingerprint or a face.
pub fn requires_user_verification() -> Result<bool, String> {
    const NAME: &str = "PYLON_PASSKEY_REQUIRE_USER_VERIFICATION";
    match std::env::var(NAME) {
        Err(std::env::VarError::NotPresent) => Ok(false),
        Ok(value) => match value.trim() {
            "1" | "true" => Ok(true),
            "" | "0" | "false" => Ok(false),
            other => Err(format!("{NAME} must be true or false, not {other:?}")),
        },
        Err(e) => Err(format!("{NAME}: {e}")),
    }
}

/// Pluggable storage. Same in-memory default + runtime SQLite/PG
/// pattern as ApiKeyBackend.
pub trait PasskeyBackend: Send + Sync {
    /// Store a passkey. Fails with [`CREDENTIAL_TAKEN`] when another user has
    /// one with this credential id, and with [`TOO_MANY_PASSKEYS`] at the
    /// limit. The count and the insert are one step, also between servers.
    fn put(&self, passkey: &Passkey) -> Result<(), String>;
    fn get(&self, id: &str) -> Result<Option<Passkey>, String>;
    fn list_for_user(&self, user_id: &str) -> Vec<Passkey>;
    fn delete(&self, id: &str) -> bool;
    fn delete_for_user(&self, user_id: &str) -> Result<usize, String>;
    /// Atomically advance the credential's `sign_count` and `last_used_at`
    /// iff the stored counter is 0 (counterless authenticator) or strictly
    /// less than `sign_count`. Returns `Ok(true)` when updated, `Ok(false)`
    /// when a concurrent higher-counter assertion already won or the row is
    /// gone, and `Err(...)` on storage failure.
    fn update_counter(&self, id: &str, sign_count: u32, last_used: u64) -> Result<bool, String>;
    /// Store a pending challenge and drop expired ones. There are at most
    /// [`MAX_PENDING_CHALLENGES`] of each kind, so registrations cannot push
    /// out sign-ins, and [`MAX_PENDING_REGISTRATIONS_PER_USER`] for one user.
    /// The challenges that expire first make room.
    fn put_challenge(&self, challenge: &PasskeyChallenge, now_unix_secs: u64)
        -> Result<(), String>;
    fn take_challenge(
        &self,
        challenge: &str,
        kind: ChallengeKind,
        now_unix_secs: u64,
    ) -> Result<Option<PasskeyChallenge>, String>;
}

pub struct InMemoryPasskeyBackend {
    keys: Mutex<HashMap<String, Passkey>>,
    challenges: Mutex<HashMap<String, PasskeyChallenge>>,
}

impl Default for InMemoryPasskeyBackend {
    fn default() -> Self {
        Self {
            keys: Mutex::new(HashMap::new()),
            challenges: Mutex::new(HashMap::new()),
        }
    }
}

impl PasskeyBackend for InMemoryPasskeyBackend {
    fn put(&self, p: &Passkey) -> Result<(), String> {
        let mut keys = self
            .keys
            .lock()
            .map_err(|e| format!("mutex poisoned: {e}"))?;
        if keys.get(&p.id).is_some_and(|k| k.user_id != p.user_id) {
            return Err(CREDENTIAL_TAKEN.into());
        }
        let others = |k: &&Passkey| k.user_id == p.user_id && k.id != p.id;
        if keys.values().filter(others).count() >= MAX_PASSKEYS_PER_USER {
            return Err(TOO_MANY_PASSKEYS.into());
        }
        keys.insert(p.id.clone(), p.clone());
        Ok(())
    }
    fn get(&self, id: &str) -> Result<Option<Passkey>, String> {
        let keys = self
            .keys
            .lock()
            .map_err(|e| format!("mutex poisoned: {e}"))?;
        Ok(keys.get(id).cloned())
    }
    fn list_for_user(&self, user_id: &str) -> Vec<Passkey> {
        self.keys
            .lock()
            .unwrap()
            .values()
            .filter(|k| k.user_id == user_id)
            .cloned()
            .collect()
    }
    fn delete(&self, id: &str) -> bool {
        self.keys.lock().unwrap().remove(id).is_some()
    }
    fn delete_for_user(&self, user_id: &str) -> Result<usize, String> {
        let mut keys = self
            .keys
            .lock()
            .map_err(|e| format!("mutex poisoned: {e}"))?;
        let before = keys.len();
        keys.retain(|_, k| k.user_id != user_id);
        Ok(before - keys.len())
    }
    fn update_counter(&self, id: &str, sign_count: u32, last_used: u64) -> Result<bool, String> {
        let mut keys = self
            .keys
            .lock()
            .map_err(|e| format!("mutex poisoned: {e}"))?;
        let Some(k) = keys.get_mut(id) else {
            return Ok(false);
        };
        if k.sign_count > 0 && sign_count <= k.sign_count {
            return Ok(false);
        }
        k.sign_count = sign_count;
        k.last_used_at = Some(last_used);
        Ok(true)
    }
    fn put_challenge(
        &self,
        challenge: &PasskeyChallenge,
        now_unix_secs: u64,
    ) -> Result<(), String> {
        let mut map = self
            .challenges
            .lock()
            .map_err(|e| format!("mutex poisoned: {e}"))?;
        map.retain(|_, c| c.expires_at > now_unix_secs);
        let make_room = |map: &mut HashMap<String, PasskeyChallenge>,
                         cap: usize,
                         counts: &dyn Fn(&PasskeyChallenge) -> bool| {
            while map.values().filter(|c| counts(c)).count() >= cap {
                let oldest = map
                    .iter()
                    .filter(|(_, c)| counts(c))
                    .min_by_key(|(_, c)| c.expires_at)
                    .map(|(k, _)| k.clone());
                match oldest {
                    Some(oldest) => map.remove(&oldest),
                    None => break,
                };
            }
        };
        if challenge.kind == ChallengeKind::Registration {
            make_room(&mut map, MAX_PENDING_REGISTRATIONS_PER_USER, &|c| {
                c.kind == challenge.kind && c.user_id == challenge.user_id
            });
        }
        make_room(&mut map, MAX_PENDING_CHALLENGES, &|c| {
            c.kind == challenge.kind
        });
        map.insert(challenge.challenge.clone(), challenge.clone());
        Ok(())
    }
    fn take_challenge(
        &self,
        challenge: &str,
        kind: ChallengeKind,
        now_unix_secs: u64,
    ) -> Result<Option<PasskeyChallenge>, String> {
        let mut map = self
            .challenges
            .lock()
            .map_err(|e| format!("mutex poisoned: {e}"))?;
        let Some(entry) = map.remove(challenge) else {
            return Ok(None);
        };
        if entry.expires_at <= now_unix_secs || entry.kind != kind {
            return Ok(None);
        }
        Ok(Some(entry))
    }
}

pub struct PasskeyStore {
    backend: Box<dyn PasskeyBackend>,
}

impl Default for PasskeyStore {
    fn default() -> Self {
        Self::new()
    }
}

impl PasskeyStore {
    pub fn new() -> Self {
        Self::with_backend(Box::new(InMemoryPasskeyBackend::default()))
    }
    pub fn with_backend(backend: Box<dyn PasskeyBackend>) -> Self {
        Self { backend }
    }

    /// Mint a fresh challenge — called by `/api/auth/passkey/register/begin`
    /// and `/api/auth/passkey/login/begin`. Returns the base64url
    /// challenge bytes for the frontend to pass to the authenticator.
    pub fn mint_challenge(&self, user_id: String, kind: ChallengeKind) -> Result<String, String> {
        use rand::RngCore;
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        let challenge = base64_url(bytes);
        let now = now_secs();
        let expires_at = now + 5 * 60;
        self.backend.put_challenge(
            &PasskeyChallenge {
                challenge: challenge.clone(),
                user_id,
                kind,
                expires_at,
            },
            now,
        )?;
        Ok(challenge)
    }

    /// Take + validate a stored challenge. Returns `Ok(Some(record))` iff the
    /// challenge exists, hasn't expired, and matches `kind`; `Ok(None)` for a
    /// miss / expiry / kind mismatch; `Err(...)` on storage failure.
    pub fn take_challenge(
        &self,
        challenge: &str,
        kind: ChallengeKind,
    ) -> Result<Option<PasskeyChallenge>, String> {
        self.backend.take_challenge(challenge, kind, now_secs())
    }

    pub fn store_passkey(&self, passkey: Passkey) -> Result<(), String> {
        self.backend.put(&passkey)
    }

    pub fn get_passkey(&self, id: &str) -> Result<Option<Passkey>, String> {
        self.backend.get(id)
    }

    pub fn list_for_user(&self, user_id: &str) -> Vec<Passkey> {
        self.backend.list_for_user(user_id)
    }

    pub fn delete(&self, id: &str) -> bool {
        self.backend.delete(id)
    }

    pub fn delete_for_user(&self, user_id: &str) -> Result<usize, String> {
        self.backend.delete_for_user(user_id)
    }

    pub fn record_use(&self, id: &str, new_count: u32) -> Result<bool, String> {
        self.backend.update_counter(id, new_count, now_secs())
    }
}

// ---------------------------------------------------------------------------
// Verification
// ---------------------------------------------------------------------------

/// Inputs the frontend posts after `navigator.credentials.get()` completes.
#[derive(Debug, Clone)]
pub struct AssertionInput<'a> {
    pub credential_id: &'a str,
    pub authenticator_data: &'a [u8],
    pub client_data_json: &'a [u8],
    pub signature: &'a [u8],
    /// Optional userHandle — present for discoverable credentials.
    pub user_handle: Option<&'a [u8]>,
}

/// Errors that can occur during assertion verification. We return
/// distinct variants so test/log paths can pinpoint failures, but
/// the HTTP layer collapses them to a single 401 to avoid oracle
/// leaks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebauthnError {
    UnknownCredential,
    BadClientData,
    WrongType,
    ChallengeMismatch,
    OriginMismatch,
    RpIdMismatch,
    AuthenticatorDataTooShort,
    UserNotPresent,
    SignatureMismatch,
    UnsupportedAlg,
    CounterRegression,
    /// Registration only: attestationObject was malformed or used
    /// an unsupported attestation format. We accept `none` (the
    /// passkey default) — `packed`, `tpm`, `android-key`, etc. are
    /// rejected because verifying them needs a trust-store of
    /// authenticator root CAs we don't ship.
    AttestationFormatUnsupported,
    /// Registration only: the authData byte stream didn't carry the
    /// "attested credential data" flag, or the flagged region
    /// couldn't be parsed (truncated AAGUID / credId length / COSE
    /// public key).
    AttestedCredentialDataMalformed,
    /// Persistent backend failed while updating the passkey counter.
    StorageError,
}

impl std::fmt::Display for WebauthnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::UnknownCredential => "credential not found",
            Self::BadClientData => "clientDataJSON malformed",
            Self::WrongType => "clientData.type mismatch",
            Self::ChallengeMismatch => "challenge mismatch",
            Self::OriginMismatch => "origin mismatch",
            Self::RpIdMismatch => "rpId hash mismatch",
            Self::AuthenticatorDataTooShort => "authenticatorData too short",
            Self::UserNotPresent => "user-presence flag not set",
            Self::SignatureMismatch => "signature verification failed",
            Self::UnsupportedAlg => "credential alg not supported (need ES256 or Ed25519)",
            Self::CounterRegression => "sign counter regressed — possible cloned credential",
            Self::AttestationFormatUnsupported => {
                "attestation format unsupported (pylon accepts only `none`)"
            }
            Self::AttestedCredentialDataMalformed => "attested credential data malformed",
            Self::StorageError => "temporary storage error",
        })
    }
}

/// Verify an assertion against a stored passkey. Updates the sign
/// counter on success. The `expected_origin` and `expected_rp_id`
/// are typically `https://yourapp.com` and `yourapp.com`.
///
/// `expected_user_id` — when set, the credential MUST belong to that
/// user. Pass `None` for discoverable-credential ("usernameless")
/// flows where the user is identified by the credential. Pass
/// `Some(user_id)` for "you claim to be Alice — prove it" flows
/// (this is the defense against a credential from user A being
/// presented as user B during a higher-stakes second-factor step).
pub fn verify_assertion(
    store: &PasskeyStore,
    input: &AssertionInput,
    expected_origin: &str,
    expected_rp_id: &str,
    expected_user_id: Option<&str>,
) -> Result<Passkey, WebauthnError> {
    let stored = store
        .get_passkey(input.credential_id)
        .map_err(|_| WebauthnError::StorageError)?
        .ok_or(WebauthnError::UnknownCredential)?;
    if let Some(uid) = expected_user_id {
        if stored.user_id != uid {
            return Err(WebauthnError::UnknownCredential);
        }
    }

    // 1. Parse clientDataJSON.
    let client_data: serde_json::Value =
        serde_json::from_slice(input.client_data_json).map_err(|_| WebauthnError::BadClientData)?;
    let kind = client_data
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if kind != "webauthn.get" {
        return Err(WebauthnError::WrongType);
    }
    let challenge_b64 = client_data
        .get("challenge")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let _ = store
        .take_challenge(challenge_b64, ChallengeKind::Assertion)
        .map_err(|_| WebauthnError::StorageError)?
        .ok_or(WebauthnError::ChallengeMismatch)?;
    let origin = client_data
        .get("origin")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if origin != expected_origin {
        return Err(WebauthnError::OriginMismatch);
    }

    // 2. Validate authenticatorData layout.
    if input.authenticator_data.len() < 37 {
        return Err(WebauthnError::AuthenticatorDataTooShort);
    }
    use sha2::{Digest, Sha256};
    let mut rp_id_hash = Sha256::new();
    rp_id_hash.update(expected_rp_id.as_bytes());
    let expected_rp_hash = rp_id_hash.finalize();
    if input.authenticator_data[..32] != expected_rp_hash[..] {
        return Err(WebauthnError::RpIdMismatch);
    }
    let flags = input.authenticator_data[32];
    if flags & 0x01 == 0 {
        return Err(WebauthnError::UserNotPresent);
    }
    let counter = u32::from_be_bytes([
        input.authenticator_data[33],
        input.authenticator_data[34],
        input.authenticator_data[35],
        input.authenticator_data[36],
    ]);
    // Authenticators that don't implement counters always send 0.
    // Only treat regression as an error when the new value is
    // strictly less than the stored value AND the stored value is > 0.
    if stored.sign_count > 0 && counter <= stored.sign_count {
        return Err(WebauthnError::CounterRegression);
    }

    // 3. Compute signature input = authenticatorData || SHA256(clientDataJSON).
    let mut client_data_hash = Sha256::new();
    client_data_hash.update(input.client_data_json);
    let cd_hash = client_data_hash.finalize();
    let mut signing_input = Vec::with_capacity(input.authenticator_data.len() + 32);
    signing_input.extend_from_slice(input.authenticator_data);
    signing_input.extend_from_slice(&cd_hash);

    // 4. Verify signature against the stored COSE_Key public key.
    let alg = cose_key_alg(&stored.public_key).ok_or(WebauthnError::UnsupportedAlg)?;
    match alg {
        -7 => {
            // ES256 = ECDSA P-256 + SHA-256 with ASN.1 (DER) signature
            let raw = cose_es256_xy(&stored.public_key).ok_or(WebauthnError::UnsupportedAlg)?;
            // Reconstruct uncompressed SEC1 point: 0x04 || X || Y.
            let mut spki = Vec::with_capacity(65);
            spki.push(0x04);
            spki.extend_from_slice(&raw.0);
            spki.extend_from_slice(&raw.1);
            let pubkey =
                signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, &spki);
            pubkey
                .verify(&signing_input, input.signature)
                .map_err(|_| WebauthnError::SignatureMismatch)?;
        }
        -8 => {
            // Ed25519 — just X (32 bytes).
            let pubkey_bytes =
                cose_eddsa_x(&stored.public_key).ok_or(WebauthnError::UnsupportedAlg)?;
            let pubkey = signature::UnparsedPublicKey::new(&signature::ED25519, &pubkey_bytes);
            pubkey
                .verify(&signing_input, input.signature)
                .map_err(|_| WebauthnError::SignatureMismatch)?;
        }
        _ => return Err(WebauthnError::UnsupportedAlg),
    }

    match store.record_use(&stored.id, counter) {
        Ok(true) => {}
        Ok(false) => return Err(WebauthnError::CounterRegression),
        Err(_) => return Err(WebauthnError::StorageError),
    }
    let mut updated = stored;
    updated.sign_count = counter;
    Ok(updated)
}

/// Whether the authenticator checked the person (PIN, fingerprint, face), not
/// only that somebody touched it. Call it with authenticator data that
/// [`verify_assertion`] accepted.
pub fn user_verified(authenticator_data: &[u8]) -> bool {
    // Bit 2 of the flags byte after the 32-byte RP id hash.
    authenticator_data
        .get(32)
        .is_some_and(|flags| flags & 0x04 != 0)
}

// ---------------------------------------------------------------------------
// Registration verification
// ---------------------------------------------------------------------------

/// What `verify_registration` returns to the caller. The route
/// handler turns this into a stored `Passkey`. We hand back the
/// raw COSE public key bytes (not just the algorithm) so the same
/// `verify_assertion` code path that does login can re-parse them
/// without a second round-trip to the database.
#[derive(Debug, Clone)]
pub struct RegistrationOutcome {
    /// Base64url-encoded credentialId from the authenticator.
    pub credential_id: String,
    /// COSE_Key bytes ready to stamp into `Passkey.public_key`.
    pub public_key_cose: Vec<u8>,
    /// Initial sign counter — almost always 0 for passkeys (Touch ID
    /// / Face ID don't implement counters; FIDO2 hardware keys do).
    pub sign_count: u32,
    /// Whether the authenticator checked the person, see [`user_verified`].
    pub user_verified: bool,
}

/// Verify a `navigator.credentials.create()` response and extract
/// the credentialId + public key the caller should store in a
/// `Passkey` row.
///
/// Inputs:
///   - `attestation_object`: the raw CBOR bytes returned from the
///     browser (base64url-decoded by the caller).
///   - `client_data_json`: the raw JSON bytes (base64url-decoded by
///     the caller).
///   - `expected_origin`: e.g. `https://app.example.com`. Must
///     match `clientDataJSON.origin` exactly — no scheme/port
///     coercion — to keep the origin gate as strict as the browser's
///     own enforcement.
///   - `expected_rp_id`: the relying-party identifier (e.g.
///     `app.example.com`). Used to verify the SHA-256 hash inside
///     authData and to scope the credential.
///
/// Side effect: consumes the matching Registration challenge from
/// the store (single-use). Returns `Err(ChallengeMismatch)` if no
/// stored challenge matches.
///
/// What we DON'T verify: the attestation signature. Pylon only
/// accepts `fmt = "none"` (the passkey default — Touch ID, Face ID,
/// Windows Hello, 1Password all use it) and refuses any other
/// attestation format. Real attestation verification needs a
/// trust-store of authenticator root CAs (FIDO Metadata Service)
/// that we don't ship today; advertising support for it without
/// the CA store would let an attacker forge an attestation chain.
pub fn verify_registration(
    store: &PasskeyStore,
    client_data_json: &[u8],
    attestation_object: &[u8],
    expected_origin: &str,
    expected_rp_id: &str,
) -> Result<RegistrationOutcome, WebauthnError> {
    // Only `fmt: "none"` is accepted, which is well under 1 KiB. Refuse
    // anything far larger before parsing it.
    if attestation_object.len() > MAX_ATTESTATION_OBJECT_BYTES {
        return Err(WebauthnError::AttestationFormatUnsupported);
    }
    // 1. Parse + validate clientDataJSON.
    let client_data: serde_json::Value =
        serde_json::from_slice(client_data_json).map_err(|_| WebauthnError::BadClientData)?;
    if client_data.get("type").and_then(|v| v.as_str()) != Some("webauthn.create") {
        return Err(WebauthnError::WrongType);
    }
    let origin = client_data
        .get("origin")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if origin != expected_origin {
        return Err(WebauthnError::OriginMismatch);
    }
    let challenge_b64 = client_data
        .get("challenge")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let _ = store
        .take_challenge(challenge_b64, ChallengeKind::Registration)
        .map_err(|_| WebauthnError::StorageError)?
        .ok_or(WebauthnError::ChallengeMismatch)?;

    // 2. Parse attestationObject as a CBOR map.
    let att_map =
        parse_cbor_map(attestation_object).ok_or(WebauthnError::AttestationFormatUnsupported)?;
    let fmt = match att_map.get(&CborKey::S("fmt".into())) {
        Some(CborVal::Text(s)) => s.as_str(),
        _ => return Err(WebauthnError::AttestationFormatUnsupported),
    };
    if fmt != "none" {
        return Err(WebauthnError::AttestationFormatUnsupported);
    }
    let auth_data = match att_map.get(&CborKey::S("authData".into())) {
        Some(CborVal::Bytes(b)) => b.as_slice(),
        _ => return Err(WebauthnError::AttestedCredentialDataMalformed),
    };

    // 3. Validate authData layout.
    if auth_data.len() < 37 {
        return Err(WebauthnError::AuthenticatorDataTooShort);
    }
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(expected_rp_id.as_bytes());
    let expected_rp_hash = hasher.finalize();
    if auth_data[..32] != expected_rp_hash[..] {
        return Err(WebauthnError::RpIdMismatch);
    }
    let flags = auth_data[32];
    // Bit 0 — User Present. Required for every WebAuthn ceremony.
    if flags & 0x01 == 0 {
        return Err(WebauthnError::UserNotPresent);
    }
    // Bit 6 — Attested Credential Data included. The whole point of
    // registration; without it there's no public key to extract.
    if flags & 0x40 == 0 {
        return Err(WebauthnError::AttestedCredentialDataMalformed);
    }
    let sign_count =
        u32::from_be_bytes([auth_data[33], auth_data[34], auth_data[35], auth_data[36]]);

    // 4. Parse attested credential data:
    //    bytes[37..53]  = AAGUID (16 bytes, ignored)
    //    bytes[53..55]  = credentialIdLength (u16 BE)
    //    bytes[55..55+L] = credentialId
    //    bytes[55+L..]  = CBOR-encoded COSE_Key (public key)
    if auth_data.len() < 55 {
        return Err(WebauthnError::AttestedCredentialDataMalformed);
    }
    let cred_id_len = u16::from_be_bytes([auth_data[53], auth_data[54]]) as usize;
    // 32KB cap matches the WebAuthn-3 spec's MAX_CREDENTIAL_ID_LENGTH
    // and avoids honoring an attacker-supplied giant length that
    // would slice past the buffer in a less paranoid impl.
    if cred_id_len == 0 || cred_id_len > 1023 {
        return Err(WebauthnError::AttestedCredentialDataMalformed);
    }
    let cred_id_end = 55 + cred_id_len;
    if auth_data.len() < cred_id_end {
        return Err(WebauthnError::AttestedCredentialDataMalformed);
    }
    let credential_id_bytes = &auth_data[55..cred_id_end];
    let cose_pubkey = &auth_data[cred_id_end..];

    // 5. Sanity check the COSE key advertises an algorithm we can
    //    later verify with. Cheaper to reject here than to let a
    //    registration succeed and then watch every subsequent
    //    assertion fail with UnsupportedAlg.
    let alg = cose_key_alg(cose_pubkey).ok_or(WebauthnError::UnsupportedAlg)?;
    if alg != -7 && alg != -8 {
        return Err(WebauthnError::UnsupportedAlg);
    }
    // And the coordinate extraction must round-trip. Catches a
    // truncated / structurally-wrong COSE map that has the right
    // `alg` field but a missing `x` / `y`.
    match alg {
        -7 => {
            cose_es256_xy(cose_pubkey).ok_or(WebauthnError::UnsupportedAlg)?;
        }
        -8 => {
            cose_eddsa_x(cose_pubkey).ok_or(WebauthnError::UnsupportedAlg)?;
        }
        _ => unreachable!(),
    }

    Ok(RegistrationOutcome {
        credential_id: base64_url(credential_id_bytes),
        public_key_cose: cose_pubkey.to_vec(),
        sign_count,
        user_verified: user_verified(auth_data),
    })
}

// ---------------------------------------------------------------------------
// COSE_Key helpers (RFC 8152) — minimal CBOR
// ---------------------------------------------------------------------------

/// Pull `alg` (-7 ES256 or -8 EdDSA) from a COSE_Key map. Returns
/// None for any other algorithm.
fn cose_key_alg(bytes: &[u8]) -> Option<i64> {
    let map = parse_cbor_map(bytes)?;
    map.get(&CborKey::I(3)).and_then(|v| v.as_i64())
}

fn cose_es256_xy(bytes: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let map = parse_cbor_map(bytes)?;
    let x = map.get(&CborKey::I(-2))?.as_bytes().cloned()?;
    let y = map.get(&CborKey::I(-3))?.as_bytes().cloned()?;
    if x.len() != 32 || y.len() != 32 {
        return None;
    }
    Some((x, y))
}

fn cose_eddsa_x(bytes: &[u8]) -> Option<Vec<u8>> {
    let map = parse_cbor_map(bytes)?;
    let x = map.get(&CborKey::I(-2))?.as_bytes().cloned()?;
    if x.len() != 32 {
        return None;
    }
    Some(x)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum CborKey {
    I(i64),
    S(String),
}

#[derive(Debug, Clone)]
enum CborVal {
    I(i64),
    Bytes(Vec<u8>),
    Text(String),
    Map(HashMap<CborKey, CborVal>),
    Other,
}

impl CborVal {
    fn as_i64(&self) -> Option<i64> {
        if let CborVal::I(n) = self {
            Some(*n)
        } else {
            None
        }
    }
    fn as_bytes(&self) -> Option<&Vec<u8>> {
        if let CborVal::Bytes(b) = self {
            Some(b)
        } else {
            None
        }
    }
}

/// Parse a CBOR major-type-5 map into a Rust HashMap. Sufficient
/// for COSE_Key (which is a small map of int/text keys to int/bytes
/// values). Doesn't try to be a full CBOR decoder.
fn parse_cbor_map(bytes: &[u8]) -> Option<HashMap<CborKey, CborVal>> {
    let mut p = CborParser { bytes, pos: 0 };
    let val = p.read_value()?;
    if let CborVal::Map(m) = val {
        Some(m)
    } else {
        None
    }
}

/// Most challenges held at once (about 1.5 MB). See `mint_challenge`.
pub const MAX_PENDING_CHALLENGES: usize = 10_000;

/// Largest attestation object `verify_registration` parses.
const MAX_ATTESTATION_OBJECT_BYTES: usize = 16 * 1024;

/// How deep CBOR containers may nest. An attestation object nests about
/// three levels (attStmt → x5c → certificate bytes); a COSE key one.
const MAX_CBOR_DEPTH: usize = 16;

struct CborParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> CborParser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    /// Take the next `n` bytes. Uses `checked_add` against the
    /// current cursor so a CBOR-declared length near `usize::MAX`
    /// can't wrap around past `bytes.len()` — pre-fix an
    /// attacker-supplied 8-byte length close to u64::MAX would
    /// overflow `self.pos + n` and pass the bounds check on
    /// 64-bit hosts. Returns None on overflow OR on insufficient
    /// remaining bytes.
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        if end > self.bytes.len() {
            return None;
        }
        let s = &self.bytes[self.pos..end];
        self.pos = end;
        Some(s)
    }
    fn read_u8(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    /// Read a CBOR length/value combo. Returns the integer value
    /// regardless of whether it came from the initial byte (0..=23)
    /// or the following 1/2/4/8 bytes.
    fn read_arg(&mut self, additional: u8) -> Option<u64> {
        match additional {
            0..=23 => Some(additional as u64),
            24 => Some(self.read_u8()? as u64),
            25 => {
                let s = self.take(2)?;
                Some(u16::from_be_bytes([s[0], s[1]]) as u64)
            }
            26 => {
                let s = self.take(4)?;
                Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as u64)
            }
            27 => {
                let s = self.take(8)?;
                Some(u64::from_be_bytes([
                    s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
                ]))
            }
            _ => None,
        }
    }

    /// Decode a declared CBOR length and prove the parser has at
    /// least that many bytes remaining BEFORE we allocate against
    /// it. The container-prealloc bug codex flagged: a CBOR map
    /// declaring 2^60 elements would otherwise call
    /// `HashMap::with_capacity(2^60)` on attacker input and OOM
    /// before we ever read a single key. Cap effective prealloc
    /// at `remaining_bytes` since each element needs at least one
    /// byte of header — anything more is a lie.
    fn read_container_len(&mut self, additional: u8) -> Option<usize> {
        let declared = self.read_arg(additional)? as usize;
        let remaining = self.bytes.len().saturating_sub(self.pos);
        if declared > remaining {
            return None;
        }
        Some(declared)
    }

    fn read_value(&mut self) -> Option<CborVal> {
        self.read_value_at(0)
    }

    /// `depth` counts the containers around this value. Past
    /// [`MAX_CBOR_DEPTH`] the input is refused: the parser recurses into
    /// arrays and maps, so unbounded nesting in a request body (one byte
    /// per level) would overflow the thread's stack and abort the server.
    fn read_value_at(&mut self, depth: usize) -> Option<CborVal> {
        if depth > MAX_CBOR_DEPTH {
            return None;
        }
        let head = self.read_u8()?;
        let major = head >> 5;
        let additional = head & 0x1F;
        match major {
            0 => Some(CborVal::I(self.read_arg(additional)? as i64)),
            1 => {
                // Negative int: -1 - n.
                let n = self.read_arg(additional)?;
                Some(CborVal::I(-1 - n as i64))
            }
            2 => {
                let len = self.read_arg(additional)? as usize;
                let s = self.take(len)?.to_vec();
                Some(CborVal::Bytes(s))
            }
            3 => {
                let len = self.read_arg(additional)? as usize;
                let s = self.take(len)?;
                Some(CborVal::Text(std::str::from_utf8(s).ok()?.to_string()))
            }
            4 => {
                // Bounded prealloc — see `read_container_len`.
                let len = self.read_container_len(additional)?;
                let mut arr = Vec::with_capacity(len);
                for _ in 0..len {
                    arr.push(self.read_value_at(depth + 1)?);
                }
                // We don't model arrays — collapse into Other.
                let _ = arr;
                Some(CborVal::Other)
            }
            5 => {
                let len = self.read_container_len(additional)?;
                let mut map = HashMap::with_capacity(len);
                for _ in 0..len {
                    let key_val = self.read_value_at(depth + 1)?;
                    let key = match key_val {
                        CborVal::I(n) => CborKey::I(n),
                        CborVal::Text(s) => CborKey::S(s),
                        _ => return None,
                    };
                    let val = self.read_value_at(depth + 1)?;
                    map.insert(key, val);
                }
                Some(CborVal::Map(map))
            }
            _ => Some(CborVal::Other),
        }
    }
}

fn now_secs() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_verified_reads_its_own_flag() {
        let data = |flags: u8| [&[0u8; 32][..], &[flags, 0, 0, 0, 0]].concat();
        assert!(user_verified(&data(0x05)));
        assert!(!user_verified(&data(0x01)), "only a touch");
        assert!(!user_verified(&[]));
    }

    #[test]
    fn challenge_round_trip() {
        let store = PasskeyStore::new();
        let challenge = store
            .mint_challenge("u-1".into(), ChallengeKind::Registration)
            .unwrap();
        let taken = store
            .take_challenge(&challenge, ChallengeKind::Registration)
            .unwrap()
            .unwrap();
        assert_eq!(taken.user_id, "u-1");
        // Single-use.
        assert!(store
            .take_challenge(&challenge, ChallengeKind::Registration)
            .unwrap()
            .is_none());
    }

    #[test]
    fn challenge_kind_mismatch_rejected() {
        let store = PasskeyStore::new();
        let challenge = store
            .mint_challenge("u-1".into(), ChallengeKind::Registration)
            .unwrap();
        // Posting an Assertion challenge against a Registration
        // record would let an attacker substitute one for the other.
        assert!(store
            .take_challenge(&challenge, ChallengeKind::Assertion)
            .unwrap()
            .is_none());
    }

    #[test]
    fn passkey_storage_round_trip() {
        let store = PasskeyStore::new();
        let p = Passkey {
            id: "cred1".into(),
            user_id: "u-1".into(),
            public_key: vec![],
            sign_count: 0,
            name: "iPhone".into(),
            created_at: 100,
            last_used_at: None,
        };
        store.store_passkey(p.clone()).unwrap();
        assert_eq!(store.get_passkey("cred1").unwrap().unwrap(), p);
        assert_eq!(store.list_for_user("u-1").len(), 1);
        assert!(store.record_use("cred1", 5).unwrap());
        // Lower or equal counter is refused once sign_count > 0.
        assert!(!store.record_use("cred1", 5).unwrap());
        assert!(!store.record_use("cred1", 4).unwrap());
        let after = store.get_passkey("cred1").unwrap().unwrap();
        assert_eq!(after.sign_count, 5);
        assert!(after.last_used_at.is_some());
        assert!(store.delete("cred1"));
        assert!(store.get_passkey("cred1").unwrap().is_none());
    }

    /// Smoke test the CBOR map parser against a hand-rolled COSE_Key
    /// for ES256: kty=2, alg=-7, crv=1, x=<32 bytes>, y=<32 bytes>.
    #[test]
    fn cose_es256_xy_extracts_coords() {
        let mut buf = Vec::new();
        // map of length 5 → major type 5, additional 5 → 0xa5
        buf.push(0xa5);
        // key 1 (kty), value 2
        buf.extend_from_slice(&[0x01, 0x02]);
        // key 3 (alg), value -7 → major 1, arg 6 → 0x26
        buf.extend_from_slice(&[0x03, 0x26]);
        // key -1 (crv), value 1 → key=0x20, value=0x01
        buf.extend_from_slice(&[0x20, 0x01]);
        // key -2 (x), value bytes(32) → key=0x21, header 0x58 0x20, then 32 bytes of 0xAA
        buf.extend_from_slice(&[0x21, 0x58, 0x20]);
        buf.extend_from_slice(&[0xAA; 32]);
        // key -3 (y), value bytes(32)
        buf.extend_from_slice(&[0x22, 0x58, 0x20]);
        buf.extend_from_slice(&[0xBB; 32]);
        let (x, y) = cose_es256_xy(&buf).expect("parse");
        assert_eq!(x, vec![0xAA; 32]);
        assert_eq!(y, vec![0xBB; 32]);
        assert_eq!(cose_key_alg(&buf), Some(-7));
    }

    #[test]
    fn cose_eddsa_extracts_x() {
        let mut buf = Vec::new();
        buf.push(0xa4); // map of 4
        buf.extend_from_slice(&[0x01, 0x01]); // kty=1
        buf.extend_from_slice(&[0x03, 0x27]); // alg=-8
        buf.extend_from_slice(&[0x20, 0x06]); // crv=6 (Ed25519)
        buf.extend_from_slice(&[0x21, 0x58, 0x20]);
        buf.extend_from_slice(&[0xCC; 32]);
        let x = cose_eddsa_x(&buf).expect("parse");
        assert_eq!(x, vec![0xCC; 32]);
        assert_eq!(cose_key_alg(&buf), Some(-8));
    }

    #[test]
    fn assertion_unknown_credential_rejected() {
        let store = PasskeyStore::new();
        let input = AssertionInput {
            credential_id: "missing",
            authenticator_data: &[0u8; 37],
            client_data_json: b"{}",
            signature: &[],
            user_handle: None,
        };
        let err = verify_assertion(&store, &input, "https://app", "app", None).unwrap_err();
        assert_eq!(err, WebauthnError::UnknownCredential);
    }

    /// Build a minimal-but-valid attestationObject CBOR map with
    /// `fmt = "none"` and the given authData. Used by the
    /// registration tests to exercise verify_registration without
    /// needing a real browser/authenticator round-trip.
    fn make_attestation_object(auth_data: &[u8]) -> Vec<u8> {
        let mut buf = Vec::new();
        // CBOR map of 3 entries: fmt, attStmt, authData.
        buf.push(0xa3);
        // "fmt" → "none". Both are text strings.
        buf.push(0x63); // text(3)
        buf.extend_from_slice(b"fmt");
        buf.push(0x64); // text(4)
        buf.extend_from_slice(b"none");
        // "attStmt" → {} (empty map).
        buf.push(0x67); // text(7)
        buf.extend_from_slice(b"attStmt");
        buf.push(0xa0); // map(0)
                        // "authData" → bytes(...).
        buf.push(0x68); // text(8)
        buf.extend_from_slice(b"authData");
        // bytes header.
        let len = auth_data.len();
        if len < 24 {
            buf.push(0x40 | (len as u8));
        } else if len < 256 {
            buf.push(0x58);
            buf.push(len as u8);
        } else if len < 65536 {
            buf.push(0x59);
            buf.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            unimplemented!("authData length doesn't fit u16 in the test helper");
        }
        buf.extend_from_slice(auth_data);
        buf
    }

    /// Build authData for an ES256 passkey registration. Layout:
    /// rpIdHash(32) | flags(1) | signCount(4) | aaguid(16) |
    /// credIdLen(2) | credId | cose_public_key
    fn make_es256_auth_data(rp_id: &str, cred_id: &[u8], flags: u8) -> Vec<u8> {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(rp_id.as_bytes());
        let rp_hash = hasher.finalize();
        let mut auth_data = Vec::new();
        auth_data.extend_from_slice(&rp_hash);
        auth_data.push(flags);
        auth_data.extend_from_slice(&0u32.to_be_bytes()); // sign count
        auth_data.extend_from_slice(&[0u8; 16]); // aaguid
        auth_data.extend_from_slice(&(cred_id.len() as u16).to_be_bytes());
        auth_data.extend_from_slice(cred_id);
        // COSE_Key for ES256: kty=2, alg=-7, crv=1, x, y.
        let mut cose = Vec::new();
        cose.push(0xa5); // map(5)
        cose.extend_from_slice(&[0x01, 0x02]); // kty=2 (EC2)
        cose.extend_from_slice(&[0x03, 0x26]); // alg=-7 (ES256)
        cose.extend_from_slice(&[0x20, 0x01]); // crv=1 (P-256)
        cose.extend_from_slice(&[0x21, 0x58, 0x20]); // x: bytes(32)
        cose.extend_from_slice(&[0x11u8; 32]);
        cose.extend_from_slice(&[0x22, 0x58, 0x20]); // y: bytes(32)
        cose.extend_from_slice(&[0x22u8; 32]);
        auth_data.extend_from_slice(&cose);
        auth_data
    }

    fn make_client_data(challenge: &str, origin: &str, kind: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "type": kind,
            "challenge": challenge,
            "origin": origin,
        }))
        .unwrap()
    }

    #[test]
    fn registration_round_trips_es256_passkey() {
        let store = PasskeyStore::new();
        let challenge = store
            .mint_challenge("u-1".into(), ChallengeKind::Registration)
            .unwrap();
        let auth_data = make_es256_auth_data("app.example.com", b"my-credential-id", 0x01 | 0x40);
        let att = make_attestation_object(&auth_data);
        let client_data =
            make_client_data(&challenge, "https://app.example.com", "webauthn.create");
        let outcome = verify_registration(
            &store,
            &client_data,
            &att,
            "https://app.example.com",
            "app.example.com",
        )
        .expect("registration succeeds");
        assert!(!outcome.credential_id.is_empty());
        // Challenge is consumed — re-using it must fail.
        let err = verify_registration(
            &store,
            &client_data,
            &att,
            "https://app.example.com",
            "app.example.com",
        )
        .unwrap_err();
        assert_eq!(err, WebauthnError::ChallengeMismatch);
    }

    #[test]
    fn registration_rejects_origin_mismatch() {
        let store = PasskeyStore::new();
        let challenge = store
            .mint_challenge("u-1".into(), ChallengeKind::Registration)
            .unwrap();
        let auth_data = make_es256_auth_data("app.example.com", b"cid", 0x01 | 0x40);
        let att = make_attestation_object(&auth_data);
        // clientDataJSON says we're on a phishing site.
        let client_data = make_client_data(&challenge, "https://attacker.com", "webauthn.create");
        let err = verify_registration(
            &store,
            &client_data,
            &att,
            "https://app.example.com",
            "app.example.com",
        )
        .unwrap_err();
        assert_eq!(err, WebauthnError::OriginMismatch);
    }

    #[test]
    fn registration_rejects_wrong_rp_id_hash() {
        let store = PasskeyStore::new();
        let challenge = store
            .mint_challenge("u-1".into(), ChallengeKind::Registration)
            .unwrap();
        // authData was generated for `other.example.com`.
        let auth_data = make_es256_auth_data("other.example.com", b"cid", 0x01 | 0x40);
        let att = make_attestation_object(&auth_data);
        let client_data =
            make_client_data(&challenge, "https://app.example.com", "webauthn.create");
        let err = verify_registration(
            &store,
            &client_data,
            &att,
            "https://app.example.com",
            "app.example.com",
        )
        .unwrap_err();
        assert_eq!(err, WebauthnError::RpIdMismatch);
    }

    #[test]
    fn registration_rejects_missing_user_present_flag() {
        let store = PasskeyStore::new();
        let challenge = store
            .mint_challenge("u-1".into(), ChallengeKind::Registration)
            .unwrap();
        // Flags = 0x40 (AT) only — no user-present bit.
        let auth_data = make_es256_auth_data("app.example.com", b"cid", 0x40);
        let att = make_attestation_object(&auth_data);
        let client_data =
            make_client_data(&challenge, "https://app.example.com", "webauthn.create");
        let err = verify_registration(
            &store,
            &client_data,
            &att,
            "https://app.example.com",
            "app.example.com",
        )
        .unwrap_err();
        assert_eq!(err, WebauthnError::UserNotPresent);
    }

    #[test]
    fn registration_rejects_missing_attested_credential_data_flag() {
        let store = PasskeyStore::new();
        let challenge = store
            .mint_challenge("u-1".into(), ChallengeKind::Registration)
            .unwrap();
        // Only UP flag, no AT flag — authenticator says there's
        // user-presence but no attested credential data attached.
        let auth_data = make_es256_auth_data("app.example.com", b"cid", 0x01);
        let att = make_attestation_object(&auth_data);
        let client_data =
            make_client_data(&challenge, "https://app.example.com", "webauthn.create");
        let err = verify_registration(
            &store,
            &client_data,
            &att,
            "https://app.example.com",
            "app.example.com",
        )
        .unwrap_err();
        assert_eq!(err, WebauthnError::AttestedCredentialDataMalformed);
    }

    #[test]
    fn registration_rejects_non_none_attestation_fmt() {
        let store = PasskeyStore::new();
        let challenge = store
            .mint_challenge("u-1".into(), ChallengeKind::Registration)
            .unwrap();
        let auth_data = make_es256_auth_data("app.example.com", b"cid", 0x01 | 0x40);
        // Hand-roll an attestationObject with fmt="packed" (would
        // require a real attestation chain to verify; we refuse).
        let mut att = Vec::new();
        att.push(0xa3); // map(3)
        att.extend_from_slice(&[0x63]); // text(3)
        att.extend_from_slice(b"fmt");
        att.extend_from_slice(&[0x66]); // text(6)
        att.extend_from_slice(b"packed");
        att.extend_from_slice(&[0x67]); // text(7)
        att.extend_from_slice(b"attStmt");
        att.push(0xa0); // map(0)
        att.extend_from_slice(&[0x68]); // text(8)
        att.extend_from_slice(b"authData");
        att.push(0x59); // bytes, 2-byte length
        att.extend_from_slice(&(auth_data.len() as u16).to_be_bytes());
        att.extend_from_slice(&auth_data);
        let client_data =
            make_client_data(&challenge, "https://app.example.com", "webauthn.create");
        let err = verify_registration(
            &store,
            &client_data,
            &att,
            "https://app.example.com",
            "app.example.com",
        )
        .unwrap_err();
        assert_eq!(err, WebauthnError::AttestationFormatUnsupported);
    }

    #[test]
    fn a_registration_challenge_pushes_out_only_older_ones_of_its_user() {
        let store = PasskeyStore::new();
        let mint = |user: &str, kind| store.mint_challenge(user.into(), kind).unwrap();
        let sign_in = mint("", ChallengeKind::Assertion);
        let bob = mint("bob", ChallengeKind::Registration);
        let alice: Vec<_> = (0..MAX_PENDING_REGISTRATIONS_PER_USER + 3)
            .map(|_| mint("alice", ChallengeKind::Registration))
            .collect();
        let live = |challenge: &str, kind| store.take_challenge(challenge, kind).unwrap().is_some();
        assert!(live(&sign_in, ChallengeKind::Assertion));
        assert!(live(&bob, ChallengeKind::Registration));
        let open = alice
            .iter()
            .filter(|c| live(c, ChallengeKind::Registration))
            .count();
        assert_eq!(open, MAX_PENDING_REGISTRATIONS_PER_USER);
    }

    #[test]
    fn delete_for_user_removes_only_that_users_keys() {
        let store = PasskeyStore::new();
        for (id, user_id) in [("c1", "u-1"), ("c2", "u-1"), ("c3", "u-2")] {
            store
                .store_passkey(Passkey {
                    id: id.into(),
                    user_id: user_id.into(),
                    public_key: vec![1, 2, 3],
                    sign_count: 0,
                    name: id.into(),
                    created_at: 100,
                    last_used_at: None,
                })
                .unwrap();
        }
        assert_eq!(store.delete_for_user("u-1").unwrap(), 2);
        assert!(store.list_for_user("u-1").is_empty());
        assert_eq!(store.list_for_user("u-2").len(), 1);
        assert_eq!(store.delete_for_user("u-1").unwrap(), 0);
    }

    #[test]
    fn pending_challenges_stay_bounded() {
        use std::sync::Arc;
        struct SharedBackend(Arc<InMemoryPasskeyBackend>);
        impl PasskeyBackend for SharedBackend {
            fn put(&self, p: &Passkey) -> Result<(), String> {
                self.0.put(p)
            }
            fn get(&self, id: &str) -> Result<Option<Passkey>, String> {
                self.0.get(id)
            }
            fn list_for_user(&self, user_id: &str) -> Vec<Passkey> {
                self.0.list_for_user(user_id)
            }
            fn delete(&self, id: &str) -> bool {
                self.0.delete(id)
            }
            fn delete_for_user(&self, user_id: &str) -> Result<usize, String> {
                self.0.delete_for_user(user_id)
            }
            fn update_counter(
                &self,
                id: &str,
                sign_count: u32,
                last_used: u64,
            ) -> Result<bool, String> {
                self.0.update_counter(id, sign_count, last_used)
            }
            fn put_challenge(
                &self,
                challenge: &PasskeyChallenge,
                now_unix_secs: u64,
            ) -> Result<(), String> {
                self.0.put_challenge(challenge, now_unix_secs)
            }
            fn take_challenge(
                &self,
                challenge: &str,
                kind: ChallengeKind,
                now_unix_secs: u64,
            ) -> Result<Option<PasskeyChallenge>, String> {
                self.0.take_challenge(challenge, kind, now_unix_secs)
            }
        }
        let backend = Arc::new(InMemoryPasskeyBackend::default());
        let store = PasskeyStore::with_backend(Box::new(SharedBackend(backend.clone())));
        for _ in 0..MAX_PENDING_CHALLENGES + 500 {
            store
                .mint_challenge(String::new(), ChallengeKind::Assertion)
                .unwrap();
        }
        assert!(backend.challenges.lock().unwrap().len() <= MAX_PENDING_CHALLENGES);
        // The newest still works.
        let last = store
            .mint_challenge("u".into(), ChallengeKind::Assertion)
            .unwrap();
        assert!(store
            .take_challenge(&last, ChallengeKind::Assertion)
            .unwrap()
            .is_some());
    }

    /// Each 0x81 opens a one-element array, and the parser recursed into
    /// it before checking anything, so a request body of nested arrays
    /// overflowed the stack and killed the server process. Parsed on a
    /// small stack so the overflow is deterministic.
    #[test]
    fn cbor_deep_nesting_is_refused_not_a_stack_overflow() {
        for open in [0x81u8, 0xA1] {
            let mut buf = vec![0xA1, 0x01]; // {1: ...
            for _ in 0..100_000 {
                buf.push(open);
                if open == 0xA1 {
                    buf.push(0x01); // key of each nested map
                }
            }
            buf.push(0x00);
            let parsed = std::thread::Builder::new()
                .stack_size(256 * 1024)
                .spawn(move || parse_cbor_map(&buf).is_none())
                .unwrap()
                .join()
                .expect("the parser must not overflow the stack");
            assert!(parsed, "deep nesting must be refused");
        }
        // A real COSE key nests one level and still parses.
        let mut ok = vec![0xA2, 0x01, 0x02, 0x20, 0x81];
        ok.push(0x01);
        assert!(parse_cbor_map(&ok).is_some());
    }

    #[test]
    fn cbor_huge_declared_length_does_not_oom_or_panic() {
        // attacker-supplied CBOR map declaring 2^60 entries.
        // Pre-fix `Vec::with_capacity(2^60)` would OOM or panic on
        // 64-bit hosts. Bounded prealloc + remaining-byte check
        // makes the parser refuse the input cleanly.
        //
        // Encoding: byte 0xBB is "map with 8-byte length", then
        // eight bytes of 0xFF for ~u64::MAX entries. No further
        // data — the parser must reject without trying to allocate.
        let mut buf = Vec::new();
        buf.push(0xBB);
        buf.extend_from_slice(&[0xFFu8; 8]);
        // Should return None instead of allocating gigabytes.
        assert!(parse_cbor_map(&buf).is_none());
    }

    #[test]
    fn cbor_take_does_not_overflow_pos() {
        // CBOR bytes-major-type-2 with 8-byte length close to
        // usize::MAX. Pre-fix `self.pos + n` would wrap and the
        // resulting end < bytes.len() would let the slice succeed
        // on a poisoned range. After `checked_add`, the take()
        // returns None and read_value bubbles None up.
        let mut buf = Vec::new();
        buf.push(0x5B); // bytes, 8-byte length
        buf.extend_from_slice(&[0xFFu8; 8]); // declared len ~u64::MAX
                                             // No actual byte payload.
        let mut p = CborParser {
            bytes: &buf,
            pos: 0,
        };
        assert!(p.read_value().is_none());
    }

    #[test]
    fn registration_consumed_challenge_cannot_replay() {
        // Same challenge used twice — second attempt must fail
        // because mint_challenge → take_challenge is single-use.
        let store = PasskeyStore::new();
        let challenge = store
            .mint_challenge("u-1".into(), ChallengeKind::Registration)
            .unwrap();
        let auth_data = make_es256_auth_data("app.example.com", b"cid", 0x01 | 0x40);
        let att = make_attestation_object(&auth_data);
        let client_data =
            make_client_data(&challenge, "https://app.example.com", "webauthn.create");
        verify_registration(
            &store,
            &client_data,
            &att,
            "https://app.example.com",
            "app.example.com",
        )
        .expect("first use ok");
        let err = verify_registration(
            &store,
            &client_data,
            &att,
            "https://app.example.com",
            "app.example.com",
        )
        .unwrap_err();
        assert_eq!(err, WebauthnError::ChallengeMismatch);
    }

    /// P3-5 (codex Wave-3 review): credential bound to user A
    /// presented as user B must reject. Defense against an attacker
    /// who registered a passkey on their own account then tries to
    /// use it during a second-factor challenge framed as another user.
    #[test]
    fn assertion_user_mismatch_rejected() {
        let store = PasskeyStore::new();
        store
            .store_passkey(Passkey {
                id: "cred1".into(),
                user_id: "alice".into(),
                public_key: vec![],
                sign_count: 0,
                name: "key".into(),
                created_at: 1,
                last_used_at: None,
            })
            .unwrap();
        let input = AssertionInput {
            credential_id: "cred1",
            authenticator_data: &[0u8; 37],
            client_data_json: b"{}",
            signature: &[],
            user_handle: None,
        };
        let err = verify_assertion(&store, &input, "https://app", "app", Some("bob")).unwrap_err();
        assert_eq!(err, WebauthnError::UnknownCredential);
    }

    #[test]
    fn failing_backend_propagates_passkey_and_challenge_errors() {
        struct FailingPasskeyBackend;
        impl PasskeyBackend for FailingPasskeyBackend {
            fn put(&self, _passkey: &Passkey) -> Result<(), String> {
                Err("write failed".into())
            }
            fn get(&self, _id: &str) -> Result<Option<Passkey>, String> {
                Err("read failed".into())
            }
            fn list_for_user(&self, _user_id: &str) -> Vec<Passkey> {
                Vec::new()
            }
            fn delete(&self, _id: &str) -> bool {
                false
            }
            fn delete_for_user(&self, _user_id: &str) -> Result<usize, String> {
                Err("bulk delete failed".into())
            }
            fn update_counter(
                &self,
                _id: &str,
                _sign_count: u32,
                _last_used: u64,
            ) -> Result<bool, String> {
                Err("counter write failed".into())
            }
            fn put_challenge(
                &self,
                _challenge: &PasskeyChallenge,
                _now_unix_secs: u64,
            ) -> Result<(), String> {
                Err("challenge write failed".into())
            }
            fn take_challenge(
                &self,
                _challenge: &str,
                _kind: ChallengeKind,
                _now_unix_secs: u64,
            ) -> Result<Option<PasskeyChallenge>, String> {
                Err("challenge read failed".into())
            }
        }
        let store = PasskeyStore::with_backend(Box::new(FailingPasskeyBackend));
        assert!(store
            .mint_challenge("u-1".into(), ChallengeKind::Registration)
            .is_err());
        assert!(store
            .store_passkey(Passkey {
                id: "c1".into(),
                user_id: "u-1".into(),
                public_key: vec![],
                sign_count: 0,
                name: "k".into(),
                created_at: 1,
                last_used_at: None,
            })
            .is_err());
        assert!(store.record_use("c1", 2).is_err());
        assert!(store.delete_for_user("u-1").is_err());
        assert!(store.get_passkey("c1").is_err());
        assert!(store.take_challenge("c", ChallengeKind::Assertion).is_err());
        let input = AssertionInput {
            credential_id: "c1",
            authenticator_data: &[0u8; 37],
            client_data_json: b"{}",
            signature: &[],
            user_handle: None,
        };
        assert_eq!(
            verify_assertion(&store, &input, "https://app", "app", None).unwrap_err(),
            WebauthnError::StorageError
        );
    }
}
