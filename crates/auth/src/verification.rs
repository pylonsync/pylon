//! Verification tokens — single-use, email-delivered random tokens
//! that back password reset, email change, and magic-link sign-in.
//!
//! All three flows share the same shape: server mints a long random
//! token, hashes it, emails the plaintext to the user, then consumes
//! the token on the verify endpoint. Same backend pattern as
//! [`crate::api_key`]: HMAC-SHA256 with a server pepper (NOT Argon2 —
//! these are 32-byte random secrets, not low-entropy passwords).
//!
//! `kind` lets the verifier reject cross-purpose replay (a magic-link
//! token can't be used as a password-reset token even if an attacker
//! intercepts both emails).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TokenKind {
    /// `/api/auth/password/reset/request` → `/complete`. `email`
    /// identifies the account; `user_id` is None at mint time
    /// (the user isn't logged in).
    PasswordReset,
    /// `/api/auth/email/change/request` → `/confirm`. `user_id` is
    /// the currently-logged-in user; `payload` carries the new
    /// email address; `email` is the new email (delivery target).
    EmailChange,
    /// `/api/auth/magic-link/send` → `/verify`. `email` identifies
    /// the account; `user_id` is None until verify creates/looks
    /// up the user.
    MagicLink,
    /// `/api/auth/totp/enroll` → `/verify`, for a user who already has a
    /// working second factor. `user_id` is the user, and `payload` has the
    /// sealed new secret and a hash of the one it replaces. Nobody holds the
    /// plaintext token; the row is found by user.
    TotpEnroll,
}

impl TokenKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PasswordReset => "password_reset",
            Self::EmailChange => "email_change",
            Self::MagicLink => "magic_link",
            Self::TotpEnroll => "totp_enroll",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationToken {
    /// Stable id for management UIs / audit logs (`vt_<24-base64url>`).
    pub id: String,
    pub kind: TokenKind,
    /// Email this token was minted for. Lowercased before storage.
    pub email: String,
    /// User id when known at mint time (email-change flow). None for
    /// password-reset / magic-link minted before any auth.
    pub user_id: Option<String>,
    /// Arbitrary opaque payload (e.g. email-change carries the
    /// proposed new email here so consume() can apply it without a
    /// second round-trip).
    pub payload: Option<String>,
    /// HMAC-SHA256 of the plaintext + server pepper (hex). Constant-
    /// time-compared at consume time.
    pub token_hash: String,
    /// First 8 chars of the plaintext for index narrowing — same
    /// trick as the org invite path.
    pub token_prefix: String,
    pub created_at: u64,
    pub expires_at: u64,
    /// Stamped on first successful consume so a replay returns the
    /// `AlreadyConsumed` error rather than `NotFound`.
    pub consumed_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerificationError {
    NotFound,
    Expired,
    AlreadyConsumed,
    /// Token was minted for a different `kind` — defends against an
    /// attacker tricking a victim into clicking a magic-link URL
    /// pointed at the password-reset endpoint.
    KindMismatch,
    /// Token belongs to another user. It is not consumed.
    WrongUser,
}

impl std::fmt::Display for VerificationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotFound => "verification token not found",
            Self::Expired => "verification token expired",
            Self::AlreadyConsumed => "verification token already consumed",
            Self::KindMismatch => "verification token is for a different flow",
            Self::WrongUser => "verification token belongs to another user",
        })
    }
}

pub trait VerificationBackend: Send + Sync {
    fn put(&self, token: &VerificationToken) -> Result<(), String>;
    /// Store `token`, which has a user, and mark the unconsumed tokens of the
    /// same kind and user as consumed at `now`. One step: after several calls
    /// at the same time, one token is left.
    fn put_only(&self, token: &VerificationToken, now: u64) -> Result<(), String>;
    fn get(&self, id: &str) -> Option<VerificationToken>;
    /// Lookup by `token_prefix` — backends index this column so
    /// `consume_by_plaintext` is one fast SQL hit per attempt.
    fn by_prefix(&self, prefix: &str) -> Vec<VerificationToken>;
    /// Mark as consumed. Implementations MUST be idempotent so
    /// concurrent verify requests can't both succeed.
    fn mark_consumed(&self, id: &str, now: u64) -> bool;
    /// Mark every unconsumed token bound to `user_id` as consumed. Returns
    /// how many there were.
    fn consume_all_for_user(&self, user_id: &str, now: u64) -> Result<usize, String>;
    /// Mark every unconsumed token addressed to `email` that is bound to no
    /// user as consumed. Returns how many there were.
    fn consume_all_for_email(&self, email: &str, now: u64) -> Result<usize, String>;
    /// The unconsumed tokens bound to `user_id`, expired ones included.
    fn unconsumed_for_user(&self, user_id: &str) -> Result<Vec<VerificationToken>, String>;
    /// Best-effort delete of every expired row. A background tick calls it.
    fn purge_expired(&self, now: u64);
}

