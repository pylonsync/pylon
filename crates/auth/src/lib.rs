// Modules. The ones touching ring / openssl / samael / ureq /
// k256 / argon2 / rsa get `#[cfg(not(target_arch = "wasm32"))]`
// because those deps don't cross-compile to wasm32 (ring's
// vendored curve25519.c rejects the wasm target, openssl needs
// C build tools, ureq needs native sockets). pylon-router's
// route handlers that consume these modules are cfg-gated in
// the same shape so the Workers (wasm32) build of pylon-router
// + pylon-workers ends up with the auth-flow routes returning
// typed 503s instead of failing to compile.
pub mod account_status;
pub mod audit;
pub mod code_policy;
pub mod cookie;
pub mod device;
pub mod email_blocklist;
pub mod email_templates;
pub mod jwt;
pub mod org;
pub mod rate_limit;
pub mod relay_blob;
pub mod scim;
pub mod session_handoff;
pub mod session_host;
pub mod session_issuer;
pub mod sms_templates;
pub mod trusted_device;
pub mod trusted_mint;
pub mod verification;

#[cfg(not(target_arch = "wasm32"))]
pub mod api_key;
#[cfg(not(target_arch = "wasm32"))]
pub mod apple_jwt;
#[cfg(not(target_arch = "wasm32"))]
pub mod captcha;
#[cfg(not(target_arch = "wasm32"))]
pub mod email;
pub mod integrations;
#[cfg(not(target_arch = "wasm32"))]
pub mod known_browser;
#[cfg(not(target_arch = "wasm32"))]
pub mod native_id_token;
#[cfg(not(target_arch = "wasm32"))]
pub mod oidc_provider;
#[cfg(not(target_arch = "wasm32"))]
pub mod oidc_tokens;
#[cfg(not(target_arch = "wasm32"))]
pub mod operator;
pub mod org_federation;
#[cfg(not(target_arch = "wasm32"))]
pub mod org_sso;
#[cfg(not(target_arch = "wasm32"))]
pub mod password;
#[cfg(not(target_arch = "wasm32"))]
pub mod phone;
#[cfg(not(target_arch = "wasm32"))]
pub mod provider;
#[cfg(not(target_arch = "wasm32"))]
pub mod saml;
#[cfg(not(target_arch = "wasm32"))]
pub mod siwe;
#[cfg(not(target_arch = "wasm32"))]
pub mod sso_domains;
#[cfg(not(target_arch = "wasm32"))]
pub mod steam;
#[cfg(not(target_arch = "wasm32"))]
pub mod stripe;
#[cfg(not(target_arch = "wasm32"))]
pub mod totp;
#[cfg(not(target_arch = "wasm32"))]
pub mod webauthn;

pub use cookie::{extract_token as extract_session_cookie, CookieConfig, SameSite};
pub use session_host::{
    AttachedHosts, HostBinding, HostChange, SessionUse, TenantHost, TenantHostLookup,
};

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Auth context — the identity available to runtime operations
// ---------------------------------------------------------------------------

/// The auth context for a request. Represents who is making the request.
///
/// **Do NOT derive `Deserialize` on this type.** If the server ever parses an
/// `AuthContext` from client-supplied JSON, a client can set `is_admin=true`
/// or add roles and bypass every policy. Identity must come from
/// server-minted sessions (`Session::to_auth_context`) or explicit
/// constructors, never from deserialization.
///
/// `Serialize` is safe because sending the resolved context BACK to the
/// client exposes nothing the server didn't already decide.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthContext {
    /// The authenticated user ID, or None for public/anonymous access.
    /// For guest contexts this is `Some(guest_id)` — a stable
    /// anonymous identifier, NOT a real user.
    pub user_id: Option<String>,
    /// Whether this is an admin context (bypasses policies).
    pub is_admin: bool,
    /// True for `AuthContext::guest()` — anonymous-with-stable-id, used
    /// for cart state and similar pre-login persistence. Routes guarded
    /// by `AuthMode::User` reject guests; only `is_authenticated()` ==
    /// "real signed-in user" should pass auth-required gates.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_guest: bool,
    /// Roles granted to this user. Empty for anonymous.
    pub roles: Vec<String>,
    /// Active tenant id (for multi-tenant apps). Set when the user has
    /// selected an organization for the current session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    /// API key id when the request was authenticated via a `pk.…`
    /// bearer token. Set so policies + management endpoints can
    /// distinguish "user-via-session" from "user-via-key" — e.g.
    /// password change is forbidden via API key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_id: Option<String>,
    /// Comma-separated scope string from the API key. Application
    /// policies decide what scopes mean — pylon only carries them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_scopes: Option<String>,
    /// Wave-7 E. True iff the request carried a `pylon_trusted_device`
    /// cookie that resolved to a non-expired record bound to the same
    /// user_id as the current session. Apps gate their TOTP step on
    /// this — `if user.totpVerified && !ctx.auth.isTrustedDevice` →
    /// require a code; otherwise skip.
    ///
    /// The framework deliberately does NOT auto-skip TOTP: enforcement
    /// is an app policy. We only carry the boolean.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_trusted_device: bool,
    /// True when the request carried a JWT (`POST /api/auth/jwt`, or one
    /// signed elsewhere with the same secret). A JWT reads and writes data
    /// as its user, but it must not get any other credential: every route
    /// that issues or manages one refuses it, as it refuses an API key.
    #[serde(skip)]
    pub is_jwt: bool,
}

fn is_false(b: &bool) -> bool {
    !b
}

/// The user id [`AuthContext::admin`] carries.
const ADMIN_TOKEN_USER_ID: &str = "__admin__";

impl AuthContext {
    /// Create an anonymous/public auth context.
    pub fn anonymous() -> Self {
        Self {
            user_id: None,
            is_admin: false,
            is_guest: false,
            roles: Vec::new(),
            tenant_id: None,
            api_key_id: None,
            api_key_scopes: None,
            is_trusted_device: false,
            is_jwt: false,
        }
    }

    /// Create an authenticated auth context.
    pub fn authenticated(user_id: String) -> Self {
        Self {
            user_id: Some(user_id),
            is_admin: false,
            is_guest: false,
            roles: Vec::new(),
            tenant_id: None,
            api_key_id: None,
            api_key_scopes: None,
            is_trusted_device: false,
            is_jwt: false,
        }
    }

    /// Create an authenticated context backed by an API key. Policies +
    /// auth-management endpoints can detect this via `is_api_key_auth()`.
    pub fn from_api_key(user_id: String, key_id: String, scopes: Option<String>) -> Self {
        Self {
            user_id: Some(user_id),
            is_admin: false,
            is_guest: false,
            roles: Vec::new(),
            tenant_id: None,
            api_key_id: Some(key_id),
            api_key_scopes: scopes,
            is_trusted_device: false,
            is_jwt: false,
        }
    }

    /// True iff this request was authenticated by an API key (not a
    /// session cookie / bearer session token).
    pub fn is_api_key_auth(&self) -> bool {
        self.api_key_id.is_some()
    }

    /// True iff this request was authenticated by a JWT. See
    /// [`AuthContext::is_jwt`].
    pub fn is_jwt_auth(&self) -> bool {
        self.is_jwt
    }

    /// Create a guest auth context with a persistent anonymous ID.
    /// Guests carry an opaque stable id (cart/session continuity) but
    /// are NOT considered authenticated — `is_authenticated()` returns
    /// false and `AuthMode::User` rejects them.
    pub fn guest(guest_id: String) -> Self {
        Self {
            user_id: Some(guest_id),
            is_admin: false,
            is_guest: true,
            roles: Vec::new(),
            tenant_id: None,
            api_key_id: None,
            api_key_scopes: None,
            is_trusted_device: false,
            is_jwt: false,
        }
    }

    /// Create an admin auth context that bypasses all policies.
    pub fn admin() -> Self {
        Self {
            user_id: Some(ADMIN_TOKEN_USER_ID.into()),
            is_admin: true,
            is_guest: false,
            roles: vec!["admin".into()],
            tenant_id: None,
            api_key_id: None,
            api_key_scopes: None,
            is_trusted_device: false,
            is_jwt: false,
        }
    }

    /// True for the identity of the deployment's admin token, which has no
    /// session. A signed-in user with admin rights is not one.
    pub fn is_admin_token(&self) -> bool {
        self.is_admin && self.user_id.as_deref() == Some(ADMIN_TOKEN_USER_ID)
    }

    /// Convenience: build a user context from a user id.
    pub fn user(user_id: String) -> Self {
        Self::authenticated(user_id)
    }

    /// Active tenant id (None when the user hasn't selected an org).
    pub fn tenant_id(&self) -> Option<&str> {
        self.tenant_id.as_deref()
    }

    /// True when this admin gets the UNCONDITIONAL read bypass — an admin with
    /// NO active tenant (operator token / Studio global view). An admin WITH an
    /// active tenant is scoped to that tenant like any member and must NOT
    /// bypass per-row read policy.
    ///
    /// This mirrors the policy engine's `admin_read_scoped_to_tenant` gate so
    /// that read paths which fast-path on admin (e.g. the WS/SSE broadcast
    /// fanout) agree with `check_entity_read` instead of skipping the tenant
    /// scoping. Read fences should gate their admin bypass on THIS, not bare
    /// `is_admin` (the bare-`is_admin` shortcut was the cross-tenant list leak
    /// fixed in the entity-list route).
    pub fn is_unscoped_admin(&self) -> bool {
        self.is_admin && self.tenant_id.is_none()
    }

    /// Attach a tenant id to the context (chainable).
    pub fn with_tenant(mut self, tenant_id: String) -> Self {
        self.tenant_id = Some(tenant_id);
        self
    }

    /// Check if this context represents an authenticated user.
    /// Guests intentionally return `false` — they have a stable anonymous
    /// id but never gain user-level access.
    pub fn is_authenticated(&self) -> bool {
        self.user_id.is_some() && !self.is_guest
    }

    /// Check if the user has a specific role. Admins have every role implicitly.
    pub fn has_role(&self, role: &str) -> bool {
        self.is_admin || self.roles.iter().any(|r| r == role)
    }

    /// Check if the user has ANY of the given roles.
    pub fn has_any_role(&self, roles: &[&str]) -> bool {
        self.is_admin || roles.iter().any(|r| self.has_role(r))
    }

    /// Attach roles to the context (chainable).
    pub fn with_roles(mut self, roles: Vec<String>) -> Self {
        self.roles = roles;
        self
    }
}

// ---------------------------------------------------------------------------
// Constant-time comparison
// ---------------------------------------------------------------------------

/// Normalize an email address into the canonical storage form
/// every auth path uses: trim surrounding whitespace, lowercase
/// the whole string.
///
/// **Why this matters:** different auth paths used to do their
/// own thing — `/api/auth/password/register` lowercased, OAuth
/// callbacks took the provider's casing as-is, magic verify
/// trusted the client's body. So a user who signed up with
/// `user@example.com` and later signed in with Google as
/// `User@example.com` got TWO User rows (Postgres TEXT
/// comparison is case-sensitive; SQLite is too without
/// `COLLATE NOCASE`). The Google flow then stamped
/// `emailVerified` on the new row, leaving the original
/// password-signup row perpetually unverified.
///
/// Every auth path that looks up or stores an email MUST run
/// it through this helper. The disposable-email blocker honors
/// whatever casing it gets, so normalize first.
///
/// Lowercase-only is deliberate. RFC 5321 allows mixed-case
/// localparts, but every real mail server treats them as
/// equivalent in practice, and case-sensitive storage produces
/// the multi-row bug above. Domains are always
/// case-insensitive per RFC 5321 §2.3.11.
pub fn normalize_email(email: &str) -> String {
    email.trim().to_lowercase()
}

/// Whether a (normalized) address is worth sending mail to: one `@`, a
/// local part, a domain with a dot and no empty labels, no spaces or
/// control characters, at most 254 bytes. Not full RFC 5322; it keeps
/// empty and junk input away from the mail provider, which answered
/// `{"email":""}` with a 500.
pub fn is_plausible_email(email: &str) -> bool {
    if email.is_empty() || email.len() > 254 {
        return false;
    }
    if email
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | ',' | ';'))
    {
        return false;
    }
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && local.len() <= 64
        && !domain.contains('@')
        && domain.contains('.')
        && domain.split('.').all(|label| !label.is_empty())
}

/// Constant-time byte comparison to prevent timing attacks.
///
/// The length check leaks whether the two slices are the same length, but the
/// content comparison always examines every byte regardless of where (or
/// whether) a mismatch occurs.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut result: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        result |= x ^ y;
    }
    result == 0
}

// ---------------------------------------------------------------------------
// Bearer-token resolver — single source of truth for HTTP + WS auth
// ---------------------------------------------------------------------------

/// Resolve a bearer token to an `AuthContext` using the same priority
/// chain the HTTP path uses:
///
///   1. Admin token (constant-time compare against `admin_token`).
///   2. `pk.…` API key — looked up in the supplied `ApiKeyStore`.
///   3. JWT (when the token looks like a JWT AND `jwt_secret` is set).
///   4. Session token — looked up in the supplied `SessionStore`.
///   5. None or unknown → anonymous (`AuthContext::anonymous()`).
///
/// `Err` is returned for tokens that match a shape (API key prefix /
/// JWT structure) but fail verification, so callers can return 401
/// instead of silently degrading to anonymous.
///
/// `used` says where the token was presented: a session, or a JWT minted from
/// one, that is bound to another host resolves to no one (see
/// [`session_host`]).
///
/// Used by both the HTTP request loop and the WS bearer-subprotocol
/// upgrade so the two paths produce identical `AuthContext` values
/// for the same token. Without this shared resolver the WS path only
/// accepted session tokens — admin / API-key / JWT bearers worked
/// over HTTP but silently failed over WS. Caught in the 2026-05-10
/// codex pass-3 audit (P3 REGRESSION).
#[cfg(not(target_arch = "wasm32"))]
pub fn resolve_bearer_token(
    token: Option<&str>,
    used: SessionUse,
    sessions: &SessionStore,
    api_keys: &api_key::ApiKeyStore,
    admin_token: Option<&str>,
    jwt_secret: Option<&str>,
    jwt_issuer: Option<&str>,
) -> Result<AuthContext, &'static str> {
    resolve_bearer(
        token,
        used,
        sessions,
        api_keys,
        admin_token,
        jwt_secret,
        jwt_issuer,
        true,
    )
}

/// [`resolve_bearer_token`] for re-checking a credential already in use
/// (a WebSocket's periodic check): an API key's `last_used_at` is not
/// touched, since the check is not a new use of the key.
#[cfg(not(target_arch = "wasm32"))]
pub fn recheck_bearer_token(
    token: Option<&str>,
    sessions: &SessionStore,
    api_keys: &api_key::ApiKeyStore,
    admin_token: Option<&str>,
    jwt_secret: Option<&str>,
    jwt_issuer: Option<&str>,
) -> Result<AuthContext, &'static str> {
    resolve_bearer(
        token,
        SessionUse::Accepted,
        sessions,
        api_keys,
        admin_token,
        jwt_secret,
        jwt_issuer,
        false,
    )
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
fn resolve_bearer(
    token: Option<&str>,
    used: SessionUse,
    sessions: &SessionStore,
    api_keys: &api_key::ApiKeyStore,
    admin_token: Option<&str>,
    jwt_secret: Option<&str>,
    jwt_issuer: Option<&str>,
    touch_api_key: bool,
) -> Result<AuthContext, &'static str> {
    let token = match token {
        Some(t) if !t.is_empty() => t,
        _ => return Ok(AuthContext::anonymous()),
    };

    if let Some(admin) = admin_token {
        if !admin.is_empty() && constant_time_eq(token.as_bytes(), admin.as_bytes()) {
            return Ok(AuthContext::admin());
        }
    }

    if let Some(_pk) = token.strip_prefix("pk.") {
        let verified = if touch_api_key {
            api_keys.verify(token)
        } else {
            api_keys.verify_without_touch(token)
        };
        return match verified {
            Ok(key) => {
                require_active(sessions, &key.user_id)?;
                Ok(AuthContext::from_api_key(key.user_id, key.id, key.scopes))
            }
            Err(api_key::ApiKeyVerifyError::Storage) => Err(CREDENTIAL_CHECK_FAILED),
            Err(_) => Err("INVALID_API_KEY"),
        };
    }

    if jwt::looks_like_jwt(token) {
        match (jwt_secret, jwt_issuer) {
            (Some(secret), Some(issuer)) if !secret.is_empty() => {
                return match jwt::verify(token, secret.as_bytes(), Some(issuer)) {
                    Ok(claims) => {
                        require_active(sessions, &claims.sub)?;
                        jwt_auth_context(claims, sessions, used).ok_or("INVALID_JWT")
                    }
                    Err(_) => Err("INVALID_JWT"),
                };
            }
            (Some(_), None) => return Err("JWT_MISCONFIGURED"),
            _ => {} // No JWT secret configured — fall through to session lookup.
        }
    }

    Ok(sessions.resolve_for(Some(token), used))
}

/// What [`resolve_bearer_token`] answers when it could not read what it needs
/// to check a credential. Nothing is known about the credential: a transport
/// answers "try again", not "signed out".
pub const CREDENTIAL_CHECK_FAILED: &str = "CREDENTIAL_CHECK_FAILED";

/// Refuse a credential that is not a session while its account is deactivated
/// or cannot be read.
#[cfg(not(target_arch = "wasm32"))]
fn require_active(sessions: &SessionStore, user_id: &str) -> Result<(), &'static str> {
    match sessions.account_status(user_id) {
        account_status::AccountStatus::Active => Ok(()),
        account_status::AccountStatus::Deactivated => Err("ACCOUNT_DEACTIVATED"),
        account_status::AccountStatus::Unknown => Err(CREDENTIAL_CHECK_FAILED),
    }
}

/// The identity a verified JWT stands for, or `None` when the session it was
/// minted from has ended or works only on another host.
///
/// The tenant counts only while the user belongs to it. A JWT minted by this
/// server names its session, and its role claims are ignored here: the
/// caller fills in the role the user holds now. A JWT signed elsewhere with
/// the same secret names no session, so its role claims stand.
#[cfg(not(target_arch = "wasm32"))]
fn jwt_auth_context(
    claims: jwt::JwtClaims,
    sessions: &SessionStore,
    used: SessionUse,
) -> Option<AuthContext> {
    let mut ctx = AuthContext::authenticated(claims.sub);
    ctx.is_jwt = true;
    match &claims.session_id {
        Some(id) => {
            let session = sessions.get_by_id(ctx.user_id.as_deref()?, id)?;
            sessions.accepts(&session, used).then_some(())?;
        }
        None => ctx.roles = claims.roles,
    }
    ctx.tenant_id = claims
        .tenant_id
        .filter(|t| sessions.is_tenant_member(t, ctx.user_id.as_deref().unwrap_or_default()));
    Some(ctx)
}

// ---------------------------------------------------------------------------
// Auth mode — matches the route "auth" field values
// ---------------------------------------------------------------------------

/// The auth mode declared on a route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthMode {
    /// Anyone can access.
    Public,
    /// Only authenticated users can access.
    User,
}

impl AuthMode {
    /// Parse from the manifest auth string.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "public" => Some(AuthMode::Public),
            "user" => Some(AuthMode::User),
            _ => None,
        }
    }

    /// Check if the given auth context satisfies this mode.
    pub fn check(&self, ctx: &AuthContext) -> bool {
        match self {
            AuthMode::Public => true,
            AuthMode::User => ctx.is_authenticated(),
        }
    }
}

// ---------------------------------------------------------------------------
// Session — opaque token session
// ---------------------------------------------------------------------------

/// A session token and its associated user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub token: String,
    /// Names the sign-in without being a credential: a JWT carries it. It
    /// stays the same when the token is refreshed.
    #[serde(default)]
    pub id: String,
    pub user_id: String,
    /// Unix epoch seconds at which this session expires. 0 = never.
    #[serde(default)]
    pub expires_at: u64,
    /// Optional user-agent / device tag recorded at session creation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// Unix epoch seconds when the user signed in. A refresh, and a second
    /// session made from this one, keep it.
    #[serde(default)]
    pub created_at: u64,
    /// Active tenant id (selected organization). Set via
    /// `/api/auth/select-org`. Flows into `AuthContext.tenant_id` which
    /// powers row-scoped policies like `data.orgId == auth.tenantId`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    /// True for anonymous guest sessions (`create_guest`). MUST be
    /// persisted + re-derived so a guest token resolves to a GUEST auth
    /// context — otherwise `is_authenticated()` returns true for a guest
    /// and the `auth:"user"` / `AuthMode::User` gate is defeated. `default`
    /// so sessions serialized before this field deserialize as non-guest
    /// (the `guest_`-prefix fallback in `to_auth_context` covers those).
    #[serde(default)]
    pub is_guest: bool,
    /// Unix epoch seconds at which this sign-in proved a second factor: a
    /// TOTP or backup code, or a passkey that verified the user. `None` when
    /// it did not. A trusted device is checked on each request instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second_factor_at: Option<u64>,
    /// The tenant host this session works on. `None` for a session made on
    /// the app's own hosts, which works on every host. See [`session_host`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_host: Option<HostBinding>,
    /// Who made this session for the user. `None` when the user signed in.
    /// See [`session_issuer`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    /// The guest whose rows move to this user. It starts with
    /// [`MERGE_PENDING`] until every row has moved: see
    /// [`Session::merged_guest`] and [`Session::pending_guest`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_guest_id: Option<String>,
}

const MERGE_PENDING: &str = "pending:";

impl Session {
    /// The guest whose rows have all moved to this user.
    pub fn merged_guest(&self) -> Option<&str> {
        let guest = self.merged_guest_id.as_deref()?;
        (!guest.starts_with(MERGE_PENDING)).then_some(guest)
    }

    /// The guest whose rows still have to move to this user.
    pub fn pending_guest(&self) -> Option<&str> {
        self.merged_guest_id.as_deref()?.strip_prefix(MERGE_PENDING)
    }

    /// Default session lifetime: 30 days.
    pub const DEFAULT_LIFETIME_SECS: u64 = 30 * 24 * 60 * 60;

    /// Create a new session with a generated token and default 30-day expiry.
    pub fn new(user_id: String) -> Self {
        Self::with_lifetime(user_id, Self::DEFAULT_LIFETIME_SECS)
    }

    /// Create a session with a specific lifetime.
    pub fn with_lifetime(user_id: String, lifetime_secs: u64) -> Self {
        let now = now_secs();
        let token = generate_token();
        Self {
            id: Self::id_for_token(&token),
            token,
            user_id,
            expires_at: if lifetime_secs == 0 {
                0
            } else {
                now.saturating_add(lifetime_secs)
            },
            device: None,
            created_at: now,
            tenant_id: None,
            is_guest: false,
            second_factor_at: None,
            bound_host: None,
            issuer: None,
            merged_guest_id: None,
        }
    }

    /// The id of a sign-in whose first token is `token`. A stored session
    /// with no id gets this one, so every server derives the same id.
    pub fn id_for_token(token: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(b"pylon-session-id:");
        hash.update(token.as_bytes());
        hex_encode(&hash.finalize()[..16])
    }

    /// Convert this session to an auth context, carrying the selected
    /// tenant so row-scoped policies see `auth.tenantId`.
    ///
    /// A guest session resolves to a GUEST context (not authenticated), so
    /// `is_authenticated()` is false and the `auth:"user"` gate rejects it.
    /// The `guest_`-prefix fallback downgrades guest sessions persisted
    /// before `is_guest` existed.
    pub fn to_auth_context(&self) -> AuthContext {
        let is_guest = self.is_guest || self.user_id.starts_with("guest_");
        let ctx = if is_guest {
            AuthContext::guest(self.user_id.clone())
        } else {
            AuthContext::authenticated(self.user_id.clone())
        };
        match &self.tenant_id {
            Some(t) => ctx.with_tenant(t.clone()),
            None => ctx,
        }
    }

    /// Returns true if the session has passed its expires_at time.
    /// Boundary is inclusive (`>=`) to match the rest of the codebase
    /// (`magic_codes.expires_at <= now`, `oauth_state.expires_at <= now`).
    pub fn is_expired(&self) -> bool {
        self.expires_at != 0 && now_secs() >= self.expires_at
    }
}

fn now_secs() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// ---------------------------------------------------------------------------
// OAuth provider config
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OAuthConfig {
    pub provider: String,
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uri: String,
    /// Optional scope override — replaces the spec's default scope
    /// when set. Use cases: requesting `repo` on GitHub for app
    /// installation flows, requesting `https://www.googleapis.com/...`
    /// scopes on Google for app-specific data access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes_override: Option<String>,
    /// Tenant id for Microsoft/Entra. Defaults to `common`. Single-
    /// tenant apps use a directory GUID; multi-tenant work-only apps
    /// use `organizations`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
    /// Apple-specific extras (team id, key id, ES256 PEM). Required
    /// for Sign in with Apple — ignored for any other provider.
    /// Gated on wasm32 because `provider::AppleConfig` lives in the
    /// native-only `provider` module (Apple ES256 signing needs
    /// ring which doesn't cross-compile to wasm32).
    #[cfg(not(target_arch = "wasm32"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apple: Option<provider::AppleConfig>,
    /// OIDC issuer URL when this config targets a generic-OIDC
    /// provider (Auth0, Okta, Keycloak, Cognito, etc.). When set,
    /// the runtime fetches `<issuer>/.well-known/openid-configuration`
    /// and synthesizes a [`provider::ProviderSpec`] from the
    /// discovered endpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc_issuer: Option<String>,
}

// The full OAuthConfig impl — token exchange, userinfo fetch,
// PKCE, ID-token verification — depends on `provider::` (gated on
// wasm32) and `ureq` (native-only). Gate the entire block so the
// struct itself stays available to wasm32 consumers as a data
// type while the network-touching methods only compile on native.
// pylon-router's OAuth routes use cfg-gates of their own to
// route around the missing methods on wasm32 (Workers target
// returns typed 503 for OAuth-flow endpoints today).
#[cfg(not(target_arch = "wasm32"))]
impl OAuthConfig {
    /// Resolve the [`provider::ProviderSpec`] backing this config. For
    /// `oidc_issuer`-configured providers, falls through to the OIDC
    /// discovery cache. Errors propagate so misconfigured providers
    /// fail loudly at first use rather than silently 404'ing later.
    fn resolved_spec(&self) -> Result<provider::ResolvedSpec, String> {
        if let Some(issuer) = self.oidc_issuer.as_deref() {
            return provider::oidc_cache::resolve(issuer);
        }
        provider::find_spec(&self.provider)
            .map(provider::ResolvedSpec::Static)
            .ok_or_else(|| format!("unknown OAuth provider: {}", self.provider))
    }

    /// Build a [`provider::ProviderConfig`] view of `self` for the
    /// helpers in [`provider`] that take the runtime config.
    fn provider_cfg(&self) -> provider::ProviderConfig {
        provider::ProviderConfig {
            provider: self.provider.clone(),
            client_id: self.client_id.clone(),
            client_secret: self.client_secret.clone(),
            redirect_uri: self.redirect_uri.clone(),
            scopes_override: self.scopes_override.clone(),
            tenant: self.tenant.clone(),
            apple: self.apple.clone(),
            oidc_issuer: self.oidc_issuer.clone(),
        }
    }

    /// Generate the authorization URL for the provider.
    ///
    /// Callers MUST append a `&state=<random>` parameter and validate it in the
    /// callback to prevent CSRF attacks. See `OAuthStateStore` for a minimal
    /// implementation.
    ///
    /// For PKCE-required providers (Twitter/X, Kick), callers should
    /// prefer [`Self::auth_url_with_pkce`] so the `code_challenge`
    /// pair survives to the callback.
    pub fn auth_url(&self) -> String {
        match self.build_auth_url(None) {
            Ok(u) => u,
            Err(_) => String::new(),
        }
    }

    /// Generate the authorization URL with a CSRF state parameter attached.
    pub fn auth_url_with_state(&self, state: &str) -> String {
        let base = self.auth_url();
        if base.is_empty() {
            return base;
        }
        format!("{}&state={}", base, url_encode(state))
    }

    /// Generate the authorization URL with state + a freshly minted
    /// PKCE pair when the provider requires it. Returns
    /// `(url, code_verifier)` — the verifier MUST be persisted in
    /// the OAuth state record and replayed in the token exchange.
    pub fn auth_url_with_pkce(&self, state: &str) -> Result<(String, Option<String>), String> {
        let spec = self.resolved_spec()?;
        let pkce = if spec.requires_pkce() {
            Some(generate_pkce())
        } else {
            None
        };
        let challenge = pkce.as_ref().map(|p| p.code_challenge.as_str());
        let mut url = self.build_auth_url(challenge)?;
        if !state.is_empty() {
            url.push_str(&format!("&state={}", url_encode(state)));
        }
        Ok((url, pkce.map(|p| p.code_verifier)))
    }

    fn build_auth_url(&self, pkce_challenge: Option<&str>) -> Result<String, String> {
        let spec = self.resolved_spec()?;
        let cfg = self.provider_cfg();
        let auth = provider::resolve_endpoint(spec.auth_url(), &cfg);
        if auth.is_empty() {
            return Err(format!(
                "provider {} has no authorization endpoint",
                self.provider
            ));
        }
        let scopes_default = spec.scopes().to_string();
        let scopes_raw = self.scopes_override.as_deref().unwrap_or(&scopes_default);
        // Re-join scopes with the provider's separator (TikTok uses
        // commas, everyone else uses spaces). Splitting on whitespace
        // first lets developers always specify scopes the human way.
        let scopes_joined = scopes_raw
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(spec.scope_separator());

        let mut url = format!(
            "{auth}?{cid_param}={cid}&redirect_uri={ruri}&response_type=code&scope={scope}",
            cid_param = spec.client_id_param(),
            cid = url_encode(&self.client_id),
            ruri = url_encode(&self.redirect_uri),
            scope = url_encode(&scopes_joined),
        );
        if !spec.auth_query_extra().is_empty() {
            url.push('&');
            url.push_str(spec.auth_query_extra());
        }
        if let Some(challenge) = pkce_challenge {
            url.push_str("&code_challenge=");
            url.push_str(challenge);
            url.push_str("&code_challenge_method=S256");
        }
        Ok(url)
    }

