//! Auth state store selection and initialization (Postgres, SQLite, and in-memory).

use std::sync::Arc;

use pylon_auth::SessionStore;

/// Bundle of the four auth-state stores. Built in one place so backend
/// selection (Postgres vs. SQLite) is consistent across them — there's
/// no scenario where sessions live in PG but accounts live in a sibling
/// SQLite file. Selection rules, in priority:
///
/// 1. `DATABASE_URL=postgres://…` → all four stores point at PG.
/// 2. `PYLON_SESSION_DB=path/to/file.db` → SQLite, explicit path.
/// 3. `<app_db_path>.sessions.db` → SQLite alongside the app DB.
/// 4. `PYLON_SESSION_IN_MEMORY=1` or no app DB → in-memory.
pub(super) struct AuthStores {
    pub(super) session_store: Arc<SessionStore>,
    pub(super) magic_codes: Arc<pylon_auth::MagicCodeStore>,
    pub(super) oauth_state: Arc<pylon_auth::OAuthStateStore>,
    pub(super) session_handoff: Arc<pylon_auth::session_handoff::SessionHandoffStore>,
    pub(super) account_store: Arc<pylon_auth::AccountStore>,
    pub(super) api_keys: Arc<pylon_auth::api_key::ApiKeyStore>,
    pub(super) siwe: Arc<pylon_auth::siwe::NonceStore>,
    pub(super) phone_codes: Arc<pylon_auth::phone::PhoneCodeStore>,
    pub(super) passkeys: Arc<pylon_auth::webauthn::PasskeyStore>,
    pub(super) verification: Arc<pylon_auth::verification::VerificationStore>,
    pub(super) audit: Arc<pylon_auth::audit::AuditStore>,
    pub(super) trusted_devices: Arc<dyn pylon_auth::trusted_device::TrustedDeviceStore>,
    /// Tokens this app issues as an OIDC provider. Installed into the
    /// provider singleton at boot; see `oidc_provider::install_token_store`.
    pub(super) oidc_tokens: Arc<dyn pylon_auth::oidc_tokens::OidcTokenStore>,
    pub(super) org_sso: Arc<dyn pylon_auth::org_sso::OrgSsoStore>,
    pub(super) saml: Arc<dyn pylon_auth::saml::SamlStore>,
}

/// What runs after a write deletes a User row: everything the user could still
/// sign in with goes. A function's `ctx.db.delete` and a retention sweep end
/// up here too; the entity routes also do it themselves. Nothing goes while it
/// is unknown whether the user is back.
pub(super) fn end_deleted_users(
    runtime: &Arc<crate::Runtime>,
    sessions: &Arc<SessionStore>,
    api_keys: &Arc<pylon_auth::api_key::ApiKeyStore>,
    passkeys: &Arc<pylon_auth::webauthn::PasskeyStore>,
    verification: &Arc<pylon_auth::verification::VerificationStore>,
    accounts: &Arc<pylon_auth::AccountStore>,
    trusted_devices: &Arc<dyn pylon_auth::trusted_device::TrustedDeviceStore>,
) -> crate::datastore::UserDeleted {
    use pylon_http::DataStore;
    // Weak: the runtime keeps the notifier that keeps this.
    let runtime = Arc::downgrade(runtime);
    let (sessions, api_keys, passkeys) = (
        Arc::clone(sessions),
        Arc::clone(api_keys),
        Arc::clone(passkeys),
    );
    let (verification, accounts, trusted_devices) = (
        Arc::clone(verification),
        Arc::clone(accounts),
        Arc::clone(trusted_devices),
    );
    super::deleted_users::with_retries(Arc::new(move |user_id: &str| {
        let Some(runtime) = runtime.upgrade() else {
            return Ok(());
        };
        let store: &dyn DataStore = &*runtime;
        // One transaction can delete a row and put it back.
        let entity = &store.manifest().auth.user.entity;
        match store.get_by_id(entity, user_id) {
            Ok(None) => {}
            Ok(Some(_)) => return Ok(()),
            Err(e) => return Err(format!("reading the user: {}", e.message)),
        }
        let removed = pylon_router::UserAuthStores {
            store,
            sessions: &sessions,
            api_keys: &api_keys,
            passkeys: &passkeys,
            verification: &verification,
            accounts: &accounts,
            trusted_devices: &*trusted_devices,
        }
        .remove_deleted_user(user_id);
        match removed.failures() {
            [] => Ok(()),
            failures => Err(failures.join("; ")),
        }
    }))
}

