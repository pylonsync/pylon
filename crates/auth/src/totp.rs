//! TOTP (RFC 6238) — time-based one-time passwords for two-factor auth.
//!
//! Standard 6-digit, 30-second window, HMAC-SHA1 — the format every
//! authenticator app expects (Google Authenticator, 1Password, Authy,
//! Bitwarden, Apple Passwords, etc.). Verification accepts the
//! current window plus ±1 window of clock drift, matching the de
//! facto standard tolerance.
//!
//! Wire format:
//!   - **Secret**: 20 random bytes, base32-encoded (no padding) for
//!     the QR/provisioning URL. Authenticator apps consume base32
//!     uppercase alphanumeric — no `=` padding.
//!   - **Provisioning URL**: `otpauth://totp/<issuer>:<account>?secret=<base32>&issuer=<issuer>`
//!     — what you encode into a QR code or pass to the user's app
//!     via deep link.
//!
//! Storage shape — pylon stores ONE secret per user along with a
//! `verified: bool` flag. Enrollment is two-step: generate secret +
//! show QR, then user posts a code to confirm they scanned it. Only
//! after confirmation does TOTP gate subsequent logins.
//!
//! See `crates/router/src/routes/auth.rs` for the endpoints:
//!   - POST /api/auth/totp/enroll      → returns secret + URL (NOT verified yet)
//!   - POST /api/auth/totp/verify      → confirm enrollment with first code
//!   - POST /api/auth/totp/disable     → revoke (requires current code)
//!   - POST /api/auth/totp/challenge   → step 2 of login when 2FA enrolled

use hmac::{Hmac, Mac};
use sha1::Sha1;
use std::time::{SystemTime, UNIX_EPOCH};

type HmacSha1 = Hmac<Sha1>;

// ---------------------------------------------------------------------------
// At-rest authenticated encryption for TOTP secrets
// ---------------------------------------------------------------------------
//
// TOTP secrets are 2FA seeds — one DB dump leaks every user's 2FA
// indefinitely. We protect them with Encrypt-then-MAC (pure-Rust
// HMAC-SHA256 CTR stream + domain-separated HMAC-SHA256 authentication tag,
// compiling cleanly on both native and wasm32) keyed off
// `PYLON_TOTP_ENCRYPTION_KEY`.
//
// Current format: `enc:v2:<nonce-hex>:<ciphertext-hex>:<mac-hex>`.
// Legacy v1 blobs (`enc:<nonce-hex>:<ciphertext-hex>`) and legacy plain
// base32 secrets without the `enc:` prefix are still accepted on read for
// seamless migration.

const ENC_V2_PREFIX: &str = "enc:v2:";

/// Encrypt a base32-encoded secret for at-rest storage using authenticated
/// Encrypt-then-MAC (`enc:v2:...`).
///
/// When `require_key` is `true` (production mode), returns `Err` instead of
/// silently storing plaintext 2FA seeds if `PYLON_TOTP_ENCRYPTION_KEY` is
/// unset or blank. When `require_key` is `false` (dev mode), emits a one-time
/// warning and returns the plaintext base32 secret.
pub fn seal_secret_checked(secret_b32: &str, require_key: bool) -> Result<String, String> {
    let key = match std::env::var("PYLON_TOTP_ENCRYPTION_KEY") {
        Ok(k) if !k.trim().is_empty() => k,
        _ => {
            if require_key {
                return Err(
                    "PYLON_TOTP_ENCRYPTION_KEY must be set in production to encrypt TOTP secrets at rest"
                        .to_string(),
                );
            }
            warn_once();
            return Ok(secret_b32.to_string());
        }
    };
    Ok(seal_v2_with_key(secret_b32, key.as_bytes()))
}

/// Encrypt a base32-encoded secret for at-rest storage. Stamps the `enc:v2:`
/// prefix so reads verify integrity before decrypting. Apps that haven't set
/// `PYLON_TOTP_ENCRYPTION_KEY` get the plain base32 back with a one-time
/// `tracing::warn!`; production HTTP handlers should prefer
/// [`seal_secret_checked`] with `require_key = !is_dev`.
pub fn seal_secret(secret_b32: &str) -> String {
    seal_secret_checked(secret_b32, false).expect("unchecked seal_secret cannot fail")
}