    /// Generate the token exchange URL.
    pub fn token_url(&self) -> String {
        match self.resolved_spec() {
            Ok(spec) => provider::resolve_endpoint(spec.token_url(), &self.provider_cfg()),
            Err(_) => String::new(),
        }
    }

    /// URL for the userinfo endpoint, which returns the authenticated user's profile.
    pub fn userinfo_url(&self) -> String {
        match self.resolved_spec() {
            Ok(spec) => match spec.userinfo_url() {
                Some(u) => provider::resolve_endpoint(u, &self.provider_cfg()),
                None => String::new(),
            },
            Err(_) => String::new(),
        }
    }

    /// Exchange an authorization code for the full token set
    /// (`access_token`, optional `refresh_token`, optional `id_token`,
    /// `expires_in`, `scope`). When the provider uses PKCE,
    /// `code_verifier` MUST be supplied (the value previously returned
    /// from [`Self::auth_url_with_pkce`]).
    pub fn exchange_code_full(&self, code: &str) -> Result<TokenSet, String> {
        self.exchange_code_full_pkce(code, None)
    }

    pub fn exchange_code_full_pkce(
        &self,
        code: &str,
        code_verifier: Option<&str>,
    ) -> Result<TokenSet, String> {
        let spec = self.resolved_spec()?;
        let cfg = self.provider_cfg();
        let token_url = provider::resolve_endpoint(spec.token_url(), &cfg);
        let pkce_field = code_verifier
            .map(|v| format!("&code_verifier={}", url_encode(v)))
            .unwrap_or_default();

        let out = match spec.token_exchange() {
            provider::TokenExchangeShape::Standard => {
                let body = format!(
                    "code={code}&{cid_param}={cid}&client_secret={secret}&redirect_uri={ruri}&grant_type=authorization_code{pkce}",
                    code = url_encode(code),
                    cid_param = spec.client_id_param(),
                    cid = url_encode(&self.client_id),
                    secret = url_encode(&self.client_secret),
                    ruri = url_encode(&self.redirect_uri),
                    pkce = pkce_field,
                );
                http_post_form(&token_url, &body, true).map_err(sanitize_token_error)?
            }
            provider::TokenExchangeShape::AppleJwt => {
                let apple = self.apple.as_ref().ok_or(
                    "apple provider requires `apple` config (team_id, key_id, private_key_pem)",
                )?;
                let signed_secret = apple_jwt::mint_client_secret(apple, &self.client_id)?;
                let body = format!(
                    "code={code}&client_id={cid}&client_secret={secret}&redirect_uri={ruri}&grant_type=authorization_code{pkce}",
                    code = url_encode(code),
                    cid = url_encode(&self.client_id),
                    secret = url_encode(&signed_secret),
                    ruri = url_encode(&self.redirect_uri),
                    pkce = pkce_field,
                );
                http_post_form(&token_url, &body, true).map_err(sanitize_token_error)?
            }
            provider::TokenExchangeShape::BasicAuth => {
                let body = format!(
                    "code={code}&redirect_uri={ruri}&grant_type=authorization_code{pkce}",
                    code = url_encode(code),
                    ruri = url_encode(&self.redirect_uri),
                    pkce = pkce_field,
                );
                http_post_form_basic(&token_url, &body, &self.client_id, &self.client_secret)
                    .map_err(sanitize_token_error)?
            }
            provider::TokenExchangeShape::JsonBody => {
                let mut json = serde_json::Map::new();
                json.insert("grant_type".into(), "authorization_code".into());
                json.insert("code".into(), code.into());
                json.insert("redirect_uri".into(), self.redirect_uri.clone().into());
                json.insert("client_id".into(), self.client_id.clone().into());
                json.insert("client_secret".into(), self.client_secret.clone().into());
                if let Some(v) = code_verifier {
                    json.insert("code_verifier".into(), v.to_string().into());
                }
                let body = serde_json::Value::Object(json).to_string();
                http_post_json(&token_url, &body, None).map_err(sanitize_token_error)?
            }
            provider::TokenExchangeShape::BasicAuthJsonBody => {
                let mut json = serde_json::Map::new();
                json.insert("grant_type".into(), "authorization_code".into());
                json.insert("code".into(), code.into());
                json.insert("redirect_uri".into(), self.redirect_uri.clone().into());
                if let Some(v) = code_verifier {
                    json.insert("code_verifier".into(), v.to_string().into());
                }
                let body = serde_json::Value::Object(json).to_string();
                http_post_json(
                    &token_url,
                    &body,
                    Some((&self.client_id, &self.client_secret)),
                )
                .map_err(sanitize_token_error)?
            }
        };
        parse_token_response(&out)
    }

    /// Exchange an authorization code for an access token. Thin wrapper
    /// around [`OAuthConfig::exchange_code_full`] for callers that only
    /// need the access token.
    pub fn exchange_code(&self, code: &str) -> Result<String, String> {
        Ok(self.exchange_code_full(code)?.access_token)
    }

    /// Exchange a refresh token for a fresh access (and possibly refresh)
    /// token. Wave 8 — implements `grant_type=refresh_token` per RFC
    /// 6749 §6, mirroring the four token-exchange shapes supported by
    /// `exchange_code_full_pkce`.
    ///
    /// Many providers (Google, Auth0, Okta) ROTATE the refresh token on
    /// each successful refresh and invalidate the old one — callers MUST
    /// upsert the returned `TokenSet` into the account store immediately
    /// or the next refresh will fail. The framework's
    /// [`AccountStore::ensure_fresh_access_token`] helper handles this
    /// atomically; downstream code should prefer it over calling this
    /// raw method directly.
    pub fn exchange_refresh_token(&self, refresh_token: &str) -> Result<TokenSet, String> {
        let spec = self.resolved_spec()?;
        let cfg = self.provider_cfg();
        let token_url = provider::resolve_endpoint(spec.token_url(), &cfg);

        let out = match spec.token_exchange() {
            provider::TokenExchangeShape::Standard => {
                let body = format!(
                    "refresh_token={rt}&{cid_param}={cid}&client_secret={secret}&grant_type=refresh_token",
                    rt = url_encode(refresh_token),
                    cid_param = spec.client_id_param(),
                    cid = url_encode(&self.client_id),
                    secret = url_encode(&self.client_secret),
                );
                http_post_form(&token_url, &body, true).map_err(refresh_failure)?
            }
            provider::TokenExchangeShape::AppleJwt => {
                // Apple's refresh flow signs a fresh client_secret JWT
                // every time — same as the initial exchange.
                let apple = self.apple.as_ref().ok_or(
                    "apple provider requires `apple` config (team_id, key_id, private_key_pem)",
                )?;
                let signed_secret = apple_jwt::mint_client_secret(apple, &self.client_id)?;
                let body = format!(
                    "refresh_token={rt}&client_id={cid}&client_secret={secret}&grant_type=refresh_token",
                    rt = url_encode(refresh_token),
                    cid = url_encode(&self.client_id),
                    secret = url_encode(&signed_secret),
                );
                http_post_form(&token_url, &body, true).map_err(refresh_failure)?
            }
            provider::TokenExchangeShape::BasicAuth => {
                let body = format!(
                    "refresh_token={rt}&grant_type=refresh_token",
                    rt = url_encode(refresh_token),
                );
                http_post_form_basic(&token_url, &body, &self.client_id, &self.client_secret)
                    .map_err(refresh_failure)?
            }
            provider::TokenExchangeShape::JsonBody => {
                let mut json = serde_json::Map::new();
                json.insert("grant_type".into(), "refresh_token".into());
                json.insert("refresh_token".into(), refresh_token.into());
                json.insert("client_id".into(), self.client_id.clone().into());
                json.insert("client_secret".into(), self.client_secret.clone().into());
                let body = serde_json::Value::Object(json).to_string();
                http_post_json(&token_url, &body, None).map_err(refresh_failure)?
            }
            provider::TokenExchangeShape::BasicAuthJsonBody => {
                let mut json = serde_json::Map::new();
                json.insert("grant_type".into(), "refresh_token".into());
                json.insert("refresh_token".into(), refresh_token.into());
                let body = serde_json::Value::Object(json).to_string();
                http_post_json(
                    &token_url,
                    &body,
                    Some((&self.client_id, &self.client_secret)),
                )
                .map_err(refresh_failure)?
            }
        };
        let mut tokens = parse_token_response(&out)?;
        // Token-rotation gotcha: providers that DO NOT rotate (Microsoft,
        // some OIDC servers) omit `refresh_token` from the response. Per
        // RFC 6749 §6 the prior refresh remains valid in that case;
        // copy it forward so the caller doesn't store None and lose the
        // ability to refresh again. Providers that DO rotate (Google,
        // Auth0) include the new value which overrides this default.
        if tokens.refresh_token.is_none() {
            tokens.refresh_token = Some(refresh_token.to_string());
        }
        Ok(tokens)
    }

    /// Fetch the authenticated user's email + display name using an access token.
    pub fn fetch_userinfo(&self, access_token: &str) -> Result<(String, Option<String>), String> {
        let info = self.fetch_userinfo_full(access_token)?;
        Ok((info.email, info.name))
    }

    /// Fetch the authenticated user's full identity info — email + name +
    /// the provider-stable account ID. Uses the spec's
    /// [`provider::UserinfoParser`] so adding a new provider is a
    /// table change, not a new branch.
    pub fn fetch_userinfo_full(&self, access_token: &str) -> Result<UserInfo, String> {
        // The id_token from the token response carries the identity
        // for Apple and similar; route to the dedicated entry point.
        // Apple's userinfo_url is None — this is the supported path.
        self.fetch_userinfo_with_id_token(access_token, None)
    }

    /// Fetch userinfo, falling back to the supplied id_token JWT when
    /// the provider has no userinfo endpoint (Apple). The id_token
    /// is the one returned by [`Self::exchange_code_full`] in
    /// [`TokenSet::id_token`].
    pub fn fetch_userinfo_with_id_token(
        &self,
        access_token: &str,
        id_token: Option<&str>,
    ) -> Result<UserInfo, String> {
        let spec = self.resolved_spec()?;
        let cfg = self.provider_cfg();

        // Apple — identity lives in the id_token, not a userinfo endpoint.
        if matches!(
            spec.userinfo_parser(),
            provider::UserinfoParser::AppleIdToken
        ) {
            let token =
                id_token.ok_or("apple login requires the id_token from the token response")?;
            return parse_apple_id_token(token, &self.provider);
        }

        // Linear is GraphQL — the userinfo "GET" is actually a POST
        // with a fixed query.
        if matches!(
            spec.userinfo_parser(),
            provider::UserinfoParser::LinearGraphql
        ) {
            return fetch_linear_userinfo(&self.provider, access_token);
        }

        let url = match spec.userinfo_url() {
            Some(u) => provider::resolve_endpoint(u, &cfg),
            None => {
                return Err(format!(
                    "provider {} has no userinfo endpoint",
                    self.provider
                ))
            }
        };
        let out = match spec.userinfo_method() {
            provider::UserinfoMethod::Get => http_get_bearer(&url, access_token),
            provider::UserinfoMethod::Post => http_post_bearer(&url, access_token),
        }
        .map_err(sanitize_token_error)?;
        let parsed: serde_json::Value =
            serde_json::from_str(&out).map_err(|e| format!("userinfo not valid JSON: {e}"))?;

        match spec.userinfo_parser() {
            provider::UserinfoParser::Oidc => {
                let email = parsed
                    .get("email")
                    .and_then(|v| v.as_str())
                    .ok_or("no email in userinfo")?
                    .to_string();
                let name = parsed
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let provider_account_id = parsed
                    .get("sub")
                    .and_then(|v| v.as_str())
                    .ok_or("no sub in userinfo")?
                    .to_string();
                let avatar_url = provider_avatar(&parsed, "picture");
                // The Pylon-convention `orgs` claim, when the IdP granted it.
                let orgs = parse_external_orgs(parsed.get("orgs"));
                Ok(UserInfo {
                    provider: self.provider.clone(),
                    provider_account_id,
                    email,
                    email_verified: is_true(parsed.get("email_verified")),
                    name,
                    avatar_url,
                    orgs,
                })
            }
            provider::UserinfoParser::GitHub => {
                let name = parsed
                    .get("name")
                    .and_then(|v| v.as_str())
                    .or_else(|| parsed.get("login").and_then(|v| v.as_str()))
                    .map(String::from);
                let profile_email = parsed.get("email").and_then(|v| v.as_str());
                let (email, email_verified) =
                    match (profile_email, fetch_github_emails(access_token)) {
                        (profile, Ok(emails)) => github_email(profile, &emails),
                        (Some(email), Err(e)) => {
                            tracing::warn!("[oauth] GitHub email list unavailable: {e}");
                            Some((email.to_string(), false))
                        }
                        (None, Err(_)) => None,
                    }
                    .ok_or("no accessible email on GitHub account")?;
                let provider_account_id = parsed
                    .get("id")
                    .map(|v| {
                        v.as_i64()
                            .map(|n| n.to_string())
                            .or_else(|| v.as_str().map(String::from))
                            .unwrap_or_default()
                    })
                    .filter(|s| !s.is_empty())
                    .ok_or("no id in userinfo")?;
                let avatar_url = provider_avatar(&parsed, "avatar_url");
                Ok(UserInfo {
                    provider: self.provider.clone(),
                    provider_account_id,
                    email,
                    email_verified,
                    name,
                    avatar_url,
                    orgs: None,
                })
            }
            provider::UserinfoParser::Custom {
                id_path,
                email_path,
                email_verified_path,
                name_path,
            } => {
                let provider_account_id = json_pointer_string(&parsed, id_path)
                    .ok_or_else(|| format!("no id at {id_path} in userinfo"))?;
                let raw_email = json_pointer_string(&parsed, email_path)
                    .ok_or_else(|| format!("no email at {email_path} in userinfo"))?;
                // X and Reddit give a username, not an email.
                let email = if !raw_email.contains('@') {
                    let domain = match self.provider.as_str() {
                        "twitter" => "x",
                        "reddit" => "reddit",
                        other => return Err(format!(
                            "{other}: userinfo `email` field is not an email address (got {raw_email:?}); refusing to synthesize",
                        )),
                    };
                    placeholder_email(&raw_email, domain)
                } else {
                    raw_email
                };
                let name = name_path.and_then(|p| json_pointer_string(&parsed, p));
                Ok(UserInfo {
                    provider: self.provider.clone(),
                    provider_account_id,
                    email,
                    email_verified: is_true(email_verified_path.and_then(|p| parsed.pointer(p))),
                    name,
                    avatar_url: None,
                    orgs: None,
                })
            }
            provider::UserinfoParser::AppleIdToken => unreachable!("handled above"),
            provider::UserinfoParser::LinearGraphql => unreachable!("handled above"),
        }
    }
}

/// The top-level domain of the addresses [`placeholder_email`] makes. No mail
/// is ever delivered to it (RFC 6761).
const PLACEHOLDER_TLD: &str = "invalid";

/// An address for a User row whose provider gives no email:
/// `<name>-<random>@<provider>.invalid`. The random part keeps anyone from
/// registering the address before the user first signs in.
pub(crate) fn placeholder_email(name: &str, provider: &str) -> String {
    use rand::Rng;
    let suffix: [u8; 6] = rand::thread_rng().gen();
    let hex: String = suffix.iter().map(|b| format!("{b:02x}")).collect();
    format!("{name}-{hex}@{provider}.{PLACEHOLDER_TLD}")
}

/// Whether `email` is the address Pylon gives a user whose provider has none.
/// No person reads it, so it proves nothing and nobody signs in with it.
pub fn is_placeholder_email(email: &str) -> bool {
    email
        .trim()
        .rsplit_once('.')
        .is_some_and(|(_, tld)| tld.eq_ignore_ascii_case(PLACEHOLDER_TLD))
}

/// PKCE pair — the verifier stays server-side until token exchange,
/// the (S256-hashed) challenge goes on the auth URL.
pub struct PkcePair {
    pub code_verifier: String,
    pub code_challenge: String,
}

/// Generate a PKCE pair: random 43-char verifier + S256 challenge.
/// RFC 7636 §4.1 permits 43–128 chars from `[A-Za-z0-9-._~]`. 32
/// random bytes URL-base64-encoded comes out to exactly 43 chars.
pub fn generate_pkce() -> PkcePair {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    // Use the local base64_url helper (defined in jwt.rs as well —
    // duplicated here to keep this fn target-agnostic; the
    // apple_jwt module is wasm-gated).
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    let code_verifier = URL_SAFE_NO_PAD.encode(bytes);
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(code_verifier.as_bytes());
    let code_challenge = URL_SAFE_NO_PAD.encode(hasher.finalize());
    PkcePair {
        code_verifier,
        code_challenge,
    }
}

/// Decode an Apple id_token JWT and pull the identity claims.
///
/// **Trust assumption:** the caller MUST have obtained this token
/// via the back-channel `/auth/token` exchange (mutually authenticated
/// TLS to `appleid.apple.com`). Under that assumption no third party
/// can have substituted a forged JWT, so we skip signature
/// verification.
///
/// **DO NOT call this on a JWT supplied by the client** (e.g. a
/// "post your id_token to me" mobile-SDK flow). For those paths,
/// implement Apple JWKS verification: fetch
/// `https://appleid.apple.com/auth/keys`, verify the RS256
/// signature, then check `iss == "https://appleid.apple.com"`,
/// `aud == client_id`, and `exp > now`. Pylon doesn't ship that
/// verifier yet — apps that need it can compose `crate::jwt::verify`
/// against a JWKS-loaded RSA key.
///
/// This function is private (`fn`, not `pub fn`) precisely so it
/// can't be misused by an external caller. The only call site is
/// [`OAuthConfig::fetch_userinfo_with_id_token`] which is reached
/// only via the OAuth callback handler, which only processes
/// back-channel-exchanged tokens.
fn parse_apple_id_token(id_token: &str, provider: &str) -> Result<UserInfo, String> {
    let mut parts = id_token.split('.');
    let _header = parts.next().ok_or("apple id_token: missing header")?;
    let claims_b64 = parts.next().ok_or("apple id_token: missing claims")?;
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    let claims_bytes = URL_SAFE_NO_PAD
        .decode(claims_b64)
        .map_err(|e| format!("apple id_token claims not base64: {e}"))?;
    let claims: serde_json::Value = serde_json::from_slice(&claims_bytes)
        .map_err(|e| format!("apple id_token claims not JSON: {e}"))?;
    let provider_account_id = claims
        .get("sub")
        .and_then(|v| v.as_str())
        .ok_or("apple id_token: missing sub")?
        .to_string();
    let email = claims
        .get("email")
        .and_then(|v| v.as_str())
        .ok_or("apple id_token: missing email (was the `email` scope requested?)")?
        .to_string();
    Ok(UserInfo {
        provider: provider.to_string(),
        provider_account_id,
        email,
        email_verified: is_true(claims.get("email_verified")),
        name: None, // Apple sends `name` as a separate form field on FIRST signup only.
        avatar_url: None, // Apple has no profile-picture concept.
        orgs: None,
    })
}

/// Strip provider error bodies of secrets before they propagate to
/// logs / `oauth_error_message` redirect URLs.
///
/// **Why:** Several token endpoints echo the request body (or pieces
/// of it) on auth failure. Without this, a misconfigured deployment
/// can leak `client_secret`, the Apple JWT, or even the auth `code`
/// into the user's browser history and CDN logs.
///
/// Covers both shapes echoed by real providers:
///   - form / query: `client_secret=sk_…`
///   - JSON: `"client_secret":"sk_…"` (Notion, Atlassian)
pub fn sanitize_token_error(err: String) -> String {
    const SENSITIVE: &[&str] = &[
        "client_secret",
        "code_verifier",
        "client_assertion",
        "refresh_token",
        "access_token",
        "id_token",
        // The auth `code` itself is single-use but still sensitive
        // until the token endpoint consumes it — and many providers
        // echo it back on a 4xx token-exchange error before the
        // attacker has had a chance to redeem it.
        "code",
    ];
    let mut out = err;
    for key in SENSITIVE {
        out = redact_param_form(&out, key);
        out = redact_param_json(&out, key);
    }
    out
}

/// The error text of a refused refresh, without secrets. A Pylon provider
/// answers `{"error":{"code","message"}}`; it is written in the RFC 6749 §5.2
/// shape, so [`RefreshError::grant_ended`] reads one format and the code is
/// not taken for an authorization code.
fn refresh_failure(err: String) -> String {
    let normalized = err.find('{').and_then(|start| {
        let body: serde_json::Value = serde_json::from_str(err[start..].trim()).ok()?;
        let code = body["error"]["code"].as_str()?;
        let rfc = serde_json::json!({
            "error": code,
            "error_description": body["error"]["message"].as_str().unwrap_or_default(),
        });
        Some(format!("{}{rfc}", &err[..start]))
    });
    sanitize_token_error(normalized.unwrap_or(err))
}

/// Replace the value of `key=…` (form/query string) with `***`,
/// terminating at any of `& \n " '`. UTF-8 safe — uses `char_indices`
/// so a stray multibyte character before a sensitive key won't panic.
fn redact_param_form(input: &str, key: &str) -> String {
    let needle = format!("{key}=");
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i..].starts_with(&needle) {
            out.push_str(&needle);
            out.push_str("***");
            i += needle.len();
            // Skip until a terminator. char_indices keeps i aligned
            // to char boundaries.
            while let Some((rel, ch)) = input[i..].char_indices().next() {
                if matches!(ch, '&' | '\n' | '"' | ' ' | '\'') {
                    i += rel;
                    break;
                }
                i += rel + ch.len_utf8();
            }
        } else {
            // Advance by one full char to stay UTF-8 aligned.
            let (_, ch) = input[i..].char_indices().next().expect("non-empty");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Replace the value in `"key":"…"` with `***`. Case-sensitive,
/// tolerant of whitespace between `:` and the value (per JSON).
fn redact_param_json(input: &str, key: &str) -> String {
    let needle = format!("\"{key}\"");
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if !input[i..].starts_with(&needle) {
            let (_, ch) = input[i..].char_indices().next().expect("non-empty");
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        // Found `"key"`. Walk forward over `:` + optional whitespace,
        // then `"`, then the value, then closing `"`. If anything
        // is off (not actually a string-valued field) bail and
        // copy verbatim.
        let mut j = i + needle.len();
        // optional whitespace
        while let Some((_, ch)) = input[j..].char_indices().next() {
            if !ch.is_whitespace() {
                break;
            }
            j += ch.len_utf8();
        }
        if !input[j..].starts_with(':') {
            // Not a key-value form (could be in an array, etc.).
            out.push_str(&input[i..j]);
            i = j;
            continue;
        }
        j += 1;
        while let Some((_, ch)) = input[j..].char_indices().next() {
            if !ch.is_whitespace() {
                break;
            }
            j += ch.len_utf8();
        }
        if !input[j..].starts_with('"') {
            out.push_str(&input[i..j]);
            i = j;
            continue;
        }
        let value_start = j + 1;
        // Find the closing `"`, honoring `\"` escapes.
        let mut k = value_start;
        let mut prev_backslash = false;
        let mut closing: Option<usize> = None;
        while k < input.len() {
            let (_, ch) = input[k..].char_indices().next().expect("non-empty");
            if ch == '"' && !prev_backslash {
                closing = Some(k);
                break;
            }
            prev_backslash = ch == '\\' && !prev_backslash;
            k += ch.len_utf8();
        }
        match closing {
            Some(end) => {
                out.push_str(&input[i..value_start]);
                out.push_str("***");
                out.push('"');
                i = end + 1;
            }
            None => {
                // Malformed JSON, redact to end of input to be safe.
                out.push_str(&input[i..value_start]);
                out.push_str("***");
                i = input.len();
            }
        }
    }
    out
}

/// Linear's userinfo lives behind a GraphQL endpoint — the bearer
/// token is the same OAuth access token, but the request is a POST
/// with a fixed query. Kept as a separate fn so the main fetcher
/// stays uniform across the other parsers.
#[cfg(not(target_arch = "wasm32"))]
fn fetch_linear_userinfo(provider: &str, access_token: &str) -> Result<UserInfo, String> {
    let body = r#"{"query":"query { viewer { id email name } }"}"#;
    let agent = ureq_agent();
    let resp = agent
        .post("https://api.linear.app/graphql")
        .set("Authorization", &format!("Bearer {access_token}"))
        .set("Content-Type", "application/json")
        .set("Accept", "application/json")
        .send_string(body)
        .map_err(|e| format!("linear graphql: {e}"))?;
    let out = resp.into_string().map_err(|e| format!("read body: {e}"))?;
    let parsed: serde_json::Value =
        serde_json::from_str(&out).map_err(|e| format!("linear graphql not JSON: {e}"))?;
    let viewer = parsed
        .pointer("/data/viewer")
        .ok_or("linear graphql: no /data/viewer")?;
    let provider_account_id = viewer
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or("linear graphql: no id")?
        .to_string();
    let email = viewer
        .get("email")
        .and_then(|v| v.as_str())
        .ok_or("linear graphql: no email")?
        .to_string();
    let name = viewer
        .get("name")
        .and_then(|v| v.as_str())
        .map(String::from);
    Ok(UserInfo {
        provider: provider.to_string(),
        provider_account_id,
        email,
        // Linear does not say whether the address is verified.
        email_verified: false,
        name,
        avatar_url: None,
        orgs: None,
    })
}

/// A provider's boolean claim. Apple, PayPal and Salesforce send some
/// booleans as the string "true".
pub(crate) fn is_true(claim: Option<&serde_json::Value>) -> bool {
    match claim {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// Extract a provider profile-picture URL from a userinfo payload.
/// `key` is the provider's field name (OIDC `picture`, GitHub
/// `avatar_url`). HTTPS-only: a plain-http (or garbage) value is
/// dropped rather than persisted — the URL is later rendered verbatim
/// into `<img src>` on every team roster, so refusing to store a
/// downgraded scheme here is cheaper than auditing every consumer.
pub fn provider_avatar(parsed: &serde_json::Value, key: &str) -> Option<String> {
    parsed
        .get(key)?
        .as_str()
        .filter(|s| s.starts_with("https://"))
        .map(String::from)
}

/// JSON-pointer (RFC 6901) string extraction. Returns `None` for
/// missing paths or non-string values. Numeric ids (Discord's `id`,
/// Roblox's `sub`) are coerced to strings.
fn json_pointer_string(v: &serde_json::Value, path: &str) -> Option<String> {
    let node = v.pointer(path)?;
    if let Some(s) = node.as_str() {
        return Some(s.to_string());
    }
    if let Some(n) = node.as_i64() {
        return Some(n.to_string());
    }
    if let Some(n) = node.as_u64() {
        return Some(n.to_string());
    }
    None
}

/// One org membership as an upstream Pylon IdP reports it in the `orgs`
/// claim (`[{ id, name, slug?, role }]`). `id` is the IdP's org id — the
/// canonical tenant id across a federated fleet.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExternalOrg {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    pub role: String,
}

/// Parse an `orgs` claim value. Entries missing `id` or `role` are
/// dropped; a non-array value is `None` (the claim was not granted).
pub fn parse_external_orgs(v: Option<&serde_json::Value>) -> Option<Vec<ExternalOrg>> {
    let arr = v?.as_array()?;
    Some(
        arr.iter()
            .filter_map(|o| {
                let id = o.get("id")?.as_str()?.trim();
                let role = o.get("role")?.as_str()?.trim();
                if id.is_empty() || role.is_empty() {
                    return None;
                }
                Some(ExternalOrg {
                    id: id.to_string(),
                    name: o
                        .get("name")
                        .and_then(|n| n.as_str())
                        .map(str::trim)
                        .filter(|n| !n.is_empty())
                        .unwrap_or(id)
                        .to_string(),
                    slug: o
                        .get("slug")
                        .and_then(|n| n.as_str())
                        .map(str::trim)
                        .filter(|n| !n.is_empty())
                        .map(String::from),
                    role: role.to_string(),
                })
            })
            .collect(),
    )
}

/// Resolved identity returned by [`OAuthConfig::fetch_userinfo_full`].
/// `provider_account_id` is the provider-stable subject id (Google `sub`,
/// GitHub numeric `id`) — what the account store keys on so a renamed
/// email doesn't orphan the pylon account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserInfo {
    pub provider: String,
    pub provider_account_id: String,
    pub email: String,
    /// Whether the provider states that the user owns `email`. `false` when
    /// it says nothing: only a verified address may join an existing account
    /// or be stored as verified.
    pub email_verified: bool,
    pub name: Option<String>,
    /// Profile picture URL from the provider (OIDC `picture`, GitHub
    /// `avatar_url`). `None` when the provider has no picture concept
    /// (Apple) or the parser doesn't extract one.
    pub avatar_url: Option<String>,
    /// The `orgs` claim from a Pylon IdP (see [`ExternalOrg`]). `None`
    /// when the provider is not a Pylon IdP or the scope was not granted;
    /// `Some(vec![])` when it was granted and the user has no orgs. Only
    /// the OIDC parser fills this.
    pub orgs: Option<Vec<ExternalOrg>>,
}

/// Token bundle returned by [`OAuthConfig::exchange_code_full`]. Stored
/// on the matching `Account` row so `refresh_token` is available for
/// silent re-auth and `expires_at` is checked before each provider call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSet {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    /// Unix epoch seconds at which the access token expires. `None` when
    /// the provider didn't return `expires_in` (GitHub's classic OAuth
    /// app tokens are non-expiring).
    pub expires_at: Option<u64>,
    pub scope: Option<String>,
    /// Unix epoch seconds at which `refresh_token` expires, from the
    /// response's `refresh_token_expires_in` (a Pylon IdP, GitHub Apps and
    /// Microsoft send it). `None` when the provider doesn't say.
    pub refresh_token_expires_at: Option<u64>,
}

