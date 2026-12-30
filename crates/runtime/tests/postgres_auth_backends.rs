//! Live-Postgres integration tests for the four auth-state backends:
//! [`PostgresSessionBackend`], [`PostgresOAuthBackend`],
//! [`PostgresMagicCodeBackend`], [`PostgresAccountBackend`]. Schema
//! aligned with better-auth so a future migration tool can map rows
//! across.
//!
//! Skipped unless `PYLON_TEST_PG_URL` is set. Run locally with the same
//! docker-compose recipe as `postgres_backend.rs`.

use pylon_auth::{
    Account, AccountBackend, MagicCode, MagicCodeBackend, OAuthStateBackend, Session,
    SessionBackend,
};
use pylon_runtime::{
    account_backend::PostgresAccountBackend, api_key_backend::PostgresApiKeyBackend,
    audit_backend::PostgresAuditBackend, magic_code_backend::PostgresMagicCodeBackend,
    oauth_backend::PostgresOAuthBackend, oidc_token_backend::PostgresOidcTokenBackend,
    org_sso_backend::PostgresOrgSsoBackend, saml_backend::PostgresSamlBackend,
    session_backend::PostgresSessionBackend, trusted_device_backend::PostgresTrustedDeviceBackend,
    verification_backend::PostgresVerificationBackend,
};
use pylon_storage::pg_datastore::PgPool;
use std::sync::Arc;
use std::time::Duration;

fn pg_url() -> Option<String> {
    std::env::var("PYLON_TEST_PG_URL").ok()
}

/// A shared pool the auth backends check connections out of, mirroring
/// production where every backend holds an `Arc` to the entity store's
/// pool instead of opening its own dedicated connection.
fn pool(url: &str) -> Arc<PgPool> {
    PgPool::connect(url, 4, Duration::from_secs(10)).expect("pool connect")
}

#[test]
fn session_backend_roundtrip() {
    let Some(url) = pg_url() else {
        return;
    };
    let b = PostgresSessionBackend::with_pool(pool(&url)).expect("with_pool");
    let mut s = Session::new("user_pg_session".into());
    s.second_factor_at = Some(1_700_000_000);
    s.merged_guest_id = Some("guest_1".into());
    b.insert(&s).unwrap();
    let all = b.load_all().unwrap();
    assert!(all.iter().any(|x| x.token == s.token));
    assert_eq!(b.load(&s.token), Ok(Some(s.clone())));
    assert_eq!(b.remove(&s.token), Ok(true));
    assert_eq!(b.load(&s.token), Ok(None));
    let all = b.load_all().unwrap();
    assert!(!all.iter().any(|x| x.token == s.token));
    // A batched remove takes several at once.
    let a = Session::new("user_pg_a".into());
    let c = Session::new("user_pg_b".into());
    b.insert(&a).unwrap();
    b.insert(&c).unwrap();
    b.remove_many(&[a.token.clone(), c.token.clone()]).unwrap();
    let all = b.load_all().unwrap();
    assert!(!all.iter().any(|x| x.token == a.token || x.token == c.token));
}

#[test]
fn oauth_state_backend_take_is_atomic_single_use() {
    let Some(url) = pg_url() else {
        return;
    };
    let b = PostgresOAuthBackend::with_pool(pool(&url)).expect("with_pool");
    let s = pylon_auth::OAuthState {
        provider: "google".into(),
        callback_url: "https://app/dash".into(),
        error_callback_url: "https://app/login".into(),
        pkce_verifier: None,
        handoff_binding: Some("abc".into()),
        client_binding: Some("def".into()),
        guest_binding: Some("guest_pg".into()),
        expires_at: 9_999_999_999,
    };
    // The first write of a process also removes expired rows.
    let mut expired = s.clone();
    expired.expires_at = 100;
    b.put("tok_pg_oauth_expired", &expired).unwrap();
    let b = PostgresOAuthBackend::with_pool(pool(&url)).expect("with_pool");
    b.put("tok_pg_oauth", &s).unwrap();
    let left = pool(&url)
        .with_client(|c| {
            c.query(
                "SELECT 1 FROM _pylon_oauth_state WHERE token = 'tok_pg_oauth_expired'",
                &[],
            )
        })
        .unwrap();
    assert!(left.is_empty());
    let got = b.take("tok_pg_oauth", 0).expect("first take wins");
    assert_eq!(got.provider, "google");
    assert_eq!(got.callback_url, "https://app/dash");
    assert_eq!(got.error_callback_url, "https://app/login");
    assert_eq!(got.handoff_binding.as_deref(), Some("abc"));
    assert_eq!(got.client_binding.as_deref(), Some("def"));
    assert_eq!(got.guest_binding.as_deref(), Some("guest_pg"));
    // Second take returns None — DELETE … RETURNING is atomic so
    // concurrent callbacks for the same token can't both succeed.
    assert!(b.take("tok_pg_oauth", 0).is_none());
}

#[test]
fn magic_code_backend_replace_get_bump_remove() {
    let Some(url) = pg_url() else {
        return;
    };
    let b = PostgresMagicCodeBackend::with_pool(pool(&url)).expect("with_pool");
    let mc = MagicCode {
        email: "mc_pg@example.com".into(),
        code: "654321".into(),
        expires_at: 9_999_999_999,
        attempts: 0,
    };
    assert_eq!(b.replace(&mc.email, None, &mc), Ok(true));
    let got = b.get(&mc.email).expect("present");
    assert_eq!(got.code, "654321");
    assert_eq!(b.take_attempt(&mc.email, "654321", 1, 100), Ok(true));
    assert_eq!(b.take_attempt(&mc.email, "654321", 1, 100), Ok(false));
    assert_eq!(b.get(&mc.email).unwrap().attempts, 1);
    // One of two servers with the right code uses it, and an older code that
    // was replaced removes nothing.
    assert_eq!(b.consume(&mc.email, "111111"), Ok(false));
    assert_eq!(b.consume(&mc.email, "654321"), Ok(true));
    assert_eq!(b.consume(&mc.email, "654321"), Ok(false));
    assert_eq!(b.replace(&mc.email, None, &mc), Ok(true));
    assert_eq!(b.get(&mc.email).unwrap().attempts, 0);
    b.remove(&mc.email);
    assert!(b.get(&mc.email).is_none());
}