// Memoized env reads — auth resolver runs PER REQUEST so we can't
// afford `std::env::var` syscalls there. OnceLock initialized
// lazily on first lookup; tests that mutate env between cases
// should use process-level isolation, not in-process mutation.
pub(super) fn jwt_secret() -> Option<&'static String> {
    static CELL: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    CELL.get_or_init(|| {
        std::env::var("PYLON_JWT_SECRET")
            .ok()
            .filter(|s| !s.is_empty())
    })
    .as_ref()
}

pub(super) fn jwt_issuer() -> Option<&'static String> {
    static CELL: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    CELL.get_or_init(|| {
        std::env::var("PYLON_JWT_ISSUER")
            .ok()
            .filter(|s| !s.is_empty())
    })
    .as_ref()
}

pub(super) fn build_auth_stores(
    app_db_path: Option<&str>,
    session_lifetime: u64,
    pg_pool: Option<std::sync::Arc<pylon_storage::pg_datastore::PgPool>>,
) -> Result<AuthStores, String> {
    // Forced in-memory escape hatch — used by integration tests that
    // never want to touch disk.
    let force_in_memory = std::env::var("PYLON_SESSION_IN_MEMORY")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);

    // Postgres path — the auth stores share the runtime's OWN entity-store
    // pool when it is Postgres-backed, so the whole app opens one pool of
    // connections instead of the pool PLUS one per auth backend. `pylon
    // start` opens the runtime on DATABASE_URL, so a set-and-PG DATABASE_URL
    // always yields Some here. Wins over PYLON_SESSION_DB so a multi-replica
    // deploy doesn't fall back to per-replica SQLite.
    if let Some(pool) = pg_pool {
        if force_in_memory {
            // Tests that explicitly opt out of persistence shouldn't be
            // overridden by an ambient DATABASE_URL in CI.
            return in_memory_auth_stores(session_lifetime);
        }
        return build_pg_auth_stores(pool, session_lifetime);
    }

    // Fallback: DATABASE_URL is Postgres but the runtime is not PG-backed.
    // This does not happen via `pylon start` (it opens the runtime on
    // DATABASE_URL), but keep it so no caller silently loses Postgres auth.
    // Open a small dedicated pool the auth backends still SHARE among
    // themselves — not one connection each.
    let pg_url = std::env::var("DATABASE_URL")
        .ok()
        .filter(|u| u.starts_with("postgres://") || u.starts_with("postgresql://"));

    if let Some(url) = pg_url {
        if force_in_memory {
            return in_memory_auth_stores(session_lifetime);
        }
        let pool = pylon_storage::pg_datastore::PgPool::connect(
            &url,
            4,
            std::time::Duration::from_secs(10),
        )
        .map_err(|e| format!("[pylon] auth Postgres pool connect failed: {}", e.message))?;
        return build_pg_auth_stores(pool, session_lifetime);
    }

    let sqlite_path = std::env::var("PYLON_SESSION_DB")
        .ok()
        .or_else(|| app_db_path.map(|p| format!("{p}.sessions.db")));

    match (force_in_memory, sqlite_path) {
        (true, _) => in_memory_auth_stores(session_lifetime),
        (false, Some(path)) => build_sqlite_auth_stores(&path, session_lifetime),
        // No persistent backend configured. In dev this is fine — ephemeral
        // sessions match the ephemeral in-memory datastore. In a production
        // boot it's a silent footgun: sessions evaporate on every restart and
        // are NOT shared across replicas, so users get logged out at random
        // and multi-machine auth breaks — but it looks fine in a single-box
        // demo. Refuse to boot rather than degrade silently (mirrors the
        // SQLite/Postgres fail-fast). Operators who genuinely want ephemeral
        // sessions in prod opt in explicitly with PYLON_SESSION_IN_MEMORY=1.
        (false, None) => {
            ephemeral_sessions_boot_check(force_in_memory, crate::frontend::is_dev_mode())?;
            in_memory_auth_stores(session_lifetime)
        }
    }
}