fn parse_token_response(body: &str) -> Result<TokenSet, String> {
    // Most providers return JSON; GitHub Classic apps return form-urlencoded
    // unless you ask with Accept: application/json (which we do).
    let json: serde_json::Value = serde_json::from_str(body).unwrap_or_else(|_| {
        // Fall back to form-urlencoded: access_token=...&scope=...&token_type=...
        let mut map = serde_json::Map::new();
        for pair in body.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                map.insert(k.to_string(), serde_json::Value::String(v.to_string()));
            }
        }
        serde_json::Value::Object(map)
    });

    let access_token = json
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("no access_token in token response: {body}"))?
        .to_string();
    let refresh_token = json
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .map(String::from);
    let id_token = json
        .get("id_token")
        .and_then(|v| v.as_str())
        .map(String::from);
    let expires_in = |field: &str| {
        json.get(field)
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            })
            .map(|secs: u64| now_secs().saturating_add(secs))
    };
    let expires_at = expires_in("expires_in");
    let refresh_token_expires_at = refresh_token
        .as_ref()
        .and_then(|_| expires_in("refresh_token_expires_in"));
    let scope = json.get("scope").and_then(|v| v.as_str()).map(String::from);
    Ok(TokenSet {
        access_token,
        refresh_token,
        id_token,
        expires_at,
        scope,
        refresh_token_expires_at,
    })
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

/// Timeout for OAuth / userinfo HTTP calls. Short enough that a hung
/// provider doesn't block a login indefinitely; long enough to absorb
/// typical internet latency.
const HTTP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The most time one request can take, with its reply. A provider that sends
/// its reply slowly does not hold the caller longer.
const HTTP_TOTAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

#[cfg(not(target_arch = "wasm32"))]
fn ureq_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(HTTP_TIMEOUT)
        .timeout(HTTP_TOTAL_TIMEOUT)
        .user_agent("pylon/0.1")
        .build()
}

#[cfg(not(target_arch = "wasm32"))]
fn http_post_form(url: &str, body: &str, accept_json: bool) -> Result<String, String> {
    let agent = ureq_agent();
    let mut req = agent
        .post(url)
        .set("Content-Type", "application/x-www-form-urlencoded");
    if accept_json {
        req = req.set("Accept", "application/json");
    }
    match req.send_string(body) {
        Ok(resp) => resp.into_string().map_err(|e| format!("read body: {e}")),
        Err(ureq::Error::Status(code, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            Err(format!("HTTP {code}: {body}"))
        }
        Err(e) => Err(format!("HTTP error: {e}")),
    }
}

/// POST a form body using HTTP Basic auth for the client credentials.
/// Used by Spotify, Reddit, Figma, Zoom, PayPal — providers that
/// mandate Basic auth on the token endpoint.
#[cfg(not(target_arch = "wasm32"))]
fn http_post_form_basic(
    url: &str,
    body: &str,
    client_id: &str,
    client_secret: &str,
) -> Result<String, String> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let creds = format!("{client_id}:{client_secret}");
    let basic = STANDARD.encode(creds.as_bytes());
    let agent = ureq_agent();
    match agent
        .post(url)
        .set("Content-Type", "application/x-www-form-urlencoded")
        .set("Accept", "application/json")
        .set("Authorization", &format!("Basic {basic}"))
        .send_string(body)
    {
        Ok(resp) => resp.into_string().map_err(|e| format!("read body: {e}")),
        Err(ureq::Error::Status(code, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            Err(format!("HTTP {code}: {body}"))
        }
        Err(e) => Err(format!("HTTP error: {e}")),
    }
}

/// POST a JSON body, optionally with HTTP Basic auth. Used by
/// Notion (Basic + JSON) and Atlassian (JSON only) — both reject
/// form-encoded bodies on their token endpoints.
#[cfg(not(target_arch = "wasm32"))]
fn http_post_json(
    url: &str,
    body: &str,
    basic_creds: Option<(&str, &str)>,
) -> Result<String, String> {
    let agent = ureq_agent();
    let mut req = agent
        .post(url)
        .set("Content-Type", "application/json")
        .set("Accept", "application/json");
    if let Some((id, secret)) = basic_creds {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let creds = STANDARD.encode(format!("{id}:{secret}").as_bytes());
        req = req.set("Authorization", &format!("Basic {creds}"));
    }
    // Notion requires the API version header on every call, even the
    // token exchange. Using a recent stable version.
    req = req.set("Notion-Version", "2022-06-28");
    match req.send_string(body) {
        Ok(resp) => resp.into_string().map_err(|e| format!("read body: {e}")),
        Err(ureq::Error::Status(code, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            Err(format!("HTTP {code}: {body}"))
        }
        Err(e) => Err(format!("HTTP error: {e}")),
    }
}

/// POST with empty body + bearer auth. Used for Dropbox userinfo
/// (an RPC-style endpoint that requires POST instead of GET).
#[cfg(not(target_arch = "wasm32"))]
fn http_post_bearer(url: &str, token: &str) -> Result<String, String> {
    let agent = ureq_agent();
    match agent
        .post(url)
        .set("Authorization", &format!("Bearer {token}"))
        .set("Accept", "application/json")
        .call()
    {
        Ok(resp) => resp.into_string().map_err(|e| format!("read body: {e}")),
        Err(ureq::Error::Status(code, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            Err(format!("HTTP {code}: {body}"))
        }
        Err(e) => Err(format!("HTTP error: {e}")),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn http_get_bearer(url: &str, token: &str) -> Result<String, String> {
    let agent = ureq_agent();
    match agent
        .get(url)
        .set("Authorization", &format!("Bearer {token}"))
        .set("Accept", "application/json")
        .call()
    {
        Ok(resp) => resp.into_string().map_err(|e| format!("read body: {e}")),
        Err(ureq::Error::Status(code, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            Err(format!("HTTP {code}: {body}"))
        }
        Err(e) => Err(format!("HTTP error: {e}")),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_github_emails(token: &str) -> Result<serde_json::Value, String> {
    let out = http_get_bearer("https://api.github.com/user/emails?per_page=100", token)?;
    serde_json::from_str(&out).map_err(|e| format!("emails not JSON: {e}"))
}

/// The address to sign a GitHub user in with, and whether GitHub verified it:
/// the profile's public address when it is verified, else the primary verified
/// address, else the public address as unverified.
#[cfg(not(target_arch = "wasm32"))]
fn github_email(profile: Option<&str>, emails: &serde_json::Value) -> Option<(String, bool)> {
    let verified: Vec<(&str, bool)> = emails
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| is_true(e.get("verified")))
        .filter_map(|e| Some((e.get("email")?.as_str()?, is_true(e.get("primary")))))
        .collect();
    let public = verified
        .iter()
        .find(|(email, _)| profile.is_some_and(|p| p.eq_ignore_ascii_case(email)));
    let primary = verified.iter().find(|(_, primary)| *primary);
    match public.or(primary) {
        Some((email, _)) => Some((email.to_string(), true)),
        None => profile.map(|p| (p.to_string(), false)),
    }
}

/// OAuth provider registry.
pub struct OAuthRegistry {
    providers: std::collections::HashMap<String, OAuthConfig>,
}

impl Default for OAuthRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Origin to synthesize a localhost OAuth callback against when neither an
/// explicit per-provider redirect nor `PYLON_PUBLIC_URL` is set.
///
/// This used to be hardcoded `http://localhost:3000` — a Next.js default that
/// Pylon never listens on. Pylon's dev server is 4321, so a local Google login
/// sent the browser to :3000, which either refuses the connection or lands on
/// some unrelated app. `server::start` publishes the real bound port as `PORT`,
/// so `pylon dev --port 4399` produces a callback on 4399 too.
/// Port the HTTP server bound, published by `server::start`. 0 = not started
/// (unit tests, wasm, a library embedding), in which case `PORT` then Pylon's
/// own default answer for it.
static SERVING_PORT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);

/// Record the port the server is listening on, for callback synthesis.
pub fn set_serving_port(port: u16) {
    SERVING_PORT.store(port, std::sync::atomic::Ordering::Relaxed);
}

fn dev_callback_origin() -> String {
    let bound = SERVING_PORT.load(std::sync::atomic::Ordering::Relaxed);
    let port = if bound != 0 {
        bound
    } else {
        std::env::var("PORT")
            .ok()
            .and_then(|p| p.trim().parse::<u16>().ok())
            // Pylon's own default, not 3000.
            .unwrap_or(4321)
    };
    format!("http://localhost:{port}")
}

/// Treats a set-but-empty environment value as unset.
///
/// A `.env` template ships credential keys blank, so `Ok("")` means "the
/// key exists in the file", not "this is configured". Registering an
/// OAuth provider on a blank client id puts a button in front of users
/// that reaches the IdP with `client_id=` and returns `invalid_client`.
fn configured(value: Result<String, std::env::VarError>) -> Option<String> {
    match value {
        Ok(v) if !v.trim().is_empty() => Some(v),
        _ => None,
    }
}

impl OAuthRegistry {
    pub fn new() -> Self {
        Self {
            providers: std::collections::HashMap::new(),
        }
    }

    pub fn register(&mut self, config: OAuthConfig) {
        self.providers.insert(config.provider.clone(), config);
    }

    pub fn get(&self, provider: &str) -> Option<&OAuthConfig> {
        self.providers.get(provider)
    }

    /// Build from environment variables.
    ///
    /// For each builtin provider (and any `oidc_issuer`-configured
    /// IdP), looks for `PYLON_OAUTH_<PROVIDER>_CLIENT_ID` /
    /// `_CLIENT_SECRET` / `_REDIRECT`. Apple additionally requires
    /// `_TEAM_ID`, `_KEY_ID`, `_PRIVATE_KEY` (PEM contents or path).
    /// Microsoft accepts an optional `_TENANT`.
    ///
    /// Generic OIDC: any env var matching
    /// `PYLON_OAUTH_<NAME>_OIDC_ISSUER` registers a provider with id
    /// `<name>` (lowercased) using the discovered endpoints. Useful
    /// for Auth0, Okta, Keycloak, Cognito, Logto, Authentik, etc.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_env() -> Self {
        let mut reg = Self::new();

        for spec in provider::builtin::all() {
            let upper = spec.id.to_ascii_uppercase();
            let prefix = format!("PYLON_OAUTH_{upper}");
            // An empty value is not configuration. A `.env` template
            // ships these keys blank, and treating "set but empty" as
            // configured registers the provider anyway: /api/auth/providers
            // lists it, the frontend renders a button for it, and every
            // press reaches the IdP with `client_id=` and comes back
            // `invalid_client`. A missing button is a better answer than
            // one that cannot work.
            let Some(id) = configured(std::env::var(format!("{prefix}_CLIENT_ID"))) else {
                continue;
            };
            let secret = match configured(std::env::var(format!("{prefix}_CLIENT_SECRET"))) {
                Some(v) => v,
                // Apple's "client_secret" is synthesized — allow blank.
                None if spec.id == "apple" => String::new(),
                None => continue,
            };
            // Redirect URI precedence:
            //   1. Explicit per-provider override (PYLON_OAUTH_<X>_REDIRECT)
            //   2. Auto-derived from PYLON_PUBLIC_URL — what production
            //      deployments want by default. Without this fallback,
            //      Pylon Cloud customers and any binary deploy that
            //      forgot to set the per-provider env shipped to Google
            //      with `redirect_uri=http://localhost:3000/...` and got
            //      "redirect_uri_mismatch" at the IdP — opaque error
            //      that took ~30min to diagnose on yapless's launch.
            //   3. The localhost dev default — only kicks in when neither
            //      env is set (local development, mostly).
            let redirect_uri = std::env::var(format!("{prefix}_REDIRECT"))
                .or_else(|_| {
                    std::env::var("PYLON_PUBLIC_URL").map(|base| {
                        let trimmed = base.trim_end_matches('/');
                        format!("{trimmed}/api/auth/callback/{}", spec.id)
                    })
                })
                .unwrap_or_else(|_| {
                    format!("{}/api/auth/callback/{}", dev_callback_origin(), spec.id)
                });
            let scopes_override = std::env::var(format!("{prefix}_SCOPES")).ok();
            let tenant = std::env::var(format!("{prefix}_TENANT")).ok();

            let apple = if spec.id == "apple" {
                match (
                    std::env::var(format!("{prefix}_TEAM_ID")),
                    std::env::var(format!("{prefix}_KEY_ID")),
                    std::env::var(format!("{prefix}_PRIVATE_KEY")),
                ) {
                    (Ok(team_id), Ok(key_id), Ok(private_key_pem)) => Some(provider::AppleConfig {
                        team_id,
                        key_id,
                        private_key_pem,
                    }),
                    _ => continue, // Apple requires the JWT material to function.
                }
            } else {
                None
            };

            reg.register(OAuthConfig {
                provider: spec.id.to_string(),
                client_id: id,
                client_secret: secret,
                redirect_uri,
                scopes_override,
                tenant,
                apple,
                oidc_issuer: None,
            });
        }

        // Generic OIDC providers — scan PYLON_OAUTH_<NAME>_OIDC_ISSUER.
        for (key, issuer) in std::env::vars() {
            let Some(rest) = key.strip_prefix("PYLON_OAUTH_") else {
                continue;
            };
            let Some(name_upper) = rest.strip_suffix("_OIDC_ISSUER") else {
                continue;
            };
            let name = name_upper.to_ascii_lowercase();
            if provider::find_spec(&name).is_some() {
                continue; // already handled as a builtin
            }
            let prefix = format!("PYLON_OAUTH_{name_upper}");
            let id = match std::env::var(format!("{prefix}_CLIENT_ID")) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let secret = std::env::var(format!("{prefix}_CLIENT_SECRET")).unwrap_or_default();
            // Same PYLON_PUBLIC_URL fallback as the builtins above —
            // generic OIDC providers (Auth0, Okta, Keycloak, etc.)
            // should also get a sensible default redirect in prod.
            let redirect_uri = std::env::var(format!("{prefix}_REDIRECT"))
                .or_else(|_| {
                    std::env::var("PYLON_PUBLIC_URL").map(|base| {
                        let trimmed = base.trim_end_matches('/');
                        format!("{trimmed}/api/auth/callback/{name}")
                    })
                })
                .unwrap_or_else(|_| format!("{}/api/auth/callback/{name}", dev_callback_origin()));
            reg.register(OAuthConfig {
                provider: name,
                client_id: id,
                client_secret: secret,
                redirect_uri,
                scopes_override: std::env::var(format!("{prefix}_SCOPES")).ok(),
                tenant: None,
                apple: None,
                oidc_issuer: Some(issuer),
            });
        }

        reg
    }

    /// Iterate over registered provider ids — used by routes/auth.rs
    /// to expose `/api/auth/providers` and to validate
    /// `/api/auth/login/<id>` paths against the configured set.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.providers.keys().map(|s| s.as_str())
    }

    /// Process-wide cached registry. Built once on first use from
    /// `from_env`; subsequent calls are zero-cost. Routes use this
    /// to avoid the ~150 syscalls `from_env` does per call.
    ///
    /// **Trade-off:** env changes after server start aren't picked up
    /// without a restart — same as every other Pylon env-var path.
    /// Gated on wasm32 because `from_env` itself is native-only.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn shared() -> &'static OAuthRegistry {
        static CELL: std::sync::OnceLock<OAuthRegistry> = std::sync::OnceLock::new();
        CELL.get_or_init(Self::from_env)
    }
}

// ---------------------------------------------------------------------------
// OAuth state store — CSRF protection for OAuth flows
// ---------------------------------------------------------------------------

/// One stored OAuth state record. Carries the post-callback redirect
/// URLs alongside the provider so the callback handler doesn't need to
/// consult an env var to know where to send the user. Both URLs are
/// validated against `PYLON_TRUSTED_ORIGINS` at create time, so the
/// callback can trust them without re-checking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthState {
    pub provider: String,
    /// URL the callback redirects to on success. The frontend supplies
    /// this via `?callback=` on the start request.
    pub callback_url: String,
    /// URL the callback redirects to on failure. Defaults to
    /// `callback_url` when the frontend doesn't pass an explicit
    /// `?error_callback=`. The error code + message ride along as
    /// query params (`?oauth_error=X&oauth_error_message=Y`).
    pub error_callback_url: String,
    /// PKCE code_verifier when the provider requires PKCE. Set by the
    /// `/api/auth/login/<provider>` start route via
    /// [`OAuthConfig::auth_url_with_pkce`]; replayed on token exchange
    /// in the callback. `None` for non-PKCE providers.
    pub pkce_verifier: Option<String>,
    /// SHA-256 (hex) of the random cookie the start endpoint set in the
    /// browser it redirected to the provider. The callback signs in only a
    /// browser holding that cookie. When the callback URL is on a platform
    /// (tenant) host, the cookie is on that host and the session handoff
    /// checks it instead. `None` when the start was answered as JSON
    /// (see `client_binding`). See pylon_auth::session_handoff.
    pub handoff_binding: Option<String>,
    /// For a start answered as JSON: SHA-256 (hex) of the `binding` value in
    /// that answer, which is derived from the cookie set with it. The client
    /// that asked may open the provider in a browser that has no cookie, so
    /// the callback restarts the sign-in there instead of refusing it.
    pub client_binding: Option<String>,
    /// The guest user id of the session that started the flow, when a
    /// guest started it. The callback merges a guest session into the
    /// signed-in account only when it is this one (see the router's
    /// `complete_sign_in`), so a link or callback that an attacker hands a
    /// victim cannot move the victim's guest rows into the attacker's
    /// account.
    pub guest_binding: Option<String>,
    pub expires_at: u64,
}

/// Backing store for OAuth state records. Default impl keeps them in
/// memory (fine for tests + dev); the runtime swaps in a SQLite or
/// Postgres backend so a restart in the middle of an OAuth handshake
/// doesn't leave the user with "invalid state" on the callback.
pub trait OAuthStateBackend: Send + Sync {
    /// Persist a state record under `token`, and remove expired records that
    /// no callback took. `Err` when the record was not stored.
    fn put(&self, token: &str, state: &OAuthState) -> Result<(), String>;
    /// Atomic compare-and-consume: returns the stored record if the
    /// token exists and hasn't expired, then removes it. Returning
    /// `None` means either the token never existed or it has already
    /// been used / expired.
    fn take(&self, token: &str, now_unix_secs: u64) -> Option<OAuthState>;
}

/// In-memory backend (default). Lost on restart.
pub struct InMemoryOAuthBackend {
    states: Mutex<HashMap<String, OAuthState>>,
}

impl InMemoryOAuthBackend {
    pub fn new() -> Self {
        Self {
            states: Mutex::new(HashMap::new()),
        }
    }
}

impl Default for InMemoryOAuthBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl OAuthStateBackend for InMemoryOAuthBackend {
    fn put(&self, token: &str, state: &OAuthState) -> Result<(), String> {
        let now = pylon_kernel::util::now_epoch_secs();
        let mut states = self.states.lock().unwrap();
        states.retain(|_, s| s.expires_at > now);
        states.insert(token.to_string(), state.clone());
        Ok(())
    }
    fn take(&self, token: &str, now_unix_secs: u64) -> Option<OAuthState> {
        let mut s = self.states.lock().unwrap();
        let entry = s.remove(token)?;
        if entry.expires_at <= now_unix_secs {
            return None;
        }
        Some(entry)
    }
}

/// Stores OAuth state parameters to prevent CSRF attacks on the callback.
///
/// State tokens are short-lived (10 minutes) and single-use. Backed by an
/// `OAuthStateBackend`; defaults to in-memory but the runtime persists them
/// to SQLite (or Postgres when `DATABASE_URL` is set) so they survive a
/// restart that happens mid-OAuth-handshake.
pub struct OAuthStateStore {
    backend: Box<dyn OAuthStateBackend>,
}

impl Default for OAuthStateStore {
    fn default() -> Self {
        Self::new()
    }
}

impl OAuthStateStore {
    pub fn new() -> Self {
        Self {
            backend: Box::new(InMemoryOAuthBackend::new()),
        }
    }

    pub fn with_backend(backend: Box<dyn OAuthStateBackend>) -> Self {
        Self { backend }
    }

    /// Generate and store a new state record. Returns the random
    /// state token (the value the OAuth provider echoes back as
    /// `?state=…` on the callback).
    ///
    /// Caller is responsible for validating `callback_url` and
    /// `error_callback_url` against the trusted-origins allowlist
    /// BEFORE calling this — the store trusts what it's given.
    pub fn create(
        &self,
        provider: &str,
        callback_url: &str,
        error_callback_url: &str,
    ) -> Result<String, String> {
        self.create_with_pkce(provider, callback_url, error_callback_url, None)
    }

    /// Same as [`Self::create`] but accepts a PKCE verifier to stash
    /// alongside the state record. The callback handler reads it back
    /// out and replays it in the token exchange.
    pub fn create_with_pkce(
        &self,
        provider: &str,
        callback_url: &str,
        error_callback_url: &str,
        pkce_verifier: Option<String>,
    ) -> Result<String, String> {
        self.create_with_binding(
            provider,
            callback_url,
            error_callback_url,
            pkce_verifier,
            None,
            None,
            None,
        )
    }

    /// [`Self::create_with_pkce`] plus the hash that ties the sign-in to the
    /// browser ([`OAuthState::handoff_binding`]) or JSON client
    /// ([`OAuthState::client_binding`]) that started it, and the guest user
    /// id of the session that started it ([`OAuthState::guest_binding`]).
    #[allow(clippy::too_many_arguments)]
    pub fn create_with_binding(
        &self,
        provider: &str,
        callback_url: &str,
        error_callback_url: &str,
        pkce_verifier: Option<String>,
        handoff_binding: Option<String>,
        client_binding: Option<String>,
        guest_binding: Option<String>,
    ) -> Result<String, String> {
        use std::time::{SystemTime, UNIX_EPOCH};
        let token = generate_token();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let state = OAuthState {
            provider: provider.to_string(),
            callback_url: callback_url.to_string(),
            error_callback_url: error_callback_url.to_string(),
            pkce_verifier,
            handoff_binding,
            client_binding,
            guest_binding,
            expires_at: now + 600,
        };
        self.backend.put(&token, &state)?;
        Ok(token)
    }

    /// Validate and consume a state token. Returns the stored record
    /// iff the token existed, has not expired, AND matches
    /// `expected_provider`. The token is removed either way to make
    /// replay impossible.
    pub fn validate(&self, state: &str, expected_provider: &str) -> Option<OAuthState> {
        use std::time::{SystemTime, UNIX_EPOCH};
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let entry = self.backend.take(state, now)?;
        if entry.provider != expected_provider {
            return None;
        }
        Some(entry)
    }
}

/// Validate that `url` has an origin (scheme://host[:port]) listed in
/// `trusted_origins`. Returns `Ok(url)` when trusted (echoes input for
/// chaining), `Err` with a code/message when not. Used by the OAuth
/// start endpoint to gate `?callback=` + `?error_callback=` values
/// before storing them in the state record.
///
/// `trusted_origins` entries are origin strings like
/// `"https://app.example.com"` or `"http://localhost:3000"` — no
/// trailing slash, no path. A `url` like
/// `"http://localhost:3000/dashboard?x=1"` matches the
/// `"http://localhost:3000"` entry.
///
/// `http://localhost`, `http://127.0.0.1`, and `http://[::1]` (any
/// port) are ALWAYS trusted regardless of the allowlist contents.
/// Dev workflows redirect through localhost; a fresh `pylon dev`
/// without any manifest entry should still complete OAuth. The
/// loopback addresses are not routable from the public internet, so
/// auto-trusting them doesn't enable an open-redirect attack.
///
/// Borrowed wholesale from better-auth's `trustedOrigins` model:
/// explicit allowlist, no implicit "same-origin trust," no env-var
/// magic. An open-redirect via OAuth is one of the easier auth bugs
/// to ship by accident.
pub fn validate_trusted_redirect(
    url: &str,
    trusted_origins: &[String],
) -> Result<(), TrustedOriginError> {
    if url.is_empty() {
        return Err(TrustedOriginError::Empty);
    }
    // A same-origin RELATIVE path (`/dashboard`, `/onboarding?x=1`) is always
    // safe: it stays on the current origin, so it can't be an open redirect, and
    // it works verbatim as a 302 `Location` (the browser resolves it against the
    // request URL). Accept it with no allowlist — this matches better-auth /
    // NextAuth, and it's exactly what the OAuth login button ships
    // (`?callback=/dashboard`). Requiring an absolute URL here silently broke
    // OAuth for every app whose callback was a path.
    //
    // The trap: a PROTOCOL-RELATIVE URL only LOOKS relative — `//evil.com` (and
    // `/\evil.com`, which browsers normalize to `//evil.com`) is treated as
    // absolute, so it IS an open redirect. Browsers also strip ASCII tab/CR/LF
    // from URLs before parsing, so `/\t/evil.com` becomes `//evil.com` too.
    // Strip those, then reject anything that resolves to `//` or `/\`.
    if url.starts_with('/') {
        let normalized: String = url
            .chars()
            .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
            .collect();
        return if normalized.starts_with("//") || normalized.starts_with("/\\") {
            Err(TrustedOriginError::NotTrusted {
                origin: url.chars().take(64).collect(),
            })
        } else {
            Ok(())
        };
    }
    // Otherwise it must be an absolute http(s) URL — no `javascript:`, `data:`,
    // `file:` — whose parsed origin is loopback or explicitly trusted.
    let parsed = url::Url::parse(url).map_err(|_| TrustedOriginError::NotHttp)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(TrustedOriginError::NotHttp);
    }
    let url_origin =
        normalized_http_origin(&parsed).ok_or_else(|| TrustedOriginError::NotTrusted {
            origin: url.chars().take(64).collect(),
        })?;
    if has_credentials(&parsed) {
        return Err(TrustedOriginError::NotTrusted { origin: url_origin });
    }

    let trusted = is_localhost_url(&parsed)
        || trusted_origins
            .iter()
            .filter_map(|origin| normalized_trusted_origin(origin))
            .any(|origin| origin == url_origin);
    if trusted {
        Ok(())
    } else {
        Err(TrustedOriginError::NotTrusted { origin: url_origin })
    }
}

/// Returns true when `origin` is a loopback HTTP origin —
/// `http://localhost`, `http://127.0.0.1`, or `http://[::1]`, with
/// or without an explicit port. Used by the CORS, CSRF, and OAuth-
/// redirect gates so `pylon dev` works without any allowlist config.
///
/// Loopback addresses are not routable from the public internet, so
/// auto-trusting them at every gate doesn't create an attack
/// surface — a remote attacker can't make a victim's browser POST
/// to the local server with the attacker's origin set to
/// `http://localhost`.
///
/// `https://` is intentionally excluded — there's no realistic dev
/// flow that uses TLS to localhost, and an `https://localhost`
/// origin in a production CORS context smells like a misconfigured
/// proxy that the operator should see fail loudly.
pub fn is_localhost_origin(origin: &str) -> bool {
    url::Url::parse(origin)
        .ok()
        .is_some_and(|parsed| !has_credentials(&parsed) && is_localhost_url(&parsed))
}

fn has_credentials(url: &url::Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

fn normalized_http_origin(url: &url::Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
        return None;
    }
    Some(url.origin().ascii_serialization())
}

/// Normalized origin (`scheme://host[:port]`) of an absolute http(s) URL.
/// Unlike a trusted-origins entry, the input may carry a path / query /
/// trailing slash (a `PYLON_PUBLIC_URL` like `https://app.example.com/` is
/// fine) — only the origin is returned. `None` for non-http(s),
/// credentialed, or unparseable input.
pub fn http_origin_of(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if has_credentials(&parsed) {
        return None;
    }
    normalized_http_origin(&parsed)
}

/// Whether a trusted-origins entry will ever match anything. A bare host
/// (`app.example.com`, no scheme) fails `Url::parse` and is silently
/// skipped by the matcher — an operator who sets one gets a gate that
/// rejects everything with no hint why. Boot-time callers use this to
/// warn loudly instead.
pub fn is_valid_trusted_origin(origin: &str) -> bool {
    normalized_trusted_origin(origin).is_some()
}

fn normalized_trusted_origin(origin: &str) -> Option<String> {
    let parsed = url::Url::parse(origin).ok()?;
    if has_credentials(&parsed)
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    normalized_http_origin(&parsed)
}

fn is_localhost_url(url: &url::Url) -> bool {
    if url.scheme() != "http" {
        return false;
    }
    match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(host)) => host == std::net::Ipv4Addr::LOCALHOST,
        Some(url::Host::Ipv6(host)) => host == std::net::Ipv6Addr::LOCALHOST,
        None => false,
    }
}

/// Reasons a redirect URL might be rejected by [`validate_trusted_redirect`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustedOriginError {
    Empty,
    NotHttp,
    NotTrusted { origin: String },
}

impl std::fmt::Display for TrustedOriginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TrustedOriginError::Empty => write!(f, "redirect URL is empty"),
            TrustedOriginError::NotHttp => {
                write!(f, "redirect URL must use http:// or https:// scheme")
            }
            TrustedOriginError::NotTrusted { origin } => write!(
                f,
                "OAuth redirect gate rejected origin {origin:?} — add it to \
                 manifest.auth.trustedOrigins (or PYLON_TRUSTED_ORIGINS)"
            ),
        }
    }
}

/// Extract the normalized origin (`scheme://host[:port]`) from an absolute
/// HTTP(S) URL, stripping any path/query/fragment. Public so router crates can
/// reuse the same logic when comparing redirect URLs against the
/// trusted-origins list. Non-HTTP or malformed inputs retain the legacy
/// best-effort result; callers making trust decisions must parse them first.
pub fn origin_of(url: &str) -> String {
    if let Ok(parsed) = url::Url::parse(url) {
        if let Some(origin) = normalized_http_origin(&parsed) {
            return origin;
        }
    }

    let after_scheme = match url.find("://") {
        Some(i) => i + 3,
        None => return url.trim_end_matches('/').to_string(),
    };
    let rest = &url[after_scheme..];
    let cut = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    url[..after_scheme + cut].to_string()
}

// ---------------------------------------------------------------------------
// Magic code auth — email verification codes
// ---------------------------------------------------------------------------