#[test]
fn account_backend_better_auth_schema_full_roundtrip() {
    // Validates the full better-auth-aligned column set: id, user_id,
    // provider_id, account_id, access/refresh/id tokens, expires-at
    // pair, scope, password (for the future credential provider),
    // created/updated_at. UPSERT on (provider_id, account_id) refreshes
    // the token bundle without losing the row id.
    let Some(url) = pg_url() else {
        return;
    };
    let b = PostgresAccountBackend::with_pool(pool(&url)).expect("with_pool");

    let now: u64 = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let initial = Account {
        id: "acct_pg_full_1".into(),
        user_id: "user_pg_acct".into(),
        provider_id: "google".into(),
        account_id: "google_sub_full_1".into(),
        access_token: Some("at_v1".into()),
        refresh_token: Some("rt_v1".into()),
        id_token: Some("id_v1".into()),
        access_token_expires_at: Some(now + 3600),
        refresh_token_expires_at: Some(now + 30 * 24 * 3600),
        scope: Some("email profile openid".into()),
        password: None,
        avatar_url: None,
        external_orgs: None,
        created_at: now,
        updated_at: now,
    };
    b.upsert(&initial);
    let got = b
        .find_by_provider("google", "google_sub_full_1")
        .expect("present");
    assert_eq!(got.user_id, "user_pg_acct");
    assert_eq!(got.access_token.as_deref(), Some("at_v1"));
    assert_eq!(got.scope.as_deref(), Some("email profile openid"));
    assert!(got.access_token_expires_at.is_some());
    assert!(got.refresh_token_expires_at.is_some());

    // Re-upsert with refreshed tokens — id should stay stable on the
    // existing row because of the (provider_id, account_id) UNIQUE
    // constraint; only token fields + updated_at should change.
    let refreshed = Account {
        access_token: Some("at_v2".into()),
        updated_at: now + 100,
        ..initial.clone()
    };
    b.upsert(&refreshed);
    let got = b.find_by_provider("google", "google_sub_full_1").unwrap();
    assert_eq!(got.access_token.as_deref(), Some("at_v2"));
    assert_eq!(got.updated_at, now + 100);
}

#[test]
fn account_backend_credential_provider_stores_password() {
    // The `password` column reserves space for email/password auth
    // (better-auth's `provider_id="credential"` rows). This test
    // exists to guarantee the column is wired end-to-end against PG —
    // without it, adding password auth later would silently lose the
    // hash and fall through to "user has no way to sign in."
    let Some(url) = pg_url() else {
        return;
    };
    let b = PostgresAccountBackend::with_pool(pool(&url)).expect("with_pool");
    let now = 42u64;
    let cred = Account {
        id: "acct_pg_cred".into(),
        user_id: "user_pg_cred".into(),
        provider_id: "credential".into(),
        account_id: "user_pg_cred".into(),
        access_token: None,
        refresh_token: None,
        id_token: None,
        access_token_expires_at: None,
        refresh_token_expires_at: None,
        scope: None,
        password: Some("argon2id$dummy_hash".into()),
        avatar_url: None,
        external_orgs: None,
        created_at: now,
        updated_at: now,
    };
    b.upsert(&cred);
    let got = b.find_by_provider("credential", "user_pg_cred").unwrap();
    assert_eq!(got.password.as_deref(), Some("argon2id$dummy_hash"));
    assert!(got.access_token.is_none());
}

#[test]
fn account_backend_find_for_user_lists_multi_provider() {
    let Some(url) = pg_url() else {
        return;
    };
    let b = PostgresAccountBackend::with_pool(pool(&url)).expect("with_pool");
    let now = 1u64;
    let user = "user_pg_multi";
    for (provider, sub) in [("google", "g_sub_multi"), ("github", "gh_sub_multi")] {
        b.upsert(&Account {
            id: format!("acct_pg_{provider}"),
            user_id: user.into(),
            provider_id: provider.into(),
            account_id: sub.into(),
            access_token: Some("at".into()),
            refresh_token: None,
            id_token: None,
            access_token_expires_at: None,
            refresh_token_expires_at: None,
            scope: None,
            password: None,
            avatar_url: None,
            external_orgs: None,
            created_at: now,
            updated_at: now,
        });
    }
    let mine = b.find_for_user(user);
    assert_eq!(mine.len(), 2);
    assert!(mine.iter().any(|a| a.provider_id == "google"));
    assert!(mine.iter().any(|a| a.provider_id == "github"));

    assert!(b.unlink("github", "gh_sub_multi"));
    assert_eq!(b.find_for_user(user).len(), 1);
}

/// The consolidation invariant: every auth backend checks connections out of
/// ONE shared pool, so building all ten opens ZERO new Postgres connections.
/// Before this, each backend held its own dedicated connection — the datastore
/// pool PLUS ~10 — which pinned an app at a small managed Postgres's cap
/// (PlanetScale PS_5, ~25) and got the next redeploy refused.
///
/// We tag this run's connections with a unique `application_name` and count
/// them in `pg_stat_activity`. The count after building all ten backends must
/// equal the count right after the pool opens. A backend that regressed to a
/// dedicated `connect(url)` would raise the count and fail here.
#[test]
fn auth_backends_share_one_pool_not_one_conn_each() {
    let Some(url) = pg_url() else {
        return;
    };
    let app = format!("pylon_share_test_{}", std::process::id());
    let sep = if url.contains('?') { '&' } else { '?' };
    let tagged = format!("{url}{sep}application_name={app}");

    let p = PgPool::connect(&tagged, 3, Duration::from_secs(10)).expect("pool connect");
    let count = |p: &Arc<PgPool>| -> i64 {
        p.with_client(|c| {
            c.query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE application_name = $1",
                &[&app],
            )
            .map(|r| r.get::<_, i64>(0))
        })
        .expect("count our connections")
    };

    // Baseline: the pool's eager connections, tagged with our app_name.
    let baseline = count(&p);
    assert!(
        baseline >= 1,
        "pool should hold at least one tagged connection"
    );

    // Build every auth backend on the SAME pool. Each runs its schema
    // bootstrap through a checked-out pooled connection.
    let _session = PostgresSessionBackend::with_pool(p.clone()).expect("session");
    let _oauth = PostgresOAuthBackend::with_pool(p.clone()).expect("oauth");
    let _magic = PostgresMagicCodeBackend::with_pool(p.clone()).expect("magic");
    let _account = PostgresAccountBackend::with_pool(p.clone()).expect("account");
    let _api_key = PostgresApiKeyBackend::with_pool(p.clone()).expect("api_key");
    let _verification = PostgresVerificationBackend::with_pool(p.clone()).expect("verification");
    let _audit = PostgresAuditBackend::with_pool(p.clone()).expect("audit");
    let _trusted = PostgresTrustedDeviceBackend::with_pool(p.clone()).expect("trusted_device");
    let _org_sso = PostgresOrgSsoBackend::with_pool(p.clone()).expect("org_sso");
    let _saml = PostgresSamlBackend::with_pool(p.clone()).expect("saml");

    // The whole point: ten backends, zero new connections.
    let after = count(&p);
    assert_eq!(
        after, baseline,
        "building the auth backends must not open new connections — they share the pool"
    );
    assert!(
        after <= p.max_size() as i64,
        "tagged connection count {after} must not exceed the pool size {}",
        p.max_size()
    );
}

