//! `POST /api/auth/session`: a session that an operator makes for a user.

use super::auth::audit;
use crate::{json_error, RouterContext};
use pylon_auth::audit::AuditAction;
use pylon_auth::session_issuer::ADMIN_TOKEN_ISSUER;
use pylon_auth::Session;

/// Create the session, record who made it, and write the audit event.
///
/// Removing an operator ends their own credentials first and the sessions
/// they made second. So the caller is checked again after the session is
/// stored: either the removal finds the new session, or this check fails.
pub(super) fn create(
    ctx: &RouterContext,
    auth_token: Option<&str>,
    host: Option<&str>,
    user_id: String,
) -> Result<Session, (u16, String)> {
    let caller = match &ctx.auth_ctx.user_id {
        _ if ctx.auth_ctx.is_admin_token() => ADMIN_TOKEN_ISSUER.to_string(),
        Some(caller) => caller.clone(),
        // Only a development server gets here.
        None => "development".to_string(),
    };
    let session = ctx
        .session_store
        .create_issued(host, user_id.clone(), caller.clone());
    if !still_signed_in(ctx, auth_token) {
        ctx.session_store
            .try_revoke(&session.token)
            .map_err(|e| super::auth::session_store_failure(&e))?;
        return Err((
            401,
            json_error("AUTH_REQUIRED", "Your access ended during the request"),
        ));
    }
    ctx.audit.log(
        audit(ctx, AuditAction::Custom("session_issued".into()))
            .user(user_id)
            .actor(caller)
            .build(),
    );
    Ok(session)
}

/// Whether the session or the API key of the caller still works. The admin
/// token and a caller without a credential have neither. A JWT names its
/// session, which a removal ends.
fn still_signed_in(ctx: &RouterContext, auth_token: Option<&str>) -> bool {
    let (Some(token), Some(user_id)) = (auth_token, &ctx.auth_ctx.user_id) else {
        return true;
    };
    if ctx.auth_ctx.is_admin_token() {
        return true;
    }
    if ctx.auth_ctx.is_api_key_auth() {
        return ctx.api_keys.verify_without_touch(token).is_ok();
    }
    ctx.auth_ctx.is_jwt_auth()
        || ctx
            .session_store
            .get_current(token)
            .is_some_and(|s| s.user_id == *user_id)
}