pub struct InMemoryVerificationBackend {
    tokens: Mutex<HashMap<String, VerificationToken>>,
}

impl Default for InMemoryVerificationBackend {
    fn default() -> Self {
        Self {
            tokens: Mutex::new(HashMap::new()),
        }
    }
}

impl VerificationBackend for InMemoryVerificationBackend {
    fn put(&self, token: &VerificationToken) -> Result<(), String> {
        self.tokens
            .lock()
            .unwrap()
            .insert(token.id.clone(), token.clone());
        Ok(())
    }
    fn put_only(&self, token: &VerificationToken, now: u64) -> Result<(), String> {
        let mut map = self.tokens.lock().unwrap();
        for t in map.values_mut() {
            if t.user_id == token.user_id && t.kind == token.kind && t.consumed_at.is_none() {
                t.consumed_at = Some(now);
            }
        }
        map.insert(token.id.clone(), token.clone());
        Ok(())
    }
    fn get(&self, id: &str) -> Option<VerificationToken> {
        self.tokens.lock().unwrap().get(id).cloned()
    }
    fn by_prefix(&self, prefix: &str) -> Vec<VerificationToken> {
        self.tokens
            .lock()
            .unwrap()
            .values()
            .filter(|t| t.token_prefix == prefix)
            .cloned()
            .collect()
    }
    fn mark_consumed(&self, id: &str, now: u64) -> bool {
        let mut map = self.tokens.lock().unwrap();
        let Some(t) = map.get_mut(id) else {
            return false;
        };
        if t.consumed_at.is_some() {
            return false;
        }
        t.consumed_at = Some(now);
        true
    }
    fn consume_all_for_user(&self, user_id: &str, now: u64) -> Result<usize, String> {
        let mut map = self.tokens.lock().unwrap();
        let mut consumed = 0;
        for t in map.values_mut() {
            if t.user_id.as_deref() == Some(user_id) && t.consumed_at.is_none() {
                t.consumed_at = Some(now);
                consumed += 1;
            }
        }
        Ok(consumed)
    }
    fn consume_all_for_email(&self, email: &str, now: u64) -> Result<usize, String> {
        let mut map = self.tokens.lock().unwrap();
        let mut consumed = 0;
        for t in map.values_mut() {
            if t.user_id.is_none() && t.email == email && t.consumed_at.is_none() {
                t.consumed_at = Some(now);
                consumed += 1;
            }
        }
        Ok(consumed)
    }
    fn unconsumed_for_user(&self, user_id: &str) -> Result<Vec<VerificationToken>, String> {
        let map = self.tokens.lock().unwrap();
        Ok(map
            .values()
            .filter(|t| t.user_id.as_deref() == Some(user_id) && t.consumed_at.is_none())
            .cloned()
            .collect())
    }
    fn purge_expired(&self, now: u64) {
        let mut map = self.tokens.lock().unwrap();
        map.retain(|_, t| t.expires_at > now);
    }
}

/// A clone uses the same stored tokens.
#[derive(Clone)]
pub struct VerificationStore {
    backend: Arc<dyn VerificationBackend>,
}

impl Default for VerificationStore {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone)]
pub struct MintedToken {
    pub token: VerificationToken,
    /// Plaintext shown to the user EXACTLY once (in the email body).
    /// Never persisted server-side after this struct is dropped.
    pub plaintext: String,
}

/// What a [`TokenKind::TotpEnroll`] row carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PendingTotpPayload {
    /// The new secret, sealed.
    secret: String,
    /// [`stored_secret_hash`] of the secret it replaces.
    replaces: String,
}

/// A TOTP secret that waits for its first code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingTotp {
    /// For [`VerificationStore::consume_pending_totp`].
    pub id: String,
    payload: PendingTotpPayload,
}

impl PendingTotp {
    pub fn sealed_secret(&self) -> &str {
        &self.payload.secret
    }