#[test]
fn verification_backend_consumes_all_tokens_of_one_user() {
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_auth::verification::{TokenKind, VerificationBackend, VerificationToken};
    let b = PostgresVerificationBackend::with_pool(pool(&url)).expect("with_pool");
    let run = format!("{:x}", rand::random::<u64>());
    let id = |name: &str| format!("vt_{name}_{run}");
    let (user, other) = (format!("u-1-{run}"), format!("u-2-{run}"));
    let token = |id: &str, user_id: Option<&str>| VerificationToken {
        id: id.into(),
        kind: TokenKind::EmailChange,
        email: "a@b.com".into(),
        user_id: user_id.map(String::from),
        payload: None,
        token_hash: "h".into(),
        token_prefix: "abcd1234".into(),
        created_at: 100,
        expires_at: 9_999_999_999,
        consumed_at: None,
    };
    b.put(&token(&id("mine"), Some(&user))).unwrap();
    b.put(&token(&id("other"), Some(&other))).unwrap();
    b.put(&token(&id("inbox"), None)).unwrap();
    let pending = b.unconsumed_for_user(&user).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, id("mine"));
    assert_eq!(b.consume_all_for_user(&user, 200), Ok(1));
    assert_eq!(b.consume_all_for_user(&user, 300), Ok(0));
    assert_eq!(b.get(&id("mine")).unwrap().consumed_at, Some(200));
    assert_eq!(b.get(&id("other")).unwrap().consumed_at, None);
    assert_eq!(b.get(&id("inbox")).unwrap().consumed_at, None);
    assert!(b.unconsumed_for_user(&user).unwrap().is_empty());
}

#[test]
fn verification_store_keeps_a_pending_totp_secret_and_voids_inbox_tokens() {
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_auth::verification::{TokenKind, VerificationStore};
    let store = || {
        VerificationStore::with_backend(Box::new(
            PostgresVerificationBackend::with_pool(pool(&url)).expect("with_pool"),
        ))
    };
    let run = format!("{:x}", rand::random::<u64>());
    let user = format!("u-totp-{run}");
    store()
        .store_pending_totp(&user, "sealed-1", "old")
        .unwrap();
    store()
        .store_pending_totp(&user, "sealed-2", "old")
        .unwrap();
    let pending = store().pending_totp(&user).unwrap().expect("pending");
    assert_eq!(pending.sealed_secret(), "sealed-2");
    assert!(pending.replaces("old") && !pending.replaces("other"));
    let id = pending.id;
    assert!(store().consume_pending_totp(&id));
    assert!(!store().consume_pending_totp(&id));
    assert_eq!(store().pending_totp(&user).unwrap(), None);

    let email = format!("{run}@corp.test");
    let mint =
        |kind, user_id: Option<&str>| store().mint(kind, &email, user_id.map(String::from), None);
    let reset = mint(TokenKind::PasswordReset, None);
    let link = mint(TokenKind::MagicLink, None);
    let change = mint(TokenKind::EmailChange, Some(&user));
    assert_eq!(store().revoke_for_email(&email), Ok(2));
    for (token, kind) in [
        (&reset, TokenKind::PasswordReset),
        (&link, TokenKind::MagicLink),
    ] {
        assert!(store().consume(&token.plaintext, kind).is_err());
    }
    store()
        .store_pending_totp(&user, "sealed-3", "old")
        .unwrap();
    store().discard_minted(&change).unwrap();
    assert!(store()
        .consume(&change.plaintext, TokenKind::EmailChange)
        .is_err());
    assert!(store().pending_totp(&user).unwrap().is_some());
}

#[test]
fn session_handoff_backend_is_single_use_and_keeps_the_binding() {
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_auth::session_handoff::{AccountLink, SessionHandoff, SessionHandoffBackend};
    let b = pylon_runtime::session_handoff_backend::PostgresSessionHandoffBackend::with_pool(pool(
        &url,
    ))
    .expect("with_pool");
    let h = SessionHandoff {
        user_id: "user_pg_handoff".into(),
        link: AccountLink {
            provider: "google".into(),
            account_id: "sub_pg_handoff".into(),
        },
        target_host: "feedback.acme.com".into(),
        redirect_url: "https://feedback.acme.com/p".into(),
        binding: Some("bind_hash".into()),
        expires_at: 9_999_999_999,
    };
    b.put("hash_pg_handoff", &h);
    assert_eq!(b.take("hash_pg_handoff", 0), Some(h.clone()));
    // DELETE … RETURNING: the second take finds nothing.
    assert_eq!(b.take("hash_pg_handoff", 0), None);
    // The codes of one user are removed, and no others.
    let other = SessionHandoff {
        user_id: "user_pg_handoff_other".into(),
        ..h.clone()
    };
    b.put("hash_pg_handoff_mine", &h);
    b.put("hash_pg_handoff_other", &other);
    assert_eq!(b.revoke_for_user("user_pg_handoff"), Ok(1));
    assert_eq!(b.take("hash_pg_handoff_mine", 0), None);
    assert_eq!(b.take("hash_pg_handoff_other", 0), Some(other));
    // Expired rows are refused.
    b.put(
        "hash_pg_handoff_old",
        &SessionHandoff {
            expires_at: 10,
            ..h
        },
    );
    assert_eq!(b.take("hash_pg_handoff_old", 100), None);
}

/// The browser and the guest that started an org SSO or SAML flow survive the
/// Postgres state round trip (the callback signs in only that browser and
/// merges only that guest).
#[test]
fn sso_and_saml_state_keep_the_bindings() {
    use pylon_auth::org_sso::{OrgSsoStateRecord, OrgSsoStore};
    use pylon_auth::saml::{SamlStateRecord, SamlStore};
    let Some(url) = pg_url() else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let sso = PostgresOrgSsoBackend::with_pool(pool(&url)).expect("with_pool");
    sso.save_state(OrgSsoStateRecord {
        state: "st_pg_guest".into(),
        org_id: "org_pg".into(),
        pkce_verifier: "v".into(),
        nonce: "n".into(),
        callback_url: "https://app/cb".into(),
        error_callback_url: "https://app/err".into(),
        created_at: now,
        guest_binding: Some("guest_sso".into()),
        browser_binding: Some("browser_sso".into()),
    });
    let got = sso.take_state("st_pg_guest", "org_pg").expect("state");
    assert_eq!(got.guest_binding.as_deref(), Some("guest_sso"));
    assert_eq!(got.browser_binding.as_deref(), Some("browser_sso"));

    let saml = PostgresSamlBackend::with_pool(pool(&url)).expect("with_pool");
    saml.save_state(SamlStateRecord {
        relay_state: "rs_pg_guest".into(),
        org_id: "org_pg".into(),
        request_id: "req".into(),
        callback_url: "https://app/cb".into(),
        error_callback_url: "https://app/err".into(),
        created_at: now,
        guest_binding: Some("guest_saml".into()),
        browser_binding: Some("browser_saml".into()),
    });
    let got = saml.take_state("rs_pg_guest", "org_pg").expect("state");
    assert_eq!(got.guest_binding.as_deref(), Some("guest_saml"));
    assert_eq!(got.browser_binding.as_deref(), Some("browser_saml"));
}