/// Boot policy for when NO persistent session backend is configured (no
/// Postgres `DATABASE_URL`, no SQLite path). In-memory sessions are only
/// acceptable in dev, or with an explicit opt-in: a production boot must fail
/// fast rather than silently losing sessions on every restart and failing to
/// share them across replicas (users randomly logged out; multi-machine auth
/// broken — but it looks fine in a single-box demo). Returns `Ok(())` to allow
/// the ephemeral fallback or `Err(msg)` to refuse the boot.
pub(super) fn ephemeral_sessions_boot_check(
    force_in_memory: bool,
    is_dev: bool,
) -> Result<(), String> {
    if force_in_memory || is_dev {
        Ok(())
    } else {
        Err(
            "[pylon] Refusing to boot with in-memory sessions outside dev: \
             sessions would be lost on every restart and not shared across replicas \
             (users randomly logged out; multi-machine auth broken). Configure a \
             database — DATABASE_URL=postgres://… or PYLON_SESSION_DB=/path/to/sessions.db \
             — or set PYLON_SESSION_IN_MEMORY=1 to explicitly accept ephemeral sessions."
                .to_string(),
        )
    }
}

/// The sign-in code length from `PYLON_AUTH_CODE_LENGTH`, with the
/// wrong-guess ledger the magic-code and phone stores share. An invalid
/// length stops the boot.
pub(super) fn code_guard(
    ledger: Arc<dyn pylon_auth::code_policy::CodeFailureLedger>,
) -> Result<pylon_auth::code_policy::CodeGuard, String> {
    let policy =
        pylon_auth::code_policy::CodePolicy::from_env().map_err(|e| format!("[pylon] {e}"))?;
    Ok(pylon_auth::code_policy::CodeGuard::new(policy, ledger))
}

/// Stop the boot for a sign-in setting that cannot work, with an error that
/// names the setting.
pub(super) fn check_auth_settings() -> Result<(), String> {
    // A sign-in with Apple fails without the key. The rest of the app works.
    let apple = pylon_auth::OAuthRegistry::shared()
        .get("apple")
        .and_then(|config| config.apple.as_ref());
    if let Some(Err(e)) = apple.map(pylon_auth::apple_jwt::check_key) {
        tracing::error!(
            "[auth] Sign in with Apple does not work: {e}. Check PYLON_OAUTH_APPLE_PRIVATE_KEY."
        );
    }
    pylon_auth::captcha::CaptchaConfig::from_env()
        .map(drop)
        .and_then(|()| pylon_auth::webauthn::requires_user_verification().map(drop))
        .and_then(|()| pylon_auth::audit::retention_days().map(drop))
        .map_err(|e| format!("[pylon] {e}"))
}

/// Every auth store in memory. Only for tests and explicit
/// `PYLON_SESSION_IN_MEMORY=1`, where all auth state is ephemeral anyway.
pub(super) fn in_memory_auth_stores(session_lifetime: u64) -> Result<AuthStores, String> {
    let guard = code_guard(Arc::new(
        pylon_auth::code_policy::InMemoryCodeFailureLedger::new(),
    ))?;
    Ok(AuthStores {
        session_store: Arc::new(SessionStore::new().with_lifetime(session_lifetime)),
        magic_codes: Arc::new(pylon_auth::MagicCodeStore::new().with_guard(guard.clone())),
        oauth_state: Arc::new(pylon_auth::OAuthStateStore::new()),
        session_handoff: Arc::new(pylon_auth::session_handoff::SessionHandoffStore::new()),
        account_store: Arc::new(pylon_auth::AccountStore::new()),
        api_keys: Arc::new(pylon_auth::api_key::ApiKeyStore::new()),
        siwe: pylon_auth::siwe::NonceStore::new(),
        phone_codes: Arc::new(pylon_auth::phone::PhoneCodeStore::new().with_guard(guard)),
        passkeys: Arc::new(pylon_auth::webauthn::PasskeyStore::new()),
        verification: Arc::new(pylon_auth::verification::VerificationStore::new()),
        audit: Arc::new(pylon_auth::audit::AuditStore::new()),
        trusted_devices: Arc::new(pylon_auth::trusted_device::InMemoryTrustedDeviceStore::new()),
        oidc_tokens: Arc::new(pylon_auth::oidc_tokens::InMemoryOidcTokenStore::new()),
        org_sso: Arc::new(pylon_auth::org_sso::InMemoryOrgSsoStore::new()),
        saml: Arc::new(pylon_auth::saml::InMemorySamlStore::new()),
    })
}