    /// Whether `active`, the stored secret of the user, is the one whose code
    /// allowed this enrollment. Otherwise it was replaced or removed since,
    /// and this one must not count.
    pub fn replaces(&self, active: &str) -> bool {
        self.payload.replaces == stored_secret_hash(active)
    }
}

/// Names a stored TOTP secret without holding it.
fn stored_secret_hash(stored: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(stored.as_bytes()))
}

impl VerificationStore {
    /// Default expiry windows. Password reset is short to limit
    /// blast radius if an inbox is compromised post-issue. Magic
    /// links match the existing magic-code TTL. Email change is
    /// longer because the user might be away from their old inbox.
    const PASSWORD_RESET_TTL_SECS: u64 = 30 * 60; // 30 min
    const MAGIC_LINK_TTL_SECS: u64 = 15 * 60; // 15 min
    const EMAIL_CHANGE_TTL_SECS: u64 = 24 * 60 * 60; // 24 hours
    const TOTP_ENROLL_TTL_SECS: u64 = 60 * 60; // 1 hour

    pub fn new() -> Self {
        Self::with_backend(Box::new(InMemoryVerificationBackend::default()))
    }

    pub fn with_backend(backend: Box<dyn VerificationBackend>) -> Self {
        Self {
            backend: backend.into(),
        }
    }

    /// Mint + store a token. Returns the plaintext (caller emails it
    /// to the user) alongside the persisted record (whose
    /// `token_hash` is what's saved). A backend failure is logged; the token
    /// then does not work.
    pub fn mint(
        &self,
        kind: TokenKind,
        email: &str,
        user_id: Option<String>,
        payload: Option<String>,
    ) -> MintedToken {
        let minted = Self::new_token(kind, email, user_id, payload);
        if let Err(e) = self.backend.put(&minted.token) {
            tracing::error!("[auth] storing a {} token failed: {e}", kind.as_str());
        }
        minted
    }

    /// [`mint`](Self::mint) that fails when the token could not be stored.
    pub fn try_mint(
        &self,
        kind: TokenKind,
        email: &str,
        user_id: Option<String>,
        payload: Option<String>,
    ) -> Result<MintedToken, String> {
        let minted = Self::new_token(kind, email, user_id, payload);
        self.backend.put(&minted.token)?;
        Ok(minted)
    }

    /// Mint a token for `user_id` that replaces their earlier ones of `kind`.
    pub fn mint_only(
        &self,
        kind: TokenKind,
        email: &str,
        user_id: &str,
        payload: Option<String>,
    ) -> Result<MintedToken, String> {
        let minted = Self::new_token(kind, email, Some(user_id.to_string()), payload);
        self.backend.put_only(&minted.token, now_secs())?;
        Ok(minted)
    }

    fn new_token(
        kind: TokenKind,
        email: &str,
        user_id: Option<String>,
        payload: Option<String>,
    ) -> MintedToken {
        let id = format!("vt_{}", random_token(20));
        let plaintext = random_token(32);
        let prefix: String = plaintext.chars().take(8).collect();
        let token_hash = hash_token(&plaintext);
        let now = now_secs();
        let ttl = match kind {
            TokenKind::PasswordReset => Self::PASSWORD_RESET_TTL_SECS,
            TokenKind::MagicLink => Self::MAGIC_LINK_TTL_SECS,
            TokenKind::EmailChange => Self::EMAIL_CHANGE_TTL_SECS,
            TokenKind::TotpEnroll => Self::TOTP_ENROLL_TTL_SECS,
        };
        let token = VerificationToken {
            id,
            kind,
            email: email.to_lowercase(),
            user_id,
            payload,
            token_hash,
            token_prefix: prefix,
            created_at: now,
            expires_at: now + ttl,
            consumed_at: None,
        };
        MintedToken { token, plaintext }
    }

    /// Look up + consume a plaintext token. Returns the matching
    /// record on success — the caller then applies the side effect
    /// (set new password, swap email, mint session). Idempotent: a
    /// second call with the same token returns `AlreadyConsumed`.
    pub fn consume(
        &self,
        plaintext: &str,
        expected_kind: TokenKind,
    ) -> Result<VerificationToken, VerificationError> {
        self.consume_checked(plaintext, expected_kind, None)
    }