#[test]
fn oidc_token_backend_passes_conformance() {
    let Some(url) = pg_url() else {
        return;
    };
    let b = PostgresOidcTokenBackend::with_pool(pool(&url)).expect("with_pool");
    // Unique tag per run: the suite's rows never collide with an earlier
    // run's on a shared database.
    let tag = format!(
        "pg-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    pylon_auth::oidc_tokens::conformance::run(&b, &tag);
    // A code issued by one server, redeemed and revoked by another.
    let other = PostgresOidcTokenBackend::with_pool(pool(&url)).expect("with_pool");
    pylon_auth::oidc_tokens::conformance::codes(&b, &other, &format!("{tag}-two"));
}

/// Concurrent refreshes with one refresh token rotate it once.
#[test]
fn oidc_token_backend_rotation_is_set_once_under_concurrency() {
    use pylon_auth::oidc_tokens::{IssueRequires, OidcTokenKind, OidcTokenRecord, OidcTokenStore};
    let Some(url) = pg_url() else {
        return;
    };
    let b = Arc::new(PostgresOidcTokenBackend::with_pool(pool(&url)).expect("with_pool"));
    let hash = format!(
        "pg-race-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let token = OidcTokenRecord {
        token_hash: hash.clone(),
        kind: OidcTokenKind::Refresh,
        grant_id: format!("{hash}-grant"),
        user_id: format!("{hash}-user"),
        client_id: "c".into(),
        scopes: vec!["openid".into(), "offline_access".into()],
        expires_at: 9_999_999_999,
        created_at: 1,
        rotated_at: None,
    };
    b.insert(&token).unwrap();
    let rotated_at = || b.find(&hash, 1_000).unwrap().unwrap().rotated_at;
    let times: Vec<Option<u64>> = std::thread::scope(|scope| {
        let refreshes: Vec<_> = (0..8u64)
            .map(|i| {
                let next = OidcTokenRecord {
                    token_hash: format!("{hash}-{i}"),
                    created_at: 1_000 + i,
                    ..token.clone()
                };
                let (b, hash, rotated_at) = (&b, &hash, &rotated_at);
                scope.spawn(move || {
                    let requires = IssueRequires::RefreshToken {
                        hash,
                        rotated_since: 900,
                    };
                    assert_eq!(b.insert_tokens(&[next], requires), Ok(true));
                    rotated_at()
                })
            })
            .collect();
        refreshes.into_iter().map(|r| r.join().unwrap()).collect()
    });
    assert!(times[0].is_some());
    assert!(times.iter().all(|t| *t == times[0]), "{times:?}");
    b.revoke_grant(&format!("{hash}-grant")).unwrap();
}

/// Requests that create keys together never pass the limit, and another
/// user's keys do not count.
fn keeps_the_key_limit(api_keys: &dyn pylon_auth::api_key::ApiKeyBackend) {
    let run = format!("{:x}", rand::random::<u64>());
    let key = |owner: &str, n: usize| pylon_auth::api_key::ApiKey {
        id: format!("key_{owner}_{n}_{run}"),
        user_id: format!("{owner}-{run}"),
        name: "k".into(),
        prefix: "p".into(),
        secret_hash: "h".into(),
        scopes: None,
        expires_at: None,
        last_used_at: None,
        created_at: 100,
    };
    assert!(api_keys.put_within_limit(&key("other", 0), 3).unwrap());
    let stored = std::thread::scope(|s| {
        let tries: Vec<_> = (0..12)
            .map(|n| {
                let key = key("limited", n);
                s.spawn(move || api_keys.put_within_limit(&key, 3).unwrap())
            })
            .collect();
        tries
            .into_iter()
            .map(|t| t.join().unwrap())
            .filter(|ok| *ok)
            .count()
    });
    assert_eq!(stored, 3);
    assert_eq!(
        api_keys
            .list_for_user(&format!("limited-{run}"))
            .unwrap()
            .len(),
        3
    );
    // Only the owner deletes a key, and only once.
    let (other, owner) = (key("other", 0), format!("limited-{run}"));
    assert_eq!(api_keys.delete_owned(&other.id, &owner), Ok(false));
    assert_eq!(api_keys.delete_owned(&other.id, &other.user_id), Ok(true));
    assert_eq!(api_keys.delete_owned(&other.id, &other.user_id), Ok(false));
}

#[test]
fn every_key_store_keeps_the_limit() {
    keeps_the_key_limit(&pylon_auth::api_key::InMemoryApiKeyBackend::new());
    keeps_the_key_limit(&pylon_runtime::api_key_backend::SqliteApiKeyBackend::in_memory().unwrap());
    if let Some(url) = pg_url() {
        keeps_the_key_limit(&PostgresApiKeyBackend::with_pool(pool(&url)).unwrap());
    }
}

/// Each store removes every credential of one user, reports the count, and
/// leaves another user's credentials alone.
fn clears_one_user(
    sessions: &dyn SessionBackend,
    api_keys: &dyn pylon_auth::api_key::ApiKeyBackend,
    accounts: &dyn AccountBackend,
    devices: &dyn pylon_auth::trusted_device::TrustedDeviceStore,
) {
    use pylon_auth::{api_key::ApiKey, trusted_device::TrustedDevice};
    let run = format!("{:x}", rand::random::<u64>());
    let (user, other) = (format!("u-1-{run}"), format!("u-2-{run}"));
    for (owner, n) in [(&user, 1), (&user, 2), (&other, 3)] {
        sessions.insert(&Session::new(owner.clone())).unwrap();
        api_keys
            .put(&ApiKey {
                id: format!("key_{n}_{run}"),
                user_id: owner.clone(),
                name: "k".into(),
                prefix: "p".into(),
                secret_hash: "h".into(),
                scopes: None,
                expires_at: None,
                last_used_at: None,
                created_at: 100,
            })
            .unwrap();
        accounts.upsert(&Account {
            id: format!("acc_{n}_{run}"),
            user_id: owner.clone(),
            provider_id: "google".into(),
            account_id: format!("sub_{n}_{run}"),
            access_token: None,
            refresh_token: None,
            id_token: None,
            access_token_expires_at: None,
            refresh_token_expires_at: None,
            scope: None,
            password: None,
            avatar_url: None,
            external_orgs: None,
            created_at: 1,
            updated_at: 1,
        });
        devices.create(TrustedDevice::mint(owner.clone(), None, 60));
    }
    let stored_sessions = |owner: &str| sessions.load_for_user(owner).unwrap().len();
    assert_eq!(stored_sessions(&user), 2);

    assert_eq!(sessions.remove_for_user(&user), Ok(2));
    assert_eq!(api_keys.delete_for_user(&user), Ok(2));
    assert_eq!(accounts.delete_for_user(&user), Ok(2));
    assert_eq!(devices.revoke_all_for_user(&user), Ok(2));
    for (owner, left) in [(&user, 0), (&other, 1)] {
        assert_eq!(stored_sessions(owner), left);
        assert_eq!(api_keys.list_for_user(owner).unwrap().len(), left);
        assert_eq!(accounts.find_for_user(owner).len(), left);
        assert_eq!(devices.list_for_user(owner).len(), left);
    }
    // Nothing left is a success, so a retry can finish.
    assert_eq!(api_keys.delete_for_user(&user), Ok(0));
}

#[test]
fn sqlite_credential_stores_clear_one_user() {
    use pylon_runtime::{
        account_backend::SqliteAccountBackend, api_key_backend::SqliteApiKeyBackend,
        session_backend::SqliteSessionBackend, trusted_device_backend::SqliteTrustedDeviceBackend,
    };
    clears_one_user(
        &SqliteSessionBackend::in_memory().unwrap(),
        &SqliteApiKeyBackend::in_memory().unwrap(),
        &SqliteAccountBackend::in_memory().unwrap(),
        &SqliteTrustedDeviceBackend::in_memory().unwrap(),
    );
}

#[test]
fn postgres_credential_stores_clear_one_user() {
    let Some(url) = pg_url() else {
        return;
    };
    let p = pool(&url);
    clears_one_user(
        &PostgresSessionBackend::with_pool(p.clone()).unwrap(),
        &PostgresApiKeyBackend::with_pool(p.clone()).unwrap(),
        &PostgresAccountBackend::with_pool(p.clone()).unwrap(),
        &PostgresTrustedDeviceBackend::with_pool(p).unwrap(),
    );
}

fn conditional_link_writes(accounts: &dyn AccountBackend) {
    let link = |id: &str, user: &str, token: &str| Account {
        id: format!("{id}_{user}"),
        user_id: user.into(),
        provider_id: "conditional".into(),
        account_id: id.into(),
        access_token: Some(token.into()),
        refresh_token: None,
        id_token: None,
        access_token_expires_at: None,
        refresh_token_expires_at: None,
        scope: None,
        password: None,
        avatar_url: None,
        external_orgs: None,
        created_at: 1,
        updated_at: 1,
    };
    let id = pylon_kernel::util::generate_id();
    assert_eq!(accounts.update_existing(&link(&id, "u1", "a")), Ok(false));
    assert!(accounts.find_by_provider("conditional", &id).is_none());

    assert_eq!(accounts.insert_new(&link(&id, "u1", "a")), Ok(true));
    assert_eq!(accounts.insert_new(&link(&id, "u2", "b")), Ok(false));
    assert_eq!(accounts.update_existing(&link(&id, "u2", "b")), Ok(false));
    assert_eq!(accounts.update_existing(&link(&id, "u1", "c")), Ok(true));

    let stored = accounts.find_by_provider("conditional", &id).unwrap();
    assert_eq!(stored.user_id, "u1");
    assert_eq!(stored.access_token.as_deref(), Some("c"));
    assert!(accounts.unlink("conditional", &id));
}

#[test]
fn in_process_account_backends_write_links_conditionally() {
    use pylon_runtime::account_backend::SqliteAccountBackend;
    conditional_link_writes(&SqliteAccountBackend::in_memory().unwrap());
    conditional_link_writes(&pylon_auth::InMemoryAccountBackend::new());
}

#[test]
fn postgres_account_backend_writes_links_conditionally() {
    let Some(url) = pg_url() else {
        return;
    };
    conditional_link_writes(&PostgresAccountBackend::with_pool(pool(&url)).expect("with_pool"));
}

/// Run `one` and `two` at the same time.
fn together<A: Send, B: Send>(
    one: impl FnOnce() -> A + Send,
    two: impl FnOnce() -> B + Send,
) -> (A, B) {
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|s| {
        let first = s.spawn(|| {
            start.wait();
            one()
        });
        start.wait();
        let second = two();
        (first.join().unwrap(), second)
    })
}

