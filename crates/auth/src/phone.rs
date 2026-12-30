//! Phone / SMS magic-code sign-in.
//!
//! Mirror of the email magic-code flow but with phone numbers as
//! the identity. Same code shape (numeric, 6 digits by default — see
//! [`crate::code_policy`]), same expiry (10 min), same single-use
//! semantics, same per-identifier wrong-guess limits. Pluggable SMS transport
//! lets apps use Twilio / MessageBird / a webhook.
//!
//! Phone numbers are E.164-normalized (`+15551234567`) before any
//! storage / lookup so case + whitespace + formatting differences
//! collapse to one identity.
//!
//! Workflow:
//!   1. POST /api/auth/phone/send-code  { phone }
//!      → SMS arrives with the sign-in text (see [`crate::sms_templates`]).
//!   2. POST /api/auth/phone/verify     { phone, code }
//!      → returns the session token, same shape as magic-email.
//!
//! Apps that need full E.164 validation (libphonenumber-style)
//! should plug a custom validator before calling `Phone::normalize`.

use std::collections::HashMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::code_policy::{
    phone_key, source_of, typed_code, Guess, LiveCode, SendPlan, CODE_TTL_SECS, MAX_ATTEMPTS,
};

/// Stored pending code. Same shape as MagicCode but keyed on phone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneCode {
    pub phone: String,
    pub code: String,
    /// Unix-epoch seconds when this code was minted. Used by the
    /// resend-throttle calculation. Stored explicitly (not derived
    /// from `expires_at - TTL`) so a TTL change between mint and
    /// throttle-check doesn't shift the throttle window.
    pub issued_at: u64,
    pub expires_at: u64,
    pub attempts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhoneCodeError {
    NotFound,
    Expired,
    BadCode,
    /// The code no longer works: too many wrong guesses. A new one does.
    TooManyAttempts,
    Throttled {
        retry_after_secs: u64,
    },
    InvalidPhone,
    /// Persistent backend failed while storing or consuming the code.
    StorageError,
}

impl std::fmt::Display for PhoneCodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("no pending code for this phone"),
            Self::Expired => f.write_str("code expired"),
            Self::BadCode => f.write_str("wrong code"),
            Self::TooManyAttempts => f.write_str("too many failed attempts; request a new code"),
            Self::Throttled { retry_after_secs } => {
                write!(f, "wait {retry_after_secs}s before requesting another code")
            }
            Self::InvalidPhone => f.write_str("phone number not in E.164 format"),
            Self::StorageError => f.write_str("temporary storage error; please retry"),
        }
    }
}

pub trait PhoneCodeBackend: Send + Sync {
    /// Atomically upsert `code` for `phone` iff no existing row was issued
    /// within the last `throttle_secs` seconds (`now_unix_secs - existing.issued_at < throttle_secs`).
    /// Returns:
    /// - `Ok(Ok(()))` when the new code was written
    /// - `Ok(Err(retry_after_secs))` when an existing row is still within the resend throttle
    /// - `Err(msg)` on storage failure
    fn put(
        &self,
        phone: &str,
        code: &PhoneCode,
        throttle_secs: u64,
        now_unix_secs: u64,
    ) -> Result<Result<(), u64>, String>;
    fn get(&self, phone: &str) -> Result<Option<PhoneCode>, String>;
    fn remove(&self, phone: &str);
    /// Atomically delete the pending code iff it matches `(phone, code)` and
    /// has not expired (`expires_at > now_unix_secs`). Returns `Ok(true)` only
    /// when exactly one row was deleted, preventing concurrent replay across
    /// threads or replicas.
    fn consume(&self, phone: &str, code: &str, now_unix_secs: u64) -> Result<bool, String>;
    /// Add one attempt to the pending code of `phone` iff it is still `code`,
    /// has not expired and has fewer than `max` attempts. One step.
    /// `Ok(false)`: nothing changed.
    fn take_attempt(
        &self,
        phone: &str,
        code: &str,
        max: u32,
        now_unix_secs: u64,
    ) -> Result<bool, String>;
    /// Delete expired codes (`expires_at <= now_unix_secs`), preserving
    /// unexpired codes and their resend timestamps.
    fn prune_expired(&self, now_unix_secs: u64);
}

