//! Access and refresh tokens issued by Pylon's OIDC provider
//! ([`crate::oidc_provider`]).
//!
//! Tokens are opaque 256-bit random strings. The store keeps only the
//! SHA-256 hash of each token, so a copy of the table cannot be replayed
//! against `/oidc/userinfo` or `/oidc/token`. The hash is unsalted: the
//! input is 256 bits from the OS CSPRNG, so there is nothing to brute force.
//!
//! Every token belongs to a grant: one sign-in of one user to one client.
//! A refresh issues new tokens under the same `grant_id`, and revocation
//! (RFC 7009, refresh-token theft, user deletion, sign-out everywhere)
//! removes the whole grant.
//!
//! The store also holds the authorization codes of `/oidc/authorize`, by
//! hash, so every server can redeem and revoke them. A redeemed code stays
//! until its tokens are stored: [`OidcTokenStore::insert_tokens`] removes it
//! in the same step, and refuses when a revocation removed it first.
//!
//! The in-memory store here is for tests and dev runs. The SQLite and
//! Postgres stores live in `pylon-runtime` (`oidc_token_backend.rs`).

use std::collections::HashMap;
use std::sync::Mutex;

/// What a stored token is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OidcTokenKind {
    /// Bearer for `/oidc/userinfo` and `ctx.auth.verifyOidcToken`.
    Access,
    /// Presented at `/oidc/token` with `grant_type=refresh_token`.
    Refresh,
}

impl OidcTokenKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Access => "access",
            Self::Refresh => "refresh",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "access" => Some(Self::Access),
            "refresh" => Some(Self::Refresh),
            _ => None,
        }
    }
}

/// One stored token. Never carries the raw token, only its hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcTokenRecord {
    /// Lowercase hex SHA-256 of the raw token. Primary key.
    pub token_hash: String,
    pub kind: OidcTokenKind,
    /// Shared by every token of one sign-in, across refreshes.
    pub grant_id: String,
    pub user_id: String,
    pub client_id: String,
    pub scopes: Vec<String>,
    /// Unix seconds.
    pub expires_at: u64,
    /// Unix seconds.
    pub created_at: u64,
    /// Refresh tokens only: when the token was first exchanged for new
    /// tokens. `None` until then. A rotated token stays in the store
    /// until it expires so a late reuse can be detected as theft.
    pub rotated_at: Option<u64>,
}

impl OidcTokenRecord {
    pub fn is_expired(&self, now: u64) -> bool {
        self.expires_at <= now
    }

    /// Scopes as stored: one space-separated string.
    pub fn scopes_joined(&self) -> String {
        self.scopes.join(" ")
    }
}

/// A stored authorization code. Never carries the raw code, only its hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcCodeRecord {
    /// Lowercase hex SHA-256 of the raw code. Primary key.
    pub code_hash: String,
    pub user_id: String,
    pub client_id: String,
    pub redirect_uri: String,
    pub scopes: Vec<String>,
    pub nonce: Option<String>,
    /// PKCE S256 challenge.
    pub code_challenge: String,
    /// Unix seconds.
    pub expires_at: u64,
}

/// What has to exist for new tokens to be stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueRequires<'a> {
    Nothing,
    /// A live refresh token of the same grant, user and client.
    LiveGrant,
    /// The redeemed authorization code with this hash, for the same user and
    /// client. Storing the tokens removes it.
    RedeemedCode(&'a str),
}

/// Split a stored space-separated scope string.
pub fn split_scopes(raw: &str) -> Vec<String> {
    raw.split_whitespace().map(String::from).collect()
}

