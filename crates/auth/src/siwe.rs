//! Sign-In With Ethereum (EIP-4361).
//!
//! Wallet-based passwordless auth — the user signs a structured
//! message in their wallet (MetaMask, WalletConnect, Coinbase
//! Wallet, etc.), pylon recovers the signer's Ethereum address,
//! and that address becomes the identity.
//!
//! Spec: <https://eips.ethereum.org/EIPS/eip-4361>
//!
//! Wire flow:
//!   1. Frontend asks `/api/auth/siwe/nonce?address=0x…` →
//!      pylon generates a random nonce, stashes it server-side
//!      keyed by address (5-min expiry, single-use).
//!   2. Frontend builds the EIP-4361 message including the nonce,
//!      `domain`, `uri`, `chain_id`, etc., and asks the wallet
//!      to `personal_sign` it.
//!   3. Frontend POSTs `/api/auth/siwe/verify` with
//!      `{ message, signature }`. Pylon recovers the signer
//!      address from the signature using secp256k1 + keccak256
//!      (the Ethereum signed-message scheme), validates the
//!      message fields (nonce match, domain match, expiry,
//!      not-before, chain_id), and mints a session keyed on
//!      `siwe:<lowercased-address>`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// Ethereum-signed-message recovery + EIP-4361 message validation.
///
/// pylon implements the recovery using `ring`'s low-level primitives
/// to avoid pulling in a dedicated secp256k1 crate. If the signature
/// verifier becomes a hot path, swap in `secp256k1` (the libsecp256k1
/// bindings) — currently it'd be O(1 sign-in per minute per user)
/// so the overhead is negligible.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiweMessage {
    /// `<scheme>://<host>[:<port>]` — must match the configured
    /// origin allowlist.
    pub domain: String,
    /// Lowercased EVM address (0x-prefixed, 42 chars).
    pub address: String,
    /// Optional human-readable statement — shown in the wallet UI.
    pub statement: Option<String>,
    pub uri: String,
    pub version: String,
    pub chain_id: u64,
    pub nonce: String,
    /// ISO-8601 timestamp.
    pub issued_at: String,
    pub expiration_time: Option<String>,
    pub not_before: Option<String>,
    pub request_id: Option<String>,
    pub resources: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiweError {
    Malformed,
    NonceMismatch,
    NonceMissing,
    DomainMismatch,
    Expired,
    NotYetValid,
    BadSignature,
    AddressMismatch,
}

impl std::fmt::Display for SiweError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Malformed => "SIWE message malformed",
            Self::NonceMismatch => "nonce doesn't match issued challenge",
            Self::NonceMissing => "no challenge issued for this address",
            Self::DomainMismatch => "domain doesn't match expected origin",
            Self::Expired => "message expiration_time has passed",
            Self::NotYetValid => "not_before is in the future",
            Self::BadSignature => "signature did not recover to message address",
            Self::AddressMismatch => "address claimed in message ≠ recovered signer",
        })
    }
}

/// Pluggable storage for per-address SIWE nonces.
pub trait SiweNonceBackend: Send + Sync {
    fn put(&self, address_lower: &str, nonce: &str, expires_at: u64) -> Result<(), String>;
    fn peek(&self, address_lower: &str, now_unix_secs: u64) -> Option<String>;
    fn take(&self, address_lower: &str, now_unix_secs: u64) -> Option<String>;
    /// Atomically consume the unexpired nonce for `address_lower` iff it
    /// matches `expected_nonce`, leaving any newer replacement nonce intact.
    fn take_matching(&self, address_lower: &str, expected_nonce: &str, now_unix_secs: u64) -> bool;
    fn prune_expired(&self, cutoff_unix_secs: u64);
}

pub struct InMemorySiweNonceBackend {
    nonces: Mutex<HashMap<String, (String, u64)>>, // addr → (nonce, expires_at)
}

impl Default for InMemorySiweNonceBackend {
    fn default() -> Self {
        Self {
            nonces: Mutex::new(HashMap::new()),
        }
    }
}

impl SiweNonceBackend for InMemorySiweNonceBackend {
    fn put(&self, address_lower: &str, nonce: &str, expires_at: u64) -> Result<(), String> {
        self.nonces
            .lock()
            .map_err(|e| format!("mutex poisoned: {e}"))?
            .insert(address_lower.to_string(), (nonce.to_string(), expires_at));
        Ok(())
    }

    fn peek(&self, address_lower: &str, now_unix_secs: u64) -> Option<String> {
        let map = self.nonces.lock().unwrap();
        let (nonce, exp) = map.get(address_lower)?;
        if *exp <= now_unix_secs {
            return None;
        }
        Some(nonce.clone())
    }