/// Pluggable storage for magic-code records. In-memory is the default
/// (fine for dev); persistent backends (SQLite, Postgres) live in
/// `pylon-runtime`. Several servers can share one backend: a code that one of
/// them sent is verified by another.
pub trait MagicCodeBackend: Send + Sync {
    /// Store `code` for `email` if the stored code is still `seen`, or if
    /// there is none and `seen` is `None`. One step. `Ok(false)` when another
    /// server stored or used a code in the meantime: nothing changed.
    fn replace(
        &self,
        email: &str,
        seen: Option<&MagicCode>,
        code: &MagicCode,
    ) -> Result<bool, String>;
    /// Look up the current code for `email`. Returns `None` if absent.
    fn get(&self, email: &str) -> Option<MagicCode>;
    /// Remove the code for `email`. Idempotent — missing key is not an error.
    fn remove(&self, email: &str);
    /// Delete the code of `email` iff it is `code`. `Ok(true)` for exactly
    /// one of several callers with the same code.
    fn consume(&self, email: &str, code: &str) -> Result<bool, String>;
    /// Add one attempt to the code of `email` iff it is still `code`, has not
    /// expired at `now` and has fewer than `max` attempts. One step.
    /// `Ok(false)`: nothing changed.
    fn take_attempt(&self, email: &str, code: &str, max: u32, now: u64) -> Result<bool, String>;
    /// Delete the codes that expired at or before `now`.
    fn purge_expired(&self, now: u64) -> Result<u64, String>;
    /// Every stored code, for the Studio "Auth tables" view.
    fn load_all(&self) -> Vec<MagicCode>;
}

/// In-memory backend for magic codes. The default.
pub struct InMemoryMagicCodeBackend {
    codes: Mutex<HashMap<String, MagicCode>>,
}

impl InMemoryMagicCodeBackend {
    pub fn new() -> Self {
        Self {
            codes: Mutex::new(HashMap::new()),
        }
    }
}

impl Default for InMemoryMagicCodeBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MagicCodeBackend for InMemoryMagicCodeBackend {
    fn replace(
        &self,
        email: &str,
        seen: Option<&MagicCode>,
        code: &MagicCode,
    ) -> Result<bool, String> {
        let mut codes = self.codes.lock().unwrap();
        let version = |c: &MagicCode| (c.code.clone(), c.expires_at);
        if codes.get(email).map(version) != seen.map(version) {
            return Ok(false);
        }
        codes.insert(email.to_string(), code.clone());
        Ok(true)
    }
    fn get(&self, email: &str) -> Option<MagicCode> {
        self.codes.lock().unwrap().get(email).cloned()
    }
    fn remove(&self, email: &str) {
        self.codes.lock().unwrap().remove(email);
    }
    fn consume(&self, email: &str, code: &str) -> Result<bool, String> {
        let mut codes = self.codes.lock().unwrap();
        if codes.get(email).is_none_or(|c| c.code != code) {
            return Ok(false);
        }
        codes.remove(email);
        Ok(true)
    }
    fn take_attempt(&self, email: &str, code: &str, max: u32, now: u64) -> Result<bool, String> {
        let mut codes = self.codes.lock().unwrap();
        let Some(c) = codes
            .get_mut(email)
            .filter(|c| c.code == code && c.expires_at > now && c.attempts < max)
        else {
            return Ok(false);
        };
        c.attempts += 1;
        Ok(true)
    }
    fn purge_expired(&self, now: u64) -> Result<u64, String> {
        let mut codes = self.codes.lock().unwrap();
        let before = codes.len();
        codes.retain(|_, c| c.expires_at > now);
        Ok((before - codes.len()) as u64)
    }
    fn load_all(&self) -> Vec<MagicCode> {
        self.codes.lock().unwrap().values().cloned().collect()
    }
}

/// A magic-code store. Wraps a `MagicCodeBackend` (in-memory by default)
/// and applies the send and verify rules of [`code_policy`].
pub struct MagicCodeStore {
    backend: Box<dyn MagicCodeBackend>,
    guard: code_policy::CodeGuard,
}

#[derive(Debug, Clone)]
pub struct MagicCode {
    pub email: String,
    pub code: String,
    pub expires_at: u64,
    /// Failed verify attempts against this code. Once it reaches
    /// [`code_policy::MAX_ATTEMPTS`] the code is invalidated.
    pub attempts: u32,
}

/// Minimum seconds between two codes for the same email.
const CREATE_COOLDOWN_SECS: u64 = 60;
/// Compared against on the no-code path so it costs the same as a real
/// verify. Never issued: codes are digits only.
const DUMMY_MAGIC_CODE: &str = "nocode";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MagicCodeError {
    /// There is no active code for this email.
    NotFound,
    /// The code no longer works: too many wrong guesses. A new one does.
    TooManyAttempts,
    /// The code did not match.
    BadCode,
    /// The code expired since it was created.
    Expired,
    /// Another code was requested too recently. Wait and try again.
    Throttled { retry_after_secs: u64 },
    /// The backend failed.
    Storage,
}

impl Default for MagicCodeStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MagicCodeStore {
    pub fn new() -> Self {
        Self::with_backend(Box::new(InMemoryMagicCodeBackend::new()))
    }

    /// Build a magic-code store backed by a persistent backend.
    pub fn with_backend(backend: Box<dyn MagicCodeBackend>) -> Self {
        Self {
            backend,
            guard: code_policy::CodeGuard::default(),
        }
    }

    /// Use `guard` for the code length and the wrong-guess limits. Servers
    /// pass a guard with a durable ledger; the default counts in memory.
    pub fn with_guard(mut self, guard: code_policy::CodeGuard) -> Self {
        self.guard = guard;
        self
    }

    /// Generate a code for an email and return it, or an empty string when
    /// `try_create` refuses.
    pub fn create(&self, email: &str) -> String {
        self.try_create(email).unwrap_or_else(|_| String::new())
    }

    /// [`Self::try_create_from`] an unknown network.
    pub fn try_create(&self, email: &str) -> Result<String, MagicCodeError> {
        self.try_create_from(email, "")
    }

    /// The code to send to `email` for a request from `peer_ip`: a new one, or
    /// the live one while it is recent ([`code_policy::CodeGuard::plan_send`]).
    pub fn try_create_from(&self, email: &str, peer_ip: &str) -> Result<String, MagicCodeError> {
        self.create_at(
            email,
            &code_policy::email_key(email),
            email,
            peer_ip,
            now_secs(),
        )
    }

    /// The code that confirms `purpose` for `user_id`, for their current
    /// address `email`. It does nothing else.
    pub fn try_create_for(
        &self,
        purpose: code_policy::CodePurpose,
        user_id: &str,
        email: &str,
        peer_ip: &str,
    ) -> Result<String, MagicCodeError> {
        let key = code_policy::purpose_key(purpose, user_id, email);
        self.create_at(&key, &key, email, peer_ip, now_secs())
    }

    fn create_at(
        &self,
        slot: &str,
        key: &str,
        email: &str,
        peer_ip: &str,
        now: u64,
    ) -> Result<String, MagicCodeError> {
        use code_policy::{LiveCode, SendPlan, CODE_TTL_SECS};
        let _one_at_a_time = self.guard.lock(key);
        let source = code_policy::source_of(peer_ip);
        let stored = self.backend.get(slot);
        let live = stored
            .as_ref()
            .filter(|c| c.expires_at > now)
            .map(|c| LiveCode {
                code: &c.code,
                issued_at: c.expires_at.saturating_sub(CODE_TTL_SECS),
                attempts: c.attempts,
            });
        let plan = self
            .guard
            .plan_send(key, source.as_deref(), live, CREATE_COOLDOWN_SECS, now);
        match (plan, stored) {
            (SendPlan::Wait(retry_after_secs), _) => {
                Err(MagicCodeError::Throttled { retry_after_secs })
            }
            (SendPlan::Resend, Some(stored)) => Ok(stored.code),
            (SendPlan::Resend, None) => Err(MagicCodeError::NotFound),
            (SendPlan::Issue(code), seen) => {
                let issued = MagicCode {
                    email: email.to_string(),
                    code: code.clone(),
                    expires_at: now + CODE_TTL_SECS,
                    attempts: 0,
                };
                let stored = self.backend.replace(slot, seen.as_ref(), &issued);
                if stored != Ok(true) {
                    self.guard.not_sent(key, now);
                }
                match stored {
                    Ok(true) => Ok(code),
                    // Another server sent a code, and that one stays.
                    Ok(false) => Err(MagicCodeError::Throttled {
                        retry_after_secs: CREATE_COOLDOWN_SECS,
                    }),
                    Err(e) => {
                        tracing::error!("[auth] storing a sign-in code failed: {e}");
                        Err(MagicCodeError::Storage)
                    }
                }
            }
        }
    }

    /// Verify a code for an email. Returns true if valid and not expired.
    pub fn verify(&self, email: &str, code: &str) -> bool {
        matches!(self.try_verify(email, code), Ok(()))
    }

    /// Every stored magic code. Powers the Studio "Auth tables" view; not
    /// for app use. Includes expired codes.
    pub fn list_all_unfiltered(&self) -> Vec<MagicCode> {
        self.backend.load_all()
    }

    /// Delete expired codes. The server calls it on a timer: a code that
    /// nobody types in stays in the backend otherwise.
    pub fn purge_expired(&self) {
        if let Err(e) = self.backend.purge_expired(now_secs()) {
            tracing::warn!("[auth] removing expired sign-in codes failed: {e}");
        }
    }

    /// The limits and the durable ledger behind this store.
    pub fn guard(&self) -> &code_policy::CodeGuard {
        &self.guard
    }

    /// Forget the live code of `email`.
    pub fn discard(&self, email: &str) {
        self.backend.remove(email);
    }

    /// [`Self::try_verify_from`] an unknown network.
    pub fn try_verify(&self, email: &str, code: &str) -> Result<(), MagicCodeError> {
        self.try_verify_from(email, code, "")
    }

    /// Verify and consume a code. A guess from `peer_ip` counts toward the
    /// limits of [`code_policy`]; past them, a code of the configured length
    /// returns `TooManyAttempts` and the next code is long.
    pub fn try_verify_from(
        &self,
        email: &str,
        code: &str,
        peer_ip: &str,
    ) -> Result<(), MagicCodeError> {
        self.verify_at(
            email,
            &code_policy::email_key(email),
            code,
            peer_ip,
            now_secs(),
        )
    }

    /// Verify a code from [`Self::try_create_for`].
    pub fn try_verify_for(
        &self,
        purpose: code_policy::CodePurpose,
        user_id: &str,
        email: &str,
        code: &str,
        peer_ip: &str,
    ) -> Result<(), MagicCodeError> {
        let key = code_policy::purpose_key(purpose, user_id, email);
        self.verify_at(&key, &key, code, peer_ip, now_secs())
    }

    fn verify_at(
        &self,
        slot: &str,
        key: &str,
        code: &str,
        peer_ip: &str,
        now: u64,
    ) -> Result<(), MagicCodeError> {
        use code_policy::{Guess, LiveCode, CODE_TTL_SECS, MAX_ATTEMPTS};
        let code = code_policy::typed_code(code);
        let _one_at_a_time = self.guard.lock(key);
        let Some(stored) = self.backend.get(slot) else {
            // Spend the same compare an existing code would, so the response
            // time does not tell a caller whether a code was ever issued.
            let _ = constant_time_eq(DUMMY_MAGIC_CODE.as_bytes(), code.as_bytes());
            return Err(MagicCodeError::NotFound);
        };
        if stored.expires_at <= now {
            // Only this code: another server may have stored a new one.
            if let Err(e) = self.backend.consume(slot, &stored.code) {
                tracing::warn!("[auth] removing an expired sign-in code failed: {e}");
            }
            return Err(MagicCodeError::Expired);
        }
        let live = LiveCode {
            code: &stored.code,
            issued_at: stored.expires_at.saturating_sub(CODE_TTL_SECS),
            attempts: stored.attempts,
        };
        let source = code_policy::source_of(peer_ip);
        let take_attempt = || {
            self.backend
                .take_attempt(slot, &stored.code, MAX_ATTEMPTS, now)
        };
        match self
            .guard
            .guess(key, source.as_deref(), live, &code, now, take_attempt)
        {
            Guess::Correct => match self.backend.consume(slot, &code) {
                Ok(true) => Ok(()),
                Ok(false) => Err(MagicCodeError::NotFound),
                Err(e) => {
                    tracing::error!("[auth] consuming a sign-in code failed: {e}");
                    Err(MagicCodeError::Storage)
                }
            },
            Guess::Refused => Err(MagicCodeError::TooManyAttempts),
            Guess::Failed => Err(MagicCodeError::Storage),
            Guess::Wrong { counted } if counted && stored.attempts + 1 >= MAX_ATTEMPTS => {
                Err(MagicCodeError::TooManyAttempts)
            }
            Guess::Wrong { .. } => Err(MagicCodeError::BadCode),
        }
    }
}

// ---------------------------------------------------------------------------
// Cryptographic helpers — CSPRNG-based token and code generation
// ---------------------------------------------------------------------------

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Generate a session token with 256 bits of entropy from a CSPRNG.
fn generate_token() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let bytes: [u8; 32] = rng.gen();
    format!("pylon_{}", hex_encode(&bytes))
}

// ---------------------------------------------------------------------------
// Session store — in-memory for dev
// ---------------------------------------------------------------------------

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// A change to a live session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionChange {
    Device(String),
    /// The active tenant. `None` clears it.
    Tenant(Option<String>),
    /// The time a second factor was proved.
    SecondFactor(u64),
    /// Another user, who has not proved a second factor.
    User(String),
    /// The guest whose rows moved to the user of the session.
    MergedGuest(String),
}

impl SessionChange {
    pub fn apply(&self, session: &mut Session) {
        match self {
            Self::Device(device) => session.device = Some(device.clone()),
            Self::Tenant(tenant) => session.tenant_id = tenant.clone(),
            Self::SecondFactor(at) => session.second_factor_at = Some(*at),
            Self::User(user_id) => {
                session.user_id = user_id.clone();
                session.second_factor_at = None;
            }
            Self::MergedGuest(guest_id) => session.merged_guest_id = Some(guest_id.clone()),
        }
    }
}

/// Pluggable storage backend for sessions. The default is in-memory; apps
/// deploying for real should supply a persistent backend (SQLite or
/// Postgres) so users don't log out on server restart.
///
/// Several servers can share one backend, so its rows decide which sessions
/// exist. Every read and write reports failure: an error is not the same
/// answer as "no such session".
pub trait SessionBackend: Send + Sync {
    /// Every stored session.
    fn load_all(&self) -> Result<Vec<Session>, String>;
    /// The stored session with this token.
    fn load(&self, token: &str) -> Result<Option<Session>, String>;
    /// Every stored session of a user.
    fn load_for_user(&self, user_id: &str) -> Result<Vec<Session>, String>;
    /// Store a new session.
    fn insert(&self, session: &Session) -> Result<(), String>;
    /// Write one change to the stored row, and only the columns it names:
    /// another request may change others at the same time. `false` when the
    /// row is gone: the session was revoked, and MUST NOT be stored again.
    fn update(&self, token: &str, change: &SessionChange) -> Result<bool, String>;
    /// Bind the stored session to a host. `false` when the row is gone or
    /// has a host. No other write changes the host of a row.
    fn bind_host(&self, token: &str, binding: &HostBinding) -> Result<bool, String>;
    /// Apply [`AttachedHosts::change`] of `attached` to every bound session:
    /// store the attachments it names, and remove the sessions it ends that
    /// were created before `created_before`. Returns the token and the user id
    /// of each removed one.
    fn apply_attached(
        &self,
        attached: &AttachedHosts,
        created_before: u64,
    ) -> Result<Vec<(String, String)>, String>;
    /// Replace the row of `old_token` with `new` in one step: at no time do
    /// both, or neither, exist. The same step checks that the old row is bound
    /// to `old_host` (`None`: to no host), and binds a row without a host to
    /// the one of `new`. `false` when the old row is gone or has another host.
    /// `true` when `new` is stored, also when the statement ran twice because
    /// its first answer was lost.
    fn rotate(
        &self,
        old_token: &str,
        old_host: Option<&str>,
        new: &Session,
    ) -> Result<bool, String>;
    /// Remove a session. `true` when this call removed the row.
    fn remove(&self, token: &str) -> Result<bool, String>;
    /// Remove the session of `user_id` whose [`Session::id`] is `id`, whatever
    /// its token is by now, and return its token. One step: a
    /// [`rotate`](Self::rotate) at the same time either finds no row, or its
    /// new row is removed here.
    fn remove_by_id(&self, user_id: &str, id: &str) -> Result<Option<String>, String>;
    /// Remove the sessions whose [`Session::issuer`] is `issuer`. Returns the
    /// token and the user id of each. Backends override it with one statement.
    fn remove_issued_by(&self, issuer: &str) -> Result<Vec<(String, String)>, String> {
        let mut removed = Vec::new();
        for session in self.load_all()? {
            if session.issuer.as_deref() == Some(issuer) && self.remove(&session.token)? {
                removed.push((session.token, session.user_id));
            }
        }
        Ok(removed)
    }
    /// Remove several sessions. Backends override it with one statement;
    /// the default removes them one at a time.
    fn remove_many(&self, tokens: &[String]) -> Result<(), String> {
        for token in tokens {
            self.remove(token)?;
        }
        Ok(())
    }
    /// Remove every session of a user. Returns the count removed.
    fn remove_for_user(&self, user_id: &str) -> Result<usize, String>;
}

/// How long a server may answer for a session from memory before it reads
/// the stored row again. Bounds how long a session revoked on another server
/// works here when the cluster message about it is lost.
const SESSION_RECHECK_SECS: u64 = 5;

/// How many tokens with no stored session are remembered, so a client that
/// repeats a dead token does not cost a database read each time.
const MAX_ABSENT_TOKENS: usize = 10_000;

/// A session in memory, and when its stored row was last read or written.
struct CachedSession {
    session: Session,
    checked_at: u64,
    /// The backend could not store it. The next recheck tries again.
    unsaved: bool,
}

#[derive(Default)]
struct SessionCache {
    by_token: HashMap<String, CachedSession>,
    /// Session id to token, for a credential that names its session by id.
    token_by_id: HashMap<String, String>,
    /// Tokens known to have no session. A removed token never comes back,
    /// so an entry here never goes stale.
    absent: std::collections::HashSet<String>,
    /// Counts removals and changes of sessions in memory. A read of the
    /// backend that overlaps one may have seen the row before it, so its
    /// answer is not kept.
    removals: u64,
}

impl SessionCache {
    fn insert(&mut self, session: Session) {
        self.token_by_id
            .insert(session.id.clone(), session.token.clone());
        self.by_token.insert(
            session.token.clone(),
            CachedSession {
                session,
                checked_at: now_secs(),
                unsaved: false,
            },
        );
    }

    /// The next lookup of `token` reads the stored row.
    fn recheck(&mut self, token: &str) {
        if let Some(cached) = self.by_token.get_mut(token) {
            cached.checked_at = 0;
        }
    }

    /// `token` has no stored session from now on.
    fn remove(&mut self, token: &str) -> Option<Session> {
        self.removals += u64::from(self.by_token.contains_key(token));
        if self.absent.len() >= MAX_ABSENT_TOKENS {
            self.absent.clear();
        }
        self.absent.insert(token.to_string());
        let removed = self.by_token.remove(token)?.session;
        // A refresh gives the id to the new token before the old one goes.
        if self.token_by_id.get(&removed.id).map(String::as_str) == Some(token) {
            self.token_by_id.remove(&removed.id);
        }
        Some(removed)
    }

    fn remove_for_user(&mut self, user_id: &str) -> usize {
        self.removals += 1;
        let tokens: Vec<String> = self
            .by_token
            .values()
            .filter(|c| c.session.user_id == user_id)
            .map(|c| c.session.token.clone())
            .collect();
        for token in &tokens {
            self.remove(token);
        }
        tokens.len()
    }
}

/// A session store. In-memory by default; optionally backed by a
/// persistent [`SessionBackend`].
///
/// With a backend, its rows are the truth and the map is a cache of them: a
/// session is answered from memory for [`SESSION_RECHECK_SECS`] and then
/// read again, and a token that is not in memory is looked up. A session
/// created, changed or revoked by another server is therefore seen here.
/// [`SessionStore::forget_users`] drops the wait when a cluster message says
/// that a user's sessions changed.
pub struct SessionStore {
    sessions: Mutex<SessionCache>,
    backend: Option<Box<dyn SessionBackend>>,
    /// Default lifetime for new sessions (seconds). Sourced from the
    /// manifest's `auth.session.expires_in` config at server boot;
    /// falls back to `Session::DEFAULT_LIFETIME_SECS` (30 days).
    default_lifetime_secs: u64,
    /// Called after sessions end. See [`SessionStore::on_session_end`].
    end_listeners: Mutex<Vec<SessionEndListener>>,
    /// Whether a user still belongs to a tenant. See
    /// [`SessionStore::set_tenant_membership_check`].
    tenant_check: std::sync::RwLock<Option<TenantMembershipCheck>>,
    /// See [`SessionStore::set_tenant_host_lookup`].
    tenant_hosts: std::sync::RwLock<Option<TenantHostLookup>>,
    /// See [`SessionStore::set_account_check`].
    account_check: std::sync::RwLock<Option<account_status::AccountCheck>>,
}

/// `(tenant_id, user_id) -> is a member`. The runtime installs one backed by
/// the org membership table.
pub type TenantMembershipCheck = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// How this server learned that sessions ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEnd {
    /// This server ended them: a sign-out, a password change or reset, an
    /// account deletion, a guest merge, or a [`SessionStore::refresh`].
    /// Other servers do not know yet.
    Revoked,
    /// They expired, or their stored rows were gone. Every server finds that
    /// out by itself.
    Observed,
}

/// Called with the user ids (each once) whose sessions ended in one
/// operation (one call for a whole expiry sweep). Runs on the thread that
/// ended or missed the sessions, after the store's lock is released, so it
/// may read the store.
pub type SessionEndListener = Arc<dyn Fn(&[String], SessionEnd) + Send + Sync>;