fn seal_v2_with_key(secret_b32: &str, master_key: &[u8]) -> String {
    use rand::RngCore;
    let mut nonce = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut nonce);
    let enc_key = derive_subkey(master_key, b"pylon:totp:enc:v2");
    let mac_key = derive_subkey(master_key, b"pylon:totp:mac:v2");
    let plaintext = secret_b32.as_bytes();
    let keystream = derive_keystream(&enc_key, &nonce, plaintext.len());
    let ciphertext: Vec<u8> = plaintext
        .iter()
        .zip(keystream.iter())
        .map(|(p, k)| p ^ k)
        .collect();
    let tag = compute_v2_tag(&mac_key, &nonce, &ciphertext);
    format!(
        "{ENC_V2_PREFIX}{}:{}:{}",
        hex(&nonce),
        hex(&ciphertext),
        hex(&tag)
    )
}

/// Reverse of [`seal_secret`] / [`seal_secret_checked`]. Accepts authenticated
/// `enc:v2:...` blobs, legacy `enc:...` v1 blobs, and legacy plain base32.
pub fn unseal_secret(blob: &str) -> Result<String, String> {
    if !blob.starts_with("enc:") {
        return Ok(blob.to_string());
    }
    let key = match std::env::var("PYLON_TOTP_ENCRYPTION_KEY") {
        Ok(k) if !k.trim().is_empty() => k,
        _ => {
            return Err(
                "PYLON_TOTP_ENCRYPTION_KEY not set but stored secret is encrypted".to_string(),
            );
        }
    };
    unseal_with_key(blob, key.as_bytes())
}

fn unseal_with_key(blob: &str, master_key: &[u8]) -> Result<String, String> {
    if let Some(rest) = blob.strip_prefix(ENC_V2_PREFIX) {
        let parts: Vec<&str> = rest.split(':').collect();
        if parts.len() != 3 {
            return Err("totp seed: malformed enc:v2 blob".into());
        }
        let nonce = unhex(parts[0]).map_err(|_| "totp seed: bad nonce hex")?;
        if nonce.len() != 16 {
            return Err("totp seed: bad nonce length".into());
        }
        let ciphertext = unhex(parts[1]).map_err(|_| "totp seed: bad ciphertext hex")?;
        let tag = unhex(parts[2]).map_err(|_| "totp seed: bad mac hex")?;
        let mac_key = derive_subkey(master_key, b"pylon:totp:mac:v2");
        verify_v2_tag(&mac_key, &nonce, &ciphertext, &tag)?;
        let enc_key = derive_subkey(master_key, b"pylon:totp:enc:v2");
        let keystream = derive_keystream(&enc_key, &nonce, ciphertext.len());
        let plaintext: Vec<u8> = ciphertext
            .iter()
            .zip(keystream.iter())
            .map(|(c, k)| c ^ k)
            .collect();
        return String::from_utf8(plaintext).map_err(|e| format!("totp seed: not utf-8: {e}"));
    }

    // Legacy v1 format: `enc:<nonce-hex>:<ciphertext-hex>` (unauthenticated).
    let parts: Vec<&str> = blob.splitn(3, ':').collect();
    if parts.len() != 3 {
        return Err("totp seed: malformed enc blob".into());
    }
    let nonce = unhex(parts[1]).map_err(|_| "totp seed: bad nonce hex")?;
    let ciphertext = unhex(parts[2]).map_err(|_| "totp seed: bad ciphertext hex")?;
    let keystream = derive_keystream(master_key, &nonce, ciphertext.len());
    let plaintext: Vec<u8> = ciphertext
        .iter()
        .zip(keystream.iter())
        .map(|(c, k)| c ^ k)
        .collect();
    String::from_utf8(plaintext).map_err(|e| format!("totp seed: not utf-8: {e}"))
}