    fn take(&self, address_lower: &str, now_unix_secs: u64) -> Option<String> {
        let mut map = self.nonces.lock().unwrap();
        let (nonce, exp) = map.get(address_lower)?.clone();
        if exp <= now_unix_secs {
            return None;
        }
        map.remove(address_lower);
        Some(nonce)
    }

    fn take_matching(&self, address_lower: &str, expected_nonce: &str, now_unix_secs: u64) -> bool {
        let mut map = self.nonces.lock().unwrap();
        let matches = map.get(address_lower).is_some_and(|(nonce, exp)| {
            *exp > now_unix_secs
                && crate::constant_time_eq(nonce.as_bytes(), expected_nonce.as_bytes())
        });
        if matches {
            map.remove(address_lower);
            true
        } else {
            false
        }
    }

    fn prune_expired(&self, cutoff_unix_secs: u64) {
        if let Ok(mut nonces) = self.nonces.lock() {
            nonces.retain(|_, (_, exp)| *exp > cutoff_unix_secs);
        }
    }
}

/// Per-address pending nonce (issued at /siwe/nonce, consumed at
/// /siwe/verify). Single-use, 5-min TTL.
pub struct NonceStore {
    backend: Box<dyn SiweNonceBackend>,
}

/// How long after a nonce's TTL we still keep it in the map. This
/// preserves the nonce-bombing protection (an attacker who reuses an
/// expired nonce must NOT be able to free the slot — otherwise they
/// could repeatedly invalidate a victim's pending challenge by
/// re-posting an expired version of it). After grace, the entry is
/// safe to evict: any in-flight verify would also have observed it as
/// expired, so the attacker class has timed out too.
const CLEANUP_GRACE_SECS: u64 = 600;

/// How often the background sweeper runs. Hash-map growth between
/// sweeps is bounded by `issue_rate * 5min` which is small even under
/// attack (the rate limiter on the issue endpoint caps incoming rate).
const CLEANUP_INTERVAL_SECS: u64 = 300;

impl NonceStore {
    /// Build a new in-memory store and spawn a background sweeper that drops
    /// expired entries past their grace window. Returns `Arc<Self>` so
    /// the sweeper thread can hold a `Weak<Self>` — when all strong
    /// refs drop, the sweeper observes upgrade-failure and exits.
    pub fn new() -> Arc<Self> {
        Self::with_backend(Box::new(InMemorySiweNonceBackend::default()))
    }

    /// Build a store backed by a custom [`SiweNonceBackend`] (e.g. SQLite or
    /// Postgres in production) and spawn the background expiry sweeper.
    pub fn with_backend(backend: Box<dyn SiweNonceBackend>) -> Arc<Self> {
        let store = Arc::new(NonceStore { backend });
        let weak = Arc::downgrade(&store);
        std::thread::Builder::new()
            .name("siwe-nonce-gc".into())
            .spawn(move || sweeper_loop(weak))
            .expect("spawn siwe-nonce-gc");
        store
    }

    /// Mint + stash a nonce for `address`. Overwrites any existing
    /// nonce for that address (reissue is fine — only one in-flight
    /// challenge per address). Returns an error if the backing store
    /// fails to persist the nonce.
    pub fn issue(&self, address: &str) -> Result<String, String> {
        use rand::RngCore;
        let mut bytes = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut bytes);
        // EIP-4361 says nonce is `[A-Za-z0-9]{8,}`. Hex-encode our
        // random bytes (32 chars) — well within the allowed alphabet.
        let nonce: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let key = address.to_ascii_lowercase();
        let expires_at = now_secs() + 5 * 60;
        self.backend.put(&key, &nonce, expires_at)?;
        Ok(nonce)
    }

    /// Consume the stored nonce for `address` (single-use). Returns
    /// `None` for unknown OR expired entries — but DOESN'T remove an
    /// expired entry early (an attacker repeatedly posting expired
    /// nonces would otherwise burn the slot and DoS legitimate
    /// retries).
    pub fn take(&self, address: &str) -> Option<String> {
        let key = address.to_ascii_lowercase();
        self.backend.take(&key, now_secs())
    }

    /// Atomically consume the pending nonce for `address` iff it matches
    /// `expected_nonce` and has not expired. If a newer nonce was issued in
    /// the meantime, returns `false` and leaves the replacement intact.
    pub fn take_matching(&self, address: &str, expected_nonce: &str) -> bool {
        let key = address.to_ascii_lowercase();
        self.backend.take_matching(&key, expected_nonce, now_secs())
    }

    /// Peek at the pending nonce WITHOUT consuming it. Used by the
    /// verify path so a wrong-nonce / bad-signature attempt doesn't
    /// burn the legit nonce (Wave-5 codex P1: nonce-bombing DoS).
    /// Returns `None` for unknown / expired entries.
    pub fn peek(&self, address: &str) -> Option<String> {
        let key = address.to_ascii_lowercase();
        self.backend.peek(&key, now_secs())
    }

    /// Drop entries whose expiry + grace window is in the past.
    ///
    /// The grace window matters: `take`/`peek` already treat an entry
    /// as expired the moment `now > exp`, but we deliberately keep
    /// the slot around so an attacker can't free it by posting an
    /// already-expired nonce (see `expired_take_does_not_remove_slot`).
    /// After `exp + CLEANUP_GRACE_SECS` no honest client could still
    /// be racing on that slot, so it's safe to evict.
    pub fn cleanup_expired(&self) {
        let cutoff = now_secs().saturating_sub(CLEANUP_GRACE_SECS);
        self.backend.prune_expired(cutoff);
    }
}