/// A session that is ended by its id is gone, also when a refresh gives it a
/// new token at the same time, and no other session goes with it.
fn a_session_ends_during_its_refresh(store: &pylon_auth::SessionStore, rounds: usize) {
    for _ in 0..rounds {
        let user = format!("u-{:x}", rand::random::<u64>());
        let session = store.create(user.clone());
        let kept = store.create(user.clone());
        let (refreshed, ended) = together(
            || store.refresh(&session.token).unwrap(),
            || store.try_revoke_by_id(&user, &session.id).unwrap(),
        );
        assert!(ended);
        let left = store.list_for_user(&user);
        assert_eq!(left, vec![kept]);
        assert_eq!(store.get(&session.token), None);
        if let Some(refreshed) = refreshed {
            assert_eq!(store.get(&refreshed.token), None);
        }
        assert_eq!(store.try_revoke_by_id(&user, &session.id), Ok(false));
        assert_eq!(store.try_revoke_by_id("somebody", &left[0].id), Ok(false));
    }
}

/// Requests that change one session at the same time, on one server or on
/// two, keep each other's changes, also while it is refreshed.
fn session_changes_add_up(
    one: &pylon_auth::SessionStore,
    two: &pylon_auth::SessionStore,
    rounds: usize,
) {
    for _ in 0..rounds {
        let user = format!("u-{:x}", rand::random::<u64>());
        let session = one.create(user.clone());
        let token = session.token.as_str();
        assert!(two.get(token).is_some());
        let org = || Some("org-1".to_string());
        together(
            || {
                assert_eq!(one.mark_second_factor(token), Ok(true));
                assert!(one.set_device(token, "phone".into()));
                assert_eq!(one.mark_merged_guest(token, "guest_1"), Ok(true));
            },
            || assert_eq!(two.try_set_tenant(token, org()), Ok(true)),
        );
        for store in [one, two] {
            let stored = store.get_current(token).unwrap();
            assert_eq!(stored.tenant_id, org());
            assert_eq!(stored.device.as_deref(), Some("phone"));
            assert!(stored.second_factor_at.is_some());
        }
        // The server that made a change answers with it from memory too.
        assert_eq!(two.get(token).unwrap().tenant_id, org());

        let (refreshed, changed) = together(
            || one.refresh(token).unwrap().unwrap(),
            || two.try_set_tenant(token, None).unwrap(),
        );
        let stored = one.get(&refreshed.token).unwrap();
        assert!(stored.second_factor_at.is_some());
        assert_eq!(stored.merged_guest_id.as_deref(), Some("guest_1"));
        if changed {
            assert_eq!(stored.tenant_id, None);
        }

        assert!(one.upgrade(&refreshed.token, format!("{user}-real")));
        let stored = two.get_current(&refreshed.token).unwrap();
        assert_eq!(stored.user_id, format!("{user}-real"));
        assert_eq!(stored.second_factor_at, None);
        assert_eq!(stored.device.as_deref(), Some("phone"));
    }
}

/// Of two requests that remove the last two links, one is refused.
fn the_last_link_stays(accounts: &dyn AccountBackend, rounds: usize) {
    use pylon_auth::Unlink;
    for _ in 0..rounds {
        let user = format!("u-{:x}", rand::random::<u64>());
        let link = |provider: &str| {
            let account = Account {
                id: format!("{provider}-{user}"),
                user_id: user.clone(),
                provider_id: provider.into(),
                account_id: user.clone(),
                access_token: None,
                refresh_token: None,
                id_token: None,
                access_token_expires_at: None,
                refresh_token_expires_at: None,
                scope: None,
                password: None,
                avatar_url: None,
                external_orgs: None,
                created_at: 1,
                updated_at: 1,
            };
            assert_eq!(accounts.insert_new(&account), Ok(true));
            account.id
        };
        let (google, github) = (link("google"), link("github"));
        let unlink = |id: &str, other| accounts.unlink_unless_last(&user, id, other).unwrap();
        let (a, b) = together(|| unlink(&google, false), || unlink(&github, false));
        assert!(
            matches!(
                (a, b),
                (Unlink::Removed, Unlink::LastWay) | (Unlink::LastWay, Unlink::Removed)
            ),
            "{a:?} {b:?}"
        );
        let left = accounts.find_for_user(&user);
        assert_eq!(left.len(), 1);
        let id = &left[0].id;
        assert_eq!(
            accounts.unlink_unless_last("somebody", id, true),
            Ok(Unlink::NotFound)
        );
        assert_eq!(unlink(id, true), Unlink::Removed);
        assert_eq!(unlink(id, true), Unlink::NotFound);
    }
}