fn derive_subkey(master_key: &[u8], purpose: &[u8]) -> [u8; 32] {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = HmacSha256::new_from_slice(master_key).expect("HMAC accepts any key length");
    mac.update(purpose);
    mac.finalize().into_bytes().into()
}

fn compute_v2_tag(mac_key: &[u8], nonce: &[u8], ciphertext: &[u8]) -> [u8; 32] {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = HmacSha256::new_from_slice(mac_key).expect("HMAC accepts any key length");
    mac.update(ENC_V2_PREFIX.as_bytes());
    mac.update(&(nonce.len() as u32).to_be_bytes());
    mac.update(nonce);
    mac.update(&(ciphertext.len() as u32).to_be_bytes());
    mac.update(ciphertext);
    mac.finalize().into_bytes().into()
}

fn verify_v2_tag(
    mac_key: &[u8],
    nonce: &[u8],
    ciphertext: &[u8],
    tag: &[u8],
) -> Result<(), String> {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = HmacSha256::new_from_slice(mac_key).expect("HMAC accepts any key length");
    mac.update(ENC_V2_PREFIX.as_bytes());
    mac.update(&(nonce.len() as u32).to_be_bytes());
    mac.update(nonce);
    mac.update(&(ciphertext.len() as u32).to_be_bytes());
    mac.update(ciphertext);
    mac.verify_slice(tag)
        .map_err(|_| "totp seed: authentication tag mismatch".to_string())
}

/// Derive a `len`-byte keystream from `(key, nonce)` via HMAC-SHA256 in CTR mode.
fn derive_keystream(key: &[u8], nonce: &[u8], len: usize) -> Vec<u8> {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    type HmacSha256 = Hmac<Sha256>;
    let mut out = Vec::with_capacity(len);
    let mut counter: u32 = 0;
    while out.len() < len {
        let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
        mac.update(nonce);
        mac.update(&counter.to_be_bytes());
        let block = mac.finalize().into_bytes();
        out.extend_from_slice(&block);
        counter += 1;
    }
    out.truncate(len);
    out
}

fn warn_once() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        tracing::warn!(
            "[totp] PYLON_TOTP_ENCRYPTION_KEY is not set — 2FA seeds stored unencrypted. \
             Set this env var to a 32+ random byte value to encrypt at rest."
        );
    });
}

fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        let _ = write!(s, "{x:02x}");
    }
    s
}