pub struct InMemoryPhoneCodeBackend {
    codes: Mutex<HashMap<String, PhoneCode>>,
}

impl Default for InMemoryPhoneCodeBackend {
    fn default() -> Self {
        Self {
            codes: Mutex::new(HashMap::new()),
        }
    }
}

impl PhoneCodeBackend for InMemoryPhoneCodeBackend {
    fn put(
        &self,
        phone: &str,
        code: &PhoneCode,
        throttle_secs: u64,
        now_unix_secs: u64,
    ) -> Result<Result<(), u64>, String> {
        let mut codes = self
            .codes
            .lock()
            .map_err(|e| format!("mutex poisoned: {e}"))?;
        if throttle_secs > 0 {
            if let Some(existing) = codes.get(phone) {
                let elapsed = now_unix_secs.saturating_sub(existing.issued_at);
                if elapsed < throttle_secs {
                    return Ok(Err(throttle_secs - elapsed));
                }
            }
        }
        codes.insert(phone.to_string(), code.clone());
        Ok(Ok(()))
    }
    fn get(&self, phone: &str) -> Result<Option<PhoneCode>, String> {
        let codes = self
            .codes
            .lock()
            .map_err(|e| format!("mutex poisoned: {e}"))?;
        Ok(codes.get(phone).cloned())
    }
    fn remove(&self, phone: &str) {
        self.codes.lock().unwrap().remove(phone);
    }
    fn consume(&self, phone: &str, code: &str, now_unix_secs: u64) -> Result<bool, String> {
        let mut codes = self
            .codes
            .lock()
            .map_err(|e| format!("mutex poisoned: {e}"))?;
        let matches = codes.get(phone).is_some_and(|entry| {
            entry.expires_at > now_unix_secs
                && crate::constant_time_eq(entry.code.as_bytes(), code.as_bytes())
        });
        if matches {
            codes.remove(phone);
            Ok(true)
        } else {
            Ok(false)
        }
    }
    fn take_attempt(
        &self,
        phone: &str,
        code: &str,
        max: u32,
        now_unix_secs: u64,
    ) -> Result<bool, String> {
        let mut codes = self
            .codes
            .lock()
            .map_err(|e| format!("mutex poisoned: {e}"))?;
        let Some(c) = codes
            .get_mut(phone)
            .filter(|c| c.code == code && c.expires_at > now_unix_secs && c.attempts < max)
        else {
            return Ok(false);
        };
        c.attempts += 1;
        Ok(true)
    }
    fn prune_expired(&self, now_unix_secs: u64) {
        if let Ok(mut codes) = self.codes.lock() {
            codes.retain(|_, c| c.expires_at > now_unix_secs);
        }
    }
}

pub struct PhoneCodeStore {
    backend: Box<dyn PhoneCodeBackend>,
    /// Code length and the per-phone wrong-guess limit.
    guard: crate::code_policy::CodeGuard,
}

impl Default for PhoneCodeStore {
    fn default() -> Self {
        Self::new()
    }
}

impl PhoneCodeStore {
    const RESEND_THROTTLE_SECS: u64 = 30;

    pub fn new() -> Self {
        Self::with_backend(Box::new(InMemoryPhoneCodeBackend::default()))
    }
    pub fn with_backend(backend: Box<dyn PhoneCodeBackend>) -> Self {
        Self {
            backend,
            guard: crate::code_policy::CodeGuard::default(),
        }
    }

    /// Use `guard` for the code length and the wrong-guess limit. Servers
    /// pass a guard with a durable ledger; the default counts in memory.
    pub fn with_guard(mut self, guard: crate::code_policy::CodeGuard) -> Self {
        self.guard = guard;
        self
    }

    /// [`Self::try_create_from`] an unknown network.
    pub fn try_create(&self, phone: &str) -> Result<String, PhoneCodeError> {
        self.try_create_from(phone, "")
    }