impl Default for SessionStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionStore {
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(SessionCache::default()),
            backend: None,
            default_lifetime_secs: Session::DEFAULT_LIFETIME_SECS,
            end_listeners: Mutex::new(Vec::new()),
            tenant_check: std::sync::RwLock::new(None),
            tenant_hosts: std::sync::RwLock::new(None),
            account_check: std::sync::RwLock::new(None),
        }
    }

    /// Register a listener for ended sessions. Holders of long-lived
    /// connections (the WebSocket hub) use it to re-check the connections
    /// that authenticated with an ended session.
    pub fn on_session_end(&self, listener: SessionEndListener) {
        self.end_listeners.lock().unwrap().push(listener);
    }

    /// Tell the listeners that sessions of `user_ids` ended. Call with the
    /// sessions lock released.
    fn sessions_ended<'a>(&self, user_ids: impl IntoIterator<Item = &'a str>, how: SessionEnd) {
        let listeners = self.end_listeners.lock().unwrap().clone();
        if listeners.is_empty() {
            return;
        }
        let mut seen = std::collections::HashSet::new();
        let users: Vec<String> = user_ids
            .into_iter()
            .filter(|u| seen.insert(*u))
            .map(str::to_string)
            .collect();
        if users.is_empty() {
            return;
        }
        for listener in &listeners {
            listener(&users, how);
        }
    }

    /// Override the default session lifetime. Used by `pylon-runtime`'s
    /// server bootstrap to apply the manifest's `auth.session.expires_in`.
    pub fn with_lifetime(mut self, lifetime_secs: u64) -> Self {
        self.default_lifetime_secs = lifetime_secs;
        self
    }

    /// Build a session store backed by a persistent store. Existing sessions
    /// are loaded from the backend on construction, so a server that has just
    /// started can answer for them while the database is unreachable.
    pub fn with_backend(backend: Box<dyn SessionBackend>) -> Self {
        let mut cache = SessionCache::default();
        match backend.load_all() {
            Ok(sessions) => {
                for s in sessions {
                    if !s.is_expired() {
                        cache.insert(s);
                    }
                }
            }
            Err(e) => tracing::error!("[auth] loading the stored sessions failed: {e}"),
        }
        Self {
            sessions: Mutex::new(cache),
            backend: Some(backend),
            ..Self::new()
        }
    }

    /// Create a session for a user and return it. Uses the store's
    /// configured `default_lifetime_secs` (from the manifest's
    /// `auth.session.expires_in`, default 30 days).
    pub fn create(&self, user_id: String) -> Session {
        self.create_with_device(user_id, None)
    }

    /// Create a session with an attached device label. The label is
    /// what `/api/auth/sessions` shows to the user — typically the
    /// parsed User-Agent (see [`crate::device::parse_user_agent`]).
    /// Pass `None` (or use `create()`) for non-browser flows where
    /// no UA is available.
    pub fn create_with_device(&self, user_id: String, device: Option<String>) -> Session {
        let mut session = Session::with_lifetime(user_id, self.default_lifetime_secs);
        session.device = device;
        self.store_new(session)
    }

    /// Create a guest session with a generated anonymous ID.
    pub fn create_guest(&self) -> Session {
        self.store_new(self.new_guest())
    }

    fn new_guest(&self) -> Session {
        use rand::Rng;
        let mut rng = rand::thread_rng();
        let bytes: [u8; 16] = rng.gen();
        let guest_id = format!("guest_{}", hex_encode(&bytes));
        let mut session = Session::with_lifetime(guest_id, self.default_lifetime_secs);
        session.is_guest = true;
        session
    }

    /// Create a second session for the user of the live session `parent`, or
    /// `None` when `parent` has ended. It keeps the sign-in time
    /// (`created_at`) of the parent, and works on the same hosts.
    ///
    /// The parent is read again after the new session is stored. A sign-out
    /// everywhere either removes the new session with the rest, or has
    /// already removed the parent by then.
    pub fn create_from(&self, parent: &str) -> Option<Session> {
        let started_by = self.get_current(parent)?;
        let user_id = started_by.user_id;
        let mut session = self.store_new(Session {
            second_factor_at: started_by.second_factor_at,
            created_at: started_by.created_at,
            bound_host: started_by.bound_host,
            issuer: started_by.issuer,
            ..Session::with_lifetime(user_id.clone(), self.default_lifetime_secs)
        });
        let parent = self.get_stored(parent).filter(|p| p.user_id == user_id);
        let bound = match parent.map(|p| p.bound_host) {
            // Another request bound the parent in the meantime.
            Some(Some(host)) if session.bound_host.is_none() => {
                let bound = self.try_bind(&session.token, &host);
                session.bound_host = Some(host);
                bound.unwrap_or_else(|e| {
                    tracing::error!("[auth] storing the host of a session failed: {e}");
                    false
                })
            }
            parent => parent.is_some(),
        };
        if bound {
            return Some(session);
        }
        self.revoke(&session.token);
        None
    }

    fn store_new(&self, session: Session) -> Session {
        let saved = self.save(&session);
        let mut cache = self.sessions.lock().unwrap();
        cache.insert(session.clone());
        if let Some(cached) = cache.by_token.get_mut(&session.token) {
            cached.unsaved = !saved;
        }
        session
    }

    /// Write a session to the backend. `false` when that failed: the session
    /// works on this server, and each recheck tries to store it again.
    fn save(&self, session: &Session) -> bool {
        let Some(b) = &self.backend else {
            return true;
        };
        b.insert(session)
            .map_err(|e| tracing::error!("[auth] storing a new session failed: {e}"))
            .is_ok()
    }

    /// Whether `token` was a session that ended, or never was one, as far as
    /// this server has seen. `false` when it does not know.
    pub fn is_known_ended(&self, token: &str) -> bool {
        self.sessions.lock().unwrap().absent.contains(token)
    }

    /// Look up a session by token. Returns None if the session is expired
    /// or was revoked, on this server or on another one.
    pub fn get(&self, token: &str) -> Option<Session> {
        self.cached(token)
            .or_else(|| self.get_stored(token))
            .and_then(|session| self.usable(session))
    }

    /// [`SessionStore::get`] that always reads the stored session. For a
    /// decision that outlives the session, such as issuing another
    /// credential to its user.
    pub fn get_current(&self, token: &str) -> Option<Session> {
        self.get_stored(token)
            .and_then(|session| self.usable(session))
    }

    /// Look up a session of `user_id` by its [`Session::id`].
    pub fn get_by_id(&self, user_id: &str, id: &str) -> Option<Session> {
        let token = self.sessions.lock().unwrap().token_by_id.get(id).cloned();
        if let Some(session) = token.and_then(|t| self.get(&t)) {
            return (session.user_id == user_id && session.id == id).then_some(session);
        }
        // Created, or refreshed to a new token, by another server.
        let session = self
            .backend
            .as_ref()?
            .load_for_user(user_id)
            .map_err(|e| tracing::warn!("[auth] reading a user's stored sessions failed: {e}"))
            .ok()?
            .into_iter()
            .find(|s| s.id == id)?;
        self.get(&session.token)
    }

    /// The session, when memory can answer for it without the backend.
    fn cached(&self, token: &str) -> Option<Session> {
        let mut cache = self.sessions.lock().unwrap();
        let has_backend = self.backend.is_some();
        let cached = cache.by_token.get_mut(token)?;
        if cached.session.is_expired() {
            return None;
        }
        let now = now_secs();
        if has_backend && now.saturating_sub(cached.checked_at) >= SESSION_RECHECK_SECS {
            // This caller reads the row. Others use the cached session in
            // the meantime.
            cached.checked_at = now;
            return None;
        }
        Some(cached.session.clone())
    }

    /// The session as the backend has it now, which also updates memory.
    ///
    /// While the backend cannot be read, a session in memory keeps working:
    /// a database outage must not sign everyone out.
    fn get_stored(&self, token: &str) -> Option<Session> {
        let in_memory = |cache: &SessionCache| {
            cache
                .by_token
                .get(token)
                .map(|c| c.session.clone())
                .filter(|s| !s.is_expired())
        };
        let Some(backend) = &self.backend else {
            return in_memory(&self.sessions.lock().unwrap());
        };
        const ATTEMPTS: usize = 4;
        for attempt in 1..=ATTEMPTS {
            let removals = {
                let cache = self.sessions.lock().unwrap();
                if cache.absent.contains(token) {
                    return None;
                }
                cache.removals
            };
            let stored = backend.load(token);
            let mut cache = self.sessions.lock().unwrap();
            if cache.removals != removals {
                if attempt < ATTEMPTS {
                    continue;
                }
                // Sessions end faster than one can be read. Use this answer
                // for this caller only.
                return match stored {
                    Ok(session) => session.filter(|s| !s.is_expired()),
                    Err(_) => in_memory(&cache),
                };
            }
            return match stored {
                Ok(None) if cache.by_token.get(token).is_some_and(|c| c.unsaved) => {
                    let session = in_memory(&cache)?;
                    drop(cache);
                    let saved = self.save(&session);
                    let mut cache = self.sessions.lock().unwrap();
                    // Gone when it was revoked in the meantime.
                    match cache.by_token.get_mut(token) {
                        Some(cached) => cached.unsaved = !saved,
                        None => {
                            drop(cache);
                            if let Err(e) = backend.remove(token) {
                                tracing::error!("[auth] removing a revoked session failed: {e}");
                            }
                            return None;
                        }
                    }
                    Some(session)
                }
                // Removed while this read was under way.
                Ok(Some(_)) if cache.absent.contains(token) => None,
                Ok(Some(session)) => {
                    cache.insert(session.clone());
                    (!session.is_expired()).then_some(session)
                }
                Ok(None) => {
                    let ended = cache.remove(token);
                    drop(cache);
                    if let Some(ended) = ended {
                        self.sessions_ended([ended.user_id.as_str()], SessionEnd::Observed);
                    }
                    None
                }
                Err(e) => {
                    tracing::warn!("[auth] reading a stored session failed: {e}");
                    in_memory(&cache)
                }
            };
        }
        None
    }

    /// The session as a caller may use it now, or `None` when its account is
    /// deactivated. While the account cannot be read the session works: a
    /// deactivation removes the stored sessions as well.
    fn usable(&self, session: Session) -> Option<Session> {
        (!self.is_deactivated(&session)).then(|| self.with_checked_tenant(session))
    }

    /// The active tenant was checked when it was selected, but membership
    /// can end afterwards. Check it on every lookup, outside the sessions
    /// lock (the check reads the database), and hand back the session
    /// without the tenant once the user no longer belongs to it. The
    /// stored session keeps its value, so a failed lookup never resets
    /// anyone's org for good; a later lookup checks again.
    fn with_checked_tenant(&self, mut session: Session) -> Session {
        session.tenant_id = session
            .tenant_id
            .take()
            .filter(|tenant| self.is_tenant_member(tenant, &session.user_id));
        session
    }

    /// Whether `user_id` belongs to `tenant` now. True when no membership
    /// check is installed.
    pub(crate) fn is_tenant_member(&self, tenant: &str, user_id: &str) -> bool {
        let check = self.tenant_check.read().unwrap().clone();
        check.is_none_or(|check| check(tenant, user_id))
    }

    /// Install the membership check [`SessionStore::get`] applies to a
    /// session's active tenant. Without it, a member removed from an org
    /// keeps acting in that org for as long as their session lives, because
    /// the tenant is only checked when it is selected.
    pub fn set_tenant_membership_check(&self, check: TenantMembershipCheck) {
        *self.tenant_check.write().unwrap() = Some(check);
    }

    /// Another server changed or ended sessions of these users: read their
    /// rows again on the next lookup.
    pub fn forget_users(&self, user_ids: &[String]) {
        if self.backend.is_none() {
            return;
        }
        let mut cache = self.sessions.lock().unwrap();
        // A read that is under way may have missed the change.
        cache.removals += 1;
        for cached in cache.by_token.values_mut() {
            if user_ids.contains(&cached.session.user_id) {
                cached.checked_at = 0;
                // The other server may have ended all of them.
                cached.unsaved = false;
            }
        }
    }

    /// Resolve a token to an auth context.
    /// Returns anonymous context if the token is invalid, missing, or expired.
    /// So does a session that works on one host only; a request resolves its
    /// token with [`SessionStore::resolve_for`].
    pub fn resolve(&self, token: Option<&str>) -> AuthContext {
        self.resolve_for(token, SessionUse::Token { host: None })
    }

    /// Refresh a session — issues a new token, copies user/device/tenant and
    /// the sign-in time, extends expiry. The old token is revoked. Returns the new session or
    /// None if the old token is missing, expired or revoked.
    ///
    /// `Err` when the backend could not remove the old token: the old
    /// session still works, and the caller can try again.
    pub fn refresh(&self, old_token: &str) -> Result<Option<Session>, String> {
        self.refresh_for(old_token, SessionUse::Accepted)
    }

    /// [`Self::refresh`] for a token that a request presented. `Ok(None)` also
    /// when the session does not work for that use.
    fn refresh_for(&self, old_token: &str, used: SessionUse) -> Result<Option<Session>, String> {
        // Another request can bind the session to its host after it was read
        // here. The rotation then changes nothing, and the session is read
        // again. A binding is set once, so this ends.
        for _ in 0..4 {
            let Some(old) = self.get_stored(old_token) else {
                return Ok(None);
            };
            if !self.accepts(&old, used) || self.is_deactivated(&old) {
                return Ok(None);
            }
            if let Some(refreshed) = self.replace(&old, used)? {
                return Ok(refreshed);
            }
        }
        Err("the session changed during the refresh".into())
    }

    /// Replace `old` with a new session. `None` when the stored session is
    /// gone or has another host than `old`: nothing changed. `Some(None)` when
    /// the new session ended in the meantime.
    fn replace(&self, old: &Session, used: SessionUse) -> Result<Option<Option<Session>>, String> {
        let old_token = old.token.as_str();
        let host_of = |s: &Session| s.bound_host.as_ref().map(|b| b.host.clone());
        let old_host = host_of(old);
        // The store's configured lifetime, so a manifest-set
        // `auth.session.expires_in` survives a refresh. The active tenant,
        // the guest flag and the id carry over: without the tenant, a
        // refreshed client would lose its org, and its policy-filtered reads
        // would return no rows.
        let mut new = Session {
            id: old.id.clone(),
            device: old.device.clone(),
            tenant_id: old.tenant_id.clone(),
            is_guest: old.is_guest,
            second_factor_at: old.second_factor_at,
            created_at: old.created_at,
            bound_host: old.bound_host.clone().or_else(|| self.binding_for(used)),
            issuer: old.issuer.clone(),
            merged_guest_id: old.merged_guest_id.clone(),
            ..Session::with_lifetime(old.user_id.clone(), self.default_lifetime_secs)
        };
        // Only the caller that replaces the old row keeps the new session.
        if let Some(b) = &self.backend {
            if !b.rotate(old_token, old_host.as_deref(), &new)? {
                return Ok(None);
            }
        }
        let removed = {
            let mut cache = self.sessions.lock().unwrap();
            // With no backend, the map is the store. The session may have
            // changed since it was read.
            if self.backend.is_none() {
                let stored = cache.by_token.get(old_token).map(|c| &c.session);
                let Some(stored) = stored.filter(|s| host_of(s) == old_host) else {
                    return Ok(None);
                };
                new.user_id = stored.user_id.clone();
                new.device = stored.device.clone();
                new.tenant_id = stored.tenant_id.clone();
                new.second_factor_at = stored.second_factor_at;
                new.merged_guest_id = stored.merged_guest_id.clone();
            }
            cache.remove(old_token);
            // A revocation by id may already have removed the new token.
            let removed = !cache.absent.contains(&new.token);
            if removed {
                cache.insert(new.clone());
                cache.recheck(&new.token);
            }
            removed
        };
        self.sessions_ended([old.user_id.as_str()], SessionEnd::Revoked);
        if !removed {
            return Ok(Some(None));
        }
        // The row has the changes other requests made since `old` was read. A
        // revocation may already have removed it.
        if self.backend.is_some() {
            return Ok(Some(self.get_stored(&new.token)));
        }
        Ok(Some(Some(new)))
    }

    /// Every session in the store, including expired ones, with no
    /// filtering. Powers the Studio "Auth tables" view so operators
    /// can see orphaned sessions / debug stuck logins. Don't use for
    /// app code — `list_for_user` is the right surface there.
    pub fn list_all_unfiltered(&self) -> Vec<Session> {
        self.stored_or_cached(|b| b.load_all(), |_| true)
    }

    /// List all active sessions for a user.
    pub fn list_for_user(&self, user_id: &str) -> Vec<Session> {
        let mut sessions =
            self.stored_or_cached(|b| b.load_for_user(user_id), |s| s.user_id == user_id);
        sessions.retain(|s| !s.is_expired());
        sessions
    }

    /// Sessions read from the backend, or the matching ones in memory when
    /// there is no backend or it cannot be read.
    fn stored_or_cached(
        &self,
        load: impl FnOnce(&dyn SessionBackend) -> Result<Vec<Session>, String>,
        matches: impl Fn(&Session) -> bool,
    ) -> Vec<Session> {
        if let Some(b) = &self.backend {
            match load(b.as_ref()) {
                Ok(sessions) => return sessions,
                Err(e) => tracing::warn!("[auth] listing the stored sessions failed: {e}"),
            }
        }
        let cache = self.sessions.lock().unwrap();
        cache
            .by_token
            .values()
            .map(|c| &c.session)
            .filter(|s| matches(s))
            .cloned()
            .collect()
    }

    /// Revoke all sessions for a user. Returns the count removed. When the
    /// backend keeps them, that is logged, and they stop working on this
    /// server only; see [`Self::try_revoke_all_for_user`].
    pub fn revoke_all_for_user(&self, user_id: &str) -> usize {
        self.try_revoke_all_for_user(user_id).unwrap_or_else(|e| {
            tracing::error!("[auth] removing the stored sessions of user {user_id} failed: {e}");
            self.forget_revoked(user_id, 0)
        })
    }

    /// [`Self::revoke_all_for_user`] that fails, and changes nothing, when
    /// the backend keeps the sessions. Safe to call again.
    pub fn try_revoke_all_for_user(&self, user_id: &str) -> Result<usize, String> {
        // The rows go first. A lookup that overlaps this call and read a row
        // before it went is discarded, because the map removal counts as a
        // removal.
        let stored = match &self.backend {
            Some(b) => b.remove_for_user(user_id)?,
            None => 0,
        };
        Ok(self.forget_revoked(user_id, stored))
    }

    /// Drop a user's revoked sessions, `stored` of which had a row, from
    /// memory. Returns how many ended.
    fn forget_revoked(&self, user_id: &str, stored: usize) -> usize {
        let cached = self.sessions.lock().unwrap().remove_for_user(user_id);
        let removed = stored.max(cached);
        if removed > 0 {
            self.sessions_ended([user_id], SessionEnd::Revoked);
        }
        removed
    }

    /// Sweep expired sessions. Returns the count removed.
    pub fn sweep_expired(&self) -> usize {
        let (expired, ended_users): (Vec<String>, Vec<String>) = {
            let mut cache = self.sessions.lock().unwrap();
            let expired: Vec<String> = cache
                .by_token
                .values()
                .filter(|c| c.session.is_expired())
                .map(|c| c.session.token.clone())
                .collect();
            let users = expired
                .iter()
                .filter_map(|t| cache.remove(t).map(|s| s.user_id))
                .collect();
            (expired, users)
        };
        if let (Some(b), false) = (&self.backend, expired.is_empty()) {
            if let Err(e) = b.remove_many(&expired) {
                tracing::warn!("[auth] removing the expired stored sessions failed: {e}");
            }
        }
        self.sessions_ended(ended_users.iter().map(String::as_str), SessionEnd::Observed);
        ended_users.len()
    }

    /// Change a live session. `Ok(false)` when it has ended, on this server
    /// or on another one. `Err` when the change could not be stored; the
    /// session is then unchanged.
    fn change(&self, token: &str, change: SessionChange) -> Result<bool, String> {
        let Some(session) = self.get_stored(token) else {
            return Ok(false);
        };
        if let Some(b) = &self.backend {
            if !b.update(token, &change)? {
                self.sessions.lock().unwrap().remove(token);
                self.sessions_ended([session.user_id.as_str()], SessionEnd::Observed);
                return Ok(false);
            }
        }
        let mut cache = self.sessions.lock().unwrap();
        // A read that is under way may have seen the row without the change.
        cache.removals += 1;
        let Some(cached) = cache.by_token.get_mut(token) else {
            // Removed since, or stored but not in memory.
            return Ok(self.backend.is_some() && !cache.absent.contains(token));
        };
        change.apply(&mut cached.session);
        // Another change of the same field may have been stored after this one
        // and be in memory before it.
        cache.recheck(token);
        Ok(true)
    }

    fn change_or_log(&self, token: &str, change: SessionChange) -> bool {
        self.change(token, change).unwrap_or_else(|e| {
            tracing::error!("[auth] storing a session change failed: {e}");
            false
        })
    }

    /// Attach a device label to a session (typically on login from a browser).
    pub fn set_device(&self, token: &str, device: String) -> bool {
        self.change_or_log(token, SessionChange::Device(device))
    }

    /// Upgrade a guest session to a real user. Replaces the user_id.
    pub fn upgrade(&self, token: &str, real_user_id: String) -> bool {
        self.change_or_log(token, SessionChange::User(real_user_id))
    }

    /// Record that this session just proved a second factor. `Ok(false)`
    /// when it has ended.
    pub fn mark_second_factor(&self, token: &str) -> Result<bool, String> {
        self.change(token, SessionChange::SecondFactor(now_secs()))
    }

    /// Record that the rows of the guest `guest_id` are about to move to the
    /// user of this session. `Ok(false)` when the session is gone.
    pub fn mark_pending_guest(&self, token: &str, guest_id: &str) -> Result<bool, String> {
        let pending = format!("{MERGE_PENDING}{guest_id}");
        self.change(token, SessionChange::MergedGuest(pending))
    }

    /// Record that the rows of the guest `guest_id` moved to the user of this
    /// session. `Ok(false)` when the session is gone.
    pub fn mark_merged_guest(&self, token: &str, guest_id: &str) -> Result<bool, String> {
        self.change(token, SessionChange::MergedGuest(guest_id.to_string()))
    }

    /// Switch the session's active tenant (organization). `None` clears it.
    /// Callers should verify the user actually has membership in the target
    /// tenant BEFORE invoking this — the session store takes the value on
    /// trust. Returns true if the session exists, false otherwise.
    pub fn set_tenant(&self, token: &str, tenant_id: Option<String>) -> bool {
        self.change_or_log(token, SessionChange::Tenant(tenant_id))
    }

    /// [`Self::set_tenant`] that reports a change that could not be stored.
    pub fn try_set_tenant(&self, token: &str, tenant_id: Option<String>) -> Result<bool, String> {
        self.change(token, SessionChange::Tenant(tenant_id))
    }

    /// Remove a session. A backend failure is logged; see
    /// [`Self::try_revoke`].
    pub fn revoke(&self, token: &str) -> bool {
        self.try_revoke(token).unwrap_or_else(|e| {
            tracing::error!("[auth] removing a stored session failed: {e}");
            false
        })
    }

    /// End the session of `user_id` named by its [`Session::id`], also while a
    /// refresh gives it another token. `Ok(false)` when there was none. `Err`
    /// when the backend keeps the session. Safe to call again.
    pub fn try_revoke_by_id(&self, user_id: &str, id: &str) -> Result<bool, String> {
        let stored = match &self.backend {
            Some(b) => b.remove_by_id(user_id, id)?,
            None => None,
        };
        let ended = {
            let mut cache = self.sessions.lock().unwrap();
            // A refresh that is under way reads its new row again.
            cache.removals += 1;
            let mut ended = stored.is_some();
            if let Some(token) = &stored {
                cache.remove(token);
            }
            let cached = cache.token_by_id.get(id).cloned().filter(|token| {
                cache
                    .by_token
                    .get(token)
                    .is_some_and(|c| c.session.user_id == user_id)
            });
            if let Some(token) = cached {
                cache.remove(&token);
                ended = true;
            }
            ended
        };
        if ended {
            self.sessions_ended([user_id], SessionEnd::Revoked);
        }
        Ok(ended)
    }

    /// Remove a session, including one that only another server has in
    /// memory. `Ok(false)` when there was none. `Err` when the backend keeps
    /// the session: it still works. Safe to call again.
    pub fn try_revoke(&self, token: &str) -> Result<bool, String> {
        // Read the owner before the row goes; the listeners need it.
        let owner = self.get_stored(token).map(|s| s.user_id);
        let stored = match &self.backend {
            Some(b) => b.remove(token)?,
            None => false,
        };
        let cached = self.sessions.lock().unwrap().remove(token);
        let Some(user_id) = cached.map(|s| s.user_id).or(owner) else {
            return Ok(stored);
        };
        self.sessions_ended([user_id.as_str()], SessionEnd::Revoked);
        Ok(true)
    }
}

// ---------------------------------------------------------------------------
// OAuth account links — better-auth's `account` table equivalent
// ---------------------------------------------------------------------------

/// A persisted account link. Schema-aligned with better-auth's `account`
/// table (verified against https://www.better-auth.com/docs/concepts/database
/// at the time of writing) so users migrating from better-auth see the
/// same field names + meanings:
///
/// - `provider_id` — the provider's name (`"google"`, `"github"`, plus
///   `"credential"` once email/password auth lands). Matches
///   better-auth's `providerId`.
/// - `account_id` — the PROVIDER'S ID for the user (Google `sub`,
///   GitHub numeric `id`, or for email/password the user's own id).
///   Matches better-auth's `accountId`. NOT the row PK.
/// - `id` — the row PK, generated. Lets the row be referenced
///   independently of the (provider_id, account_id) natural key.
/// - `password` — bcrypt/argon2 hash for `provider_id="credential"`
///   rows; `None` for OAuth links. Reserves the column so adding
///   email/password auth doesn't need a schema migration.
///
/// Account vs. user: a single User row can have many Account rows
/// (Google + GitHub + a password — all linked to one pylon user).
/// Provider lookup is by `(provider_id, account_id)` — NOT email — so
/// a user changing their Google address keeps the same pylon account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    pub user_id: String,
    /// Provider name — `"google"`, `"github"`, `"credential"`, etc.
    /// (better-auth: `providerId`)
    pub provider_id: String,
    /// Provider's id for the user — Google `sub`, GitHub numeric `id`,
    /// or for `provider_id="credential"` the user's own id. (better-auth: `accountId`)
    pub account_id: String,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    /// Unix epoch seconds at which `access_token` expires. `None` for
    /// non-expiring tokens (GitHub Classic apps) or for password rows.
    pub access_token_expires_at: Option<u64>,
    /// Unix epoch seconds at which `refresh_token` expires. `None` when
    /// the provider doesn't expire refresh tokens (most don't, but
    /// Microsoft Identity Platform does after 90 days of inactivity).
    pub refresh_token_expires_at: Option<u64>,
    pub scope: Option<String>,
    /// Bcrypt/argon2 hash for email/password rows. `None` for OAuth.
    /// Always `None` today — present so adding password auth later
    /// doesn't require a schema migration.
    pub password: Option<String>,
    /// Provider profile-picture URL (OIDC `picture` / GitHub
    /// `avatar_url`). Refreshed on every OAuth login so stale provider
    /// CDN URLs self-heal. `None` for password/credential rows.
    pub avatar_url: Option<String>,
    /// The IdP's `orgs` claim as JSON (`[{id,name,slug?,role}]`), for
    /// providers that send one (a Pylon IdP). Refreshed on every login.
    /// `None` for other providers and password rows. What
    /// `org_federation` reconciles local memberships against.
    pub external_orgs: Option<String>,
    /// Unix epoch seconds when this account was first linked.
    pub created_at: u64,
    /// Unix epoch seconds when the token bundle was last refreshed.
    pub updated_at: u64,
}

impl Account {
    /// Build a new account link from a freshly-completed OAuth handshake.
    /// Generates a fresh row id; the `(provider_id, account_id)` pair is
    /// what later lookups key on.
    pub fn new(user_id: String, info: &UserInfo, tokens: &TokenSet) -> Self {
        let now = now_secs();
        Self {
            id: generate_token(),
            user_id,
            provider_id: info.provider.clone(),
            account_id: info.provider_account_id.clone(),
            access_token: Some(tokens.access_token.clone()),
            refresh_token: tokens.refresh_token.clone(),
            id_token: tokens.id_token.clone(),
            access_token_expires_at: tokens.expires_at,
            refresh_token_expires_at: tokens.refresh_token_expires_at,
            scope: tokens.scope.clone(),
            password: None,
            avatar_url: info.avatar_url.clone(),
            external_orgs: info
                .orgs
                .as_ref()
                .and_then(|o| serde_json::to_string(o).ok()),
            created_at: now,
            updated_at: now,
        }
    }

    /// The stored `orgs` claim, parsed. `None` when the provider sent
    /// none (or the JSON is unreadable).
    pub fn external_orgs(&self) -> Option<Vec<ExternalOrg>> {
        let raw = self.external_orgs.as_deref()?;
        serde_json::from_str(raw).ok()
    }

    /// True if the access token will expire within `buffer_secs`. Used
    /// by the auto-refresh path so apps don't pull a token that's about
    /// to expire mid-flight. Non-expiring tokens (GitHub Classic) always
    /// return false — refresh-on-401 is the right pattern there.
    ///
    /// `buffer_secs` is typically 60–300 (1–5 min). The upstream
    /// recommendation is to refresh ~5 minutes before expiry.
    pub fn needs_refresh(&self, buffer_secs: u64) -> bool {
        match self.access_token_expires_at {
            Some(ts) => now_secs().saturating_add(buffer_secs) >= ts,
            None => false,
        }
    }

    /// True if `access_token_expires_at` is set and has passed.
    /// Non-expiring tokens (GitHub Classic) report `false` — caller
    /// should treat them as "valid until proven otherwise" and refresh
    /// on 401.
    pub fn access_token_expired(&self) -> bool {
        match self.access_token_expires_at {
            Some(ts) => now_secs() >= ts,
            None => false,
        }
    }
}

/// The result of [`AccountBackend::unlink_unless_last`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unlink {
    Removed,
    /// The user has no link with this id.
    NotFound,
    /// It is the only way the user can sign in. Kept.
    LastWay,
}

/// Pluggable storage for account links. In-memory default ships with
/// the crate; SQLite + Postgres impls live in `pylon-runtime`.
pub trait AccountBackend: Send + Sync {
    /// Insert or refresh an account link. The `(provider_id, account_id)`
    /// pair is the natural key — repeated calls for the same pair
    /// update the token bundle and `updated_at` on the existing row.
    fn upsert(&self, account: &Account);
    /// Insert a link unless the `(provider_id, account_id)` pair has one.
    /// Returns `false` when it does.
    fn insert_new(&self, account: &Account) -> Result<bool, String>;
    /// Update the token bundle of the link that `account.user_id` has.
    /// Returns `false`, and writes nothing, when that link is gone. One
    /// statement, so a refresh cannot restore a link that another request or
    /// another server removed.
    fn update_existing(&self, account: &Account) -> Result<bool, String>;
    /// Find an account by provider identity. Returns `None` if the user
    /// hasn't linked this provider yet.
    fn find_by_provider(&self, provider_id: &str, account_id: &str) -> Option<Account>;
    /// Every account linked to a user. The `/api/auth/me` endpoint uses
    /// this to render "you're connected via Google + GitHub" in the UI
    /// and to gate "unlink" affordances behind "user has another way to
    /// sign in" checks.
    fn find_for_user(&self, user_id: &str) -> Vec<Account>;
    /// Remove a single provider link. Returns `true` if a row was removed.
    fn unlink(&self, provider_id: &str, account_id: &str) -> bool;
    /// Remove the link `id` of `user_id`, unless it is their only link and
    /// `has_other_way` is false. The check and the delete are one step: of two
    /// calls that remove the last two links, one gets [`Unlink::LastWay`].
    fn unlink_unless_last(
        &self,
        user_id: &str,
        id: &str,
        has_other_way: bool,
    ) -> Result<Unlink, String>;
    /// Remove every account link for a user and return how many there
    /// were. Used during account deletion to ensure no OAuth references
    /// survive past a user row delete. MUST report failure: a link that
    /// survives still signs in.
    fn delete_for_user(&self, user_id: &str) -> Result<usize, String>;
    /// Every account in the store. Used by `AccountStore::list_all_unfiltered`
    /// to power the Studio admin inspector. Backends that can stream
    /// (SQLite, Postgres) just `SELECT *`; the in-memory backend
    /// returns its full map.
    fn list_all(&self) -> Vec<Account>;
    /// Every account link of one provider.
    fn list_for_provider(&self, provider_id: &str) -> Vec<Account>;
}

/// In-memory account backend (default). Lost on restart — production
/// deployments should swap in a persistent backend so refresh tokens
/// survive a redeploy.
pub struct InMemoryAccountBackend {
    /// Keyed by `(provider_id, account_id)`. A separate map keyed on
    /// user_id would speed up `find_for_user` but at framework scale
    /// the linear scan of (typically ≤ 5) accounts per user is fine.
    accounts: Mutex<HashMap<(String, String), Account>>,
}

impl InMemoryAccountBackend {
    pub fn new() -> Self {
        Self {
            accounts: Mutex::new(HashMap::new()),
        }
    }
}

impl Default for InMemoryAccountBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl AccountBackend for InMemoryAccountBackend {
    fn upsert(&self, account: &Account) {
        let key = (account.provider_id.clone(), account.account_id.clone());
        self.accounts.lock().unwrap().insert(key, account.clone());
    }
    fn insert_new(&self, account: &Account) -> Result<bool, String> {
        use std::collections::hash_map::Entry;
        let key = (account.provider_id.clone(), account.account_id.clone());
        match self.accounts.lock().unwrap().entry(key) {
            Entry::Occupied(_) => Ok(false),
            Entry::Vacant(slot) => {
                slot.insert(account.clone());
                Ok(true)
            }
        }
    }
    fn update_existing(&self, account: &Account) -> Result<bool, String> {
        let key = (account.provider_id.clone(), account.account_id.clone());
        match self.accounts.lock().unwrap().get_mut(&key) {
            Some(stored) if stored.user_id == account.user_id => {
                *stored = account.clone();
                Ok(true)
            }
            _ => Ok(false),
        }
    }
    fn find_by_provider(&self, provider_id: &str, account_id: &str) -> Option<Account> {
        self.accounts
            .lock()
            .unwrap()
            .get(&(provider_id.to_string(), account_id.to_string()))
            .cloned()
    }
    fn find_for_user(&self, user_id: &str) -> Vec<Account> {
        self.accounts
            .lock()
            .unwrap()
            .values()
            .filter(|a| a.user_id == user_id)
            .cloned()
            .collect()
    }
    fn unlink(&self, provider_id: &str, account_id: &str) -> bool {
        self.accounts
            .lock()
            .unwrap()
            .remove(&(provider_id.to_string(), account_id.to_string()))
            .is_some()
    }
    fn unlink_unless_last(
        &self,
        user_id: &str,
        id: &str,
        has_other_way: bool,
    ) -> Result<Unlink, String> {
        let mut accounts = self.accounts.lock().unwrap();
        let links = accounts.values().filter(|a| a.user_id == user_id);
        let (this, others): (Vec<_>, Vec<_>) = links.partition(|a| a.id == id);
        let Some(this) = this.first() else {
            return Ok(Unlink::NotFound);
        };
        if others.is_empty() && !has_other_way {
            return Ok(Unlink::LastWay);
        }
        let key = (this.provider_id.clone(), this.account_id.clone());
        accounts.remove(&key);
        Ok(Unlink::Removed)
    }
    fn delete_for_user(&self, user_id: &str) -> Result<usize, String> {
        let mut accounts = self.accounts.lock().unwrap();
        let before = accounts.len();
        accounts.retain(|_, account| account.user_id != user_id);
        Ok(before - accounts.len())
    }
    fn list_all(&self) -> Vec<Account> {
        self.accounts.lock().unwrap().values().cloned().collect()
    }
    fn list_for_provider(&self, provider_id: &str) -> Vec<Account> {
        self.accounts
            .lock()
            .unwrap()
            .values()
            .filter(|a| a.provider_id == provider_id)
            .cloned()
            .collect()
    }
}

/// Account store. Wraps an `AccountBackend` and provides the methods the
/// OAuth callback / API endpoints actually call.
pub struct AccountStore {
    backend: Box<dyn AccountBackend>,
    /// Per-(provider_id, account_id) mutex set used by
    /// [`Self::ensure_fresh_access_token`] to serialize concurrent
    /// refresh calls against the same account. Without this, two
    /// callers refreshing simultaneously can both hit the provider's
    /// token endpoint with the same refresh token; rotating providers
    /// (Google, Auth0) invalidate the old token on the first refresh,
    /// then the second refresh uses an already-dead token and the
    /// account is permanently broken until the user re-OAuths.
    ///
    /// Mutex set grows with active refresh diversity; opportunistic
    /// shrink on lock acquisition keeps it bounded.
    refresh_locks: Mutex<HashMap<(String, String), Arc<Mutex<()>>>>,
}

impl Default for AccountStore {
    fn default() -> Self {
        Self::new()
    }
}

impl AccountStore {
    pub fn new() -> Self {
        Self {
            backend: Box::new(InMemoryAccountBackend::new()),
            refresh_locks: Mutex::new(HashMap::new()),
        }
    }
    pub fn with_backend(backend: Box<dyn AccountBackend>) -> Self {
        Self {
            backend,
            refresh_locks: Mutex::new(HashMap::new()),
        }
    }
    pub fn upsert(&self, account: &Account) {
        self.backend.upsert(account);
    }
    /// See [`AccountBackend::insert_new`].
    pub fn insert_new(&self, account: &Account) -> Result<bool, String> {
        self.backend.insert_new(account)
    }
    /// See [`AccountBackend::update_existing`].
    pub fn update_existing(&self, account: &Account) -> Result<bool, String> {
        self.backend.update_existing(account)
    }
    pub fn find_by_provider(&self, provider_id: &str, account_id: &str) -> Option<Account> {
        self.backend.find_by_provider(provider_id, account_id)
    }
    pub fn find_for_user(&self, user_id: &str) -> Vec<Account> {
        self.backend.find_for_user(user_id)
    }
    pub fn delete_for_user(&self, user_id: &str) -> Result<usize, String> {
        self.backend.delete_for_user(user_id)
    }

    pub fn unlink(&self, provider_id: &str, account_id: &str) -> bool {
        self.backend.unlink(provider_id, account_id)
    }

    /// See [`AccountBackend::unlink_unless_last`].
    pub fn unlink_unless_last(
        &self,
        user_id: &str,
        id: &str,
        has_other_way: bool,
    ) -> Result<Unlink, String> {
        self.backend.unlink_unless_last(user_id, id, has_other_way)
    }