/// Requests at the same time leave one token that works.
fn one_email_change_is_left(tokens: &pylon_auth::verification::VerificationStore, rounds: usize) {
    use pylon_auth::verification::TokenKind::{EmailChange, TotpEnroll};
    for _ in 0..rounds {
        let user = format!("u-{:x}", rand::random::<u64>());
        tokens.store_pending_totp(&user, "sealed", "old").unwrap();
        let ask = || {
            tokens
                .mint_only(EmailChange, "new@corp.test", &user, None)
                .unwrap()
                .plaintext
        };
        let (a, b) = together(ask, ask);
        let works = |t: &str| tokens.check(t, EmailChange).is_ok();
        assert!(works(&a) != works(&b));
        let live = if works(&a) { &a } else { &b };
        // Giving up on one that was replaced leaves the later one.
        let earlier = tokens
            .mint_only(TotpEnroll, "", &format!("{user}-2"), None)
            .unwrap();
        let later = tokens
            .mint_only(TotpEnroll, "", &format!("{user}-2"), None)
            .unwrap();
        tokens.discard_minted(&earlier).unwrap();
        assert!(tokens.check(&later.plaintext, TotpEnroll).is_ok());
        tokens.discard_minted(&later).unwrap();
        assert!(tokens.check(&later.plaintext, TotpEnroll).is_err());
        assert!(tokens.check(live, TotpEnroll).is_err());
        assert!(tokens.consume(live, EmailChange).is_ok());
        assert!(tokens.check(live, EmailChange).is_err());
        assert!(tokens.pending_totp(&user).unwrap().is_some());
    }
}

/// The parts one server builds its code stores from. Each call makes another
/// server on the same database.
struct CodeServer {
    magic: Box<dyn MagicCodeBackend>,
    phone: Box<dyn pylon_auth::phone::PhoneCodeBackend>,
    ledger: std::sync::Arc<dyn pylon_auth::code_policy::CodeFailureLedger>,
}

/// Two servers that are asked for a code together send one, and it works.
fn one_code_is_sent(server: impl Fn() -> CodeServer, rounds: usize) {
    use pylon_auth::code_policy::{CodeGuard, CodePolicy, CodePurpose};
    use pylon_auth::{phone::PhoneCodeStore, MagicCodeStore};
    let stores = || {
        let CodeServer {
            magic,
            phone,
            ledger,
        } = server();
        let guard = CodeGuard::new(CodePolicy::default(), ledger);
        (
            MagicCodeStore::with_backend(magic).with_guard(guard.clone()),
            PhoneCodeStore::with_backend(phone).with_guard(guard),
        )
    };
    let (one, two) = (stores(), stores());
    let ledgers = (server().ledger, server().ledger);
    fn sent<E: std::fmt::Debug>(a: Result<String, E>, b: Result<String, E>) -> String {
        match (a, b) {
            (Ok(code), Err(_)) | (Err(_), Ok(code)) => code,
            both => panic!("{both:?}"),
        }
    }
    for _ in 0..rounds {
        let key = format!("sent:{:x}", rand::random::<u64>());
        let (a, b) = together(
            || ledgers.0.record_unless_since(&key, 100, 40),
            || ledgers.1.record_unless_since(&key, 100, 40),
        );
        assert!(a != b);
        assert_eq!(ledgers.0.count_since(&key, 0), 1);
        assert!(ledgers.0.record_unless_since(&key, 161, 101));

        let email = format!("{:x}@corp.test", rand::random::<u64>());
        let (a, b) = together(|| one.0.try_create(&email), || two.0.try_create(&email));
        let code = sent(a, b);
        assert_eq!(one.0.try_verify(&email, &code), Ok(()));

        let ask = |store: &MagicCodeStore| {
            store.try_create_for(CodePurpose::TotpEnroll, "u-1", &email, "")
        };
        let (a, b) = together(|| ask(&one.0), || ask(&two.0));
        let code = sent(a, b);
        let works = two
            .0
            .try_verify_for(CodePurpose::TotpEnroll, "u-1", &email, &code, "");
        assert_eq!(works, Ok(()));

        let phone = format!("+1555{:07}", rand::random::<u32>() % 10_000_000);
        let (a, b) = together(|| one.1.try_create(&phone), || two.1.try_create(&phone));
        assert_eq!(two.1.try_verify(&phone, &sent(a, b)), Ok(()));
    }
}

/// Guesses that arrive at several servers together get five tries at one code,
/// and all codes of one address together get the daily limit.
fn parallel_guesses_stay_inside_the_limits(server: impl Fn() -> CodeServer) {
    use pylon_auth::code_policy::{CodeGuard, CodePolicy, FAILURE_WINDOW_SECS, MAX_ATTEMPTS};
    use pylon_auth::phone::{PhoneCodeError, PhoneCodeStore};
    use pylon_auth::{MagicCodeError, MagicCodeStore};

    fn compared<S: Sync>(servers: &[S], guess: impl Fn(&S) -> bool + Sync) -> usize {
        let start = std::sync::Barrier::new(servers.len() * 4);
        std::thread::scope(|scope| {
            let guesses: Vec<_> = (0..servers.len() * 4)
                .map(|i| {
                    let (start, guess, server) = (&start, &guess, &servers[i % servers.len()]);
                    scope.spawn(move || {
                        start.wait();
                        (0..3).filter(|_| guess(server)).count()
                    })
                })
                .collect();
            guesses.into_iter().map(|g| g.join().unwrap()).sum()
        })
    }
    let guard = |ledger| CodeGuard::new(CodePolicy::default(), ledger);
    let phones: Vec<_> = (0..4)
        .map(|_| {
            let s = server();
            PhoneCodeStore::with_backend(s.phone).with_guard(guard(s.ledger))
        })
        .collect();
    let magic: Vec<_> = (0..4)
        .map(|_| {
            let s = server();
            MagicCodeStore::with_backend(s.magic).with_guard(guard(s.ledger))
        })
        .collect();
    let phone = format!("+1555{:07}", rand::random::<u32>() % 10_000_000);
    let code = phones[0].try_create(&phone).unwrap();
    let wrong = if code == "000000" { "000001" } else { "000000" };
    let tries = std::sync::atomic::AtomicUsize::new(0);
    // The guess that uses up the last attempt also answers TooManyAttempts, so
    // the ledger tells how many were compared.
    compared(&phones, |store| {
        let answer = store.try_verify(&phone, wrong);
        assert!(
            matches!(
                answer,
                Err(PhoneCodeError::BadCode | PhoneCodeError::TooManyAttempts)
            ),
            "{answer:?}"
        );
        tries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        false
    });
    assert_eq!(tries.into_inner(), 48);
    let ledger = server().ledger;
    let key = pylon_auth::code_policy::phone_key(&phone);
    assert_eq!(ledger.count_since(&key, 0), MAX_ATTEMPTS);
    assert_eq!(
        phones[1].try_verify(&phone, &code),
        Err(PhoneCodeError::TooManyAttempts)
    );

    let email = format!("{:x}@corp.test", rand::random::<u64>());
    let code = magic[0].try_create(&email).unwrap();
    let wrong = if code == "000000" { "000001" } else { "000000" };
    compared(&magic, |store| {
        let answer = store.try_verify(&email, wrong);
        assert!(
            matches!(
                answer,
                Err(MagicCodeError::BadCode | MagicCodeError::TooManyAttempts)
            ),
            "{answer:?}"
        );
        false
    });
    let key = pylon_auth::code_policy::email_key(&email);
    assert_eq!(ledger.count_since(&key, 0), MAX_ATTEMPTS);

    let limit = CodePolicy::default().daily_guess_limit();
    let key = format!("email:{:x}", rand::random::<u64>());
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
    for _ in 0..limit - 3 {
        ledger.record(&key, now);
    }
    let ledgers: Vec<_> = (0..4).map(|_| server().ledger).collect();
    let recorded = compared(&ledgers, |ledger| {
        ledger
            .record_within(now, now - FAILURE_WINDOW_SECS, &[(&key, limit)])
            .unwrap()
    });
    assert_eq!(recorded, 3);
    assert_eq!(ledger.count_since(&key, 0), limit);
}

