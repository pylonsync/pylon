//! Deactivated accounts: refusing a sign-in, and ending what is open.
//!
//! [`pylon_auth::account_status`] refuses the stored credentials of a
//! deactivated account. The functions here give a sign-in a clear answer and
//! end the sessions, connections and grants when the account is deactivated.

use super::auth::{audit_sign_in, try_revoke_oidc_grants_for_user};
use crate::{json_error, RouterContext};
use pylon_auth::account_status::AccountStatus;
use pylon_auth::audit::AuditAction;

/// The answer for a sign-in to an account that may not be used, `None` when
/// it may.
pub(super) fn refuse_sign_in(ctx: &RouterContext, user_id: &str) -> Option<(u16, String)> {
    let (status, code, message) = refusal(ctx, user_id)?;
    Some((status, json_error(code, message)))
}

/// [`refuse_sign_in`] for a step that reports a store error.
/// `store_failure_status` has the status of both codes.
pub(super) fn ensure_active(
    ctx: &RouterContext,
    user_id: &str,
) -> Result<(), pylon_http::DataError> {
    match refusal(ctx, user_id) {
        None => Ok(()),
        Some((_, code, message)) => Err(pylon_http::DataError {
            code: code.into(),
            message: message.into(),
        }),
    }
}

/// [`refuse_sign_in`], as the parts of an answer.
pub(crate) fn refusal(
    ctx: &RouterContext,
    user_id: &str,
) -> Option<(u16, &'static str, &'static str)> {
    match ctx.session_store.account_status(user_id) {
        AccountStatus::Active => None,
        AccountStatus::Deactivated => {
            ctx.audit.log(
                audit_sign_in(ctx, AuditAction::SignInFailed)
                    .user(user_id.to_string())
                    .failed("ACCOUNT_DEACTIVATED")
                    .build(),
            );
            Some((
                403,
                "ACCOUNT_DEACTIVATED",
                "This account is deactivated. Contact your administrator.",
            ))
        }
        AccountStatus::Unknown => Some((
            503,
            pylon_auth::CREDENTIAL_CHECK_FAILED,
            "The account could not be read. Try again.",
        )),
    }
}

/// End every session, open connection, sign-in in progress and OIDC grant of
/// an account that was just deactivated. API keys, passkeys, linked accounts
/// and the password stay stored for a reactivation; none of them works until
/// then. Safe to call again after an error.
pub(super) fn end_access(ctx: &RouterContext, user_id: &str) -> Result<(), String> {
    // Every step runs, also after one that failed.
    let results = [
        ctx.session_store.end_access(user_id).map(drop),
        ctx.session_handoff.revoke_for_user(user_id).map(drop),
        ctx.verification.revoke_for_user(user_id).map(drop),
        try_revoke_oidc_grants_for_user(user_id).map(drop),
    ];
    results.into_iter().collect()
}