/// Open every SQLite-backed auth store at `path`. Fails fast at boot
/// if any one can't be opened — pre-0.3.93 we silently fell back to
/// in-memory, which produced cross-process state loss that surfaced
/// later as `OAUTH_INVALID_STATE` (state minted on one process,
/// validated on a different one after a machine restart). No more
/// silent degradation.
pub(super) fn build_sqlite_auth_stores(
    path: &str,
    session_lifetime: u64,
) -> Result<AuthStores, String> {
    let map_err = |what: &str, e: String| format!("[pylon] {what} SQLite backend at {path}: {e}");

    let session_store = SessionStore::with_backend(Box::new(
        crate::session_backend::SqliteSessionBackend::open(path)
            .map_err(|e| map_err("session", e))?,
    ))
    .with_lifetime(session_lifetime);
    tracing::info!("[pylon] Auth state (SQLite): {path}");
    let guard = code_guard(Arc::new(
        crate::code_failure_backend::SqliteCodeFailureLedger::open(path)
            .map_err(|e| map_err("code-failure", e))?,
    ))?;
    let magic_codes = pylon_auth::MagicCodeStore::with_backend(Box::new(
        crate::magic_code_backend::SqliteMagicCodeBackend::open(path)
            .map_err(|e| map_err("magic-code", e))?,
    ))
    .with_guard(guard.clone());
    let oauth_state = pylon_auth::OAuthStateStore::with_backend(Box::new(
        crate::oauth_backend::SqliteOAuthBackend::open(path)
            .map_err(|e| map_err("OAuth state", e))?,
    ));
    let session_handoff = pylon_auth::session_handoff::SessionHandoffStore::with_backend(Box::new(
        crate::session_handoff_backend::SqliteSessionHandoffBackend::open(path)
            .map_err(|e| map_err("session handoff", e))?,
    ));
    let account_store = pylon_auth::AccountStore::with_backend(Box::new(
        crate::account_backend::SqliteAccountBackend::open(path)
            .map_err(|e| map_err("account-link", e))?,
    ));
    let api_keys = pylon_auth::api_key::ApiKeyStore::with_backend(Box::new(
        crate::api_key_backend::SqliteApiKeyBackend::open(path)
            .map_err(|e| map_err("api-key", e))?,
    ));
    let siwe = pylon_auth::siwe::NonceStore::with_backend(Box::new(
        crate::siwe_backend::SqliteSiweNonceBackend::open(path)
            .map_err(|e| map_err("SIWE nonce", e))?,
    ));
    let phone_codes = pylon_auth::phone::PhoneCodeStore::with_backend(Box::new(
        crate::phone_code_backend::SqlitePhoneCodeBackend::open(path)
            .map_err(|e| map_err("phone-code", e))?,
    ))
    .with_guard(guard);
    let passkeys = pylon_auth::webauthn::PasskeyStore::with_backend(Box::new(
        crate::passkey_backend::SqlitePasskeyBackend::open(path)
            .map_err(|e| map_err("passkey", e))?,
    ));
    let verification = pylon_auth::verification::VerificationStore::with_backend(Box::new(
        crate::verification_backend::SqliteVerificationBackend::open(path)
            .map_err(|e| map_err("verification", e))?,
    ));
    let audit = pylon_auth::audit::AuditStore::with_backend(Box::new(
        crate::audit_backend::SqliteAuditBackend::open(path).map_err(|e| map_err("audit", e))?,
    ));
    let trusted_devices: Arc<dyn pylon_auth::trusted_device::TrustedDeviceStore> = Arc::new(
        crate::trusted_device_backend::SqliteTrustedDeviceBackend::open(path)
            .map_err(|e| map_err("trusted-device", e))?,
    );
    let oidc_tokens: Arc<dyn pylon_auth::oidc_tokens::OidcTokenStore> = Arc::new(
        crate::oidc_token_backend::SqliteOidcTokenBackend::open(path)
            .map_err(|e| map_err("OIDC token", e))?,
    );
    let org_sso: Arc<dyn pylon_auth::org_sso::OrgSsoStore> = Arc::new(
        crate::org_sso_backend::SqliteOrgSsoBackend::open(path)
            .map_err(|e| map_err("org-SSO", e))?,
    );
    let saml: Arc<dyn pylon_auth::saml::SamlStore> = Arc::new(
        crate::saml_backend::SqliteSamlBackend::open(path).map_err(|e| map_err("SAML", e))?,
    );
    Ok(AuthStores {
        session_store: Arc::new(session_store),
        magic_codes: Arc::new(magic_codes),
        oauth_state: Arc::new(oauth_state),
        session_handoff: Arc::new(session_handoff),
        account_store: Arc::new(account_store),
        api_keys: Arc::new(api_keys),
        siwe,
        phone_codes: Arc::new(phone_codes),
        passkeys: Arc::new(passkeys),
        verification: Arc::new(verification),
        audit: Arc::new(audit),
        trusted_devices,
        oidc_tokens,
        org_sso,
        saml,
    })
}