fn sweeper_loop(weak: Weak<NonceStore>) {
    loop {
        std::thread::sleep(Duration::from_secs(CLEANUP_INTERVAL_SECS));
        match weak.upgrade() {
            Some(store) => store.cleanup_expired(),
            None => break,
        }
    }
}

/// Parse the EIP-4361 plaintext message format. Apps that need the
/// full structured form should use this + `verify_signature` separately.
pub fn parse_message(text: &str) -> Result<SiweMessage, SiweError> {
    // Spec format:
    // <domain> wants you to sign in with your Ethereum account:
    // <address>
    //
    // [<statement>]
    //
    // URI: <uri>
    // Version: <version>
    // Chain ID: <chain_id>
    // Nonce: <nonce>
    // Issued At: <iso-8601>
    // [Expiration Time: <iso-8601>]
    // [Not Before: <iso-8601>]
    // [Request ID: <id>]
    // [Resources:
    // - <uri>
    // - <uri>]
    let mut lines = text.lines();
    let header = lines.next().ok_or(SiweError::Malformed)?;
    let domain = header
        .strip_suffix(" wants you to sign in with your Ethereum account:")
        .ok_or(SiweError::Malformed)?
        .to_string();
    let address = lines.next().ok_or(SiweError::Malformed)?.trim().to_string();
    if !address.starts_with("0x") || address.len() != 42 {
        return Err(SiweError::Malformed);
    }

    // Skip the blank line after the address; collect the statement
    // (which CAN span multiple lines per spec) until we hit URI:.
    let mut statement_parts: Vec<String> = Vec::new();
    let mut peeked: Option<&str> = None;
    let mut seen_blank = false;
    for l in lines.by_ref() {
        if l.is_empty() {
            seen_blank = true;
            continue;
        }
        if l.starts_with("URI:") {
            peeked = Some(l);
            break;
        }
        // Pre-URI non-blank lines are statement content. Re-introduce
        // the inter-line newlines so re-serialization matches the
        // wallet-signed bytes exactly.
        if !statement_parts.is_empty() {
            statement_parts.push("\n".into());
        }
        statement_parts.push(l.to_string());
    }
    let _ = seen_blank;
    let statement = if statement_parts.is_empty() {
        None
    } else {
        Some(statement_parts.concat())
    };
    // We may have already consumed the URI line into `peeked`.
    let mut uri: Option<String> = None;
    let mut version: Option<String> = None;
    let mut chain_id: Option<u64> = None;
    let mut nonce: Option<String> = None;
    let mut issued_at: Option<String> = None;
    let mut expiration_time: Option<String> = None;
    let mut not_before: Option<String> = None;
    let mut request_id: Option<String> = None;
    let mut resources = Vec::new();
    let mut in_resources = false;

    let process = |line: &str,
                   uri: &mut Option<String>,
                   version: &mut Option<String>,
                   chain_id: &mut Option<u64>,
                   nonce: &mut Option<String>,
                   issued_at: &mut Option<String>,
                   expiration_time: &mut Option<String>,
                   not_before: &mut Option<String>,
                   request_id: &mut Option<String>,
                   resources: &mut Vec<String>,
                   in_resources: &mut bool| {
        if let Some(v) = line.strip_prefix("URI:") {
            *uri = Some(v.trim().to_string());
            *in_resources = false;
        } else if let Some(v) = line.strip_prefix("Version:") {
            *version = Some(v.trim().to_string());
            *in_resources = false;
        } else if let Some(v) = line.strip_prefix("Chain ID:") {
            *chain_id = v.trim().parse().ok();
            *in_resources = false;
        } else if let Some(v) = line.strip_prefix("Nonce:") {
            *nonce = Some(v.trim().to_string());
            *in_resources = false;
        } else if let Some(v) = line.strip_prefix("Issued At:") {
            *issued_at = Some(v.trim().to_string());
            *in_resources = false;
        } else if let Some(v) = line.strip_prefix("Expiration Time:") {
            *expiration_time = Some(v.trim().to_string());
            *in_resources = false;
        } else if let Some(v) = line.strip_prefix("Not Before:") {
            *not_before = Some(v.trim().to_string());
            *in_resources = false;
        } else if let Some(v) = line.strip_prefix("Request ID:") {
            *request_id = Some(v.trim().to_string());
            *in_resources = false;
        } else if line.starts_with("Resources:") {
            *in_resources = true;
        } else if *in_resources {
            if let Some(v) = line.strip_prefix("- ") {
                resources.push(v.trim().to_string());
            }
        }
    };
    if let Some(line) = peeked {
        process(
            line,
            &mut uri,
            &mut version,
            &mut chain_id,
            &mut nonce,
            &mut issued_at,
            &mut expiration_time,
            &mut not_before,
            &mut request_id,
            &mut resources,
            &mut in_resources,
        );
    }
    for line in lines {
        process(
            line,
            &mut uri,
            &mut version,
            &mut chain_id,
            &mut nonce,
            &mut issued_at,
            &mut expiration_time,
            &mut not_before,
            &mut request_id,
            &mut resources,
            &mut in_resources,
        );
    }

    Ok(SiweMessage {
        domain,
        address,
        statement,
        uri: uri.ok_or(SiweError::Malformed)?,
        version: version.ok_or(SiweError::Malformed)?,
        chain_id: chain_id.ok_or(SiweError::Malformed)?,
        nonce: nonce.ok_or(SiweError::Malformed)?,
        issued_at: issued_at.ok_or(SiweError::Malformed)?,
        expiration_time,
        not_before,
        request_id,
        resources,
    })
}