/// Hash a raw token for storage and lookup.
pub fn hash_token(token: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Storage for OIDC tokens. Every method reports storage failures as
/// `Err` so the routes can answer `server_error` instead of treating an
/// outage as "unknown token" (which would make clients drop a good
/// refresh token).
pub trait OidcTokenStore: Send + Sync {
    /// Store a new token. A token whose insert fails must not be handed
    /// to the client.
    fn insert(&self, record: &OidcTokenRecord) -> Result<(), String> {
        self.insert_tokens(std::slice::from_ref(record), IssueRequires::Nothing)
            .map(|_| ())
    }

    /// Insert one token bundle atomically with respect to revocation.
    /// `Ok(false)`, with nothing stored, when what `requires` names is gone:
    /// a revoked grant or code must not turn into new tokens.
    fn insert_tokens(
        &self,
        records: &[OidcTokenRecord],
        requires: IssueRequires<'_>,
    ) -> Result<bool, String>;

    /// Store a new authorization code.
    fn insert_code(&self, code: &OidcCodeRecord) -> Result<(), String>;

    /// Redeem a code, in one atomic step: only the first call gets it.
    /// `None` when it is unknown, expired, revoked or already redeemed.
    fn redeem_code(&self, code_hash: &str, now: u64) -> Result<Option<OidcCodeRecord>, String>;

    /// Delete a code.
    fn delete_code(&self, code_hash: &str) -> Result<(), String>;

    /// Find a token by hash. Expired rows are deleted and reported as
    /// `None`.
    fn find(&self, token_hash: &str, now: u64) -> Result<Option<OidcTokenRecord>, String>;

    /// Set `rotated_at = now` on a refresh token that has not been rotated
    /// yet, in one atomic step. Returns the token's `rotated_at` after the
    /// call: `now` for the first caller, the earlier time for later ones,
    /// `None` when the row is gone.
    fn mark_rotated(&self, token_hash: &str, now: u64) -> Result<Option<u64>, String>;

    /// Delete every token of a grant. Returns how many rows were removed.
    fn revoke_grant(&self, grant_id: &str) -> Result<usize, String>;

    /// Delete every token of every grant of a user, and every code issued
    /// to them. Returns how many grants were revoked.
    fn revoke_user(&self, user_id: &str) -> Result<usize, String>;

    /// Delete expired tokens and codes. Returns how many were removed.
    fn sweep_expired(&self, now: u64) -> Result<usize, String>;
}

/// Validate the shared identity and unique token hashes of an issued bundle.
pub fn validate_token_bundle(records: &[OidcTokenRecord]) -> Result<&OidcTokenRecord, String> {
    let first = records.first().ok_or("empty OIDC token bundle")?;
    let mut hashes = std::collections::HashSet::new();
    if records.iter().any(|r| {
        r.grant_id != first.grant_id
            || r.user_id != first.user_id
            || r.client_id != first.client_id
            || r.created_at != first.created_at
            || !hashes.insert(&r.token_hash)
    }) {
        return Err("invalid OIDC token bundle".into());
    }
    Ok(first)
}

/// In-memory token store. Lost on restart; tests and dev only.
#[derive(Default)]
pub struct InMemoryOidcTokenStore {
    state: Mutex<InMemoryState>,
}

#[derive(Default)]
struct InMemoryState {
    rows: HashMap<String, OidcTokenRecord>,
    /// Codes by hash, and whether each was redeemed.
    codes: HashMap<String, (OidcCodeRecord, bool)>,
}

impl InMemoryOidcTokenStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, InMemoryState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl OidcTokenStore for InMemoryOidcTokenStore {
    fn insert_tokens(
        &self,
        records: &[OidcTokenRecord],
        requires: IssueRequires<'_>,
    ) -> Result<bool, String> {
        let first = validate_token_bundle(records)?;
        let mut state = self.lock();
        let InMemoryState { rows, codes } = &mut *state;
        let active = match requires {
            IssueRequires::Nothing => true,
            IssueRequires::LiveGrant => rows.values().any(|r| {
                r.grant_id == first.grant_id
                    && r.user_id == first.user_id
                    && r.client_id == first.client_id
                    && r.kind == OidcTokenKind::Refresh
                    && !r.is_expired(first.created_at)
            }),
            IssueRequires::RedeemedCode(hash) => codes.get(hash).is_some_and(|(c, redeemed)| {
                *redeemed && c.user_id == first.user_id && c.client_id == first.client_id
            }),
        };
        if !active {
            return Ok(false);
        }
        if records.iter().any(|r| rows.contains_key(&r.token_hash)) {
            return Err("duplicate OIDC token hash".into());
        }
        for r in records {
            rows.insert(r.token_hash.clone(), r.clone());
        }
        if let IssueRequires::RedeemedCode(hash) = requires {
            codes.remove(hash);
        }
        Ok(true)
    }

    fn insert_code(&self, code: &OidcCodeRecord) -> Result<(), String> {
        self.lock()
            .codes
            .insert(code.code_hash.clone(), (code.clone(), false));
        Ok(())
    }

    fn redeem_code(&self, code_hash: &str, now: u64) -> Result<Option<OidcCodeRecord>, String> {
        let mut state = self.lock();
        let Some((code, redeemed)) = state.codes.get_mut(code_hash) else {
            return Ok(None);
        };
        if *redeemed || code.expires_at <= now {
            return Ok(None);
        }
        *redeemed = true;
        Ok(Some(code.clone()))
    }

    fn delete_code(&self, code_hash: &str) -> Result<(), String> {
        self.lock().codes.remove(code_hash);
        Ok(())
    }

    fn find(&self, token_hash: &str, now: u64) -> Result<Option<OidcTokenRecord>, String> {
        let rows = &mut self.lock().rows;
        match rows.get(token_hash) {
            Some(r) if r.is_expired(now) => {
                rows.remove(token_hash);
                Ok(None)
            }
            Some(r) => Ok(Some(r.clone())),
            None => Ok(None),
        }
    }

    fn mark_rotated(&self, token_hash: &str, now: u64) -> Result<Option<u64>, String> {
        Ok(self
            .lock()
            .rows
            .get_mut(token_hash)
            .map(|r| *r.rotated_at.get_or_insert(now)))
    }

    fn revoke_grant(&self, grant_id: &str) -> Result<usize, String> {
        let rows = &mut self.lock().rows;
        let before = rows.len();
        rows.retain(|_, r| r.grant_id != grant_id);
        Ok(before - rows.len())
    }

    fn revoke_user(&self, user_id: &str) -> Result<usize, String> {
        let mut state = self.lock();
        let InMemoryState { rows, codes } = &mut *state;
        codes.retain(|_, (c, _)| c.user_id != user_id);
        let grants: std::collections::HashSet<String> = rows
            .values()
            .filter(|r| r.user_id == user_id)
            .map(|r| r.grant_id.clone())
            .collect();
        rows.retain(|_, r| r.user_id != user_id);
        Ok(grants.len())
    }

    fn sweep_expired(&self, now: u64) -> Result<usize, String> {
        let mut state = self.lock();
        let InMemoryState { rows, codes } = &mut *state;
        let before = rows.len() + codes.len();
        rows.retain(|_, r| !r.is_expired(now));
        codes.retain(|_, (c, _)| c.expires_at > now);
        Ok(before - rows.len() - codes.len())
    }
}

/// Shared behavior tests every [`OidcTokenStore`] must pass. The SQLite
/// and Postgres stores in `pylon-runtime` run the same suite.
#[doc(hidden)]
pub mod conformance {
    use super::*;

    fn record(
        hash: &str,
        kind: OidcTokenKind,
        grant: &str,
        user: &str,
        exp: u64,
    ) -> OidcTokenRecord {
        OidcTokenRecord {
            token_hash: hash.into(),
            kind,
            grant_id: grant.into(),
            user_id: user.into(),
            client_id: "client-a".into(),
            scopes: vec!["openid".into(), "offline_access".into()],
            expires_at: exp,
            created_at: 100,
            rotated_at: None,
        }
    }

    fn code(hash: &str, user: &str, exp: u64) -> OidcCodeRecord {
        OidcCodeRecord {
            code_hash: hash.into(),
            user_id: user.into(),
            client_id: "client-a".into(),
            redirect_uri: "https://app.example/cb".into(),
            scopes: vec!["openid".into(), "offline_access".into()],
            nonce: Some("n".into()),
            code_challenge: "challenge".into(),
            expires_at: exp,
        }
    }

    /// Codes are shared by the stores `a` and `b` of one database, work once,
    /// and give no tokens after a revocation, whenever it happens.
    pub fn codes(a: &dyn OidcTokenStore, b: &dyn OidcTokenStore, tag: &str) {
        let now = 1_000;
        let h = |s: &str| format!("{tag}-code-{s}");
        let user = format!("{tag}-code-user");
        let other = format!("{tag}-code-other");
        let token = |s: &str, user: &str| {
            let grant = format!("{tag}-code-grant-{s}");
            record(&h(s), OidcTokenKind::Refresh, &grant, user, now + 600)
        };
        let issue = |store: &dyn OidcTokenStore, s: &str, user: &str| {
            store.insert_tokens(&[token(s, user)], IssueRequires::RedeemedCode(&h(s)))
        };

        // Every field survives, and only the first redemption gets the code.
        a.insert_code(&code(&h("one"), &user, now + 60)).unwrap();
        assert_eq!(issue(b, "one", &user), Ok(false), "not redeemed yet");
        let got = b.redeem_code(&h("one"), now).unwrap();
        assert_eq!(got, Some(code(&h("one"), &user, now + 60)));
        assert_eq!(a.redeem_code(&h("one"), now).unwrap(), None);
        assert_eq!(issue(a, "one", &other), Ok(false), "another user");
        assert_eq!(issue(a, "one", &user), Ok(true));
        assert_eq!(issue(a, "one", &user), Ok(false), "one grant for one code");

        // Expired, unknown and deleted codes.
        a.insert_code(&code(&h("old"), &user, now)).unwrap();
        assert_eq!(a.redeem_code(&h("old"), now).unwrap(), None);
        assert_eq!(a.redeem_code(&h("missing"), now).unwrap(), None);
        a.insert_code(&code(&h("gone"), &user, now + 60)).unwrap();
        b.delete_code(&h("gone")).unwrap();
        assert_eq!(a.redeem_code(&h("gone"), now).unwrap(), None);
        assert!(a.sweep_expired(now).unwrap() >= 1);
        assert_eq!(a.redeem_code(&h("old"), 0).unwrap(), None);

        // A revocation in another store ends an unused code, and one that is
        // being redeemed. Another user's code stays.
        for (s, owner) in [("unused", &user), ("redeeming", &user), ("kept", &other)] {
            b.insert_code(&code(&h(s), owner, now + 60)).unwrap();
        }
        assert!(b.redeem_code(&h("redeeming"), now).unwrap().is_some());
        a.revoke_user(&user).unwrap();
        assert_eq!(b.redeem_code(&h("unused"), now).unwrap(), None);
        assert_eq!(issue(b, "redeeming", &user), Ok(false));
        assert!(b.redeem_code(&h("kept"), now).unwrap().is_some());
        a.revoke_user(&other).unwrap();

        // Whichever comes first, no token is left.
        for i in 0..10 {
            let s = format!("race-{i}");
            a.insert_code(&code(&h(&s), &user, now + 60)).unwrap();
            let barrier = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                let redeem = scope.spawn(|| {
                    barrier.wait();
                    if a.redeem_code(&h(&s), now).unwrap().is_some() {
                        issue(a, &s, &user).unwrap();
                    }
                });
                barrier.wait();
                b.revoke_user(&user).unwrap();
                redeem.join().unwrap();
            });
            assert!(a.find(&h(&s), now).unwrap().is_none());
        }
    }

    /// Check that a refresh cannot restore access after either revocation path.
    pub fn concurrent_revocation(a: &dyn OidcTokenStore, b: &dyn OidcTokenStore, tag: &str) {
        for user_wide in [false, true] {
            for i in 0..10 {
                let grant = format!("{tag}-{user_wide}-{i}");
                let user = format!("user-{grant}");
                let old = record(
                    &format!("{grant}-old"),
                    OidcTokenKind::Refresh,
                    &grant,
                    &user,
                    1_000,
                );
                let next = record(
                    &format!("{grant}-next"),
                    OidcTokenKind::Access,
                    &grant,
                    &user,
                    1_000,
                );
                a.insert(&old).unwrap();
                let barrier = std::sync::Barrier::new(2);
                std::thread::scope(|scope| {
                    let issue = scope.spawn(|| {
                        barrier.wait();
                        a.insert_tokens(std::slice::from_ref(&next), IssueRequires::LiveGrant)
                    });
                    barrier.wait();
                    if user_wide {
                        b.revoke_user(&user).unwrap();
                    } else {
                        b.revoke_grant(&grant).unwrap();
                    }
                    // Either issuance won and revocation removed it, or issuance was refused.
                    let _ = issue.join().unwrap();
                });
                assert!(a.find(&next.token_hash, 100).unwrap().is_none());
                assert_eq!(
                    a.insert_tokens(std::slice::from_ref(&next), IssueRequires::LiveGrant),
                    Ok(false)
                );
            }
        }
    }

    /// Run every check against `store`. Hashes are prefixed with `tag` so
    /// a shared database (Postgres in CI) can run the suite more than once.
    pub fn run(store: &dyn OidcTokenStore, tag: &str) {
        let now = 1_000;
        let h = |s: &str| format!("{tag}-{s}");
        let g = |s: &str| format!("{tag}-grant-{s}");
        let u = |s: &str| format!("{tag}-user-{s}");

        concurrent_revocation(store, store, tag);
        codes(store, store, tag);
        // An insert failure must roll back the whole bundle.
        let existing = record(
            &h("duplicate"),
            OidcTokenKind::Refresh,
            &g("atomic"),
            &u("atomic"),
            now + 60,
        );
        let fresh = record(
            &h("rollback"),
            OidcTokenKind::Access,
            &g("atomic"),
            &u("atomic"),
            now + 60,
        );
        store.insert(&existing).unwrap();
        assert!(store
            .insert_tokens(&[fresh.clone(), existing.clone()], IssueRequires::LiveGrant)
            .is_err());
        assert!(store.find(&fresh.token_hash, now).unwrap().is_none());
        store.revoke_grant(&existing.grant_id).unwrap();
        assert_eq!(
            store.insert_tokens(std::slice::from_ref(&fresh), IssueRequires::LiveGrant),
            Ok(false)
        );

        // Round trip keeps every field.
        let access = record(&h("a1"), OidcTokenKind::Access, &g("1"), &u("1"), now + 60);
        store.insert(&access).unwrap();
        assert_eq!(store.find(&h("a1"), now).unwrap(), Some(access.clone()));
        assert_eq!(store.find(&h("missing"), now).unwrap(), None);

        // Expired rows read as missing and are deleted on lookup.
        let old = record(&h("old"), OidcTokenKind::Access, &g("1"), &u("1"), now);
        store.insert(&old).unwrap();
        assert_eq!(store.find(&h("old"), now).unwrap(), None);
        assert_eq!(
            store.find(&h("old"), 0).unwrap(),
            None,
            "lookup deleted the row"
        );

        // Rotation is set once; later calls see the first time.
        let refresh = record(
            &h("r1"),
            OidcTokenKind::Refresh,
            &g("1"),
            &u("1"),
            now + 600,
        );
        store.insert(&refresh).unwrap();
        assert_eq!(store.mark_rotated(&h("r1"), now).unwrap(), Some(now));
        assert_eq!(store.mark_rotated(&h("r1"), now + 30).unwrap(), Some(now));
        assert_eq!(
            store.find(&h("r1"), now).unwrap().unwrap().rotated_at,
            Some(now)
        );
        assert_eq!(store.mark_rotated(&h("missing"), now).unwrap(), None);

        // Revoking a grant removes its tokens and nothing else.
        let other = record(&h("a2"), OidcTokenKind::Access, &g("2"), &u("1"), now + 60);
        store.insert(&other).unwrap();
        assert_eq!(store.revoke_grant(&g("1")).unwrap(), 2);
        assert_eq!(store.find(&h("a1"), now).unwrap(), None);
        assert_eq!(store.find(&h("r1"), now).unwrap(), None);
        assert!(store.find(&h("a2"), now).unwrap().is_some());

        // Revoking a user counts grants and leaves other users alone.
        store
            .insert(&record(
                &h("a3"),
                OidcTokenKind::Access,
                &g("3"),
                &u("1"),
                now + 60,
            ))
            .unwrap();
        store
            .insert(&record(
                &h("r3"),
                OidcTokenKind::Refresh,
                &g("3"),
                &u("1"),
                now + 60,
            ))
            .unwrap();
        store
            .insert(&record(
                &h("a4"),
                OidcTokenKind::Access,
                &g("4"),
                &u("2"),
                now + 60,
            ))
            .unwrap();
        assert_eq!(store.revoke_user(&u("1")).unwrap(), 2);
        assert_eq!(store.find(&h("a2"), now).unwrap(), None);
        assert_eq!(store.find(&h("r3"), now).unwrap(), None);
        assert!(store.find(&h("a4"), now).unwrap().is_some());

        // Sweep removes expired rows only.
        store
            .insert(&record(
                &h("stale"),
                OidcTokenKind::Refresh,
                &g("5"),
                &u("2"),
                now - 1,
            ))
            .unwrap();
        assert!(store.sweep_expired(now).unwrap() >= 1);
        assert!(store.find(&h("a4"), now).unwrap().is_some());
        assert_eq!(store.find(&h("stale"), 0).unwrap(), None);
        store.revoke_user(&u("2")).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_memory_store_passes_conformance() {
        conformance::run(&InMemoryOidcTokenStore::new(), "mem");
    }

    #[test]
    fn hash_is_hex_sha256_and_not_the_token() {
        let h = hash_token("abc");
        assert_eq!(
            h,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_ne!(hash_token("abd"), h);
    }

    #[test]
    fn kind_round_trips() {
        for k in [OidcTokenKind::Access, OidcTokenKind::Refresh] {
            assert_eq!(OidcTokenKind::parse(k.as_str()), Some(k));
        }
        assert_eq!(OidcTokenKind::parse("code"), None);
    }
}