/// Connect every Postgres-backed auth store on the runtime's SHARED
/// connection pool. Fail-fast at boot if any backend's schema bootstrap
/// fails — pre-0.3.93 we silently fell back to in-memory backends per-store,
/// which is exactly the OAUTH_INVALID_STATE failure pylon-cloud hit: PG error
/// at boot → state lives in-process → machine auto-stop + cold boot wipes
/// state → every OAuth callback fails with "Invalid, expired, or
/// already-consumed state" and the operator has no signal.
///
/// Every backend checks a connection out of `pool` per operation instead of
/// holding its own dedicated one. So an app's steady-state Postgres footprint
/// is the pool size plus the scheduler-leader session — not the pool size
/// plus one connection per auth backend (~10). On a small managed Postgres
/// (PlanetScale PS_5, ~25 connections) that headroom is what lets a redeploy
/// or burst get a connection instead of being refused.
/// Create every auth table on Postgres, the same way boot does. Used by
/// `db_copy` before it copies auth rows from SQLite.
pub(crate) fn create_pg_auth_tables(
    pool: std::sync::Arc<pylon_storage::pg_datastore::PgPool>,
) -> Result<(), String> {
    build_pg_auth_stores(pool, 0).map(|_| ())
}

pub(super) fn build_pg_auth_stores(
    pool: std::sync::Arc<pylon_storage::pg_datastore::PgPool>,
    session_lifetime: u64,
) -> Result<AuthStores, String> {
    let map_err = |what: &str, e: String| {
        format!(
            "[pylon] {what} Postgres backend: {e}. The shared connection pool \
             is up but this backend's schema bootstrap failed — pylon refuses \
             to boot rather than silently fall back to in-memory state that \
             would lose every OAuth flow on restart."
        )
    };

    let session_store = SessionStore::with_backend(Box::new(
        crate::session_backend::PostgresSessionBackend::with_pool(pool.clone())
            .map_err(|e| map_err("session", e))?,
    ))
    .with_lifetime(session_lifetime);
    tracing::info!(
        "[pylon] Auth state (Postgres): sharing the entity-store pool ({} conns)",
        pool.max_size()
    );
    let guard = code_guard(Arc::new(
        crate::code_failure_backend::PostgresCodeFailureLedger::with_pool(pool.clone())
            .map_err(|e| map_err("code-failure", e))?,
    ))?;
    let magic_codes = pylon_auth::MagicCodeStore::with_backend(Box::new(
        crate::magic_code_backend::PostgresMagicCodeBackend::with_pool(pool.clone())
            .map_err(|e| map_err("magic-code", e))?,
    ))
    .with_guard(guard.clone());
    let oauth_state = pylon_auth::OAuthStateStore::with_backend(Box::new(
        crate::oauth_backend::PostgresOAuthBackend::with_pool(pool.clone())
            .map_err(|e| map_err("OAuth state", e))?,
    ));
    let session_handoff = pylon_auth::session_handoff::SessionHandoffStore::with_backend(Box::new(
        crate::session_handoff_backend::PostgresSessionHandoffBackend::with_pool(pool.clone())
            .map_err(|e| map_err("session handoff", e))?,
    ));
    let account_store = pylon_auth::AccountStore::with_backend(Box::new(
        crate::account_backend::PostgresAccountBackend::with_pool(pool.clone())
            .map_err(|e| map_err("account-link", e))?,
    ));
    let api_keys = pylon_auth::api_key::ApiKeyStore::with_backend(Box::new(
        crate::api_key_backend::PostgresApiKeyBackend::with_pool(pool.clone())
            .map_err(|e| map_err("api-key", e))?,
    ));
    let siwe = pylon_auth::siwe::NonceStore::with_backend(Box::new(
        crate::siwe_backend::PostgresSiweNonceBackend::with_pool(pool.clone())
            .map_err(|e| map_err("SIWE nonce", e))?,
    ));
    let phone_codes = pylon_auth::phone::PhoneCodeStore::with_backend(Box::new(
        crate::phone_code_backend::PostgresPhoneCodeBackend::with_pool(pool.clone())
            .map_err(|e| map_err("phone-code", e))?,
    ))
    .with_guard(guard);
    let passkeys = pylon_auth::webauthn::PasskeyStore::with_backend(Box::new(
        crate::passkey_backend::PostgresPasskeyBackend::with_pool(pool.clone())
            .map_err(|e| map_err("passkey", e))?,
    ));
    let verification = pylon_auth::verification::VerificationStore::with_backend(Box::new(
        crate::verification_backend::PostgresVerificationBackend::with_pool(pool.clone())
            .map_err(|e| map_err("verification", e))?,
    ));
    let audit = pylon_auth::audit::AuditStore::with_backend(Box::new(
        crate::audit_backend::PostgresAuditBackend::with_pool(pool.clone())
            .map_err(|e| map_err("audit", e))?,
    ));
    let trusted_devices: Arc<dyn pylon_auth::trusted_device::TrustedDeviceStore> = Arc::new(
        crate::trusted_device_backend::PostgresTrustedDeviceBackend::with_pool(pool.clone())
            .map_err(|e| map_err("trusted-device", e))?,
    );
    let oidc_tokens: Arc<dyn pylon_auth::oidc_tokens::OidcTokenStore> = Arc::new(
        crate::oidc_token_backend::PostgresOidcTokenBackend::with_pool(pool.clone())
            .map_err(|e| map_err("OIDC token", e))?,
    );
    let org_sso: Arc<dyn pylon_auth::org_sso::OrgSsoStore> = Arc::new(
        crate::org_sso_backend::PostgresOrgSsoBackend::with_pool(pool.clone())
            .map_err(|e| map_err("org-SSO", e))?,
    );
    let saml: Arc<dyn pylon_auth::saml::SamlStore> = Arc::new(
        crate::saml_backend::PostgresSamlBackend::with_pool(pool.clone())
            .map_err(|e| map_err("SAML", e))?,
    );
    Ok(AuthStores {
        session_store: Arc::new(session_store),
        magic_codes: Arc::new(magic_codes),
        oauth_state: Arc::new(oauth_state),
        session_handoff: Arc::new(session_handoff),
        account_store: Arc::new(account_store),
        api_keys: Arc::new(api_keys),
        siwe,
        phone_codes: Arc::new(phone_codes),
        passkeys: Arc::new(passkeys),
        verification: Arc::new(verification),
        audit: Arc::new(audit),
        trusted_devices,
        oidc_tokens,
        org_sso,
        saml,
    })
}