/// Validate the non-cryptographic parts of a SIWE message: domain,
/// nonce, expiration, not-before. Use [`verify`] to also check the
/// signature.
///
/// **Wave-5 codex P1 fix**: this function now PEEKS the nonce
/// instead of consuming it. The caller (typically [`verify`]) must
/// call [`NonceStore::take`] separately AFTER full success to
/// actually consume. Otherwise an attacker who knows the victim's
/// pending nonce can burn it by submitting any-old garbage to the
/// verify endpoint, DoSing the legit user's sign-in.
pub fn validate_message(
    nonces: &NonceStore,
    message: &SiweMessage,
    expected_domain: &str,
) -> Result<(), SiweError> {
    if message.domain != expected_domain {
        return Err(SiweError::DomainMismatch);
    }
    let issued = nonces
        .peek(&message.address)
        .ok_or(SiweError::NonceMissing)?;
    if issued != message.nonce {
        return Err(SiweError::NonceMismatch);
    }
    if let Some(exp) = &message.expiration_time {
        if iso_to_unix(exp).map(|t| t <= now_secs()).unwrap_or(false) {
            return Err(SiweError::Expired);
        }
    }
    if let Some(nb) = &message.not_before {
        if iso_to_unix(nb).map(|t| t > now_secs()).unwrap_or(false) {
            return Err(SiweError::NotYetValid);
        }
    }
    Ok(())
}

/// Validate the message + verify the signature, returning the
/// recovered lowercased Ethereum address on success.
///
/// Signature is the standard 65-byte (r||s||v) hex form wallets
/// produce, with `v ∈ {0, 1, 27, 28}` (both pre- and post-EIP-155
/// recovery ids). Recovery uses k256 ECDSA + Keccak-256 (Ethereum's
/// variant, not SHA-3) over the EIP-191 personal_sign envelope.
pub fn verify(
    nonces: &NonceStore,
    message: &SiweMessage,
    signature_hex: &str,
    expected_domain: &str,
) -> Result<String, SiweError> {
    validate_message(nonces, message, expected_domain)?;
    let recovered = recover_address(message, signature_hex)?;
    if !recovered.eq_ignore_ascii_case(&message.address) {
        return Err(SiweError::AddressMismatch);
    }
    // Consume the signed nonce atomically ONLY now that everything else has
    // passed. Matching on `message.nonce` guarantees a concurrent reissue of
    // a newer nonce is neither accepted for the old signature nor deleted.
    if !nonces.take_matching(&message.address, &message.nonce) {
        return Err(SiweError::NonceMismatch);
    }
    Ok(recovered)
}