/// A code that could not be stored was not sent, so the next request does not
/// wait. The sends before it still count.
fn a_code_that_is_not_stored_is_not_a_send(
    ledger: std::sync::Arc<dyn pylon_auth::code_policy::CodeFailureLedger>,
) {
    use pylon_auth::code_policy::{email_key, phone_key, purpose_key, CodeGuard, CodePolicy};
    use pylon_auth::code_policy::{CodePurpose, FAST_SENDS_PER_HOUR, SLOW_SEND_SECS};
    use pylon_auth::phone::{InMemoryPhoneCodeBackend, PhoneCode, PhoneCodeBackend};
    use pylon_auth::{phone::PhoneCodeStore, InMemoryMagicCodeBackend, MagicCodeStore};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Refuses the first two writes: one fails, one finds a newer code.
    struct Refusing<T>(T, AtomicUsize);
    impl<T> Refusing<T> {
        fn new(inner: T) -> Box<Self> {
            Box::new(Self(inner, AtomicUsize::new(0)))
        }
        fn refusal(&self) -> Option<Result<(), String>> {
            match self.1.fetch_add(1, Ordering::Relaxed) {
                0 => Some(Err("disk full".into())),
                1 => Some(Ok(())),
                _ => None,
            }
        }
    }
    impl MagicCodeBackend for Refusing<InMemoryMagicCodeBackend> {
        fn replace(
            &self,
            email: &str,
            seen: Option<&MagicCode>,
            code: &MagicCode,
        ) -> Result<bool, String> {
            match self.refusal() {
                Some(refused) => refused.map(|()| false),
                None => self.0.replace(email, seen, code),
            }
        }
        fn get(&self, email: &str) -> Option<MagicCode> {
            self.0.get(email)
        }
        fn remove(&self, email: &str) {
            self.0.remove(email)
        }
        fn consume(&self, email: &str, code: &str) -> Result<bool, String> {
            self.0.consume(email, code)
        }
        fn take_attempt(
            &self,
            email: &str,
            code: &str,
            max: u32,
            now: u64,
        ) -> Result<bool, String> {
            self.0.take_attempt(email, code, max, now)
        }
        fn purge_expired(&self, now: u64) -> Result<u64, String> {
            self.0.purge_expired(now)
        }
        fn load_all(&self) -> Vec<MagicCode> {
            self.0.load_all()
        }
    }
    impl PhoneCodeBackend for Refusing<InMemoryPhoneCodeBackend> {
        fn put(
            &self,
            phone: &str,
            code: &PhoneCode,
            throttle_secs: u64,
            now: u64,
        ) -> Result<Result<(), u64>, String> {
            match self.refusal() {
                Some(refused) => refused.map(|()| Err(1)),
                None => self.0.put(phone, code, throttle_secs, now),
            }
        }
        fn get(&self, phone: &str) -> Result<Option<PhoneCode>, String> {
            self.0.get(phone)
        }
        fn remove(&self, phone: &str) {
            self.0.remove(phone)
        }
        fn consume(&self, phone: &str, code: &str, now: u64) -> Result<bool, String> {
            self.0.consume(phone, code, now)
        }
        fn take_attempt(
            &self,
            phone: &str,
            code: &str,
            max: u32,
            now: u64,
        ) -> Result<bool, String> {
            self.0.take_attempt(phone, code, max, now)
        }
        fn prune_expired(&self, now: u64) {
            self.0.prune_expired(now)
        }
    }

    let guard = CodeGuard::new(CodePolicy::default(), ledger.clone());
    let magic = || {
        MagicCodeStore::with_backend(Refusing::new(InMemoryMagicCodeBackend::new()))
            .with_guard(guard.clone())
    };
    let phones = PhoneCodeStore::with_backend(Refusing::new(InMemoryPhoneCodeBackend::default()))
        .with_guard(guard.clone());
    let email = format!("{:x}@corp.test", rand::random::<u64>());
    let phone = format!("+1555{:07}", rand::random::<u32>() % 10_000_000);
    let purpose = CodePurpose::EmailChange;
    let (sign_in, confirm) = (magic(), magic());
    type Ask<'a> = Box<dyn Fn() -> bool + 'a>;
    let asks: [(String, Ask); 3] = [
        (
            email_key(&email),
            Box::new(|| sign_in.try_create(&email).is_ok()),
        ),
        (
            purpose_key(purpose, "u-1", &email),
            Box::new(|| confirm.try_create_for(purpose, "u-1", &email, "").is_ok()),
        ),
        (
            phone_key(&phone),
            Box::new(|| phones.try_create(&phone).is_ok()),
        ),
    ];
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
    for (key, ask) in asks {
        let sends = format!("sent:{key}");
        // Enough sends that the next two are minutes apart.
        for _ in 0..FAST_SENDS_PER_HOUR {
            ledger.record(&sends, now - SLOW_SEND_SECS - 60);
        }
        assert_eq!([ask(), ask(), ask(), ask()], [false, false, true, false]);
        assert_eq!(ledger.count_since(&sends, 0), FAST_SENDS_PER_HOUR + 1);
    }

    // One event goes, also when another one has the same time.
    let key = format!("sent:{:x}", rand::random::<u64>());
    let other = format!("{key}-other");
    for (key, at) in [(&key, now), (&key, now), (&key, now + 1), (&other, now)] {
        ledger.record(key, at);
    }
    ledger.forget(&key, now);
    ledger.forget(&key, now - 1);
    assert_eq!(ledger.count_since(&key, 0), 2);
    assert_eq!(ledger.newest_since(&key, 0), Some(now + 1));
    assert_eq!(ledger.count_since(&other, 0), 1);
}