    /// The code to send to `phone` for a request from `peer_ip`: a new one, or
    /// the live one while it is recent
    /// ([`crate::code_policy::CodeGuard::plan_send`]). Two sends to one phone
    /// are at least 30 seconds apart.
    pub fn try_create_from(&self, phone: &str, peer_ip: &str) -> Result<String, PhoneCodeError> {
        self.create_at(phone, peer_ip, now_secs())
    }

    fn create_at(&self, phone: &str, peer_ip: &str, now: u64) -> Result<String, PhoneCodeError> {
        let normalized = normalize(phone).ok_or(PhoneCodeError::InvalidPhone)?;
        let key = phone_key(&normalized);
        let _one_at_a_time = self.guard.lock(&key);
        let source = source_of(peer_ip);
        let stored = self
            .backend
            .get(&normalized)
            .map_err(|_| PhoneCodeError::StorageError)?
            .filter(|c| c.expires_at > now);
        let live = stored.as_ref().map(|c| LiveCode {
            code: &c.code,
            issued_at: c.issued_at,
            attempts: c.attempts,
        });
        let plan = self.guard.plan_send(
            &key,
            source.as_deref(),
            live,
            Self::RESEND_THROTTLE_SECS,
            now,
        );
        let code = match (plan, stored) {
            (SendPlan::Wait(retry_after_secs), _) => {
                return Err(PhoneCodeError::Throttled { retry_after_secs })
            }
            (SendPlan::Resend, Some(stored)) => return Ok(stored.code),
            (SendPlan::Resend, None) => return Err(PhoneCodeError::NotFound),
            (SendPlan::Issue(code), _) => code,
        };
        let pc = PhoneCode {
            phone: normalized.clone(),
            code: code.clone(),
            issued_at: now,
            expires_at: now + CODE_TTL_SECS,
            attempts: 0,
        };
        // Another server can have stored a code since the read above.
        let stored = self
            .backend
            .put(&normalized, &pc, Self::RESEND_THROTTLE_SECS, now);
        if !matches!(stored, Ok(Ok(()))) {
            self.guard.not_sent(&key, now);
        }
        match stored {
            Ok(Ok(())) => Ok(code),
            Ok(Err(retry_after_secs)) => Err(PhoneCodeError::Throttled { retry_after_secs }),
            Err(_) => Err(PhoneCodeError::StorageError),
        }
    }

    /// [`Self::try_verify_from`] an unknown network.
    pub fn try_verify(&self, phone: &str, code: &str) -> Result<(), PhoneCodeError> {
        self.try_verify_from(phone, code, "")
    }

    /// Verify and consume a code. A guess from `peer_ip` counts toward the
    /// limits of [`crate::code_policy`]; past them, a code of the configured
    /// length returns `TooManyAttempts` and the next code is long.
    ///
    /// The path with no pending code runs the same constant-time compare, so
    /// the response time does not tell which numbers have requested codes.
    pub fn try_verify_from(
        &self,
        phone: &str,
        code: &str,
        peer_ip: &str,
    ) -> Result<(), PhoneCodeError> {
        self.verify_at(phone, code, peer_ip, now_secs())
    }

    fn verify_at(
        &self,
        phone: &str,
        code: &str,
        peer_ip: &str,
        now: u64,
    ) -> Result<(), PhoneCodeError> {
        let normalized = normalize(phone).ok_or(PhoneCodeError::InvalidPhone)?;
        let code = typed_code(code);
        let key = phone_key(&normalized);
        let _one_at_a_time = self.guard.lock(&key);
        let Some(entry) = self
            .backend
            .get(&normalized)
            .map_err(|_| PhoneCodeError::StorageError)?
        else {
            let _ = crate::constant_time_eq(b"nocode", code.as_bytes());
            return Err(PhoneCodeError::NotFound);
        };
        if entry.expires_at <= now {
            // Only expired codes: another server may have stored a new one.
            self.backend.prune_expired(now);
            return Err(PhoneCodeError::Expired);
        }
        let live = LiveCode {
            code: &entry.code,
            issued_at: entry.issued_at,
            attempts: entry.attempts,
        };
        let source = source_of(peer_ip);
        let take_attempt = || {
            self.backend
                .take_attempt(&normalized, &entry.code, MAX_ATTEMPTS, now)
        };
        match self
            .guard
            .guess(&key, source.as_deref(), live, &code, now, take_attempt)
        {
            Guess::Correct => match self.backend.consume(&normalized, &code, now) {
                Ok(true) => Ok(()),
                Ok(false) => Err(PhoneCodeError::NotFound),
                Err(_) => Err(PhoneCodeError::StorageError),
            },
            Guess::Refused => Err(PhoneCodeError::TooManyAttempts),
            Guess::Failed => Err(PhoneCodeError::StorageError),
            Guess::Wrong { counted } if counted && entry.attempts + 1 >= MAX_ATTEMPTS => {
                Err(PhoneCodeError::TooManyAttempts)
            }
            Guess::Wrong { .. } => Err(PhoneCodeError::BadCode),
        }
    }
}