    /// The token, if [`consume`](Self::consume) would accept it now. Another
    /// request can still use it first. For checks that must not use it up.
    pub fn check(
        &self,
        plaintext: &str,
        expected_kind: TokenKind,
    ) -> Result<VerificationToken, VerificationError> {
        self.find_live(plaintext, expected_kind, now_secs())
    }

    /// [`consume`](Self::consume) a token that must belong to `user_id`.
    pub fn consume_for_user(
        &self,
        plaintext: &str,
        expected_kind: TokenKind,
        user_id: &str,
    ) -> Result<VerificationToken, VerificationError> {
        self.consume_checked(plaintext, expected_kind, Some(user_id))
    }

    fn consume_checked(
        &self,
        plaintext: &str,
        expected_kind: TokenKind,
        user_id: Option<&str>,
    ) -> Result<VerificationToken, VerificationError> {
        let now = now_secs();
        let token = self.find_live(plaintext, expected_kind, now)?;
        if user_id.is_some() && token.user_id.as_deref() != user_id {
            return Err(VerificationError::WrongUser);
        }
        // Atomic mark-consumed; loses the race if another
        // concurrent verify already did it.
        if !self.backend.mark_consumed(&token.id, now) {
            return Err(VerificationError::AlreadyConsumed);
        }
        Ok(token)
    }

    /// The stored token of `plaintext`, if it can be used at `now`.
    fn find_live(
        &self,
        plaintext: &str,
        expected_kind: TokenKind,
        now: u64,
    ) -> Result<VerificationToken, VerificationError> {
        let prefix: String = plaintext.chars().take(8).collect();
        // Constant-set HMAC prevents timing distinction from the
        // narrow prefix lookup. Per-row hash compare is also
        // constant-time via constant_time_eq.
        let expected_hash = hash_token(plaintext);
        let candidates = self.backend.by_prefix(&prefix);
        for t in candidates {
            if !crate::constant_time_eq(t.token_hash.as_bytes(), expected_hash.as_bytes()) {
                continue;
            }
            // Hash matched — now run the lifecycle checks.
            if t.kind != expected_kind {
                return Err(VerificationError::KindMismatch);
            }
            if t.consumed_at.is_some() {
                return Err(VerificationError::AlreadyConsumed);
            }
            if t.expires_at <= now {
                return Err(VerificationError::Expired);
            }
            return Ok(t);
        }
        Err(VerificationError::NotFound)
    }

    /// Keep `sealed_secret` as the pending TOTP secret of `user_id`, in place
    /// of an earlier one. `active` is the stored secret whose code allowed it.
    pub fn store_pending_totp(
        &self,
        user_id: &str,
        sealed_secret: &str,
        active: &str,
    ) -> Result<(), String> {
        let payload = PendingTotpPayload {
            secret: sealed_secret.to_string(),
            replaces: stored_secret_hash(active),
        };
        let payload = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
        self.mint_only(TokenKind::TotpEnroll, "", user_id, Some(payload))
            .map(|_| ())
    }

    /// The pending TOTP secret of `user_id`. One that does not say which
    /// secret it replaces does not count.
    pub fn pending_totp(&self, user_id: &str) -> Result<Option<PendingTotp>, String> {
        let now = now_secs();
        Ok(self
            .backend
            .unconsumed_for_user(user_id)?
            .into_iter()
            .filter(|t| t.kind == TokenKind::TotpEnroll && t.expires_at > now)
            .max_by_key(|t| t.created_at)
            .and_then(|t| {
                let payload = serde_json::from_str(&t.payload?).ok()?;
                Some(PendingTotp { id: t.id, payload })
            }))
    }

    /// `true` for the one caller that ends the pending enrollment `id`.
    pub fn consume_pending_totp(&self, id: &str) -> bool {
        self.backend.mark_consumed(id, now_secs())
    }

    /// Drop the pending TOTP secret of `user_id`.
    pub fn discard_pending_totp(&self, user_id: &str) -> Result<(), String> {
        self.discard(user_id, |t| t.kind == TokenKind::TotpEnroll)
    }

    /// Void `minted`, a token of [`Self::mint_only`]. One that replaced it
    /// stays.
    pub fn discard_minted(&self, minted: &MintedToken) -> Result<(), String> {
        let user_id = minted.token.user_id.as_deref().unwrap_or("");
        self.discard(user_id, |t| t.id == minted.token.id)
    }