/// Build the session store. Persists by default for file-backed runtimes —
/// sessions live in a sibling `<db>.sessions.db` file next to the app DB
/// unless `PYLON_SESSION_DB` overrides the path or
/// `PYLON_SESSION_IN_MEMORY=1` opts out. In-memory runtimes (tests)
/// get an in-memory session store.
///
/// Persistent by default: without it, tokens in browser localStorage resolve
/// to anonymous after a restart — pulls come back empty under policy and
/// mutations 400 with UNAUTHENTICATED.
#[allow(dead_code)]
pub(super) fn build_session_store(app_db_path: Option<&str>) -> SessionStore {
    if std::env::var("PYLON_SESSION_IN_MEMORY")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false)
    {
        return SessionStore::new();
    }
    let explicit = std::env::var("PYLON_SESSION_DB").ok();
    let default_path = app_db_path.map(|p| format!("{p}.sessions.db"));
    let path = match explicit.or(default_path) {
        Some(p) => p,
        None => return SessionStore::new(),
    };
    match crate::session_backend::SqliteSessionBackend::open(&path) {
        Ok(backend) => {
            tracing::info!("[pylon] Session persistence enabled: {path}");
            SessionStore::with_backend(Box::new(backend))
        }
        Err(e) => {
            tracing::warn!(
                "[pylon] could not open session DB {path}: {e}. Falling back to in-memory sessions."
            );
            SessionStore::new()
        }
    }
}

#[cfg(test)]
mod auth_store_persistence_tests {
    use super::build_sqlite_auth_stores;
    use pylon_auth::webauthn::{ChallengeKind, Passkey};

    #[test]
    fn sqlite_auth_stores_persist_passkeys_phone_codes_and_siwe_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let path_str = path.to_str().unwrap();