/// Normalize a user-supplied phone number to E.164. Strips spaces,
/// dashes, parens, dots. Leading `+` required. ASCII digits only.
/// Returns None for malformed input.
pub fn normalize(input: &str) -> Option<String> {
    let mut out = String::with_capacity(input.len());
    let mut started = false;
    for ch in input.chars() {
        match ch {
            '+' if !started => {
                out.push('+');
                started = true;
            }
            '0'..='9' => {
                out.push(ch);
                started = true;
            }
            ' ' | '-' | '.' | '(' | ')' | '\t' => continue,
            _ => return None,
        }
    }
    if !out.starts_with('+') || out.len() < 8 || out.len() > 16 {
        return None;
    }
    // Wave-5 codex P3: E.164 country codes can never start with 0.
    // Reject `+0...` outright instead of accepting and routing to
    // a phone number that doesn't exist on any carrier.
    if out.as_bytes().get(1) == Some(&b'0') {
        return None;
    }
    Some(out)
}

fn now_secs() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// ---------------------------------------------------------------------------
// SMS transport — pluggable, same shape as the email transport
// ---------------------------------------------------------------------------

/// SMS sender. Apps register a Twilio/MessageBird transport at
/// startup; tests use [`NullSmsTransport`].
pub trait SmsSender: Send + Sync {
    fn send_sms(&self, phone: &str, body: &str) -> Result<(), String>;
}

/// No-op transport for tests + the in-memory dev runtime.
pub struct NullSmsTransport;

impl SmsSender for NullSmsTransport {
    fn send_sms(&self, _phone: &str, _body: &str) -> Result<(), String> {
        Ok(())
    }
}

/// Twilio REST API transport. Reads PYLON_TWILIO_ACCOUNT_SID +
/// PYLON_TWILIO_AUTH_TOKEN + PYLON_TWILIO_FROM at construction.
/// `from` MUST be a verified Twilio number / messaging service id.
pub struct TwilioSmsTransport {
    account_sid: String,
    auth_token: String,
    from: String,
}

impl TwilioSmsTransport {
    pub fn from_env() -> Option<Self> {
        Some(Self {
            account_sid: std::env::var("PYLON_TWILIO_ACCOUNT_SID").ok()?,
            auth_token: std::env::var("PYLON_TWILIO_AUTH_TOKEN").ok()?,
            from: std::env::var("PYLON_TWILIO_FROM").ok()?,
        })
    }
}

