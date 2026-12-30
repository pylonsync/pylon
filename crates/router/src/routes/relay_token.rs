//! What a sync-relay token may stand for.
//!
//! The relay cannot look anything up, so the token carries the caller's
//! identity. This module reads the caller's credential again right before
//! the token is minted, and limits the token to the credential's own life.

use pylon_auth::account_status::AccountStatus;
use pylon_auth::AuthContext;

use crate::{json_error, RouterContext};

/// When a token may be issued to the caller, and until when.
pub(super) struct Lifetime {
    /// Unix milliseconds before the credential was read again. The relay
    /// refuses the token when the user's access changed at or after it.
    pub issued_ms: u64,
    /// Unix seconds.
    pub expires_at: u64,
}

/// Read the caller's credential from storage and return the token's
/// lifetime: at most `ttl_secs`, and never longer than the credential. `Err`
/// is the answer to send when the credential has ended or cannot be read.
pub(super) fn lifetime(
    ctx: &RouterContext,
    auth_token: Option<&str>,
    ttl_secs: u64,
) -> Result<Lifetime, (u16, String)> {
    // The token cannot carry the scopes of an API key, and the relay keeps no
    // record of revoked keys. The caller syncs over the server's own socket,
    // which checks the key.
    if ctx.auth_ctx.is_api_key_auth() {
        return Err((
            404,
            json_error(
                "NOT_FOUND",
                "The sync relay does not accept API keys. Sync over /api/sync/ws.",
            ),
        ));
    }
    let issued_ms = now_ms();
    let ttl = ttl_secs.min(pylon_auth::relay_blob::DEFAULT_TTL_SECS);
    let mut expires_at = (issued_ms / 1000).saturating_add(ttl);
    let credential = read_credential(ctx, auth_token)?;
    if let Some(end) = credential.expires_at {
        expires_at = expires_at.min(end);
    }
    if credential.has_member_role && role_changed(ctx.orgs, ctx.auth_ctx) {
        return Err(try_again(
            "The role of this user changed during the request",
        ));
    }
    Ok(Lifetime {
        issued_ms,
        expires_at,
    })
}

#[derive(Default)]
struct Credential {
    /// Unix seconds. `None` for one that does not expire.
    expires_at: Option<u64>,
    /// The caller's roles come from the membership table. A JWT signed
    /// elsewhere brings its own.
    has_member_role: bool,
}

/// The caller's credential as it is stored now. An anonymous caller and the
/// admin token have nothing stored.
fn read_credential(
    ctx: &RouterContext,
    auth_token: Option<&str>,
) -> Result<Credential, (u16, String)> {
    let Some(user_id) = ctx.auth_ctx.user_id.as_deref() else {
        return Ok(Credential::default());
    };
    match ctx.session_store.account_status(user_id) {
        AccountStatus::Active => {}
        AccountStatus::Deactivated => return Err(ended()),
        AccountStatus::Unknown => return Err(try_again("The server could not read the account")),
    }
    let token = auth_token.unwrap_or_default();
    if ctx.auth_ctx.is_jwt {
        let secret = std::env::var("PYLON_JWT_SECRET").unwrap_or_default();
        let issuer = std::env::var("PYLON_JWT_ISSUER").ok();
        let claims = pylon_auth::jwt::verify(token, secret.as_bytes(), issuer.as_deref())
            .map_err(|_| ended())?;
        let Some(session_id) = claims.session_id else {
            return Ok(Credential {
                expires_at: Some(claims.exp),
                has_member_role: false,
            });
        };
        let session = ctx
            .session_store
            .get_by_id(user_id, &session_id)
            .and_then(|s| ctx.session_store.get_current(&s.token))
            .ok_or_else(ended)?;
        return Ok(Credential {
            expires_at: Some(earlier(claims.exp, session.expires_at)),
            has_member_role: true,
        });
    }
    let session = ctx.session_store.get_current(token).ok_or_else(ended)?;
    Ok(Credential {
        expires_at: (session.expires_at > 0).then_some(session.expires_at),
        has_member_role: true,
    })
}

/// The earlier of a JWT's expiry and its session's, where 0 means never.
fn earlier(jwt: u64, session: u64) -> u64 {
    if session == 0 {
        jwt
    } else {
        jwt.min(session)
    }
}

/// Whether the caller's org role is another one than the request resolved.
/// An admin passes every role check, whatever roles it carries.
fn role_changed(orgs: &pylon_auth::org::OrgStore, auth: &AuthContext) -> bool {
    if auth.is_admin || auth.tenant_id.is_none() {
        return false;
    }
    let mut now = auth.clone();
    now.roles.clear();
    pylon_auth::org::enrich_active_org_role(orgs, &mut now);
    now.roles != auth.roles
}

fn ended() -> (u16, String) {
    (
        401,
        json_error("SESSION_ENDED", "The sign-in for this request has ended"),
    )
}

fn try_again(message: &str) -> (u16, String) {
    (503, json_error("CREDENTIAL_CHECK_FAILED", message))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