        let (challenge, phone_code, siwe_nonce) = {
            let stores = build_sqlite_auth_stores(path_str, 3600).expect("open sqlite auth stores");
            stores
                .passkeys
                .store_passkey(Passkey {
                    id: "cred-restart".into(),
                    user_id: "user-1".into(),
                    public_key: vec![0xa5, 0x01, 0x02, 0x03, 0x26],
                    sign_count: 1,
                    name: "Key".into(),
                    created_at: 1_700_000_000,
                    last_used_at: None,
                })
                .unwrap();
            assert!(stores.passkeys.record_use("cred-restart", 4).unwrap());
            let challenge = stores
                .passkeys
                .mint_challenge("user-1".into(), ChallengeKind::Assertion)
                .unwrap();
            let phone_code = stores.phone_codes.try_create("+15551234567").unwrap();
            let siwe_nonce = stores
                .siwe
                .issue("0x1111222233334444555566667777888899990000")
                .unwrap();
            (challenge, phone_code, siwe_nonce)
        };

        let reopened = build_sqlite_auth_stores(path_str, 3600).expect("reopen sqlite auth stores");
        let pk = reopened
            .passkeys
            .get_passkey("cred-restart")
            .unwrap()
            .expect("passkey survived restart");
        assert_eq!(pk.sign_count, 4);
        assert_eq!(pk.public_key, vec![0xa5, 0x01, 0x02, 0x03, 0x26]);
        assert!(pk.last_used_at.is_some());
        assert!(reopened
            .passkeys
            .take_challenge(&challenge, ChallengeKind::Assertion)
            .unwrap()
            .is_some());
        assert!(reopened
            .phone_codes
            .try_verify("+15551234567", &phone_code)
            .is_ok());
        assert!(reopened
            .siwe
            .take_matching("0x1111222233334444555566667777888899990000", &siwe_nonce)
            .unwrap());

        // Every table created in the auth SQLite DB must be listed in db_copy::AUTH_TABLES.
        let conn = rusqlite::Connection::open(path_str).unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
            )
            .unwrap();
        let tables: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        for table in &tables {
            assert!(
                crate::db_copy::AUTH_TABLES.contains(&table.as_str()),
                "auth SQLite table {table} missing from db_copy::AUTH_TABLES"
            );
        }
    }
}

#[cfg(test)]
mod deleted_user_tests {
    use super::*;
    use pylon_kernel::{AppManifest, ManifestEntity, ManifestField, MANIFEST_VERSION};
    use std::time::{Duration, Instant};

    /// While the User table cannot be read, a deleted user may be back:
    /// nothing goes until it is known.
    #[test]
    fn only_a_user_who_is_gone_loses_the_credentials() {
        let manifest = AppManifest {
            manifest_version: MANIFEST_VERSION,
            name: "deleted-users".into(),
            version: "0.1.0".into(),
            entities: vec![ManifestEntity {
                name: "User".into(),
                fields: vec![ManifestField {
                    name: "email".into(),
                    field_type: "string".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let runtime = Arc::new(crate::Runtime::in_memory(manifest).unwrap());
        let stores = in_memory_auth_stores(3600).unwrap();
        let deleted = end_deleted_users(
            &runtime,
            &stores.session_store,
            &stores.api_keys,
            &stores.passkeys,
            &stores.verification,
            &stores.account_store,
            &stores.trusted_devices,
        );
        let user = serde_json::json!({ "email": "back@example.com" });
        let back = runtime.insert("User", &user).unwrap();
        let sessions = |user: &str| stores.session_store.list_for_user(user).len();
        stores.session_store.create(back.clone());
        stores.session_store.create("gone".into());
        let rename = |from: &str, to: &str| {
            let sql = format!("ALTER TABLE \"{from}\" RENAME TO \"{to}\"");
            let conn = runtime.lock_conn_pub().unwrap();
            conn.execute_batch(&sql).unwrap();
        };

        rename("User", "Away");
        deleted(&back);
        deleted("gone");
        assert_eq!((sessions(&back), sessions("gone")), (1, 1));
        rename("Away", "User");
        let deadline = Instant::now() + Duration::from_secs(10);
        while sessions("gone") > 0 {
            assert!(Instant::now() < deadline, "not removed");
            std::thread::sleep(Duration::from_millis(20));
        }
        deleted(&back);
        assert_eq!(sessions(&back), 1);
    }
}