impl SmsSender for TwilioSmsTransport {
    fn send_sms(&self, phone: &str, body: &str) -> Result<(), String> {
        let url = format!(
            "https://api.twilio.com/2010-04-01/Accounts/{}/Messages.json",
            self.account_sid
        );
        let form = format!(
            "From={}&To={}&Body={}",
            url_encode(&self.from),
            url_encode(phone),
            url_encode(body),
        );
        use base64::{engine::general_purpose::STANDARD, Engine};
        let basic = STANDARD.encode(format!("{}:{}", self.account_sid, self.auth_token).as_bytes());
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(std::time::Duration::from_secs(10))
            .timeout_read(std::time::Duration::from_secs(10))
            .build();
        match agent
            .post(&url)
            .set("Content-Type", "application/x-www-form-urlencoded")
            .set("Authorization", &format!("Basic {basic}"))
            .send_string(&form)
        {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(code, r)) => {
                let body = r.into_string().unwrap_or_default();
                Err(format!("twilio HTTP {code}: {body}"))
            }
            Err(e) => Err(format!("twilio: {e}")),
        }
    }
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

    #[test]
    fn normalize_strips_formatting() {
        assert_eq!(normalize("+1 (555) 123-4567"), Some("+15551234567".into()));
        assert_eq!(normalize("+44 20 7946 0958"), Some("+442079460958".into()));
        assert_eq!(normalize("+1.555.123.4567"), Some("+15551234567".into()));
    }

    #[test]
    fn normalize_rejects_no_plus() {
        assert!(normalize("5551234567").is_none());
    }

    #[test]
    fn normalize_rejects_letters() {
        assert!(normalize("+1-555-CALL-NOW").is_none());
    }

    #[test]
    fn normalize_length_bounds() {
        assert!(normalize("+1234").is_none()); // too short
        assert!(normalize("+12345678901234567").is_none()); // too long
    }

    /// Wave-5 codex P3 regression: E.164 country codes can never
    /// start with 0. `+0...` should be rejected even though it
    /// passes the length + plus checks.
    #[test]
    fn normalize_rejects_zero_country_code() {
        assert!(normalize("+0123456789").is_none());
        assert!(normalize("+0 12 345 6789").is_none());
    }

    #[test]
    fn create_and_verify_round_trip() {
        let store = PhoneCodeStore::new();
        let code = store.try_create("+15551234567").unwrap();
        assert_eq!(code.len(), 6);
        assert!(store.try_verify("+15551234567", &code).is_ok());
        // Single-use.
        assert_eq!(
            store.try_verify("+15551234567", &code).unwrap_err(),
            PhoneCodeError::NotFound
        );
    }

    #[test]
    fn verify_rejects_wrong_code() {
        let store = PhoneCodeStore::new();
        let _ = store.try_create("+15551234567").unwrap();
        assert_eq!(
            store.try_verify("+15551234567", "000000").unwrap_err(),
            PhoneCodeError::BadCode
        );
    }

    #[test]
    fn too_many_attempts_burn_the_code() {
        let store = PhoneCodeStore::new();
        let _ = store.try_create("+15551234567").unwrap();
        for _ in 0..MAX_ATTEMPTS - 1 {
            let _ = store.try_verify("+15551234567", "000000");
        }
        // Last failure flips to TooManyAttempts.
        assert_eq!(
            store.try_verify("+15551234567", "000000").unwrap_err(),
            PhoneCodeError::TooManyAttempts
        );
    }

    #[test]
    fn invalid_phone_rejected() {
        let store = PhoneCodeStore::new();
        assert_eq!(
            store.try_create("not-a-number").unwrap_err(),
            PhoneCodeError::InvalidPhone
        );
    }

    #[test]
    fn normalization_collapses_formatting_at_send() {
        // Different formatted inputs map to the same store key so a
        // resend uses the same throttle bucket.
        let store = PhoneCodeStore::new();
        let _ = store.try_create("+1 555 123 4567").unwrap();
        // Same phone, different formatting → throttled.
        let err = store.try_create("+15551234567").unwrap_err();
        assert!(matches!(err, PhoneCodeError::Throttled { .. }));
    }

    #[test]
    fn phone_code_uses_the_configured_length() {
        use crate::code_policy::{CodeGuard, CodePolicy, InMemoryCodeFailureLedger};
        let ledger = std::sync::Arc::new(InMemoryCodeFailureLedger::new());
        let store =
            PhoneCodeStore::new().with_guard(CodeGuard::new(CodePolicy::new(4).unwrap(), ledger));
        let code = store.try_create("+15551234567").unwrap();
        assert_eq!(code.len(), 4);
        assert!(code.bytes().all(|b| b.is_ascii_digit()));
    }

    /// Strangers on many networks burn every short code. The owner still
    /// signs in with the code from their phone.
    #[test]
    fn phone_owner_signs_in_while_strangers_guess() {
        let store = PhoneCodeStore::new();
        let phone = "+15551234567";
        let start = 1_000_000;
        let mut now = start;
        let mut compared = 0;
        let mut signed_in = false;
        while now < start + 24 * 60 * 60 && !signed_in {
            let Ok(code) = store.create_at(phone, "198.51.100.4", now) else {
                now += 30;
                continue;
            };
            let wrong = if code.starts_with('0') { "1" } else { "0" }.to_string() + &code[1..];
            for guess in 0..200u64 {
                let stranger = format!("203.0.{}.{}", (now / 30) % 250, guess % 250);
                let result = store.verify_at(phone, &wrong, &stranger, now);
                if code.len() == 6 {
                    compared += (result == Err(PhoneCodeError::BadCode)) as u32;
                }
            }
            signed_in = store
                .verify_at(phone, &code, "198.51.100.4", now + 20)
                .is_ok();
            now += 30;
        }
        assert!(signed_in);
        assert!(compared <= 50, "{compared} guesses");
        assert!(now - start <= 60 * 60, "{} s", now - start);
    }

    #[test]
    fn failing_backend_propagates_put_and_consume_errors() {
        struct FailingBackend {
            code: Result<Option<PhoneCode>, String>,
            put_result: Result<Result<(), u64>, String>,
            consume_result: Result<bool, String>,
        }
        impl PhoneCodeBackend for FailingBackend {
            fn put(
                &self,
                _phone: &str,
                _code: &PhoneCode,
                _throttle_secs: u64,
                _now_unix_secs: u64,
            ) -> Result<Result<(), u64>, String> {
                self.put_result.clone()
            }
            fn get(&self, _phone: &str) -> Result<Option<PhoneCode>, String> {
                self.code.clone()
            }
            fn remove(&self, _phone: &str) {}
            fn consume(&self, _phone: &str, _code: &str, _now: u64) -> Result<bool, String> {
                self.consume_result.clone()
            }
            fn take_attempt(&self, _: &str, _: &str, _: u32, _: u64) -> Result<bool, String> {
                Ok(true)
            }
            fn prune_expired(&self, _now_unix_secs: u64) {}
        }

        let put_fail = PhoneCodeStore::with_backend(Box::new(FailingBackend {
            code: Ok(None),
            put_result: Err("disk full".into()),
            consume_result: Ok(false),
        }));
        assert_eq!(
            put_fail.try_create("+15551234567"),
            Err(PhoneCodeError::StorageError)
        );

        let throttle_race = PhoneCodeStore::with_backend(Box::new(FailingBackend {
            code: Ok(None),
            put_result: Ok(Err(19)),
            consume_result: Ok(false),
        }));
        assert_eq!(
            throttle_race.try_create("+15551234567"),
            Err(PhoneCodeError::Throttled {
                retry_after_secs: 19
            })
        );

        let get_fail = PhoneCodeStore::with_backend(Box::new(FailingBackend {
            code: Err("db unreachable".into()),
            put_result: Ok(Ok(())),
            consume_result: Ok(false),
        }));
        assert_eq!(
            get_fail.try_verify("+15551234567", "123456"),
            Err(PhoneCodeError::StorageError)
        );

        let live = PhoneCode {
            phone: "+15551234567".into(),
            code: "123456".into(),
            issued_at: now_secs(),
            expires_at: now_secs() + 600,
            attempts: 0,
        };
        // Concurrent consumer won the race -> Ok(false) must reject verification.
        let lost_race = PhoneCodeStore::with_backend(Box::new(FailingBackend {
            code: Ok(Some(live.clone())),
            put_result: Ok(Ok(())),
            consume_result: Ok(false),
        }));
        assert_eq!(
            lost_race.try_verify("+15551234567", "123456"),
            Err(PhoneCodeError::NotFound)
        );

        // Storage error during consume -> Err(StorageError).
        let consume_err = PhoneCodeStore::with_backend(Box::new(FailingBackend {
            code: Ok(Some(live)),
            put_result: Ok(Ok(())),
            consume_result: Err("io error".into()),
        }));
        assert_eq!(
            consume_err.try_verify("+15551234567", "123456"),
            Err(PhoneCodeError::StorageError)
        );
    }
}