fn unhex(s: &str) -> Result<Vec<u8>, ()> {
    if s.len() % 2 != 0 {
        return Err(());
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for chunk in s.as_bytes().chunks(2) {
        let hi = match chunk[0] {
            b'0'..=b'9' => chunk[0] - b'0',
            b'a'..=b'f' => chunk[0] - b'a' + 10,
            b'A'..=b'F' => chunk[0] - b'A' + 10,
            _ => return Err(()),
        };
        let lo = match chunk[1] {
            b'0'..=b'9' => chunk[1] - b'0',
            b'a'..=b'f' => chunk[1] - b'a' + 10,
            b'A'..=b'F' => chunk[1] - b'A' + 10,
            _ => return Err(()),
        };
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

/// 30-second window per RFC 6238 — the universally implemented choice.
pub const TOTP_PERIOD_SECS: u64 = 30;

/// 6 digits per RFC 6238 — what every authenticator app shows.
pub const TOTP_DIGITS: u32 = 6;

/// Generate a fresh TOTP secret (20 random bytes — RFC 4226 §4
/// recommends ≥ 128 bits; 160 is the SHA-1 block size and the
/// industry default).
pub fn generate_secret() -> Vec<u8> {
    use rand::RngCore;
    let mut bytes = vec![0u8; 20];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes
}

/// Encode a secret into the base32 form authenticator apps expect.
/// RFC 4648 base32 alphabet (uppercase A-Z + 2-7), NO padding.
pub fn base32_encode(bytes: &[u8]) -> String {
    const ALPHA: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::with_capacity((bytes.len() * 8 + 4) / 5);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for &b in bytes {
        buf = (buf << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((buf >> bits) & 0x1F) as usize;
            out.push(ALPHA[idx] as char);
        }
    }
    if bits > 0 {
        let idx = ((buf << (5 - bits)) & 0x1F) as usize;
        out.push(ALPHA[idx] as char);
    }
    out
}

/// Decode a base32 string back to bytes. Tolerates lowercase + `=`
/// padding so users can paste a secret in either form.
pub fn base32_decode(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len() * 5 / 8);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for ch in input.chars() {
        if ch == '=' || ch.is_whitespace() {
            continue;
        }
        let v = match ch.to_ascii_uppercase() {
            c @ 'A'..='Z' => (c as u32) - ('A' as u32),
            c @ '2'..='7' => (c as u32) - ('2' as u32) + 26,
            c => return Err(format!("base32: illegal char {c:?}")),
        };
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

/// Build the provisioning URL the authenticator app consumes.
/// `account` is typically the user's email; `issuer` is the app
/// name. Both are URL-encoded so spaces / special chars work.
///
/// Format: `otpauth://totp/<issuer>:<account>?secret=<base32>&issuer=<issuer>&algorithm=SHA1&digits=6&period=30`
pub fn provisioning_url(issuer: &str, account: &str, secret_b32: &str) -> String {
    let issuer_enc = url_encode(issuer);
    let account_enc = url_encode(account);
    format!(
        "otpauth://totp/{issuer_enc}:{account_enc}?secret={secret_b32}&issuer={issuer_enc}&algorithm=SHA1&digits=6&period=30"
    )
}

/// Compute the TOTP code for a given secret + Unix-epoch second.
/// Pure function — no clock access, so tests can pin the time.
pub fn compute_at(secret: &[u8], unix_seconds: u64) -> String {
    let counter = unix_seconds / TOTP_PERIOD_SECS;
    hotp(secret, counter, TOTP_DIGITS)
}

/// Compute the current TOTP code (uses system clock).
pub fn compute_now(secret: &[u8]) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    compute_at(secret, now)
}

/// Whether `code` is a TOTP code of `secret` at `unix_seconds`, for `window`
/// time steps before and after it (typically 1). Each compare is constant
/// time. A code stays valid for all of that time, so a caller that signs
/// somebody in also needs [`matched_step`] and
/// [`crate::code_policy::CodeGuard::use_once`].
pub fn verify_at(secret: &[u8], code: &str, unix_seconds: u64, window: i64) -> bool {
    matched_step(secret, code, unix_seconds, window).is_some()
}

/// The time step whose code is `code`, or `None` for a wrong code. See
/// [`verify_at`].
pub fn matched_step(secret: &[u8], code: &str, unix_seconds: u64, window: i64) -> Option<u64> {
    let counter = (unix_seconds / TOTP_PERIOD_SECS) as i64;
    (-window..=window)
        .map(|delta| (counter + delta).max(0) as u64)
        .find(|step| {
            let expected = hotp(secret, *step, TOTP_DIGITS);
            crate::constant_time_eq(expected.as_bytes(), code.as_bytes())
        })
}

/// The key under which a used code of `secret` is recorded for `user_id`. A
/// new secret has its own keys, so its first code works in the time step of
/// the last code of the old secret.
pub fn used_step_key(user_id: &str, secret: &[u8], step: u64) -> String {
    use sha2::Sha256;
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(b"pylon-totp-used-step");
    mac.update(&step.to_be_bytes());
    mac.update(user_id.as_bytes());
    format!("totp:{}", hex(&mac.finalize().into_bytes()))
}

/// HOTP (RFC 4226) — the building block TOTP wraps. Public so apps
/// that want raw HOTP (counter-based) can use it directly.
pub fn hotp(secret: &[u8], counter: u64, digits: u32) -> String {
    let mut mac = HmacSha1::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(&counter.to_be_bytes());
    let result = mac.finalize().into_bytes();
    // RFC 4226 §5.3 — dynamic truncation.
    let offset = (result[result.len() - 1] & 0x0f) as usize;
    let bin = ((result[offset] as u32 & 0x7f) << 24)
        | ((result[offset + 1] as u32) << 16)
        | ((result[offset + 2] as u32) << 8)
        | (result[offset + 3] as u32);
    let code = bin % 10u32.pow(digits);
    format!("{:0>width$}", code, width = digits as usize)
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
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

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 4226 Appendix D test vector — secret = "12345678901234567890",
    /// counter sequence 0..10, expected codes are well-known.
    #[test]
    fn hotp_matches_rfc4226_vectors() {
        let secret = b"12345678901234567890";
        let expected = [
            "755224", "287082", "359152", "969429", "338314", "254676", "287922", "162583",
            "399871", "520489",
        ];
        for (i, want) in expected.iter().enumerate() {
            assert_eq!(hotp(secret, i as u64, 6), *want, "counter {i}");
        }
    }

    /// RFC 6238 Appendix B vectors — TOTP at fixed seconds.
    /// Secret = "12345678901234567890" (SHA-1 variant), digits = 8.
    #[test]
    fn totp_matches_rfc6238_vectors() {
        let secret = b"12345678901234567890";
        // (epoch_secs, expected_8_digit_code)
        for (t, want) in [
            (59u64, "94287082"),
            (1111111109, "07081804"),
            (1234567890, "89005924"),
        ] {
            assert_eq!(hotp(secret, t / 30, 8), want);
        }
    }

    #[test]
    fn base32_round_trip() {
        for raw in [
            &b""[..],
            &b"a"[..],
            &b"hello"[..],
            &b"\x00\xff\xa5\x5a\x12\x34\x56\x78\x9a\xbc"[..],
        ] {
            let enc = base32_encode(raw);
            // RFC 4648 base32 alphabet only.
            assert!(enc
                .chars()
                .all(|c| c.is_ascii_uppercase() || ('2'..='7').contains(&c)));
            let dec = base32_decode(&enc).expect("decode");
            assert_eq!(dec, raw);
        }
    }

    #[test]
    fn base32_decode_tolerates_padding_and_lowercase() {
        let enc = base32_encode(b"hello world");
        let lower = enc.to_ascii_lowercase();
        let with_pad = format!("{enc}====");
        assert_eq!(base32_decode(&lower).unwrap(), b"hello world");
        assert_eq!(base32_decode(&with_pad).unwrap(), b"hello world");
    }

    #[test]
    fn verify_at_accepts_current_window() {
        let secret = generate_secret();
        let t = 1_700_000_000;
        let code = compute_at(&secret, t);
        assert!(verify_at(&secret, &code, t, 1));
    }

    #[test]
    fn verify_at_accepts_one_step_drift() {
        let secret = generate_secret();
        let t = 1_700_000_000;
        let code = compute_at(&secret, t);
        // Code from window N must validate at windows N-1 and N+1.
        assert!(verify_at(&secret, &code, t + 30, 1));
        assert!(verify_at(&secret, &code, t.saturating_sub(30), 1));
        // But NOT at window N+2 (60s drift).
        assert!(!verify_at(&secret, &code, t + 60, 1));
    }

    #[test]
    fn verify_at_rejects_wrong_code() {
        let secret = generate_secret();
        let t = 1_700_000_000;
        assert!(!verify_at(&secret, "000000", t, 1));
        assert!(!verify_at(&secret, "999999", t, 1));
        assert!(!verify_at(&secret, "", t, 1));
    }

    // Env-var tests must run serially — Rust runs `#[test]` in
    // parallel by default and `set_var` / `remove_var` race.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn seal_unseal_round_trip_with_key() {
        let _g = ENV_LOCK.lock().unwrap();
        std::env::set_var(
            "PYLON_TOTP_ENCRYPTION_KEY",
            "test-encryption-key-do-not-reuse",
        );
        let secret = "JBSWY3DPEHPK3PXP";
        let sealed = seal_secret(secret);
        assert!(sealed.starts_with("enc:v2:"));
        assert_ne!(sealed, secret);
        let unsealed = unseal_secret(&sealed).unwrap();
        assert_eq!(unsealed, secret);
        std::env::remove_var("PYLON_TOTP_ENCRYPTION_KEY");
    }

    #[test]
    fn seal_v2_detects_tampering_and_wrong_key() {
        let secret = "JBSWY3DPEHPK3PXP";
        let sealed = seal_v2_with_key(secret, b"correct-key");
        assert_eq!(unseal_with_key(&sealed, b"correct-key").unwrap(), secret);

        // Wrong key must fail authentication tag verification.
        let err = unseal_with_key(&sealed, b"wrong-key").unwrap_err();
        assert!(err.contains("authentication tag mismatch"), "got: {err}");

        // Tampering with ciphertext must fail authentication tag verification.
        let mut parts: Vec<String> = sealed
            .strip_prefix(ENC_V2_PREFIX)
            .unwrap()
            .split(':')
            .map(String::from)
            .collect();
        let mut ct = unhex(&parts[1]).unwrap();
        ct[0] ^= 0x01;
        parts[1] = hex(&ct);
        let tampered = format!("{ENC_V2_PREFIX}{}", parts.join(":"));
        let err = unseal_with_key(&tampered, b"correct-key").unwrap_err();
        assert!(err.contains("authentication tag mismatch"), "got: {err}");
    }

    #[test]
    fn unseal_still_decrypts_legacy_v1_enc_blobs() {
        let secret = "JBSWY3DPEHPK3PXP";
        let nonce = [7u8; 16];
        let keystream = derive_keystream(b"legacy-key", &nonce, secret.len());
        let ct: Vec<u8> = secret
            .as_bytes()
            .iter()
            .zip(keystream.iter())
            .map(|(p, k)| p ^ k)
            .collect();
        let legacy_blob = format!("enc:{}:{}", hex(&nonce), hex(&ct));
        assert_eq!(
            unseal_with_key(&legacy_blob, b"legacy-key").unwrap(),
            secret
        );
    }

    #[test]
    fn seal_secret_checked_fails_closed_when_required_and_key_missing() {
        let _g = ENV_LOCK.lock().unwrap();
        std::env::remove_var("PYLON_TOTP_ENCRYPTION_KEY");
        let err = seal_secret_checked("JBSWY3DPEHPK3PXP", true).unwrap_err();
        assert!(err.contains("PYLON_TOTP_ENCRYPTION_KEY"));
        // Dev mode (require_key = false) still falls back to plaintext.
        assert_eq!(
            seal_secret_checked("JBSWY3DPEHPK3PXP", false).unwrap(),
            "JBSWY3DPEHPK3PXP"
        );
    }

    #[test]
    fn unseal_passes_through_legacy_plaintext() {
        let _g = ENV_LOCK.lock().unwrap();
        // Migration path: existing plain base32 secrets stored before
        // the seal-at-rest change must still unseal to themselves.
        std::env::set_var("PYLON_TOTP_ENCRYPTION_KEY", "k");
        assert_eq!(
            unseal_secret("JBSWY3DPEHPK3PXP").unwrap(),
            "JBSWY3DPEHPK3PXP"
        );
        std::env::remove_var("PYLON_TOTP_ENCRYPTION_KEY");
    }

    #[test]
    fn unseal_without_key_errors_on_encrypted() {
        let _g = ENV_LOCK.lock().unwrap();
        std::env::remove_var("PYLON_TOTP_ENCRYPTION_KEY");
        let err = unseal_secret("enc:abcd:ef01").unwrap_err();
        assert!(err.contains("PYLON_TOTP_ENCRYPTION_KEY"));
    }

    #[test]
    fn provisioning_url_encodes_special_chars() {
        let url = provisioning_url("My App", "user+tag@example.com", "JBSWY3DPEHPK3PXP");
        assert!(url.starts_with("otpauth://totp/My%20App:user%2Btag%40example.com?"));
        assert!(url.contains("secret=JBSWY3DPEHPK3PXP"));
        assert!(url.contains("issuer=My%20App"));
        assert!(url.contains("algorithm=SHA1"));
        assert!(url.contains("digits=6"));
        assert!(url.contains("period=30"));
    }
}