    /// Void the pending tokens of `user_id` that `which` selects. An error
    /// means one may still work.
    fn discard(
        &self,
        user_id: &str,
        which: impl Fn(&VerificationToken) -> bool,
    ) -> Result<(), String> {
        let pending = || {
            let mut tokens = self.backend.unconsumed_for_user(user_id)?;
            tokens.retain(&which);
            Ok::<_, String>(tokens)
        };
        let now = now_secs();
        let tokens = pending()?;
        let mut all_marked = true;
        for token in &tokens {
            all_marked &= self.backend.mark_consumed(&token.id, now);
        }
        // `false` is a failed write, or a token that another request used.
        if !all_marked
            && pending()?
                .iter()
                .any(|left| tokens.iter().any(|t| t.id == left.id))
        {
            return Err("a token could not be voided".into());
        }
        Ok(())
    }

    /// Void the pending password reset and magic links addressed to `email`.
    pub fn revoke_for_email(&self, email: &str) -> Result<usize, String> {
        self.backend
            .consume_all_for_email(&email.to_lowercase(), now_secs())
    }

    /// Void every pending token bound to `user_id` (email changes the user
    /// requested, a pending TOTP secret). Tokens addressed to an inbox carry
    /// no user id and stay; see [`Self::revoke_for_email`].
    pub fn revoke_for_user(&self, user_id: &str) -> Result<usize, String> {
        self.backend.consume_all_for_user(user_id, now_secs())
    }

    /// Opportunistic sweep — call from a background tick.
    pub fn purge_expired(&self) {
        self.backend.purge_expired(now_secs());
    }
}

fn random_token(n_bytes: usize) -> String {
    use rand::RngCore;
    let mut bytes = vec![0u8; n_bytes];
    rand::thread_rng().fill_bytes(&mut bytes);
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    URL_SAFE_NO_PAD.encode(bytes)
}