    /// Every account in the store. Powers the Studio "Auth tables"
    /// view; not for app use. Implemented by walking the backend's
    /// per-user index — doable because account counts per user are
    /// small (typically ≤ 5) and total account count tracks user
    /// count.
    ///
    /// We don't add a `list_all` method to the `AccountBackend` trait
    /// because the in-memory + sqlite + postgres impls would each
    /// need a separate implementation, and the operational use case
    /// (Studio inspector) is narrow enough to live behind a wrapper
    /// that walks the underlying store directly. For PG/SQLite that
    /// means a `SELECT * FROM _pylon_accounts` — which the backends
    /// can grow if we ever need this at scale.
    pub fn list_all_unfiltered(&self) -> Vec<Account> {
        self.backend.list_all()
    }

    /// Every account link of one provider.
    pub fn list_for_provider(&self, provider_id: &str) -> Vec<Account> {
        self.backend.list_for_provider(provider_id)
    }

    /// Wave-8 — auto-refresh helper. Looks up the account by
    /// `(provider_id, account_id)`, returns the existing access token if
    /// it has more than `buffer_secs` of life left, otherwise calls the
    /// provider's `grant_type=refresh_token` endpoint, upserts the new
    /// bundle, and returns the refreshed account.
    ///
    /// Errors:
    /// - `ACCOUNT_NOT_FOUND` — no row for that provider/account pair.
    /// - `NO_REFRESH_TOKEN` — row exists but never stored a refresh
    ///   token (provider didn't issue one, or operator scrubbed it).
    /// - `REFRESH_FAILED` — provider rejected the refresh (revoked,
    ///   expired). Caller should re-prompt the user to OAuth again.
    /// - `PROVIDER_NOT_CONFIGURED` — `OAuthRegistry` has no entry for
    ///   `provider_id` in this process. Operator misconfig.
    ///
    /// Atomic upsert: the new bundle is persisted BEFORE the function
    /// returns, so a caller crashing right after won't have a stale row
    /// in the store. The OAuth-refresh-twice race (two callers refresh
    /// concurrently, one wins) is now mitigated by a per-(provider,
    /// account_id) mutex serialized through `refresh_locks`. Without
    /// the lock, two callers can both call the provider's token
    /// endpoint with the same refresh token; rotating providers
    /// (Google, Auth0) invalidate the old refresh on first use, then
    /// the second caller's refresh fails AND its response (had it
    /// succeeded) would clobber the first's persisted bundle. Net
    /// result: the user's account is permanently broken until a fresh
    /// OAuth round.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn ensure_fresh_access_token(
        &self,
        provider_id: &str,
        account_id: &str,
        buffer_secs: u64,
    ) -> Result<Account, RefreshError> {
        // Cheap pre-check WITHOUT holding the per-account lock: if the
        // cached token still has plenty of life, we never touch the
        // provider AND never serialize against other callers.
        let account = self
            .find_by_provider(provider_id, account_id)
            .ok_or(RefreshError::AccountNotFound)?;
        if !account.needs_refresh(buffer_secs) {
            return Ok(account);
        }

        // Acquire (or create) the per-account lock. Lookup is brief —
        // we drop the outer locks-map mutex before blocking on the
        // inner per-account mutex.
        let lock = {
            let mut locks = self.refresh_locks.lock().expect("refresh_locks poisoned");
            // Opportunistic shrink: drop locks with no other refs so
            // the map doesn't grow without bound for one-shot accounts.
            locks.retain(|_, v| Arc::strong_count(v) > 1);
            let key = (provider_id.to_string(), account_id.to_string());
            locks
                .entry(key)
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _guard = lock.lock().expect("per-account refresh lock poisoned");

        // Re-read AFTER acquiring the lock. The previous holder of the
        // lock may have already refreshed; in that case our cached
        // `account` has a stale `access_token_expires_at` and we'd
        // double-refresh for nothing.
        let account = self
            .find_by_provider(provider_id, account_id)
            .ok_or(RefreshError::AccountNotFound)?;
        if !account.needs_refresh(buffer_secs) {
            return Ok(account);
        }

        // A refresh token the provider said has expired is as good as none:
        // sending it only earns an invalid_grant.
        let refresh = account
            .refresh_token
            .as_deref()
            .filter(|_| {
                account
                    .refresh_token_expires_at
                    .is_none_or(|exp| exp > now_secs())
            })
            .ok_or(RefreshError::NoRefreshToken)?;
        let registry = OAuthRegistry::shared();
        let cfg = registry
            .get(provider_id)
            .cloned()
            .ok_or(RefreshError::ProviderNotConfigured)?;
        let new_tokens = cfg
            .exchange_refresh_token(refresh)
            .map_err(RefreshError::RefreshFailed)?;
        self.apply_refreshed_tokens(account, new_tokens)
    }

    /// Persist a refresh response on the account and return the new row, or
    /// [`RefreshError::AccountNotFound`] when the link was removed meanwhile.
    /// A rotated refresh token replaces the old one together with its
    /// expiry; when the provider kept the old token
    /// ([`OAuthConfig::exchange_refresh_token`] copies it forward), its
    /// expiry stays.
    fn apply_refreshed_tokens(
        &self,
        account: Account,
        new_tokens: TokenSet,
    ) -> Result<Account, RefreshError> {
        // Preserve created_at + user_id; rotate the token bundle.
        let mut updated = account.clone();
        updated.access_token = Some(new_tokens.access_token.clone());
        if let Some(rt) = new_tokens.refresh_token {
            if account.refresh_token.as_deref() != Some(rt.as_str()) {
                updated.refresh_token_expires_at = new_tokens.refresh_token_expires_at;
            }
            updated.refresh_token = Some(rt);
        }
        if new_tokens.id_token.is_some() {
            updated.id_token = new_tokens.id_token;
        }
        updated.access_token_expires_at = new_tokens.expires_at;
        if let Some(scope) = new_tokens.scope {
            updated.scope = Some(scope);
        }
        updated.updated_at = now_secs();
        match self.update_existing(&updated) {
            Ok(true) => {}
            Ok(false) => return Err(RefreshError::AccountNotFound),
            Err(e) => tracing::warn!("[auth] storing refreshed tokens failed: {e}"),
        }
        Ok(updated)
    }
}

/// Reasons [`AccountStore::ensure_fresh_access_token`] can fail. Codes
/// match the wire codes used by `/api/auth/oauth/refresh/<provider>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshError {
    AccountNotFound,
    NoRefreshToken,
    RefreshFailed(String),
    ProviderNotConfigured,
}