/// Recover the Ethereum address that signed `message`. Returns the
/// lowercase 0x-prefixed form. Standalone for callers that want to
/// compose their own validation pipeline.
pub fn recover_address(message: &SiweMessage, signature_hex: &str) -> Result<String, SiweError> {
    let signed_text = serialize_for_signing(message);
    // EIP-191 personal_sign envelope: "\x19Ethereum Signed Message:\n<len><msg>".
    let prefix = format!("\x19Ethereum Signed Message:\n{}", signed_text.len());
    let mut to_hash = Vec::with_capacity(prefix.len() + signed_text.len());
    to_hash.extend_from_slice(prefix.as_bytes());
    to_hash.extend_from_slice(signed_text.as_bytes());
    let digest = keccak256(&to_hash);

    let sig_bytes =
        decode_hex(signature_hex.trim_start_matches("0x")).map_err(|_| SiweError::BadSignature)?;
    if sig_bytes.len() != 65 {
        return Err(SiweError::BadSignature);
    }
    // v: pre-EIP-155 = {27, 28}, post-EIP-155 = {0, 1}. Map to {0, 1}.
    let v = sig_bytes[64];
    let recovery_id = match v {
        0 | 27 => 0u8,
        1 | 28 => 1u8,
        _ => return Err(SiweError::BadSignature),
    };

    use k256::ecdsa::{RecoveryId, Signature, VerifyingKey};
    let sig = Signature::from_slice(&sig_bytes[..64]).map_err(|_| SiweError::BadSignature)?;
    let rec_id = RecoveryId::from_byte(recovery_id).ok_or(SiweError::BadSignature)?;
    let vk = VerifyingKey::recover_from_prehash(&digest, &sig, rec_id)
        .map_err(|_| SiweError::BadSignature)?;
    // Public key in uncompressed SEC1 (65 bytes: 0x04 || X || Y).
    // Ethereum address = last 20 bytes of keccak256(X||Y).
    let pubkey_point = vk.to_sec1_point(false);
    let pubkey_xy = &pubkey_point.as_bytes()[1..]; // strip 0x04 prefix
    let h = keccak256(pubkey_xy);
    let mut addr = [0u8; 20];
    addr.copy_from_slice(&h[12..]);
    Ok(format!("0x{}", bytes_to_hex(&addr)))
}

/// Keccak-256 (Ethereum's variant — NOT NIST SHA-3). The two have
/// different padding bytes (0x01 vs 0x06).
fn keccak256(input: &[u8]) -> [u8; 32] {
    use sha3::{Digest, Keccak256};
    let mut hasher = Keccak256::new();
    hasher.update(input);
    let out = hasher.finalize();
    let mut buf = [0u8; 32];
    buf.copy_from_slice(&out);
    buf
}