/// A code replaces the one that was read, not one stored since.
fn a_code_replaces_what_was_read(codes: &dyn MagicCodeBackend) {
    let email = format!("{:x}@corp.test", rand::random::<u64>());
    let code = |code: &str, expires_at| MagicCode {
        email: email.clone(),
        code: code.into(),
        expires_at,
        attempts: 0,
    };
    let (first, second) = (code("111111", 100), code("222222", 200));
    assert_eq!(codes.replace(&email, Some(&first), &second), Ok(false));
    assert_eq!(codes.replace(&email, None, &first), Ok(true));
    assert_eq!(codes.replace(&email, None, &second), Ok(false));
    assert_eq!(codes.take_attempt(&email, "111111", 5, 50), Ok(true));
    assert_eq!(codes.replace(&email, Some(&first), &second), Ok(true));
    assert_eq!(codes.replace(&email, Some(&first), &first), Ok(false));
    let stored = codes.get(&email).unwrap();
    assert_eq!((stored.code.as_str(), stored.attempts), ("222222", 0));
}

#[test]
fn two_servers_on_one_sqlite_file_send_one_code() {
    use pylon_runtime::{
        code_failure_backend::SqliteCodeFailureLedger, magic_code_backend::SqliteMagicCodeBackend,
        phone_code_backend::SqlitePhoneCodeBackend,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auth.db");
    let path = path.to_str().unwrap();
    one_code_is_sent(
        || CodeServer {
            magic: Box::new(SqliteMagicCodeBackend::open(path).unwrap()),
            phone: Box::new(SqlitePhoneCodeBackend::open(path).unwrap()),
            ledger: std::sync::Arc::new(SqliteCodeFailureLedger::open(path).unwrap()),
        },
        100,
    );
    parallel_guesses_stay_inside_the_limits(|| CodeServer {
        magic: Box::new(SqliteMagicCodeBackend::open(path).unwrap()),
        phone: Box::new(SqlitePhoneCodeBackend::open(path).unwrap()),
        ledger: std::sync::Arc::new(SqliteCodeFailureLedger::open(path).unwrap()),
    });
    a_code_replaces_what_was_read(&SqliteMagicCodeBackend::open(path).unwrap());
    a_code_replaces_what_was_read(&pylon_auth::InMemoryMagicCodeBackend::new());
    a_code_that_is_not_stored_is_not_a_send(std::sync::Arc::new(
        SqliteCodeFailureLedger::open(path).unwrap(),
    ));
    a_code_that_is_not_stored_is_not_a_send(std::sync::Arc::new(
        pylon_auth::code_policy::InMemoryCodeFailureLedger::new(),
    ));
}

#[test]
fn two_servers_on_one_postgres_database_send_one_code() {
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_runtime::{
        code_failure_backend::PostgresCodeFailureLedger,
        phone_code_backend::PostgresPhoneCodeBackend,
    };
    let pool = pool(&url);
    one_code_is_sent(
        || CodeServer {
            magic: Box::new(PostgresMagicCodeBackend::with_pool(pool.clone()).unwrap()),
            phone: Box::new(PostgresPhoneCodeBackend::with_pool(pool.clone()).unwrap()),
            ledger: std::sync::Arc::new(
                PostgresCodeFailureLedger::with_pool(pool.clone()).unwrap(),
            ),
        },
        60,
    );
    parallel_guesses_stay_inside_the_limits(|| CodeServer {
        magic: Box::new(PostgresMagicCodeBackend::with_pool(pool.clone()).unwrap()),
        phone: Box::new(PostgresPhoneCodeBackend::with_pool(pool.clone()).unwrap()),
        ledger: std::sync::Arc::new(PostgresCodeFailureLedger::with_pool(pool.clone()).unwrap()),
    });
    a_code_replaces_what_was_read(&PostgresMagicCodeBackend::with_pool(pool.clone()).unwrap());
    a_code_that_is_not_stored_is_not_a_send(std::sync::Arc::new(
        PostgresCodeFailureLedger::with_pool(pool).unwrap(),
    ));
}

#[test]
fn in_process_stores_decide_and_write_in_one_step() {
    use pylon_auth::verification::VerificationStore;
    use pylon_runtime::{
        account_backend::SqliteAccountBackend, session_backend::SqliteSessionBackend,
        verification_backend::SqliteVerificationBackend,
    };
    a_session_ends_during_its_refresh(&pylon_auth::SessionStore::new(), 500);
    a_session_ends_during_its_refresh(
        &pylon_auth::SessionStore::with_backend(Box::new(
            SqliteSessionBackend::in_memory().unwrap(),
        )),
        500,
    );
    let store = pylon_auth::SessionStore::new();
    session_changes_add_up(&store, &store, 500);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sessions.db");
    let server = || {
        let backend = SqliteSessionBackend::open(file.to_str().unwrap()).unwrap();
        pylon_auth::SessionStore::with_backend(Box::new(backend))
    };
    let (one, two) = (server(), server());
    session_changes_add_up(&one, &two, 200);
    session_changes_add_up(&one, &one, 200);
    the_last_link_stays(&pylon_auth::InMemoryAccountBackend::new(), 200);
    the_last_link_stays(&SqliteAccountBackend::in_memory().unwrap(), 200);
    one_email_change_is_left(&VerificationStore::new(), 200);
    one_email_change_is_left(
        &VerificationStore::with_backend(Box::new(SqliteVerificationBackend::in_memory().unwrap())),
        200,
    );
}

#[test]
fn postgres_stores_decide_and_write_in_one_step() {
    let Some(url) = pg_url() else {
        return;
    };
    let pool = pool(&url);
    a_session_ends_during_its_refresh(
        &pylon_auth::SessionStore::with_backend(Box::new(
            PostgresSessionBackend::with_pool(pool.clone()).unwrap(),
        )),
        200,
    );
    let server = || {
        let backend = PostgresSessionBackend::with_pool(pool.clone()).unwrap();
        pylon_auth::SessionStore::with_backend(Box::new(backend))
    };
    let (one, two) = (server(), server());
    session_changes_add_up(&one, &two, 100);
    session_changes_add_up(&one, &one, 100);
    the_last_link_stays(
        &PostgresAccountBackend::with_pool(pool.clone()).unwrap(),
        100,
    );
    one_email_change_is_left(
        &pylon_auth::verification::VerificationStore::with_backend(Box::new(
            PostgresVerificationBackend::with_pool(pool).unwrap(),
        )),
        100,
    );
}

/// Servers that start for the first time on one empty database.
#[test]
fn servers_that_start_together_create_the_tables() {
    let Some(url) = pg_url() else {
        return;
    };
    let admin = pool(&url);
    let joined = if url.contains('?') { '&' } else { '?' };
    for round in 0..5 {
        let schema = format!("start_together_{}_{round}", std::process::id());
        admin
            .with_client(|c| c.batch_execute(&format!("CREATE SCHEMA {schema}")))
            .unwrap();
        let empty = format!("{url}{joined}options=-csearch_path%3D{schema}");
        let ready = std::sync::Barrier::new(6);
        std::thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| {
                    let pool = PgPool::connect(&empty, 1, Duration::from_secs(10)).unwrap();
                    ready.wait();
                    PostgresSessionBackend::with_pool(Arc::clone(&pool)).unwrap();
                    PostgresAccountBackend::with_pool(pool).unwrap();
                });
            }
        });
        let tables: i64 = admin
            .with_client(|c| {
                let count = "SELECT count(*) FROM pg_tables WHERE schemaname = $1";
                let row = c.query_one(count, &[&schema])?;
                c.batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))?;
                Ok(row.get(0))
            })
            .unwrap();
        assert!(tables >= 2, "{tables} tables");
    }
}
