//! `POST /api/auth/password/login`.

use super::account_credentials::create_session_if;
use super::auth::{audit_sign_in, complete_sign_in, store_failure, GuestMerge};
use crate::{json_error, json_error_safe, json_error_with_hint, redact_email, RouterContext};
use pylon_auth::audit::AuditAction;
use pylon_auth::known_browser;
use pylon_auth::password::{dummy_hash, verify_password};
use pylon_auth::rate_limit::{
    AuthBucket, AuthRateLimiter, PasswordAttempt, PasswordForm, RateLimitDecision,
};
use serde_json::{json, Value};

type Response = (u16, String);

pub(super) fn handle(ctx: &RouterContext, body: &str) -> Result<Response, Response> {
    let data: Value = serde_json::from_str(body).map_err(|e| {
        (
            400,
            json_error_safe(
                "INVALID_JSON",
                "Invalid request body",
                &format!("Invalid JSON: {e}"),
            ),
        )
    })?;
    let email = data
        .get("email")
        .and_then(Value::as_str)
        .map(pylon_auth::normalize_email)
        .ok_or_else(|| (400, json_error("MISSING_EMAIL", "email is required")))?;
    let password = data
        .get("password")
        .and_then(Value::as_str)
        .ok_or_else(|| (400, json_error("MISSING_PASSWORD", "password is required")))?;

    // Every attempt counts for the client address: each one costs a password
    // hash.
    let limits = AuthRateLimiter::shared();
    if let RateLimitDecision::Deny { retry_after_secs } =
        limits.check(AuthBucket::Login, ctx.peer_ip, None)
    {
        return Err(too_many(ctx, retry_after_secs));
    }
    if !pylon_auth::is_plausible_email(&email) {
        let _ = verify_password(password, dummy_hash());
        log_failure(ctx, None);
        return Err(wrong());
    }

    let row = ctx
        .store
        .lookup(&ctx.store.manifest().auth.user.entity, "email", &email)
        .map_err(|e| store_failure(&e))?;
    let text = |field: &str| {
        row.as_ref()
            .and_then(|r| r.get(field))
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
    };
    let (user_id, stored_hash) = (text("id"), text("passwordHash"));

    let known = match (user_id, stored_hash) {
        (Some(user_id), Some(hash)) => browser_id(ctx, user_id, hash),
        _ => None,
    };
    let attempt = limits
        .reserve_password(PasswordAttempt {
            form: PasswordForm::App,
            ip: ctx.peer_ip,
            account: &email,
            known_browser: known.as_deref(),
        })
        .map_err(|full| {
            tracing::warn!(
                "[auth] too many wrong passwords for {}; {} raises the limit",
                redact_email(&email),
                full.setting
            );
            too_many(ctx, full.retry_after_secs)
        })?;

    let matched = verify_password(password, stored_hash.unwrap_or_else(|| dummy_hash()));
    let (true, Some(user_id), Some(hash)) = (matched, user_id, stored_hash) else {
        attempt.keep();
        log_failure(ctx, Some(user_id.unwrap_or(&email)));
        return Err(wrong());
    };
    // The place of a correct password is given back.
    drop(attempt);

    let session =
        create_session_if(ctx, user_id, &[("passwordHash", &json!(hash))])?.ok_or_else(wrong)?;
    ctx.maybe_set_session_cookie(&session.token);
    remember_browser(ctx, user_id, hash);
    complete_sign_in(ctx, &session, "password", &[], GuestMerge::Caller);
    Ok((
        200,
        json!({
            "token": session.token,
            "user_id": user_id,
            "expires_at": session.expires_at,
        })
        .to_string(),
    ))
}

/// Give a browser that signed in with a password its
/// [`known_browser`] cookie.
pub(super) fn remember_browser(ctx: &RouterContext, user_id: &str, password_hash: &str) {
    if ctx.request_origin().is_none() {
        return;
    }
    let now = pylon_kernel::util::now_epoch_secs();
    ctx.add_response_header(
        "Set-Cookie",
        ctx.response_cookie_config().set_value_for(
            known_browser::COOKIE_NAME,
            &known_browser::mint(password_hash, user_id, now),
            Some(known_browser::LIFETIME_SECS),
        ),
    );
}

fn browser_id(ctx: &RouterContext, user_id: &str, password_hash: &str) -> Option<String> {
    let value = ctx
        .request_headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("cookie"))
        .find_map(|(_, v)| pylon_auth::extract_session_cookie(v, known_browser::COOKIE_NAME))?;
    let now = pylon_kernel::util::now_epoch_secs();
    known_browser::verify(&value, password_hash, user_id, now)
}

/// `who` is the user id, or the address when no user has it.
fn log_failure(ctx: &RouterContext, who: Option<&str>) {
    let mut event = audit_sign_in(ctx, AuditAction::SignInFailed)
        .failed("WRONG_PASSWORD")
        .meta("method", "password");
    if let Some(who) = who {
        event = event.user(who.to_string());
    }
    ctx.audit.log(event.build());
}

fn wrong() -> Response {
    (
        401,
        json_error("INVALID_CREDENTIALS", "Email or password is incorrect"),
    )
}

fn too_many(ctx: &RouterContext, retry_after_secs: u64) -> Response {
    ctx.add_response_header("Retry-After", retry_after_secs.to_string());
    (
        429,
        json_error_with_hint(
            "RATE_LIMITED",
            "Too many login attempts",
            &format!("Try again in {retry_after_secs}s"),
        ),
    )
}