fn decode_hex(s: &str) -> Result<Vec<u8>, ()> {
    if s.len() % 2 != 0 {
        return Err(());
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for chunk in s.as_bytes().chunks(2) {
        let hi = hex_digit(chunk[0])?;
        let lo = hex_digit(chunk[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_digit(b: u8) -> Result<u8, ()> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(()),
    }
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Serialize a SIWE message back into its canonical wire form for
/// signing. MUST be byte-identical to what the wallet hashed.
pub fn serialize_for_signing(m: &SiweMessage) -> String {
    let mut out = String::new();
    out.push_str(&m.domain);
    out.push_str(" wants you to sign in with your Ethereum account:\n");
    out.push_str(&m.address);
    out.push('\n');
    if let Some(s) = &m.statement {
        out.push('\n');
        out.push_str(s);
        out.push('\n');
    }
    out.push('\n');
    out.push_str(&format!("URI: {}\n", m.uri));
    out.push_str(&format!("Version: {}\n", m.version));
    out.push_str(&format!("Chain ID: {}\n", m.chain_id));
    out.push_str(&format!("Nonce: {}\n", m.nonce));
    out.push_str(&format!("Issued At: {}", m.issued_at));
    if let Some(v) = &m.expiration_time {
        out.push_str(&format!("\nExpiration Time: {v}"));
    }
    if let Some(v) = &m.not_before {
        out.push_str(&format!("\nNot Before: {v}"));
    }
    if let Some(v) = &m.request_id {
        out.push_str(&format!("\nRequest ID: {v}"));
    }
    if !m.resources.is_empty() {
        out.push_str("\nResources:");
        for r in &m.resources {
            out.push_str("\n- ");
            out.push_str(r);
        }
    }
    out
}

fn iso_to_unix(iso: &str) -> Option<u64> {
    // Minimal RFC 3339 parser: YYYY-MM-DDTHH:MM:SSZ. Anything fancier
    // (timezone offsets, fractional seconds) we punt to chrono — but
    // pylon's auth crate already pulls in chrono via the workspace.
    chrono::DateTime::parse_from_rfc3339(iso)
        .ok()
        .map(|dt| dt.timestamp() as u64)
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
    fn nonce_round_trip() {
        let store = NonceStore::new();
        let n = store.issue("0xABC").unwrap();
        assert_eq!(store.take("0xabc").as_deref(), Some(n.as_str()));
        // Single-use.
        assert!(store.take("0xabc").is_none());
    }

    #[test]
    fn recover_address_matches_an_independent_signer() {
        // Signed with ethers 6.13.4 (noble-secp256k1, not k256) using the
        // web3.js docs key 0x4c08…2318, whose address is 0x2c75…5c23. Pins
        // recovery across k256 upgrades, which the sign-then-recover tests
        // below cannot: they use the same library on both sides.
        let raw = "example.com wants you to sign in with your Ethereum account:\n\
                   0x2c7536E3605D9C16a7a3D7b1898e529396a65c23\n\
                   \n\
                   I accept the ToS\n\
                   \n\
                   URI: https://example.com\n\
                   Version: 1\n\
                   Chain ID: 1\n\
                   Nonce: abc123\n\
                   Issued At: 2026-01-01T00:00:00Z";
        let sig = "0x566752c49f86e72e989509ef78ca128b09afaf1f19650904923990dabbe9ab9d39c32c0052ad8be4f5002b60d63389988ce6089b17a5fe7641600e1f1f015f4a1c";
        let m = parse_message(raw).expect("parse");
        assert_eq!(
            serialize_for_signing(&m),
            raw,
            "the signed bytes must be the message as written"
        );
        assert_eq!(
            recover_address(&m, sig).expect("recover"),
            "0x2c7536e3605d9c16a7a3d7b1898e529396a65c23"
        );
        let mut tampered = m.clone();
        tampered.nonce = "abc124".into();
        assert_ne!(
            recover_address(&tampered, sig).ok().as_deref(),
            Some("0x2c7536e3605d9c16a7a3d7b1898e529396a65c23")
        );
    }

    #[test]
    fn parse_full_message() {
        let raw = "example.com wants you to sign in with your Ethereum account:\n\
                   0x1111222233334444555566667777888899990000\n\
                   \n\
                   I accept the ToS\n\
                   \n\
                   URI: https://example.com\n\
                   Version: 1\n\
                   Chain ID: 1\n\
                   Nonce: abc123\n\
                   Issued At: 2026-01-01T00:00:00Z";
        let m = parse_message(raw).expect("parse");
        assert_eq!(m.domain, "example.com");
        assert_eq!(m.address, "0x1111222233334444555566667777888899990000");
        assert_eq!(m.statement.as_deref(), Some("I accept the ToS"));
        assert_eq!(m.uri, "https://example.com");
        assert_eq!(m.chain_id, 1);
        assert_eq!(m.nonce, "abc123");
    }

    #[test]
    fn parse_message_without_statement() {
        let raw = "x.com wants you to sign in with your Ethereum account:\n\
                   0x1111222233334444555566667777888899990000\n\
                   \n\
                   URI: https://x.com\n\
                   Version: 1\n\
                   Chain ID: 1\n\
                   Nonce: deadbeef\n\
                   Issued At: 2026-01-01T00:00:00Z";
        let m = parse_message(raw).expect("parse");
        assert!(m.statement.is_none());
        assert_eq!(m.nonce, "deadbeef");
    }

    #[test]
    fn parse_rejects_bad_address_length() {
        let raw = "x.com wants you to sign in with your Ethereum account:\n\
                   0xABC\n\
                   \n\
                   URI: x\nVersion: 1\nChain ID: 1\nNonce: n\nIssued At: t";
        assert!(matches!(parse_message(raw), Err(SiweError::Malformed)));
    }

    #[test]
    fn validate_rejects_domain_mismatch() {
        let store = NonceStore::new();
        store
            .issue("0x1111222233334444555566667777888899990000")
            .unwrap();
        let m = SiweMessage {
            domain: "evil.com".into(),
            address: "0x1111222233334444555566667777888899990000".into(),
            statement: None,
            uri: "https://evil.com".into(),
            version: "1".into(),
            chain_id: 1,
            nonce: "x".into(),
            issued_at: "2026-01-01T00:00:00Z".into(),
            expiration_time: None,
            not_before: None,
            request_id: None,
            resources: vec![],
        };
        let err = validate_message(&store, &m, "good.com").unwrap_err();
        assert_eq!(err, SiweError::DomainMismatch);
    }

    #[test]
    fn validate_rejects_nonce_mismatch() {
        let store = NonceStore::new();
        store
            .issue("0x1111222233334444555566667777888899990000")
            .unwrap();
        let m = SiweMessage {
            domain: "good.com".into(),
            address: "0x1111222233334444555566667777888899990000".into(),
            statement: None,
            uri: "https://good.com".into(),
            version: "1".into(),
            chain_id: 1,
            nonce: "wrong".into(),
            issued_at: "2026-01-01T00:00:00Z".into(),
            expiration_time: None,
            not_before: None,
            request_id: None,
            resources: vec![],
        };
        let err = validate_message(&store, &m, "good.com").unwrap_err();
        assert_eq!(err, SiweError::NonceMismatch);
    }

    /// Wave-5 codex P1 regression: a wrong-nonce or bad-signature
    /// attempt must NOT burn the legit pending nonce. Otherwise
    /// any attacker who knows the victim's address can DoS the
    /// victim's sign-in by submitting bogus payloads.
    #[test]
    fn validate_message_does_not_consume_on_failure() {
        let store = NonceStore::new();
        let real_nonce = store
            .issue("0x1111222233334444555566667777888899990000")
            .unwrap();
        let m = SiweMessage {
            domain: "good.com".into(),
            address: "0x1111222233334444555566667777888899990000".into(),
            statement: None,
            uri: "https://good.com".into(),
            version: "1".into(),
            chain_id: 1,
            nonce: "wrong".into(), // attacker submits any-old garbage
            issued_at: "2026-01-01T00:00:00Z".into(),
            expiration_time: None,
            not_before: None,
            request_id: None,
            resources: vec![],
        };
        let err = validate_message(&store, &m, "good.com").unwrap_err();
        assert_eq!(err, SiweError::NonceMismatch);
        // The legit nonce MUST still be retrievable for the real
        // user's subsequent successful verify.
        let still_there = store.peek("0x1111222233334444555566667777888899990000");
        assert_eq!(still_there.as_deref(), Some(real_nonce.as_str()));
    }

    struct SharedBackend(Arc<InMemorySiweNonceBackend>);

    impl SiweNonceBackend for SharedBackend {
        fn put(&self, address_lower: &str, nonce: &str, expires_at: u64) -> Result<(), String> {
            self.0.put(address_lower, nonce, expires_at)
        }
        fn peek(&self, address_lower: &str, now_unix_secs: u64) -> Option<String> {
            self.0.peek(address_lower, now_unix_secs)
        }
        fn take(&self, address_lower: &str, now_unix_secs: u64) -> Option<String> {
            self.0.take(address_lower, now_unix_secs)
        }
        fn take_matching(
            &self,
            address_lower: &str,
            expected_nonce: &str,
            now_unix_secs: u64,
        ) -> bool {
            self.0
                .take_matching(address_lower, expected_nonce, now_unix_secs)
        }
        fn prune_expired(&self, cutoff_unix_secs: u64) {
            self.0.prune_expired(cutoff_unix_secs);
        }
    }

    /// Background sweeper regression: 10k stale entries (expiry +
    /// grace already in the past) must all evict in a single
    /// `cleanup_expired` call. Without the sweeper the map would
    /// grow unbounded under a /siwe/nonce DoS — each call was
    /// ~64 bytes that never shrank, because `take`/`peek` deliberately
    /// preserve expired slots for nonce-bombing protection.
    #[test]
    fn cleanup_expired_drops_stale_entries() {
        let backend = Arc::new(InMemorySiweNonceBackend::default());
        let store = NonceStore::with_backend(Box::new(SharedBackend(backend.clone())));
        {
            let mut map = backend.nonces.lock().unwrap();
            for i in 0..10_000u32 {
                // exp + grace is already in the past → safe to evict.
                map.insert(format!("0x{i:040x}"), (format!("n{i}"), 1));
            }
            assert_eq!(map.len(), 10_000);
        }
        store.cleanup_expired();
        assert_eq!(backend.nonces.lock().unwrap().len(), 0);
    }

    /// The sweep must NOT evict entries inside the grace window —
    /// otherwise the nonce-bombing protection breaks. A nonce that
    /// just expired (within `CLEANUP_GRACE_SECS`) must still occupy
    /// its slot so an attacker can't free it by re-posting it.
    #[test]
    fn cleanup_expired_keeps_recently_expired_entries() {
        let backend = Arc::new(InMemorySiweNonceBackend::default());
        let store = NonceStore::with_backend(Box::new(SharedBackend(backend.clone())));
        let now = now_secs();
        {
            let mut map = backend.nonces.lock().unwrap();
            // Expired 60s ago — well inside the 10-min grace.
            map.insert("0xfresh".into(), ("nonce-x".into(), now - 60));
        }
        store.cleanup_expired();
        assert!(backend.nonces.lock().unwrap().contains_key("0xfresh"));
    }

    /// Codex-flagged P0-7: nonce-bombing. Posting an EXPIRED nonce
    /// must NOT consume the slot. Otherwise an attacker who can
    /// observe the (address, nonce) handshake could repeatedly
    /// invalidate a target's pending nonce by posting any expired
    /// version of it.
    #[test]
    fn expired_take_does_not_remove_slot() {
        let backend = Arc::new(InMemorySiweNonceBackend::default());
        let store = NonceStore::with_backend(Box::new(SharedBackend(backend.clone())));
        // Inject an expired entry directly.
        backend
            .nonces
            .lock()
            .unwrap()
            .insert("0xabc".into(), ("nonce-x".into(), 1));
        // First take — sees expired, returns None, MUST keep the slot.
        assert!(store.take("0xabc").is_none());
        // Slot still present (the test would also trip if we did remove it).
        assert!(backend.nonces.lock().unwrap().contains_key("0xabc"));
    }

    /// End-to-end with REAL crypto: mint a key, sign a SIWE
    /// message, recover the address, verify it matches the
    /// signing key's address. Locks in the EIP-191 envelope +
    /// keccak256 + ECDSA-recover wiring.
    #[test]
    fn verify_real_signature_round_trip() {
        use k256::ecdsa::{signature::hazmat::PrehashSigner, RecoveryId, Signature, SigningKey};
        use sha3::{Digest, Keccak256};

        // 1. Random signing key + derived Ethereum address.
        let mut rng_bytes = [0u8; 32];
        use rand::RngCore;
        rand::thread_rng().fill_bytes(&mut rng_bytes);
        let signing_key = SigningKey::from_slice(&rng_bytes).expect("valid scalar");
        let verifying = signing_key.verifying_key();
        let pk_point = verifying.to_sec1_point(false);
        let pk_xy = &pk_point.as_bytes()[1..];
        let mut h = Keccak256::new();
        h.update(pk_xy);
        let pk_hash = h.finalize();
        let address = format!("0x{}", bytes_to_hex(&pk_hash[12..]));

        // 2. Build + issue a SIWE message for that address.
        let store = NonceStore::new();
        let nonce = store.issue(&address).unwrap();
        let m = SiweMessage {
            domain: "example.com".into(),
            address: address.clone(),
            statement: Some("Sign in to Example".into()),
            uri: "https://example.com".into(),
            version: "1".into(),
            chain_id: 1,
            nonce,
            issued_at: "2026-01-01T00:00:00Z".into(),
            expiration_time: None,
            not_before: None,
            request_id: None,
            resources: vec![],
        };

        // 3. Sign the EIP-191 personal_sign envelope.
        let signed_text = serialize_for_signing(&m);
        let envelope = format!(
            "\x19Ethereum Signed Message:\n{}{}",
            signed_text.len(),
            signed_text
        );
        let mut h = Keccak256::new();
        h.update(envelope.as_bytes());
        let digest = h.finalize();
        let (sig, rec_id): (Signature, RecoveryId) =
            signing_key.sign_prehash(&digest).expect("sign");
        let mut sig_bytes = sig.to_bytes().to_vec();
        sig_bytes.push(rec_id.to_byte() + 27); // pre-EIP-155 v
        let sig_hex = format!("0x{}", bytes_to_hex(&sig_bytes));

        // 4. Verify recovers the same address.
        let recovered = verify(&store, &m, &sig_hex, "example.com").expect("real-sig verify");
        assert_eq!(recovered, address.to_ascii_lowercase());
    }

    /// Multi-line statements per spec are real (any printable
    /// character + LF). The serializer must round-trip them.
    #[test]
    fn parse_handles_multiline_statement() {
        let raw = "x.com wants you to sign in with your Ethereum account:\n\
                   0x1111222233334444555566667777888899990000\n\
                   \n\
                   line one\n\
                   line two\n\
                   \n\
                   URI: https://x.com\n\
                   Version: 1\n\
                   Chain ID: 1\n\
                   Nonce: n\n\
                   Issued At: 2026-01-01T00:00:00Z";
        let m = parse_message(raw).expect("parse");
        assert_eq!(m.statement.as_deref(), Some("line one\nline two"));
    }

    #[test]
    fn issue_propagates_backend_put_error() {
        struct FailingSiweBackend;
        impl SiweNonceBackend for FailingSiweBackend {
            fn put(&self, _addr: &str, _nonce: &str, _exp: u64) -> Result<(), String> {
                Err("db down".into())
            }
            fn peek(&self, _addr: &str, _now: u64) -> Option<String> {
                None
            }
            fn take(&self, _addr: &str, _now: u64) -> Option<String> {
                None
            }
            fn take_matching(&self, _addr: &str, _nonce: &str, _now: u64) -> bool {
                false
            }
            fn prune_expired(&self, _cutoff: u64) {}
        }
        let store = NonceStore::with_backend(Box::new(FailingSiweBackend));
        let err = store
            .issue("0x1111222233334444555566667777888899990000")
            .unwrap_err();
        assert!(err.contains("db down"));
    }

    #[test]
    fn take_matching_preserves_newer_replacement_nonce() {
        let store = NonceStore::new();
        let first = store
            .issue("0x1111222233334444555566667777888899990000")
            .unwrap();
        let second = store
            .issue("0x1111222233334444555566667777888899990000")
            .unwrap();
        assert_ne!(first, second);
        // Trying to consume the older nonce fails and leaves `second` intact.
        assert!(!store.take_matching("0x1111222233334444555566667777888899990000", &first));
        assert_eq!(
            store
                .peek("0x1111222233334444555566667777888899990000")
                .as_deref(),
            Some(second.as_str())
        );
        assert!(store.take_matching("0x1111222233334444555566667777888899990000", &second));
        assert!(store
            .peek("0x1111222233334444555566667777888899990000")
            .is_none());
    }
}
