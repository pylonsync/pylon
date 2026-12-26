//! The second-factor check of the OIDC provider.
//!
//! An app decides itself where it asks for a TOTP code, but `/oidc/*` are
//! Pylon's own routes, which the app's pages and policies do not cover. So a
//! user who enabled TOTP gets tokens for a client app only from a session
//! that proved a second factor ([`pylon_auth::Session::second_factor_at`])
//! or from a trusted device. Users without TOTP are not affected. Adding a
//! passkey has the same rule, because a sign-in with one counts as both factors.

use crate::{url_encode, RouterContext};
use pylon_auth::trusted_device::TRUST_COOKIE_NAME;
use pylon_http::DataError;

/// Query parameter of the `/oidc/authorize` URL a user returns to from the
/// TOTP step. When the session still has no second factor then, the client
/// gets an error; without it, a page that sends signed-in users straight back
/// would loop.
const RETURNED: &str = "pylon_step";

/// Whether `session` may get tokens for a client app, or add a passkey.
pub(super) fn passed(
    ctx: &RouterContext,
    session: &pylon_auth::Session,
) -> Result<bool, DataError> {
    if session.second_factor_at.is_some() || on_trusted_device(ctx, &session.user_id) {
        return Ok(true);
    }
    let user_entity = &ctx.store.manifest().auth.user.entity;
    let row = ctx.store.get_by_id(user_entity, &session.user_id)?;
    let totp_enabled = row
        .as_ref()
        .and_then(|r| r.get("totpVerified"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    Ok(!totp_enabled)
}

/// Whether the request carries the trusted-device cookie of this user, by the
/// rules that set `ctx.auth.isTrustedDevice`.
fn on_trusted_device(ctx: &RouterContext, user_id: &str) -> bool {
    ctx.request_headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("cookie"))
        .find_map(|(_, v)| pylon_auth::extract_session_cookie(v, TRUST_COOKIE_NAME))
        .and_then(|token| ctx.trusted_devices.find(&token))
        .is_some_and(|device| device.user_id == user_id)
}

/// Whether this authorize request comes back from the TOTP step.
pub(super) fn returned(params: &std::collections::HashMap<String, String>) -> bool {
    params.contains_key(RETURNED)
}

/// The app's sign-in page, returning to the authorize request `query`.
pub(super) fn login_url(query: &str) -> String {
    let next = format!("/oidc/authorize?{}", without_mark(query));
    with_param(&login_base(), "next", &next)
}

/// The app's page for the TOTP step, returning to the authorize request
/// `query`: `PYLON_TOTP_URL`, or the sign-in page. `step=totp` tells a sign-in
/// page to ask for the code although the user is signed in.
pub(super) fn totp_url(query: &str) -> String {
    let page = std::env::var("PYLON_TOTP_URL")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(login_base);
    let next = format!("/oidc/authorize?{}&{RETURNED}=totp", without_mark(query));
    with_param(&with_param(&page, "step", "totp"), "next", &next)
}

fn login_base() -> String {
    std::env::var("PYLON_LOGIN_URL").unwrap_or_else(|_| "/login".to_string())
}

fn without_mark(query: &str) -> String {
    query
        .trim_start_matches('?')
        .split('&')
        .filter(|pair| pair.split('=').next() != Some(RETURNED))
        .collect::<Vec<_>>()
        .join("&")
}

fn with_param(url: &str, name: &str, value: &str) -> String {
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}{name}={}", url_encode(value))
}