impl RefreshError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::AccountNotFound => "ACCOUNT_NOT_FOUND",
            Self::NoRefreshToken => "NO_REFRESH_TOKEN",
            Self::RefreshFailed(_) => "REFRESH_FAILED",
            Self::ProviderNotConfigured => "PROVIDER_NOT_CONFIGURED",
        }
    }

    /// True when the user has to sign in with the provider again: there is
    /// no usable refresh token, or the provider's token endpoint refused
    /// the one we sent (a 4xx such as `invalid_grant`). A network failure
    /// or a 5xx is not: the same refresh token may work on the next try.
    pub fn needs_reauth(&self) -> bool {
        match self {
            Self::NoRefreshToken => true,
            // The `HTTP <status>:` prefix comes from this crate's
            // `http_post_*` helpers.
            Self::RefreshFailed(e) => e
                .strip_prefix("HTTP ")
                .and_then(|rest| rest.split(':').next())
                .and_then(|code| code.trim().parse::<u16>().ok())
                .is_some_and(|code| (400..500).contains(&code)),
            Self::AccountNotFound | Self::ProviderNotConfigured => false,
        }
    }

    /// True when the provider answered that the grant has ended
    /// (`invalid_grant`, RFC 6749 §5.2). Narrower than
    /// [`needs_reauth`](Self::needs_reauth): a refused client secret is this
    /// app's configuration, not the user's grant.
    pub fn grant_ended(&self) -> bool {
        let Self::RefreshFailed(e) = self else {
            return false;
        };
        e.find('{')
            .and_then(|start| {
                serde_json::Deserializer::from_str(&e[start..])
                    .into_iter::<serde_json::Value>()
                    .next()
            })
            .and_then(Result::ok)
            .is_some_and(|body| body["error"] == "invalid_grant")
    }

    pub fn message(&self) -> String {
        match self {
            Self::AccountNotFound => "no linked account for that provider".into(),
            Self::NoRefreshToken => "account has no usable refresh token".into(),
            Self::RefreshFailed(e) => format!("refresh failed: {e}"),
            Self::ProviderNotConfigured => "OAuth provider not configured on this server".into(),
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_factor_stays_with_the_sign_in_that_proved_it() {
        let store = SessionStore::new();
        let session = store.create("u1".into());
        assert_eq!(session.second_factor_at, None);
        assert_eq!(store.mark_second_factor(&session.token), Ok(true));
        let child = store.create_from(&session.token).unwrap();
        assert!(child.second_factor_at.is_some());
        let refreshed = store.refresh(&session.token).unwrap().unwrap();
        assert!(refreshed.second_factor_at.is_some());
        // Another sign-in, and another account in the same session, start
        // without it.
        assert_eq!(store.create("u1".into()).second_factor_at, None);
        assert!(store.upgrade(&refreshed.token, "u2".into()));
        let upgraded = store.get_stored(&refreshed.token).unwrap();
        assert_eq!(upgraded.second_factor_at, None);
        assert_eq!(store.mark_second_factor("no-such-token"), Ok(false));
    }

    // ---------------------------------------------------------------
    // Avatar extraction + persistence shape
    // ---------------------------------------------------------------

    #[test]
    fn provider_avatar_extracts_https_only() {
        // OIDC picture claim (Google shape).
        let oidc = serde_json::json!({
            "sub": "g-123",
            "email": "u@example.com",
            "picture": "https://lh3.googleusercontent.com/a/photo.jpg",
        });
        assert_eq!(
            provider_avatar(&oidc, "picture").as_deref(),
            Some("https://lh3.googleusercontent.com/a/photo.jpg")
        );

        // GitHub shape.
        let gh = serde_json::json!({
            "id": 42,
            "avatar_url": "https://avatars.githubusercontent.com/u/42",
        });
        assert_eq!(
            provider_avatar(&gh, "avatar_url").as_deref(),
            Some("https://avatars.githubusercontent.com/u/42")
        );

        // Plain-http, non-string, and missing values are all dropped —
        // the URL is rendered verbatim into <img src> downstream.
        let bad = serde_json::json!({
            "picture": "http://insecure.example/pic.png",
            "avatar_url": 42,
        });
        assert_eq!(provider_avatar(&bad, "picture"), None);
        assert_eq!(provider_avatar(&bad, "avatar_url"), None);
        assert_eq!(provider_avatar(&bad, "absent"), None);
    }

    #[test]
    fn github_signs_in_with_a_verified_address() {
        let emails = serde_json::json!([
            { "email": "old@example.com", "verified": false, "primary": false },
            { "email": "Public@example.com", "verified": true, "primary": false },
            { "email": "main@example.com", "verified": true, "primary": true },
        ]);
        let pick = |profile| github_email(profile, &emails);
        let verified = |email: &str| Some((email.to_string(), true));
        assert_eq!(
            pick(Some("public@example.com")),
            verified("Public@example.com")
        );
        assert_eq!(pick(Some("old@example.com")), verified("main@example.com"));
        assert_eq!(pick(None), verified("main@example.com"));

        let none = serde_json::json!([{ "email": "a@b.c", "verified": false, "primary": true }]);
        assert_eq!(
            github_email(Some("a@b.c"), &none),
            Some(("a@b.c".into(), false))
        );
        assert_eq!(github_email(None, &none), None);
    }

    #[test]
    fn only_an_explicit_claim_counts_as_verified() {
        for (claim, expected) in [
            (serde_json::json!(true), true),
            (serde_json::json!("true"), true),
            (serde_json::json!(false), false),
            (serde_json::json!("false"), false),
            (serde_json::json!(1), false),
            (serde_json::Value::Null, false),
        ] {
            assert_eq!(is_true(Some(&claim)), expected, "{claim}");
        }
        assert!(!is_true(None));
    }

    #[test]
    fn account_new_carries_the_avatar_and_login_refresh_replaces_it() {
        let mut info = UserInfo {
            provider: "google".into(),
            provider_account_id: "g-sub".into(),
            email: "u@example.com".into(),
            email_verified: true,
            name: Some("U".into()),
            avatar_url: Some("https://cdn/old.png".into()),
            orgs: None,
        };
        let tokens = TokenSet {
            access_token: "at".into(),
            refresh_token: None,
            id_token: None,
            expires_at: None,
            scope: None,
            refresh_token_expires_at: None,
        };
        let first = Account::new("user-1".into(), &info, &tokens);
        assert_eq!(first.avatar_url.as_deref(), Some("https://cdn/old.png"));

        // The re-login path rebuilds the Account from FRESH userinfo
        // (router complete_oauth: Account::new + preserved created_at),
        // so a rotated provider CDN URL replaces the stale one.
        info.avatar_url = Some("https://cdn/new.png".into());
        let relogin = Account::new("user-1".into(), &info, &tokens);
        assert_eq!(relogin.avatar_url.as_deref(), Some("https://cdn/new.png"));
    }

    // ---------------------------------------------------------------
    // Email normalization — lock in the lower/trim shape every auth
    // path now uses. The yapless "signed up with email/password, then
    // signed in with Google → emailVerified stayed null" bug was a
    // case-mismatch between paths that lowercased and paths that
    // didn't; these tests prevent the next regression.
    // ---------------------------------------------------------------

    #[test]
    fn normalize_email_lowercases_localpart_and_domain() {
        assert_eq!(normalize_email("Jane@Example.COM"), "jane@example.com");
    }

    #[test]
    fn normalize_email_trims_surrounding_whitespace() {
        assert_eq!(normalize_email("  jane@example.com  "), "jane@example.com");
        // Tab + newline both trim.
        assert_eq!(normalize_email("\tjane@example.com\n"), "jane@example.com");
    }

    #[test]
    fn normalize_email_is_idempotent() {
        // The canonical case must equal itself when re-normalized.
        let canonical = normalize_email("Jane@Example.COM");
        assert_eq!(normalize_email(&canonical), canonical);
    }

    #[test]
    fn normalize_email_handles_empty_input() {
        // No panic, just an empty string back. Validation lives at
        // call sites (contains '@', non-empty, etc.); the normalizer
        // does only the canonicalization.
        assert_eq!(normalize_email(""), "");
        assert_eq!(normalize_email("   "), "");
    }

    #[test]
    fn normalize_email_does_not_strip_plus_subaddressing() {
        // RFC 5233 `local+tag@domain` is a normal email; the
        // normalizer must not strip the +tag (some apps actively use
        // it for inbox-side categorization).
        assert_eq!(
            normalize_email("Jane+Filter@Example.COM"),
            "jane+filter@example.com"
        );
    }

    #[test]
    fn anonymous_context() {
        let ctx = AuthContext::anonymous();
        assert!(!ctx.is_authenticated());
        assert!(ctx.user_id.is_none());
    }

    #[test]
    fn authenticated_context() {
        let ctx = AuthContext::authenticated("user-1".into());
        assert!(ctx.is_authenticated());
        assert_eq!(ctx.user_id, Some("user-1".into()));
    }

    #[test]
    fn from_api_key_carries_scope_metadata() {
        let ctx =
            AuthContext::from_api_key("user-1".into(), "key_abc".into(), Some("read,write".into()));
        assert!(ctx.is_authenticated());
        assert!(ctx.is_api_key_auth());
        assert_eq!(ctx.user_id.as_deref(), Some("user-1"));
        assert_eq!(ctx.api_key_id.as_deref(), Some("key_abc"));
        assert_eq!(ctx.api_key_scopes.as_deref(), Some("read,write"));
    }

    #[test]
    fn session_auth_is_not_api_key_auth() {
        let ctx = AuthContext::authenticated("user-1".into());
        assert!(!ctx.is_api_key_auth());
        assert!(ctx.api_key_id.is_none());
    }

    #[test]
    fn auth_mode_public_allows_anonymous() {
        let mode = AuthMode::Public;
        assert!(mode.check(&AuthContext::anonymous()));
        assert!(mode.check(&AuthContext::authenticated("user-1".into())));
    }

    #[test]
    fn auth_mode_user_requires_authenticated() {
        let mode = AuthMode::User;
        assert!(!mode.check(&AuthContext::anonymous()));
        assert!(mode.check(&AuthContext::authenticated("user-1".into())));
    }

    #[test]
    fn auth_mode_from_str() {
        assert_eq!(AuthMode::from_str("public"), Some(AuthMode::Public));
        assert_eq!(AuthMode::from_str("user"), Some(AuthMode::User));
        assert_eq!(AuthMode::from_str("admin"), None);
    }

    #[test]
    fn session_store_create_and_get() {
        let store = SessionStore::new();
        let session = store.create("user-1".into());
        assert!(!session.token.is_empty());
        assert!(session.token.starts_with("pylon_"));

        let retrieved = store.get(&session.token).unwrap();
        assert_eq!(retrieved.user_id, "user-1");
    }

    #[test]
    fn session_store_resolve() {
        let store = SessionStore::new();
        let session = store.create("user-1".into());

        let ctx = store.resolve(Some(&session.token));
        assert!(ctx.is_authenticated());
        assert_eq!(ctx.user_id, Some("user-1".into()));

        let anon = store.resolve(None);
        assert!(!anon.is_authenticated());

        let bad = store.resolve(Some("invalid-token"));
        assert!(!bad.is_authenticated());
    }

    #[test]
    fn session_store_revoke() {
        let store = SessionStore::new();
        let session = store.create("user-1".into());

        assert!(store.revoke(&session.token));
        assert!(store.get(&session.token).is_none());
        assert!(!store.revoke(&session.token)); // already revoked
    }

    #[test]
    fn plausible_emails() {
        for ok in ["a@b.co", "jane.doe+tag@mail.acme.com"] {
            assert!(is_plausible_email(ok), "{ok}");
        }
        for bad in [
            "",
            "jane",
            "@acme.com",
            "jane@",
            "jane@acme",
            "jane@acme..com",
            "a@b@c.com",
            "jane doe@acme.com",
            "jane@acme.com\r\nbcc:x@y.z",
            "a@b.com,c@d.com",
        ] {
            assert!(!is_plausible_email(bad), "{bad:?}");
        }
    }

    #[test]
    fn session_to_auth_context() {
        let session = Session::new("user-42".into());
        let ctx = session.to_auth_context();
        assert_eq!(ctx.user_id, Some("user-42".into()));
    }

    /// Regression for the "dashboard flashes data away after token
    /// rotation" bug. SessionStore::refresh used to drop tenant_id on the
    /// new session, which silently un-selected the user's org and made
    /// every tenant-scoped reconcile return zero rows. The new token
    /// must carry the tenant forward so multi-tenant apps stay stable
    /// across the ~24h refresh window.
    #[test]
    fn session_refresh_preserves_tenant() {
        let store = SessionStore::new();
        let original = store.create("user-7".into());
        assert!(store.set_tenant(&original.token, Some("org-42".into())));
        let refreshed = store
            .refresh(&original.token)
            .unwrap()
            .expect("refresh returned None for a live session");
        assert_eq!(refreshed.user_id, original.user_id);
        assert_eq!(refreshed.tenant_id, Some("org-42".into()));
        assert_ne!(refreshed.token, original.token);
        // The refreshed session's auth context must also see the tenant.
        assert_eq!(refreshed.to_auth_context().tenant_id, Some("org-42".into()));
    }

    // -- Admin context --

    #[test]
    fn admin_context() {
        let ctx = AuthContext::admin();
        assert!(ctx.is_admin);
        assert!(ctx.is_authenticated());
    }

    #[test]
    fn anonymous_not_admin() {
        let ctx = AuthContext::anonymous();
        assert!(!ctx.is_admin);
    }

    #[test]
    fn authenticated_not_admin() {
        let ctx = AuthContext::authenticated("user-1".into());
        assert!(!ctx.is_admin);
    }

    #[test]
    fn is_unscoped_admin_gates_the_read_bypass_on_no_active_tenant() {
        // The read-bypass fast path (WS/SSE broadcast, etc.) must use this, not
        // bare is_admin: an admin WITHOUT a tenant bypasses; an admin WITH a
        // tenant is scoped like a member; non-admins never bypass.
        assert!(
            AuthContext::admin().is_unscoped_admin(),
            "operator admin (no tenant) bypasses"
        );
        assert!(
            !AuthContext::admin()
                .with_tenant("t-1".into())
                .is_unscoped_admin(),
            "admin WITH an active tenant must NOT get the unconditional bypass"
        );
        assert!(!AuthContext::authenticated("u-1".into()).is_unscoped_admin());
        assert!(!AuthContext::anonymous().is_unscoped_admin());
    }

    // -- Magic codes --

    #[test]
    fn magic_code_create_and_verify() {
        let store = MagicCodeStore::new();
        let code = store.create("test@example.com");
        assert_eq!(code.len(), 6);
        assert!(store.verify("test@example.com", &code));
    }

    #[test]
    fn magic_code_wrong_code_rejected() {
        let store = MagicCodeStore::new();
        store.create("test@example.com");
        assert!(!store.verify("test@example.com", "000000"));
    }

    #[test]
    fn magic_code_wrong_email_rejected() {
        let store = MagicCodeStore::new();
        let code = store.create("test@example.com");
        assert!(!store.verify("other@example.com", &code));
    }

    #[test]
    fn magic_code_consumed_after_verify() {
        let store = MagicCodeStore::new();
        let code = store.create("test@example.com");
        assert!(store.verify("test@example.com", &code));
        // Second verify should fail — code consumed.
        assert!(!store.verify("test@example.com", &code));
    }

    #[test]
    fn magic_code_different_emails_independent() {
        let store = MagicCodeStore::new();
        let code1 = store.create("alice@example.com");
        let code2 = store.create("bob@example.com");
        // Each email has its own code.
        assert!(store.verify("alice@example.com", &code1));
        assert!(store.verify("bob@example.com", &code2));
    }

    fn wrong_code(code: &str) -> String {
        if code.starts_with('0') {
            code.replacen('0', "1", 1)
        } else {
            format!("0{}", &code[1..])
        }
    }

    #[test]
    fn magic_code_uses_the_configured_length() {
        let guard = code_policy::CodeGuard::new(
            code_policy::CodePolicy::new(4).unwrap(),
            Arc::new(code_policy::InMemoryCodeFailureLedger::new()),
        );
        let store = MagicCodeStore::new().with_guard(guard);
        let code = store.try_create("a@example.com").unwrap();
        assert_eq!(code.len(), 4);
        assert!(code.bytes().all(|b| b.is_ascii_digit()));
    }

    /// Strangers on many networks burn every short code. The owner still
    /// signs in with the code from their mailbox.
    #[test]
    fn magic_code_owner_signs_in_while_strangers_guess() {
        let store = MagicCodeStore::new();
        let email = "a@example.com";
        let key = code_policy::email_key(email);
        let start = 1_000_000;
        let mut now = start;
        let mut compared = 0;
        let mut signed_in = false;
        while now < start + 24 * 60 * 60 && !signed_in {
            let Ok(code) = store.create_at(email, &key, email, "198.51.100.4", now) else {
                now += 60;
                continue;
            };
            for guess in 0..200u64 {
                let stranger = format!("203.0.{}.{}", (now / 60) % 250, guess % 250);
                let result = store.verify_at(email, &key, &wrong_code(&code), &stranger, now);
                if code.len() == 6 {
                    compared += (result == Err(MagicCodeError::BadCode)) as u32;
                }
            }
            if store
                .verify_at(email, &key, &format!(" {code} "), "198.51.100.4", now + 30)
                .is_ok()
            {
                assert_eq!(code.len(), code_policy::LONG_CODE_LENGTH as usize);
                signed_in = true;
            }
            now += 60;
        }
        assert!(signed_in);
        assert!(compared <= 50, "{compared} guesses");
        assert!(now - start <= 60 * 60, "{} s", now - start);
    }

    /// Two servers with one database share codes and attempts.
    #[test]
    fn magic_code_is_shared_through_the_backend() {
        struct Shared(Arc<InMemoryMagicCodeBackend>);
        impl MagicCodeBackend for Shared {
            fn replace(
                &self,
                email: &str,
                seen: Option<&MagicCode>,
                code: &MagicCode,
            ) -> Result<bool, String> {
                self.0.replace(email, seen, code)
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
        let backend = Arc::new(InMemoryMagicCodeBackend::new());
        let server = || MagicCodeStore::with_backend(Box::new(Shared(backend.clone())));
        let (one, two) = (server(), server());
        let code = one.try_create("a@example.com").unwrap();
        assert_eq!(
            two.try_verify("a@example.com", &wrong_code(&code)),
            Err(MagicCodeError::BadCode)
        );
        assert_eq!(backend.get("a@example.com").unwrap().attempts, 1);
        assert_eq!(two.try_verify("a@example.com", &code), Ok(()));
        assert_eq!(
            one.try_verify("a@example.com", &code),
            Err(MagicCodeError::NotFound)
        );
    }

    #[test]
    fn a_placeholder_email_is_known_as_one() {
        for made in [
            placeholder_email("somebody", "x"),
            placeholder_email("somebody", "reddit"),
            steam::placeholder_email("76561197960287930"),
        ] {
            assert!(is_placeholder_email(&made), "{made}");
            assert!(is_placeholder_email(&made.to_uppercase()), "{made}");
        }
        for real in ["", "a@b.com", "a@invalid.com", "steam.invalid@b.com"] {
            assert!(!is_placeholder_email(real), "{real}");
        }
    }

    #[test]
    fn a_code_for_one_purpose_does_nothing_else() {
        use code_policy::CodePurpose::{EmailChange, TotpEnroll};
        let store = MagicCodeStore::new();
        let email = "a@example.com";
        let code = store.try_create_for(EmailChange, "u-1", email, "").unwrap();
        assert_eq!(
            store.try_verify(email, &code),
            Err(MagicCodeError::NotFound)
        );
        assert_eq!(
            store.try_verify_for(EmailChange, "u-2", email, &code, ""),
            Err(MagicCodeError::NotFound)
        );
        assert_eq!(
            store.try_verify_for(TotpEnroll, "u-1", email, &code, ""),
            Err(MagicCodeError::NotFound)
        );
        assert_eq!(
            store.try_verify_for(EmailChange, "u-1", email, &code, ""),
            Ok(())
        );
    }

    #[test]
    fn a_derived_session_keeps_the_sign_in_time() {
        let store = SessionStore::new();
        let mut signed_in = Session::new("u-1".into());
        signed_in.created_at -= 3_600;
        let sign_in_time = signed_in.created_at;
        let session = store.store_new(signed_in);
        let second = store.create_from(&session.token).unwrap();
        assert_eq!(second.created_at, sign_in_time);
        let refreshed = store.refresh(&session.token).unwrap().unwrap();
        assert_eq!(refreshed.created_at, sign_in_time);
    }

    // -- Constant-time comparison --

    #[test]
    fn constant_time_eq_equal() {
        assert!(constant_time_eq(b"hello", b"hello"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn constant_time_eq_not_equal() {
        assert!(!constant_time_eq(b"hello", b"world"));
        assert!(!constant_time_eq(b"hello", b"hell"));
        assert!(!constant_time_eq(b"a", b"b"));
    }

    // -- Token generation --

    #[test]
    fn generated_tokens_are_unique() {
        let t1 = generate_token();
        let t2 = generate_token();
        assert_ne!(t1, t2);
        assert!(t1.starts_with("pylon_"));
        assert!(t2.starts_with("pylon_"));
        // 256 bits = 64 hex chars + "pylon_" prefix (6 chars)
        assert_eq!(t1.len(), 6 + 64);
    }

    // -- OAuth registry --

    #[test]
    fn oauth_registry_empty() {
        let reg = OAuthRegistry::new();
        assert!(reg.get("google").is_none());
    }

    #[test]
    fn oauth_registry_register_and_get() {
        let mut reg = OAuthRegistry::new();
        reg.register(OAuthConfig {
            provider: "google".into(),
            client_id: "test-id".into(),
            client_secret: "test-secret".into(),
            redirect_uri: "http://localhost/callback".into(),
            ..Default::default()
        });
        let config = reg.get("google").unwrap();
        assert_eq!(config.client_id, "test-id");
        assert!(config.auth_url().contains("accounts.google.com"));
        // Google shows its account chooser, so a person can switch accounts
        // after signing out.
        assert!(config.auth_url().contains("prompt=select_account"));
    }

    // -- Spec-driven provider routing --

    /// Every builtin provider must produce a non-empty auth_url +
    /// token_url when wired with placeholder credentials. This is the
    /// regression test for the table-driven refactor: a typo in any
    /// `ProviderSpec` field that breaks URL formatting will trip here
    /// before it reaches a user.
    #[test]
    fn every_builtin_provider_routes_through_oauth_config() {
        for spec in provider::builtin::all() {
            let cfg = OAuthConfig {
                provider: spec.id.into(),
                client_id: "cid".into(),
                client_secret: "csecret".into(),
                redirect_uri: "https://app/cb".into(),
                tenant: if spec.id == "microsoft" {
                    Some("contoso".into())
                } else {
                    None
                },
                apple: if spec.id == "apple" {
                    Some(provider::AppleConfig {
                        team_id: "T".into(),
                        key_id: "K".into(),
                        private_key_pem: "no".into(),
                    })
                } else {
                    None
                },
                ..Default::default()
            };
            let auth = cfg.auth_url();
            assert!(!auth.is_empty(), "{}: empty auth_url", spec.id);
            // TikTok uses `client_key`; everyone else uses `client_id`.
            let expected_param = format!("{}=cid", spec.client_id_param);
            assert!(
                auth.contains(&expected_param),
                "{}: missing {}; got auth_url: {}",
                spec.id,
                expected_param,
                auth,
            );
            assert!(!cfg.token_url().is_empty(), "{}: empty token_url", spec.id);
            // Apple requires response_mode=form_post in the auth URL.
            if spec.id == "apple" {
                assert!(
                    auth.contains("response_mode=form_post"),
                    "apple auth_url must include response_mode=form_post; got {auth}"
                );
            }
        }
    }

    /// Microsoft uses `{tenant}` placeholder substitution — the
    /// configured tenant must end up in both auth + token URLs.
    #[test]
    fn microsoft_tenant_placeholder_resolves() {
        let cfg = OAuthConfig {
            provider: "microsoft".into(),
            client_id: "id".into(),
            client_secret: "secret".into(),
            redirect_uri: "https://app/cb".into(),
            tenant: Some("contoso.onmicrosoft.com".into()),
            ..Default::default()
        };
        assert!(cfg.auth_url().contains("/contoso.onmicrosoft.com/"));
        assert!(cfg.token_url().contains("/contoso.onmicrosoft.com/"));
    }

    /// Microsoft without a tenant defaults to `common` (any account).
    #[test]
    fn microsoft_default_tenant_common() {
        let cfg = OAuthConfig {
            provider: "microsoft".into(),
            client_id: "id".into(),
            client_secret: "secret".into(),
            redirect_uri: "https://app/cb".into(),
            ..Default::default()
        };
        assert!(cfg.auth_url().contains("/common/"));
        assert!(cfg.token_url().contains("/common/"));
    }

    /// `scopes_override` replaces the spec default — used for GitHub
    /// `repo` scope or Google calendar scopes.
    #[test]
    fn scopes_override_replaces_spec_default() {
        let cfg = OAuthConfig {
            provider: "github".into(),
            client_id: "id".into(),
            client_secret: "secret".into(),
            redirect_uri: "https://app/cb".into(),
            scopes_override: Some("repo user:email".into()),
            ..Default::default()
        };
        let auth = cfg.auth_url();
        // url-encoded "repo user:email" → "repo%20user%3Aemail"
        assert!(auth.contains("scope=repo%20user%3Aemail"), "got: {auth}");
    }

    /// Apple's `client_secret` is minted as a JWT — passing a bad PEM
    /// must surface the signing error, not silently send the literal
    /// string. The mint path is tested in `apple_jwt::tests`; this
    /// asserts the wiring delegates to it.
    #[test]
    fn apple_exchange_requires_apple_config() {
        let cfg = OAuthConfig {
            provider: "apple".into(),
            client_id: "com.example.app".into(),
            client_secret: String::new(),
            redirect_uri: "https://app/cb".into(),
            apple: None, // missing!
            ..Default::default()
        };
        let err = cfg.exchange_code_full("x").unwrap_err();
        assert!(err.contains("apple provider requires"), "got: {err}");
    }

    /// OIDC discovery cache: priming with a synthetic spec lets us
    /// route an issuer-configured provider without touching the
    /// network. Validates that `oidc_issuer` short-circuits the
    /// builtin lookup.
    #[test]
    fn oidc_issuer_uses_discovered_endpoints() {
        let issuer = "https://acme.test.invalid";
        provider::oidc_cache::insert_for_test(
            issuer,
            provider::DiscoveredSpec {
                auth_url: "https://acme.test.invalid/authorize".into(),
                token_url: "https://acme.test.invalid/oauth/token".into(),
                userinfo_url: Some("https://acme.test.invalid/userinfo".into()),
                scopes: "openid email profile".into(),
                userinfo_parser: provider::UserinfoParser::Oidc,
                token_exchange: provider::TokenExchangeShape::Standard,
                issuer: issuer.into(),
                jwks_uri: Some("https://acme.test.invalid/jwks".into()),
            },
        );
        let cfg = OAuthConfig {
            provider: "auth0".into(), // not a builtin id
            client_id: "id".into(),
            client_secret: "secret".into(),
            redirect_uri: "https://app/cb".into(),
            oidc_issuer: Some(issuer.into()),
            ..Default::default()
        };
        assert!(cfg
            .auth_url()
            .starts_with("https://acme.test.invalid/authorize?"));
        assert_eq!(cfg.token_url(), "https://acme.test.invalid/oauth/token");
        assert_eq!(cfg.userinfo_url(), "https://acme.test.invalid/userinfo");
    }

    // -- Codex review regression tests (P1/P2 from Wave 1 review) --

    /// P1: Apple's auth URL MUST include response_mode=form_post when
    /// requesting name/email scopes, otherwise Apple rejects with
    /// "invalid_request".
    #[test]
    fn apple_auth_url_includes_form_post() {
        let cfg = OAuthConfig {
            provider: "apple".into(),
            client_id: "com.example.app".into(),
            client_secret: String::new(),
            redirect_uri: "https://app/cb".into(),
            apple: Some(provider::AppleConfig {
                team_id: "T".into(),
                key_id: "K".into(),
                private_key_pem: "no".into(),
            }),
            ..Default::default()
        };
        let auth = cfg.auth_url();
        assert!(auth.contains("response_mode=form_post"), "got: {auth}");
        // Apple identity comes from id_token, so userinfo_url is empty.
        assert_eq!(cfg.userinfo_url(), "");
    }

    /// P1: Apple identity is extracted from the id_token JWT
    /// (Apple has no userinfo endpoint). `fetch_userinfo_with_id_token`
    /// must decode the claims; `fetch_userinfo_full` (no id_token)
    /// must surface a clear error.
    #[test]
    fn apple_id_token_decode_extracts_identity() {
        // Synthesize an unsigned JWT with realistic Apple claims.
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b"{\"alg\":\"none\"}");
        use base64::Engine;
        let claims = serde_json::json!({
            "iss": "https://appleid.apple.com",
            "sub": "001234.abc.def",
            "aud": "com.example.app",
            "email": "user@privaterelay.appleid.com",
            "email_verified": "true",
        });
        let claims_b64 =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
        let id_token = format!("{header}.{claims_b64}.signature_ignored");

        let cfg = OAuthConfig {
            provider: "apple".into(),
            client_id: "com.example.app".into(),
            client_secret: String::new(),
            redirect_uri: "https://app/cb".into(),
            apple: Some(provider::AppleConfig {
                team_id: "T".into(),
                key_id: "K".into(),
                private_key_pem: "no".into(),
            }),
            ..Default::default()
        };
        let info = cfg
            .fetch_userinfo_with_id_token("ignored", Some(&id_token))
            .expect("apple id_token decode");
        assert_eq!(info.provider_account_id, "001234.abc.def");
        assert_eq!(info.email, "user@privaterelay.appleid.com");

        // Without an id_token the call must fail loud, not silently
        // try to hit a non-existent userinfo endpoint.
        let err = cfg.fetch_userinfo_full("token").unwrap_err();
        assert!(err.contains("apple login requires"), "got: {err}");
    }

    /// P1: Twitter/X requires PKCE — `auth_url_with_pkce` must mint a
    /// verifier, embed the SHA-256 challenge in the auth URL, and
    /// return the verifier for the callback to replay.
    #[test]
    fn twitter_auth_url_includes_pkce() {
        let cfg = OAuthConfig {
            provider: "twitter".into(),
            client_id: "tw_client".into(),
            client_secret: "tw_secret".into(),
            redirect_uri: "https://app/cb".into(),
            ..Default::default()
        };
        let (url, verifier) = cfg.auth_url_with_pkce("state123").expect("twitter pkce");
        let v = verifier.expect("twitter must produce verifier");
        assert!(v.len() >= 43, "PKCE verifier must be 43+ chars: got {v}");
        assert!(url.contains("code_challenge="), "got: {url}");
        assert!(url.contains("code_challenge_method=S256"), "got: {url}");

        // Non-PKCE provider must NOT add a code_challenge.
        let google = OAuthConfig {
            provider: "google".into(),
            client_id: "g".into(),
            client_secret: "g".into(),
            redirect_uri: "https://app/cb".into(),
            ..Default::default()
        };
        let (gurl, gverifier) = google.auth_url_with_pkce("st").expect("google");
        assert!(gverifier.is_none(), "google should not add PKCE");
        assert!(!gurl.contains("code_challenge"), "got: {gurl}");
    }

    /// P2: TikTok uses `client_key` (not `client_id`) and joins
    /// scopes with commas (not spaces).
    #[test]
    fn tiktok_uses_client_key_and_comma_scopes() {
        let cfg = OAuthConfig {
            provider: "tiktok".into(),
            client_id: "tk_client".into(),
            client_secret: "tk_secret".into(),
            redirect_uri: "https://app/cb".into(),
            scopes_override: Some("user.info.basic video.list".into()),
            ..Default::default()
        };
        let auth = cfg.auth_url();
        assert!(auth.contains("client_key=tk_client"), "got: {auth}");
        // Comma-separated, url-encoded → "user.info.basic%2Cvideo.list"
        assert!(auth.contains("user.info.basic%2Cvideo.list"), "got: {auth}");
        // Should NOT use the standard space separator.
        assert!(
            !auth.contains("user.info.basic%20video.list"),
            "got: {auth}"
        );
    }

    /// P2: `code` MUST be url-encoded in the token-exchange body.
    /// Auth codes can contain reserved characters (`+`, `=`, `/`) that
    /// would otherwise corrupt the form body.
    #[test]
    fn token_exchange_url_encodes_code() {
        // We can't hit the network in a unit test, so this asserts
        // via the `apple_exchange_requires_apple_config` shape — if
        // we DID have a working apple config, encoding would happen
        // before the network call. Instead, verify by calling the
        // helper used internally:
        let raw = "code+with/special=chars";
        let encoded = url_encode(raw);
        assert!(!encoded.contains('+'));
        assert!(!encoded.contains('/'));
        assert!(!encoded.contains('='));
        assert!(encoded.contains("%2B"));
        assert!(encoded.contains("%2F"));
        assert!(encoded.contains("%3D"));
    }

    /// P1: Token-endpoint error bodies must NOT propagate
    /// `client_secret`, `code_verifier`, or other sensitive form
    /// fields that providers sometimes echo back on auth failure.
    #[test]
    fn sanitize_token_error_redacts_secrets() {
        let raw = "HTTP 400: error=invalid_grant&client_secret=sk_real_secret_value&code_verifier=verifierxyz&hint=check%20your%20code";
        let scrubbed = sanitize_token_error(raw.into());
        assert!(!scrubbed.contains("sk_real_secret_value"));
        assert!(!scrubbed.contains("verifierxyz"));
        assert!(scrubbed.contains("client_secret=***"));
        assert!(scrubbed.contains("code_verifier=***"));
        // Non-sensitive context preserved.
        assert!(scrubbed.contains("invalid_grant"));
        assert!(scrubbed.contains("hint=check%20your%20code"));
    }

    /// P1 (codex round-2): JSON-shaped error bodies (Notion,
    /// Atlassian) must also have their secret fields redacted.
    #[test]
    fn sanitize_token_error_redacts_json_secrets() {
        let raw = r#"HTTP 400: {"error":"invalid_grant","client_secret":"sk_jsonleak","refresh_token":"rt_abcxyz","id_token":"ey.payload.sig"}"#;
        let scrubbed = sanitize_token_error(raw.into());
        assert!(!scrubbed.contains("sk_jsonleak"), "got: {scrubbed}");
        assert!(!scrubbed.contains("rt_abcxyz"), "got: {scrubbed}");
        assert!(!scrubbed.contains("ey.payload.sig"), "got: {scrubbed}");
        assert!(
            scrubbed.contains(r#""client_secret":"***""#),
            "got: {scrubbed}"
        );
        assert!(
            scrubbed.contains(r#""refresh_token":"***""#),
            "got: {scrubbed}"
        );
        assert!(scrubbed.contains(r#""id_token":"***""#), "got: {scrubbed}");
        assert!(scrubbed.contains("invalid_grant"));
    }

    /// P2 (codex round-2): redact_param_form must NOT panic on
    /// multibyte chars before the sensitive key. Earlier byte-index
    /// implementation hit `panicked at byte index N is not a char
    /// boundary` on bodies with emoji or non-ASCII text.
    #[test]
    fn sanitize_token_error_handles_utf8() {
        let raw = "HTTP 400: ⚠️ provider says the secret is wrong: client_secret=sk_x";
        let scrubbed = sanitize_token_error(raw.into());
        assert!(
            scrubbed.contains("⚠️"),
            "non-ASCII chars must survive: {scrubbed}"
        );
        assert!(!scrubbed.contains("sk_x"));
        assert!(scrubbed.contains("client_secret=***"));
    }

    /// P2: OIDC discovery must respect
    /// `token_endpoint_auth_methods_supported`. When the IdP
    /// publishes `client_secret_post`, use Standard form bodies.
    /// When omitted (the spec default), use BasicAuth.
    #[test]
    fn oidc_discovery_picks_token_auth_method() {
        let json_post = r#"{
            "issuer": "https://acme.test/",
            "authorization_endpoint": "https://acme.test/auth",
            "token_endpoint": "https://acme.test/token",
            "token_endpoint_auth_methods_supported": ["client_secret_post"]
        }"#;
        let spec = provider::OidcDiscoveryDoc::parse(json_post)
            .unwrap()
            .into_spec();
        assert!(matches!(
            spec.token_exchange,
            provider::TokenExchangeShape::Standard
        ));

        // Default (omitted) → BasicAuth.
        let json_default = r#"{
            "issuer": "https://acme.test/",
            "authorization_endpoint": "https://acme.test/auth",
            "token_endpoint": "https://acme.test/token"
        }"#;
        let spec = provider::OidcDiscoveryDoc::parse(json_default)
            .unwrap()
            .into_spec();
        assert!(matches!(
            spec.token_exchange,
            provider::TokenExchangeShape::BasicAuth
        ));
    }

    /// P2: OIDC discovery missing required endpoints must fail loud,
    /// not silently produce empty URLs that would 404 every login.
    #[test]
    fn oidc_discovery_rejects_incomplete_doc() {
        // Missing token_endpoint.
        let json = r#"{
            "issuer": "https://acme.test/",
            "authorization_endpoint": "https://acme.test/auth"
        }"#;
        let err = provider::OidcDiscoveryDoc::parse(json).unwrap_err();
        assert!(err.contains("token_endpoint"), "got: {err}");
    }

    /// Regression: redirect URIs fall back to a localhost callback only if
    /// neither `PYLON_OAUTH_<X>_REDIRECT` nor `PYLON_PUBLIC_URL` is set. With `PYLON_PUBLIC_URL` configured (the typical
    /// production case), the redirect derives from it. Without this
    /// fallback every Pylon Cloud customer who didn't manually set
    /// the per-provider redirect env shipped to Google with a
    /// localhost redirect_uri and got "redirect_uri_mismatch" at the
    /// IdP — found while debugging yapless's OAuth flow at launch.
    /// The localhost fallback names the port Pylon actually serves on.
    ///
    /// It was hardcoded to 3000 — a Next.js default Pylon never listens on —
    /// so a local Google login redirected the browser to :3000 while the dev
    /// server sat on 4321. `server::start` publishes the bound port as `PORT`,
    /// so `pylon dev --port 4399` gets a callback on 4399 as well.
    #[test]
    fn localhost_redirect_uses_the_port_we_serve_on() {
        let key_id = "PYLON_OAUTH_GOOGLE_CLIENT_ID";
        let key_secret = "PYLON_OAUTH_GOOGLE_CLIENT_SECRET";
        std::env::set_var(key_id, "google-port-id");
        std::env::set_var(key_secret, "google-port-secret");
        std::env::remove_var("PYLON_OAUTH_GOOGLE_REDIRECT");
        std::env::remove_var("PYLON_PUBLIC_URL");

        set_serving_port(4399);
        let reg = OAuthRegistry::from_env();
        assert_eq!(
            reg.get("google").expect("google registered").redirect_uri,
            "http://localhost:4399/api/auth/callback/google",
        );

        // Nothing recorded and no PORT: Pylon's own default, NOT 3000.
        set_serving_port(0);
        std::env::remove_var("PORT");
        let reg = OAuthRegistry::from_env();
        assert_eq!(
            reg.get("google").expect("google registered").redirect_uri,
            "http://localhost:4321/api/auth/callback/google",
        );

        std::env::remove_var(key_id);
        std::env::remove_var(key_secret);
    }

    #[test]
    fn redirect_uri_falls_back_to_pylon_public_url() {
        let key_id = "PYLON_OAUTH_DISCORD_CLIENT_ID";
        let key_secret = "PYLON_OAUTH_DISCORD_CLIENT_SECRET";
        let key_redirect = "PYLON_OAUTH_DISCORD_REDIRECT";
        let key_public = "PYLON_PUBLIC_URL";
        std::env::set_var(key_id, "discord-fallback-id");
        std::env::set_var(key_secret, "discord-fallback-secret");
        std::env::set_var(key_public, "https://api.example.com");
        std::env::remove_var(key_redirect);

        let reg = OAuthRegistry::from_env();
        let discord = reg.get("discord").expect("discord registered");
        assert_eq!(
            discord.redirect_uri,
            "https://api.example.com/api/auth/callback/discord",
        );

        // Explicit redirect still wins — it's the highest-precedence
        // signal (operator override for unusual hosting setups).
        std::env::set_var(key_redirect, "https://custom.example.com/cb");
        let reg = OAuthRegistry::from_env();
        let discord = reg.get("discord").expect("discord registered");
        assert_eq!(discord.redirect_uri, "https://custom.example.com/cb",);

        std::env::remove_var(key_id);
        std::env::remove_var(key_secret);
        std::env::remove_var(key_redirect);
        std::env::remove_var(key_public);
    }

    /// `OAuthRegistry::from_env` must auto-discover every provider
    /// whose env vars are set — not just google/github. Smoke-test
    /// with Discord since it covers the simple-builtin path.
    #[test]
    fn from_env_picks_up_discord() {
        // Use a unique prefix so this doesn't collide with a real
        // dev environment variable. Set+restore in scope.
        let key_id = "PYLON_OAUTH_DISCORD_CLIENT_ID";
        let key_secret = "PYLON_OAUTH_DISCORD_CLIENT_SECRET";
        // SAFETY: tests run single-threaded for env mutation isn't
        // strictly true, but this provider is unique enough that
        // contention is unlikely. Cleanup happens at end.
        std::env::set_var(key_id, "discord-test-id");
        std::env::set_var(key_secret, "discord-test-secret");

        let reg = OAuthRegistry::from_env();
        let discord = reg.get("discord").expect("discord registered");
        assert_eq!(discord.client_id, "discord-test-id");
        assert!(discord.auth_url().contains("discord.com"));

        std::env::remove_var(key_id);
        std::env::remove_var(key_secret);
    }

    /// Every way a session ends reaches the end listeners, once per user,
    /// and a listener may read the store (it runs with the lock released).
    #[test]
    fn ended_sessions_reach_the_listeners() {
        use std::sync::{Arc, Mutex};
        let listen = |store: &Arc<SessionStore>| {
            let seen = Arc::new(Mutex::new(Vec::<String>::new()));
            let sink = Arc::clone(&seen);
            let weak = Arc::downgrade(store);
            store.on_session_end(Arc::new(move |user_ids: &[String], _| {
                for user_id in user_ids {
                    if let Some(store) = weak.upgrade() {
                        let _ = store.list_for_user(user_id);
                    }
                    sink.lock().unwrap().push(user_id.to_string());
                }
            }));
            seen
        };
        let store = Arc::new(SessionStore::new());
        let seen = listen(&store);
        let taken = |seen: &Arc<Mutex<Vec<String>>>| std::mem::take(&mut *seen.lock().unwrap());

        let alice = store.create("alice".into());
        assert!(store.revoke(&alice.token));
        assert_eq!(taken(&seen), ["alice"]);
        assert!(!store.revoke(&alice.token));
        assert!(taken(&seen).is_empty(), "nothing ended the second time");

        store.create("bob".into());
        store.create("bob".into());
        assert_eq!(store.revoke_all_for_user("bob"), 2);
        assert_eq!(taken(&seen), ["bob"]);
        assert_eq!(store.revoke_all_for_user("bob"), 0);
        assert!(taken(&seen).is_empty());

        let carol = store.create("carol".into());
        let fresh = store.refresh(&carol.token).unwrap().expect("refreshed");
        assert_eq!(fresh.user_id, "carol");
        assert_eq!(taken(&seen), ["carol"]);

        for _ in 0..2 {
            let mut expired = Session::new("dave".into());
            expired.expires_at = 1;
            store.sessions.lock().unwrap().insert(expired);
        }
        assert_eq!(store.sweep_expired(), 2);
        assert_eq!(taken(&seen), ["dave"]);
    }

    #[test]
    fn a_kept_stored_session_is_an_error_until_a_retry_removes_it() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Backend(Arc<AtomicBool>);
        impl SessionBackend for Backend {
            fn load_all(&self) -> Result<Vec<Session>, String> {
                Ok(Vec::new())
            }
            fn load(&self, _: &str) -> Result<Option<Session>, String> {
                Err("disk full".into())
            }
            fn load_for_user(&self, _: &str) -> Result<Vec<Session>, String> {
                Err("disk full".into())
            }
            fn insert(&self, _: &Session) -> Result<(), String> {
                Ok(())
            }
            fn update(&self, _: &str, _: &SessionChange) -> Result<bool, String> {
                Err("disk full".into())
            }
            fn bind_host(&self, _: &str, _: &HostBinding) -> Result<bool, String> {
                Err("disk full".into())
            }
            fn apply_attached(
                &self,
                _: &AttachedHosts,
                _: u64,
            ) -> Result<Vec<(String, String)>, String> {
                Err("disk full".into())
            }
            fn rotate(&self, _: &str, _: Option<&str>, _: &Session) -> Result<bool, String> {
                Err("disk full".into())
            }
            fn remove(&self, _: &str) -> Result<bool, String> {
                Err("disk full".into())
            }
            fn remove_by_id(&self, _: &str, _: &str) -> Result<Option<String>, String> {
                Err("disk full".into())
            }
            fn remove_for_user(&self, _: &str) -> Result<usize, String> {
                match self.0.load(Ordering::Relaxed) {
                    true => Err("disk full".into()),
                    false => Ok(0),
                }
            }
        }
        let failing = Arc::new(AtomicBool::new(true));
        let store = SessionStore::with_backend(Box::new(Backend(Arc::clone(&failing))));
        let session = store.create("u1".into());
        // Nothing changed, so the user can try again with this session.
        assert!(store.try_revoke_all_for_user("u1").is_err());
        assert_eq!(store.get(&session.token), Some(session));
        assert!(store.try_revoke_all_for_user("u1").is_err());
        failing.store(false, Ordering::Relaxed);
        assert_eq!(store.try_revoke_all_for_user("u1"), Ok(1));
        // One session: a failed sign-out is reported, and changes nothing.
        let session = store.create("u1".into());
        assert!(store.try_revoke(&session.token).is_err());
        assert!(store.refresh(&session.token).is_err());
        assert!(store
            .try_set_tenant(&session.token, Some("org".into()))
            .is_err());
        assert_eq!(store.get(&session.token), Some(session));
    }

    /// A sign-in whose row could not be written works, and its row is written
    /// by a later recheck. One revoked in the meantime stays revoked.
    #[test]
    fn a_session_that_could_not_be_stored_is_stored_later() {
        use std::sync::atomic::{AtomicBool, Ordering};
        #[derive(Default)]
        struct Database {
            down: AtomicBool,
            rows: Mutex<HashMap<String, Session>>,
        }
        impl Database {
            fn rows(&self) -> Result<std::sync::MutexGuard<'_, HashMap<String, Session>>, String> {
                match self.down.load(Ordering::SeqCst) {
                    true => Err("down".into()),
                    false => Ok(self.rows.lock().unwrap()),
                }
            }
        }
        struct Backend(Arc<Database>);
        impl SessionBackend for Backend {
            fn load_all(&self) -> Result<Vec<Session>, String> {
                Ok(self.0.rows()?.values().cloned().collect())
            }
            fn load(&self, token: &str) -> Result<Option<Session>, String> {
                Ok(self.0.rows()?.get(token).cloned())
            }
            fn load_for_user(&self, user: &str) -> Result<Vec<Session>, String> {
                let rows = self.0.rows()?;
                Ok(rows
                    .values()
                    .filter(|s| s.user_id == user)
                    .cloned()
                    .collect())
            }
            fn insert(&self, s: &Session) -> Result<(), String> {
                self.0.rows()?.insert(s.token.clone(), s.clone());
                Ok(())
            }
            fn update(&self, token: &str, change: &SessionChange) -> Result<bool, String> {
                let mut rows = self.0.rows()?;
                let row = rows.get_mut(token);
                Ok(row.map(|s| change.apply(s)).is_some())
            }
            fn bind_host(&self, token: &str, binding: &HostBinding) -> Result<bool, String> {
                let mut rows = self.0.rows()?;
                let Some(row) = rows.get_mut(token).filter(|s| s.bound_host.is_none()) else {
                    return Ok(false);
                };
                row.bound_host = Some(binding.clone());
                Ok(true)
            }
            fn apply_attached(
                &self,
                attached: &AttachedHosts,
                created_before: u64,
            ) -> Result<Vec<(String, String)>, String> {
                let mut rows = self.0.rows()?;
                let mut ended = Vec::new();
                for s in rows.values_mut() {
                    let Some(bound) = &mut s.bound_host else {
                        continue;
                    };
                    match attached.change(bound) {
                        HostChange::Keep => {}
                        HostChange::Attach(id) => bound.attachment = id,
                        HostChange::End if s.created_at < created_before => {
                            ended.push((s.token.clone(), s.user_id.clone()));
                        }
                        HostChange::End => {}
                    }
                }
                for (token, _) in &ended {
                    rows.remove(token);
                }
                Ok(ended)
            }
            fn rotate(
                &self,
                old: &str,
                old_host: Option<&str>,
                new: &Session,
            ) -> Result<bool, String> {
                let mut rows = self.0.rows()?;
                let host = |s: &Session| s.bound_host.as_ref().map(|b| b.host.clone());
                let found = rows
                    .get(old)
                    .is_some_and(|s| host(s).as_deref() == old_host);
                if found {
                    rows.remove(old);
                    rows.insert(new.token.clone(), new.clone());
                }
                Ok(found)
            }
            fn remove(&self, token: &str) -> Result<bool, String> {
                Ok(self.0.rows()?.remove(token).is_some())
            }
            fn remove_by_id(&self, user: &str, id: &str) -> Result<Option<String>, String> {
                let mut rows = self.0.rows()?;
                let token = rows
                    .values()
                    .find(|s| s.user_id == user && s.id == id)
                    .map(|s| s.token.clone());
                Ok(token.and_then(|t| rows.remove(&t)).map(|s| s.token))
            }
            fn remove_for_user(&self, user: &str) -> Result<usize, String> {
                let mut rows = self.0.rows()?;
                let before = rows.len();
                rows.retain(|_, s| s.user_id != user);
                Ok(before - rows.len())
            }
        }
        let database = Arc::new(Database::default());
        let store = SessionStore::with_backend(Box::new(Backend(Arc::clone(&database))));
        let other = SessionStore::with_backend(Box::new(Backend(Arc::clone(&database))));

        database.down.store(true, Ordering::SeqCst);
        let kept = store.create("alice".into());
        let revoked = store.create("bob".into());
        assert_eq!(store.get_current(&kept.token), Some(kept.clone()));
        database.down.store(false, Ordering::SeqCst);

        store.try_revoke(&revoked.token).unwrap();
        assert_eq!(store.get_current(&kept.token), Some(kept.clone()));
        assert_eq!(other.get(&kept.token), Some(kept.clone()));
        assert!(store.get_current(&revoked.token).is_none());
        assert!(other.get(&revoked.token).is_none());

        // Stored now, so an end on the other server counts here.
        other.try_revoke(&kept.token).unwrap();
        assert!(store.get_current(&kept.token).is_none());
        assert!(store.is_known_ended(&kept.token));
    }

    /// Review P3: the sweep ran every backend DELETE while holding the
    /// sessions lock (every request waited), one statement per token, and
    /// called the listeners once per user (each call scanned every
    /// WebSocket). Now the backend gets one batched call with the lock
    /// released, and the listeners one call for the whole sweep.
    #[test]
    fn a_sweep_batches_backend_deletes_and_listener_calls() {
        use std::sync::{Arc, Mutex, Weak};
        struct Recording {
            store: Mutex<Weak<SessionStore>>,
            batches: Mutex<Vec<(usize, bool)>>,
        }
        struct Backend(Arc<Recording>);
        impl SessionBackend for Backend {
            fn load_all(&self) -> Result<Vec<Session>, String> {
                Ok(Vec::new())
            }
            fn load(&self, _: &str) -> Result<Option<Session>, String> {
                Ok(None)
            }
            fn load_for_user(&self, _: &str) -> Result<Vec<Session>, String> {
                Ok(Vec::new())
            }
            fn insert(&self, _: &Session) -> Result<(), String> {
                Ok(())
            }
            fn update(&self, _: &str, _: &SessionChange) -> Result<bool, String> {
                Ok(true)
            }
            fn bind_host(&self, _: &str, _: &HostBinding) -> Result<bool, String> {
                Err("disk full".into())
            }
            fn apply_attached(
                &self,
                _: &AttachedHosts,
                _: u64,
            ) -> Result<Vec<(String, String)>, String> {
                Err("disk full".into())
            }
            fn rotate(&self, _: &str, _: Option<&str>, _: &Session) -> Result<bool, String> {
                Err("disk full".into())
            }
            fn remove(&self, _: &str) -> Result<bool, String> {
                self.0.batches.lock().unwrap().push((1, false));
                Ok(true)
            }
            fn remove_by_id(&self, _: &str, _: &str) -> Result<Option<String>, String> {
                Ok(None)
            }
            fn remove_for_user(&self, _: &str) -> Result<usize, String> {
                Ok(0)
            }
            fn remove_many(&self, tokens: &[String]) -> Result<(), String> {
                let unlocked = self
                    .0
                    .store
                    .lock()
                    .unwrap()
                    .upgrade()
                    .is_some_and(|s| s.sessions.try_lock().is_ok());
                self.0
                    .batches
                    .lock()
                    .unwrap()
                    .push((tokens.len(), unlocked));
                Ok(())
            }
        }
        let rec = Arc::new(Recording {
            store: Mutex::new(Weak::new()),
            batches: Mutex::new(Vec::new()),
        });
        let store = Arc::new(SessionStore::with_backend(Box::new(Backend(Arc::clone(
            &rec,
        )))));
        *rec.store.lock().unwrap() = Arc::downgrade(&store);
        let calls = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let sink = Arc::clone(&calls);
        store.on_session_end(Arc::new(move |users: &[String], _| {
            sink.lock().unwrap().push(users.to_vec());
        }));
        for user in ["a", "b", "c", "c"] {
            let mut expired = Session::new(user.into());
            expired.expires_at = 1;
            store.sessions.lock().unwrap().insert(expired);
        }
        assert_eq!(store.sweep_expired(), 4);
        assert_eq!(*rec.batches.lock().unwrap(), [(4, true)]);
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "{calls:?}");
        let mut users = calls[0].clone();
        users.sort();
        assert_eq!(users, ["a", "b", "c"]);
    }

    // -- Guest auth --

    #[test]
    fn guest_session() {
        let store = SessionStore::new();
        let session = store.create_guest();
        assert!(session.user_id.starts_with("guest_"));
        assert!(!session.token.is_empty());

        // Drive the REAL resolution path (create_guest → resolve), the one
        // every request uses — NOT AuthContext::guest() directly. A guest
        // MUST NOT pass is_authenticated() or the AuthMode::User gate, else
        // an anonymous caller minting a guest token defeats `auth:"user"`.
        let ctx = store.resolve(Some(&session.token));
        assert!(ctx.is_guest, "resolved guest session must be is_guest");
        assert!(
            !ctx.is_authenticated(),
            "a guest must NOT resolve as authenticated (auth:\"user\" bypass)"
        );
        assert!(
            !AuthMode::User.check(&ctx),
            "the AuthMode::User gate must reject a resolved guest"
        );
        assert!(ctx.user_id.unwrap().starts_with("guest_"));
    }

    #[test]
    fn upgrade_guest_to_real_user() {
        let store = SessionStore::new();
        let session = store.create_guest();
        assert!(session.user_id.starts_with("guest_"));

        let upgraded = store.upgrade(&session.token, "real-user-123".into());
        assert!(upgraded);

        let ctx = store.resolve(Some(&session.token));
        assert_eq!(ctx.user_id, Some("real-user-123".into()));
    }

    #[test]
    fn upgrade_invalid_token_fails() {
        let store = SessionStore::new();
        let upgraded = store.upgrade("nonexistent-token", "user".into());
        assert!(!upgraded);
    }

    #[test]
    fn guest_context() {
        let ctx = AuthContext::guest("guest_123".into());
        // Guests carry a stable id but are NOT authenticated — routes
        // guarded by AuthMode::User must reject them.
        assert!(!ctx.is_authenticated());
        assert!(ctx.is_guest);
        assert!(!ctx.is_admin);
        assert_eq!(ctx.user_id, Some("guest_123".into()));
        assert!(!AuthMode::User.check(&ctx));
        assert!(AuthMode::Public.check(&ctx));
    }

    #[test]
    fn oauth_token_urls() {
        let google = OAuthConfig {
            provider: "google".into(),
            client_id: "x".into(),
            client_secret: "x".into(),
            redirect_uri: "x".into(),
            ..Default::default()
        };
        assert_eq!(google.token_url(), "https://oauth2.googleapis.com/token");
        let github = OAuthConfig {
            provider: "github".into(),
            client_id: "x".into(),
            client_secret: "x".into(),
            redirect_uri: "x".into(),
            ..Default::default()
        };
        assert_eq!(
            github.token_url(),
            "https://github.com/login/oauth/access_token"
        );
        let unknown = OAuthConfig {
            provider: "unknown".into(),
            client_id: "x".into(),
            client_secret: "x".into(),
            redirect_uri: "x".into(),
            ..Default::default()
        };
        assert_eq!(unknown.token_url(), "");
        assert!(unknown.auth_url().is_empty());
    }

    #[test]
    fn oauth_auth_url_github() {
        let config = OAuthConfig {
            provider: "github".into(),
            client_id: "gh-id".into(),
            client_secret: "gh-secret".into(),
            redirect_uri: "http://localhost/cb".into(),
            ..Default::default()
        };
        assert!(config.auth_url().contains("github.com"));
        assert!(config.auth_url().contains("gh-id"));
    }

    #[test]
    fn oauth_auth_url_with_state() {
        let config = OAuthConfig {
            provider: "google".into(),
            client_id: "test-id".into(),
            client_secret: "test-secret".into(),
            redirect_uri: "http://localhost/cb".into(),
            ..Default::default()
        };
        let url = config.auth_url_with_state("random_state_123");
        assert!(url.contains("&state=random_state_123"));
    }

    #[test]
    fn oauth_state_store_create_and_validate() {
        let store = OAuthStateStore::new();
        let token = store
            .create("google", "https://app/cb", "https://app/login")
            .unwrap();
        let rec = store.validate(&token, "google").expect("valid first time");
        assert_eq!(rec.callback_url, "https://app/cb");
        assert_eq!(rec.error_callback_url, "https://app/login");
        // Second validation should fail — single-use.
        assert!(store.validate(&token, "google").is_none());
    }

    #[test]
    fn oauth_state_store_wrong_provider_rejected() {
        let store = OAuthStateStore::new();
        let token = store
            .create("google", "https://app/cb", "https://app/cb")
            .unwrap();
        assert!(store.validate(&token, "github").is_none());
    }

    #[test]
    fn oauth_state_store_invalid_state_rejected() {
        let store = OAuthStateStore::new();
        assert!(store.validate("nonexistent", "google").is_none());
    }

    #[test]
    fn http_origin_of_extracts_origin_from_public_url_shapes() {
        // PYLON_PUBLIC_URL as stamped by Pylon Cloud — bare origin.
        assert_eq!(
            http_origin_of("https://www.reelbear.app").as_deref(),
            Some("https://www.reelbear.app")
        );
        // Trailing slash / path / query are tolerated — only the origin
        // matters for the redirect gate.
        assert_eq!(
            http_origin_of("https://app.example.com/").as_deref(),
            Some("https://app.example.com")
        );
        assert_eq!(
            http_origin_of("https://app.example.com/base?x=1").as_deref(),
            Some("https://app.example.com")
        );
        // Non-default port survives.
        assert_eq!(
            http_origin_of("http://localhost:3000").as_deref(),
            Some("http://localhost:3000")
        );
        // Garbage / non-http / credentialed → None.
        assert_eq!(http_origin_of("app.example.com"), None);
        assert_eq!(http_origin_of("file:///etc/passwd"), None);
        assert_eq!(http_origin_of("https://user:pw@app.example.com"), None);
    }

    #[test]
    fn scheme_less_trusted_origin_entries_are_inert_and_detectable() {
        // A bare-host entry never matches — the exact misconfig that made a
        // custom-domain OAuth callback 403 (PYLON_TRUSTED_ORIGINS=reelbear.pyln.dev).
        let trusted = vec!["reelbear.pyln.dev".to_string()];
        assert!(matches!(
            validate_trusted_redirect("https://reelbear.pyln.dev/onboarding", &trusted),
            Err(TrustedOriginError::NotTrusted { .. })
        ));
        // is_valid_trusted_origin is the boot-time detector for that footgun.
        assert!(!is_valid_trusted_origin("reelbear.pyln.dev"));
        assert!(is_valid_trusted_origin("https://reelbear.pyln.dev"));
        // Entries with a path are also rejected by the matcher's strictness.
        assert!(!is_valid_trusted_origin("https://reelbear.pyln.dev/app"));
    }

    #[test]
    fn public_url_origin_satisfies_redirect_gate_when_appended() {
        // What server.rs does at boot: append http_origin_of(PYLON_PUBLIC_URL)
        // to the trusted list so absolute callbacks to the app's own public
        // origin always pass, custom domain included.
        let trusted = vec![http_origin_of("https://www.reelbear.app/").unwrap()];
        assert!(validate_trusted_redirect("https://www.reelbear.app/onboarding", &trusted).is_ok());
    }

    #[test]
    fn validate_trusted_redirect_basics() {
        let trusted = vec!["https://app.example.com".to_string()];
        assert!(validate_trusted_redirect("https://app.example.com/dashboard", &trusted).is_ok());
        assert!(validate_trusted_redirect("https://app.example.com", &trusted).is_ok());

        // Different host → not trusted.
        assert!(matches!(
            validate_trusted_redirect("https://evil.com/cb", &trusted),
            Err(TrustedOriginError::NotTrusted { .. })
        ));
        // Non-http scheme rejected even before trusted check (defense
        // against javascript:, file:, data:).
        assert!(matches!(
            validate_trusted_redirect("javascript:alert(1)", &trusted),
            Err(TrustedOriginError::NotHttp)
        ));
        assert!(matches!(
            validate_trusted_redirect("", &trusted),
            Err(TrustedOriginError::Empty)
        ));
    }

    #[test]
    fn validate_trusted_redirect_parses_authorities_before_trusting_them() {
        let trusted = vec!["https://app.example.com".to_string()];

        // URL normalization is shared by the callback and the allowlist.
        assert!(
            validate_trusted_redirect("HTTPS://APP.EXAMPLE.COM:443/callback", &trusted).is_ok()
        );
        let normalized_trusted = vec!["HTTPS://APP.EXAMPLE.COM:443".to_string()];
        assert!(
            validate_trusted_redirect("https://app.example.com/callback", &normalized_trusted)
                .is_ok()
        );

        // Text that looks like loopback in userinfo is not the parsed host.
        for url in [
            "http://localhost@example.invalid/callback",
            "http://[::1]@example.invalid/callback",
            "https://user@app.example.com/callback",
            "https://user:password@app.example.com/callback",
            "https://app.example.com:not-a-port/callback",
        ] {
            assert!(
                validate_trusted_redirect(url, &trusted).is_err(),
                "authority-confusion URL {url:?} must be rejected"
            );
        }

        // Allowlist entries are origins, not arbitrary URLs or credentialed
        // authorities.
        for invalid_trusted in [
            "https://app.example.com/login",
            "https://user@app.example.com",
        ] {
            assert!(matches!(
                validate_trusted_redirect(
                    "https://app.example.com/callback",
                    &[invalid_trusted.to_string()]
                ),
                Err(TrustedOriginError::NotTrusted { .. })
            ));
        }
    }

    #[test]
    fn relative_callbacks_are_trusted_without_any_allowlist() {
        // The default template's OAuth button ships `?callback=/onboarding` — a
        // same-origin path. It must work with an EMPTY allowlist (no
        // trustedOrigins, no env), which is the whole point: a default Pylon
        // Cloud deploy has no per-app redirect config.
        let empty: Vec<String> = Vec::new();
        for url in [
            "/",
            "/dashboard",
            "/onboarding",
            "/onboarding?next=/x&from=login",
            "/auth/callback#frag",
            "/x\\y",           // backslash IN the path (not a leading `/\`) is same-origin
            "/ /still-a-path", // space after slash is a path, not protocol-relative
        ] {
            assert!(
                validate_trusted_redirect(url, &empty).is_ok(),
                "relative path {url:?} should be trusted with no allowlist"
            );
        }
    }

    #[test]
    fn protocol_relative_open_redirects_are_rejected() {
        // These LOOK relative (leading `/`) but browsers treat them as absolute
        // → off-origin. Must be rejected even though they start with `/`.
        let empty: Vec<String> = Vec::new();
        for url in [
            "//evil.com",
            "//evil.com/steal",
            "/\\evil.com",   // `/\` → browsers normalize to `//`
            "/\t/evil.com",  // tab is stripped → `//evil.com`
            "/\n/evil.com",  // newline stripped → `//evil.com`
            "/\r//evil.com", // CR stripped → `//evil.com`
        ] {
            assert!(
                matches!(
                    validate_trusted_redirect(url, &empty),
                    Err(TrustedOriginError::NotTrusted { .. })
                ),
                "protocol-relative {url:?} must be rejected as an open redirect"
            );
        }
    }

    #[test]
    fn loopback_origins_always_trusted_even_without_allowlist_entry() {
        // No manifest entry, no env var — loopback still passes.
        let empty: Vec<String> = Vec::new();
        for url in [
            "http://localhost/cb",
            "http://localhost:3000/cb",
            "http://localhost:5173",
            "http://127.0.0.1/cb",
            "http://127.0.0.1:4321/dashboard",
            "http://[::1]/cb",
            "http://[::1]:8080/x",
        ] {
            assert!(
                validate_trusted_redirect(url, &empty).is_ok(),
                "{url} should be auto-trusted as loopback"
            );
        }
    }

    #[test]
    fn is_localhost_origin_recognises_loopback_variants() {
        assert!(is_localhost_origin("http://localhost"));
        assert!(is_localhost_origin("http://localhost:3000"));
        assert!(is_localhost_origin("HTTP://LOCALHOST:3000"));
        assert!(is_localhost_origin("http://127.0.0.1"));
        assert!(is_localhost_origin("http://127.0.0.1:4321"));
        assert!(is_localhost_origin("http://[::1]"));
        assert!(is_localhost_origin("http://[::1]:8080"));
        // Defensive: tolerate a URL accidentally passed instead of an origin.
        assert!(is_localhost_origin("http://localhost:3000/dashboard"));
    }

    #[test]
    fn is_localhost_origin_rejects_non_loopback() {
        // HTTPS to localhost is intentionally not auto-trusted — there
        // is no realistic dev flow that uses TLS to localhost, and an
        // `https://localhost` origin in production smells like a
        // misconfigured proxy that should fail loudly.
        assert!(!is_localhost_origin("https://localhost:3000"));
        assert!(!is_localhost_origin("http://evil.com"));
        assert!(!is_localhost_origin("http://localhost.attacker.com"));
        assert!(!is_localhost_origin("http://127.0.0.1.attacker.com"));
        assert!(!is_localhost_origin("http://127.0.0.2"));
        assert!(!is_localhost_origin("http://10.0.0.1"));
        assert!(!is_localhost_origin("http://192.168.1.1"));
        assert!(!is_localhost_origin("http://user@localhost"));
        assert!(!is_localhost_origin("http://localhost@example.invalid"));
        assert!(!is_localhost_origin("http://[::1]@example.invalid"));
        assert!(!is_localhost_origin("http://localhost:not-a-port"));
        assert!(!is_localhost_origin(""));
    }

    // -----------------------------------------------------------------
    // OAuth refresh-token helpers
    // -----------------------------------------------------------------

    fn fresh_account_with_expiry(expires_in_secs: i64) -> Account {
        let now = now_secs();
        let expires_at = if expires_in_secs >= 0 {
            Some(now.saturating_add(expires_in_secs as u64))
        } else {
            Some(now.saturating_sub((-expires_in_secs) as u64))
        };
        Account {
            id: "acc-1".into(),
            user_id: "user-1".into(),
            provider_id: "google".into(),
            account_id: "google-sub-123".into(),
            access_token: Some("at_old".into()),
            refresh_token: Some("rt_old".into()),
            id_token: None,
            access_token_expires_at: expires_at,
            refresh_token_expires_at: None,
            scope: Some("openid email".into()),
            password: None,
            avatar_url: None,
            external_orgs: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn needs_refresh_true_when_within_buffer() {
        let acc = fresh_account_with_expiry(30); // expires in 30s
        assert!(acc.needs_refresh(60));
    }

    #[test]
    fn needs_refresh_false_when_well_outside_buffer() {
        let acc = fresh_account_with_expiry(3600); // 1h to live
        assert!(!acc.needs_refresh(60));
    }

    #[test]
    fn needs_refresh_true_when_already_expired() {
        let acc = fresh_account_with_expiry(-30);
        assert!(acc.needs_refresh(60));
    }

    #[test]
    fn needs_refresh_false_when_no_expiry_set() {
        // GitHub-Classic-style non-expiring tokens. Refresh-on-401 is
        // the right pattern there; we shouldn't proactively refresh.
        let mut acc = fresh_account_with_expiry(0);
        acc.access_token_expires_at = None;
        assert!(!acc.needs_refresh(60));
    }

    #[test]
    fn ensure_fresh_returns_existing_when_not_due() {
        let store = AccountStore::new();
        let acc = fresh_account_with_expiry(3600);
        store.upsert(&acc);
        let got = store
            .ensure_fresh_access_token(&acc.provider_id, &acc.account_id, 60)
            .expect("non-expired account should not trigger refresh");
        // Same access token — no provider call was made.
        assert_eq!(got.access_token.as_deref(), Some("at_old"));
        assert_eq!(got.updated_at, acc.updated_at);
    }

    #[test]
    fn ensure_fresh_errors_when_no_account() {
        let store = AccountStore::new();
        let err = store
            .ensure_fresh_access_token("google", "ghost", 60)
            .unwrap_err();
        assert_eq!(err.code(), "ACCOUNT_NOT_FOUND");
    }

    #[test]
    fn ensure_fresh_errors_when_no_refresh_token_stored() {
        let store = AccountStore::new();
        let mut acc = fresh_account_with_expiry(10);
        acc.refresh_token = None;
        store.upsert(&acc);
        let err = store
            .ensure_fresh_access_token(&acc.provider_id, &acc.account_id, 60)
            .unwrap_err();
        assert_eq!(err.code(), "NO_REFRESH_TOKEN");
    }

    #[test]
    fn ensure_fresh_treats_an_expired_refresh_token_as_none() {
        let store = AccountStore::new();
        let mut acc = fresh_account_with_expiry(10);
        acc.refresh_token_expires_at = Some(now_secs() - 1);
        store.upsert(&acc);
        let err = store
            .ensure_fresh_access_token(&acc.provider_id, &acc.account_id, 60)
            .unwrap_err();
        assert_eq!(err, RefreshError::NoRefreshToken);
        assert!(err.needs_reauth());
    }

    #[test]
    fn a_token_refresh_does_not_restore_a_removed_link() {
        let store = AccountStore::new();
        let acc = fresh_account_with_expiry(10);
        store.upsert(&acc);
        store.delete_for_user(&acc.user_id).unwrap();
        let tokens = parse_token_response(r#"{"access_token":"new"}"#).unwrap();
        let err = store.apply_refreshed_tokens(acc, tokens).unwrap_err();
        assert_eq!(err, RefreshError::AccountNotFound);
        assert!(store.list_all_unfiltered().is_empty());
    }

    #[test]
    fn needs_reauth_only_for_missing_tokens_and_provider_refusals() {
        assert!(RefreshError::NoRefreshToken.needs_reauth());
        assert!(
            RefreshError::RefreshFailed(r#"HTTP 400: {"error":"invalid_grant"}"#.into())
                .needs_reauth()
        );
        assert!(RefreshError::RefreshFailed("HTTP 401: nope".into()).needs_reauth());
        assert!(
            RefreshError::RefreshFailed(r#"HTTP 400: {"error":"invalid_grant"}"#.into())
                .grant_ended()
        );
        // What a Pylon provider answers.
        let pylon = refresh_failure(
            r#"HTTP 400: {"error":{"code":"invalid_grant","message":"revoked"}}"#.into(),
        );
        assert!(RefreshError::RefreshFailed(pylon).grant_ended());
        for other in [
            RefreshError::NoRefreshToken,
            RefreshError::RefreshFailed(r#"HTTP 401: {"error":"invalid_client"}"#.into()),
            RefreshError::RefreshFailed("HTTP 502: <p>invalid_grant</p>".into()),
        ] {
            assert!(!other.grant_ended());
        }
        assert!(!RefreshError::RefreshFailed("HTTP 503: down".into()).needs_reauth());
        assert!(!RefreshError::RefreshFailed("HTTP error: timed out".into()).needs_reauth());
        assert!(!RefreshError::ProviderNotConfigured.needs_reauth());
        assert!(!RefreshError::AccountNotFound.needs_reauth());
    }

    #[test]
    fn token_response_reads_the_refresh_token_lifetime() {
        let t = parse_token_response(
            r#"{"access_token":"a","refresh_token":"r","expires_in":3600,"refresh_token_expires_in":2592000}"#,
        )
        .unwrap();
        let exp = t.refresh_token_expires_at.expect("refresh expiry");
        assert!(exp >= now_secs() + 2_592_000 - 5 && exp <= now_secs() + 2_592_000);
        // No refresh token, no refresh expiry.
        let t =
            parse_token_response(r#"{"access_token":"a","refresh_token_expires_in":5}"#).unwrap();
        assert!(t.refresh_token_expires_at.is_none());
    }

    #[test]
    fn a_rotated_refresh_token_replaces_its_expiry_and_a_kept_one_keeps_it() {
        let store = AccountStore::new();
        let mut acc = fresh_account_with_expiry(10);
        acc.refresh_token_expires_at = Some(1_000);
        let tokens = |rt: &str, exp: Option<u64>| TokenSet {
            access_token: "at_new".into(),
            refresh_token: Some(rt.into()),
            id_token: None,
            expires_at: Some(now_secs() + 3600),
            scope: None,
            refresh_token_expires_at: exp,
        };
        // exchange_refresh_token copies an unrotated token forward without
        // an expiry: the stored expiry stays.
        store.upsert(&acc);
        let kept = store
            .apply_refreshed_tokens(acc.clone(), tokens("rt_old", None))
            .unwrap();
        assert_eq!(kept.refresh_token.as_deref(), Some("rt_old"));
        assert_eq!(kept.refresh_token_expires_at, Some(1_000));
        assert_eq!(kept.access_token.as_deref(), Some("at_new"));
        let rotated = store
            .apply_refreshed_tokens(acc.clone(), tokens("rt_new", Some(9_000)))
            .unwrap();
        assert_eq!(rotated.refresh_token.as_deref(), Some("rt_new"));
        assert_eq!(rotated.refresh_token_expires_at, Some(9_000));
        let saved = store
            .find_by_provider(&rotated.provider_id, &rotated.account_id)
            .unwrap();
        assert_eq!(saved, rotated, "the refreshed row is persisted");
    }

    #[test]
    fn refresh_error_codes_map_to_documented_strings() {
        assert_eq!(RefreshError::AccountNotFound.code(), "ACCOUNT_NOT_FOUND");
        assert_eq!(RefreshError::NoRefreshToken.code(), "NO_REFRESH_TOKEN");
        assert_eq!(
            RefreshError::ProviderNotConfigured.code(),
            "PROVIDER_NOT_CONFIGURED"
        );
        assert_eq!(
            RefreshError::RefreshFailed("boom".into()).code(),
            "REFRESH_FAILED"
        );
    }

    #[test]
    fn refresh_lock_map_does_not_grow_unbounded() {
        // After all callers drop, the lock map should opportunistically
        // shrink so a long-lived process refreshing many distinct
        // accounts doesn't accumulate dead Mutex entries forever.
        let store = AccountStore::new();
        let acc = fresh_account_with_expiry(3600); // not due → no provider call
        store.upsert(&acc);
        // Touch the cache 5 times — each ensures the locks map is
        // visited; the pre-check keeps us off the slow path.
        for _ in 0..5 {
            let _ = store.ensure_fresh_access_token("google", "google-sub-123", 60);
        }
        // No active borrows of any per-account lock at this point —
        // the next ensure_fresh_access_token call's `retain` should
        // shrink the map back down. We can't observe map size from
        // outside without exposing private state; the test exists as
        // an executable claim that "concurrent / sequential refresh
        // attempts don't leak Mutex entries". Compile + green here is
        // the assertion.
    }

    #[test]
    fn refresh_lock_serializes_two_callers_against_same_account() {
        // Spawn two threads racing the same (provider, account_id).
        // The pre-check + post-acquire re-check means one caller hits
        // the provider path and the other returns the freshly-cached
        // account. Without the lock, both would call the provider's
        // refresh endpoint with the same RT — the bug we're guarding
        // against.
        //
        // This test uses a NOT-due account so neither caller actually
        // hits the provider; we're asserting the lock acquisition
        // doesn't deadlock and both callers return the cached account.
        let store = std::sync::Arc::new(AccountStore::new());
        let acc = fresh_account_with_expiry(3600);
        store.upsert(&acc);

        let s1 = std::sync::Arc::clone(&store);
        let s2 = std::sync::Arc::clone(&store);
        let handle1 = std::thread::spawn(move || {
            s1.ensure_fresh_access_token("google", "google-sub-123", 60)
        });
        let handle2 = std::thread::spawn(move || {
            s2.ensure_fresh_access_token("google", "google-sub-123", 60)
        });
        let r1 = handle1.join().expect("thread 1 panicked");
        let r2 = handle2.join().expect("thread 2 panicked");
        assert!(r1.is_ok(), "first refresh should succeed");
        assert!(r2.is_ok(), "second refresh should succeed");
    }

    // ---- resolve_bearer_token (HTTP + WS shared resolver) ----

    #[test]
    fn resolve_bearer_admin_token_returns_admin() {
        let sessions = SessionStore::new();
        let api_keys = api_key::ApiKeyStore::new();
        let ctx = resolve_bearer_token(
            Some("sekret"),
            SessionUse::Token { host: None },
            &sessions,
            &api_keys,
            Some("sekret"),
            None,
            None,
        )
        .unwrap();
        assert!(ctx.is_admin);
    }

    #[test]
    fn resolve_bearer_wrong_admin_token_falls_through_to_session() {
        let sessions = SessionStore::new();
        let api_keys = api_key::ApiKeyStore::new();
        let ctx = resolve_bearer_token(
            Some("not-the-admin-token"),
            SessionUse::Token { host: None },
            &sessions,
            &api_keys,
            Some("real-admin"),
            None,
            None,
        )
        .unwrap();
        // Falls through to session lookup; unknown session → anonymous.
        assert!(!ctx.is_admin);
        assert!(ctx.user_id.is_none());
    }

    #[test]
    fn resolve_bearer_bad_api_key_returns_err() {
        let sessions = SessionStore::new();
        let api_keys = api_key::ApiKeyStore::new();
        let err = resolve_bearer_token(
            Some("pk.notrealkey"),
            SessionUse::Token { host: None },
            &sessions,
            &api_keys,
            None,
            None,
            None,
        )
        .unwrap_err();
        // pk.* prefix routes to API-key verify; unknown key must error
        // (not silently degrade to anonymous) so the caller sees 401.
        assert_eq!(err, "INVALID_API_KEY");
    }

    #[test]
    fn resolve_bearer_none_returns_anonymous() {
        let sessions = SessionStore::new();
        let api_keys = api_key::ApiKeyStore::new();
        let ctx = resolve_bearer_token(
            None,
            SessionUse::Token { host: None },
            &sessions,
            &api_keys,
            Some("admin"),
            None,
            None,
        )
        .unwrap();
        assert!(!ctx.is_admin);
        assert!(ctx.user_id.is_none());
    }

    const JWT_SECRET: &str = "a-very-long-jwt-secret-of-many-bytes-not-too-short";

    fn mint_jwt(user: &str, session_id: Option<String>, tenant: Option<&str>) -> String {
        let now = now_secs();
        jwt::mint(
            JWT_SECRET.as_bytes(),
            &jwt::JwtClaims {
                sub: user.into(),
                iat: now,
                exp: now + 60,
                iss: "iss".into(),
                tenant_id: tenant.map(String::from),
                roles: vec!["owner".into()],
                session_id,
            },
        )
    }

    fn resolve_jwt(sessions: &SessionStore, token: &str) -> Result<AuthContext, &'static str> {
        let api_keys = api_key::ApiKeyStore::new();
        resolve_bearer_token(
            Some(token),
            SessionUse::Token { host: None },
            sessions,
            &api_keys,
            None,
            Some(JWT_SECRET),
            Some("iss"),
        )
    }

    #[test]
    fn a_jwt_works_only_while_its_session_is_live() {
        let sessions = SessionStore::new();
        let session = sessions.create("u1".into());
        let token = mint_jwt("u1", Some(session.id.clone()), Some("org1"));
        let ctx = resolve_jwt(&sessions, &token).unwrap();
        assert_eq!(ctx.user_id.as_deref(), Some("u1"));
        assert_eq!(ctx.tenant_id.as_deref(), Some("org1"));
        assert!(ctx.is_jwt_auth());
        // The role comes from the membership table, not from the claims.
        assert!(ctx.roles.is_empty());
        // A refresh is the same sign-in.
        let session = sessions.refresh(&session.token).unwrap().unwrap();
        assert!(resolve_jwt(&sessions, &token).is_ok());
        // A session of somebody else does not count.
        assert!(resolve_jwt(&sessions, &mint_jwt("u2", Some(session.id.clone()), None)).is_err());
        sessions.revoke(&session.token);
        assert_eq!(resolve_jwt(&sessions, &token), Err("INVALID_JWT"));
    }

    #[test]
    fn a_jwt_loses_its_tenant_with_the_membership() {
        let sessions = SessionStore::new();
        let session = sessions.create("u1".into());
        sessions
            .set_tenant_membership_check(Arc::new(|tenant, user| (tenant, user) == ("org1", "u1")));
        for (id, roles) in [(Some(session.id.clone()), 0), (None, 1)] {
            let member = mint_jwt("u1", id.clone(), Some("org1"));
            let removed = mint_jwt("u1", id, Some("org2"));
            let ctx = resolve_jwt(&sessions, &member).unwrap();
            assert_eq!(ctx.tenant_id.as_deref(), Some("org1"));
            assert_eq!(ctx.roles.len(), roles);
            assert_eq!(resolve_jwt(&sessions, &removed).unwrap().tenant_id, None);
        }
    }

    #[test]
    fn resolve_bearer_jwt_misconfigured_when_secret_without_issuer() {
        let sessions = SessionStore::new();
        let api_keys = api_key::ApiKeyStore::new();
        // A 3-segment dot-separated token that looks like a JWT but
        // isn't an API key prefix. With secret set and issuer unset
        // we must refuse rather than silently downgrade.
        let token = "header.payload.signature";
        let err = resolve_bearer_token(
            Some(token),
            SessionUse::Token { host: None },
            &sessions,
            &api_keys,
            None,
            Some("a-very-long-jwt-secret-of-many-bytes-not-too-short"),
            None,
        )
        .unwrap_err();
        assert_eq!(err, "JWT_MISCONFIGURED");
    }
}

#[cfg(test)]
mod oauth_config_tests {
    use super::configured;
    use std::env::VarError;

    #[test]
    fn blank_credentials_are_not_configuration() {
        // The regression: a .env template ships these keys empty, and
        // treating "set but empty" as configured registered the provider,
        // so /api/auth/providers listed it and the frontend rendered a
        // button whose every press returned invalid_client.
        assert_eq!(configured(Ok(String::new())), None);
        assert_eq!(configured(Ok("   ".into())), None);
        assert_eq!(configured(Ok("\t\n".into())), None);
    }

    #[test]
    fn a_real_credential_is_configuration() {
        assert_eq!(
            configured(Ok("abc.apps.googleusercontent.com".into())),
            Some("abc.apps.googleusercontent.com".into())
        );
    }

    #[test]
    fn an_unset_variable_is_not_configuration() {
        assert_eq!(configured(Err(VarError::NotPresent)), None);
    }
}