fn hash_token(plaintext: &str) -> String {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    type HmacSha256 = Hmac<Sha256>;
    // Same pepper as API keys — both classes are server-side random
    // 32-byte secrets. Sharing the pepper is fine because we never
    // accept one token's hash as proof for the other (the consume
    // path narrows by `prefix` then by `token_hash` then by `kind`).
    let pepper = std::env::var("PYLON_API_KEY_PEPPER")
        .unwrap_or_else(|_| "pylon-dev-api-key-pepper-not-for-production".into());
    let mut mac =
        HmacSha256::new_from_slice(pepper.as_bytes()).expect("HMAC accepts any key length");
    mac.update(plaintext.as_bytes());
    let out = mac.finalize().into_bytes();
    use std::fmt::Write;
    let mut s = String::with_capacity(64);
    for b in out {
        let _ = write!(s, "{b:02x}");
    }
    s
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
    fn mint_and_consume_round_trip() {
        let store = VerificationStore::new();
        let minted = store.mint(TokenKind::PasswordReset, "alice@example.com", None, None);
        let consumed = store
            .consume(&minted.plaintext, TokenKind::PasswordReset)
            .expect("consume");
        assert_eq!(consumed.id, minted.token.id);
        assert_eq!(consumed.email, "alice@example.com");
    }

    #[test]
    fn consume_is_single_use() {
        let store = VerificationStore::new();
        let minted = store.mint(TokenKind::MagicLink, "a@b.com", None, None);
        store
            .consume(&minted.plaintext, TokenKind::MagicLink)
            .unwrap();
        let err = store
            .consume(&minted.plaintext, TokenKind::MagicLink)
            .unwrap_err();
        assert_eq!(err, VerificationError::AlreadyConsumed);
    }

    #[test]
    fn cross_kind_replay_rejected() {
        // Critical safety check: a token minted as a magic-link
        // must NOT be accepted as a password-reset token even
        // though both share the same hash + expiry shape.
        let store = VerificationStore::new();
        let minted = store.mint(TokenKind::MagicLink, "a@b.com", None, None);
        let err = store
            .consume(&minted.plaintext, TokenKind::PasswordReset)
            .unwrap_err();
        assert_eq!(err, VerificationError::KindMismatch);
    }

    #[test]
    fn unknown_token_returns_not_found() {
        let store = VerificationStore::new();
        let err = store
            .consume(
                "nonexistent_plaintext_xxxxxxxxxxxxxxxxxxxx",
                TokenKind::PasswordReset,
            )
            .unwrap_err();
        assert_eq!(err, VerificationError::NotFound);
    }

    #[test]
    fn email_lowercased_at_mint() {
        let store = VerificationStore::new();
        let minted = store.mint(TokenKind::MagicLink, "MIXED@CASE.com", None, None);
        assert_eq!(minted.token.email, "mixed@case.com");
    }

    #[test]
    fn payload_round_trips() {
        // Email-change flow stuffs the proposed new email into payload.
        let store = VerificationStore::new();
        let minted = store.mint(
            TokenKind::EmailChange,
            "new@example.com",
            Some("user-1".into()),
            Some("new@example.com".into()),
        );
        let consumed = store
            .consume(&minted.plaintext, TokenKind::EmailChange)
            .unwrap();
        assert_eq!(consumed.payload.as_deref(), Some("new@example.com"));
        assert_eq!(consumed.user_id.as_deref(), Some("user-1"));
    }

    #[test]
    fn another_user_cannot_consume_a_token() {
        let store = VerificationStore::new();
        let minted = store.mint(
            TokenKind::EmailChange,
            "new@example.com",
            Some("user-1".into()),
            Some("new@example.com".into()),
        );
        let consume =
            |user: &str| store.consume_for_user(&minted.plaintext, TokenKind::EmailChange, user);
        assert_eq!(consume("user-2"), Err(VerificationError::WrongUser));
        assert!(consume("user-1").is_ok());
        assert_eq!(consume("user-1"), Err(VerificationError::AlreadyConsumed));
        // A token bound to nobody belongs to no user.
        let unbound = store.mint(TokenKind::MagicLink, "a@b.com", None, None);
        assert_eq!(
            store.consume_for_user(&unbound.plaintext, TokenKind::MagicLink, "user-1"),
            Err(VerificationError::WrongUser)
        );
    }

    #[test]
    fn a_new_pending_totp_secret_replaces_the_earlier_one() {
        let store = VerificationStore::new();
        store.store_pending_totp("u-1", "first", "old").unwrap();
        store.store_pending_totp("u-1", "second", "old").unwrap();
        store.store_pending_totp("u-2", "other", "old").unwrap();
        let pending = store.pending_totp("u-1").unwrap().unwrap();
        assert!(pending.replaces("old"));
        assert!(!pending.replaces("newer"));
        assert!(!pending.payload.replaces.contains("old"));
        let (id, secret) = (pending.id.clone(), pending.sealed_secret());
        assert_eq!(secret, "second");
        assert!(store.consume_pending_totp(&id));
        assert!(!store.consume_pending_totp(&id));
        assert_eq!(store.pending_totp("u-1"), Ok(None));
        store.revoke_for_user("u-2").unwrap();
        assert_eq!(store.pending_totp("u-2"), Ok(None));
    }

    #[test]
    fn revoke_for_email_voids_links_to_that_inbox_only() {
        let store = VerificationStore::new();
        let reset = store.mint(TokenKind::PasswordReset, "A@b.com", None, None);
        let link = store.mint(TokenKind::MagicLink, "a@b.com", None, None);
        let other = store.mint(TokenKind::MagicLink, "c@b.com", None, None);
        // Somebody else's request to move to this address.
        let change = store.mint(TokenKind::EmailChange, "a@b.com", Some("u-2".into()), None);
        assert_eq!(store.revoke_for_email("a@b.com"), Ok(2));
        for (token, kind) in [
            (reset, TokenKind::PasswordReset),
            (link, TokenKind::MagicLink),
        ] {
            assert_eq!(
                store.consume(&token.plaintext, kind),
                Err(VerificationError::AlreadyConsumed)
            );
        }
        assert!(store
            .consume(&other.plaintext, TokenKind::MagicLink)
            .is_ok());
        assert!(store
            .consume(&change.plaintext, TokenKind::EmailChange)
            .is_ok());
    }

    #[test]
    fn expired_token_rejected() {
        let store = VerificationStore::new();
        let minted = store.mint(TokenKind::MagicLink, "a@b.com", None, None);
        // Force expiry by mutating the backend directly.
        let backend = InMemoryVerificationBackend::default();
        let mut expired = minted.token.clone();
        expired.expires_at = 1;
        backend.put(&expired).unwrap();
        let store2 = VerificationStore::with_backend(Box::new(backend));
        let err = store2
            .consume(&minted.plaintext, TokenKind::MagicLink)
            .unwrap_err();
        assert_eq!(err, VerificationError::Expired);
    }
}
