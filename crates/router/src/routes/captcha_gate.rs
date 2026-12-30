//! The CAPTCHA check of the routes that send mail or texts, or make accounts.

use crate::{json_error, RouterContext};
use pylon_auth::captcha::CaptchaConfig;

/// Refuse a request whose `captchaToken` the CAPTCHA provider does not accept.
/// Passes every request when the app has no CAPTCHA.
pub(super) fn refuse_robot(
    ctx: &RouterContext,
    data: &serde_json::Value,
    route: &str,
) -> Option<(u16, String)> {
    let captcha = match CaptchaConfig::from_env() {
        Ok(captcha) => captcha?,
        // The server does not start with such settings.
        Err(e) => {
            tracing::error!("[captcha] {route}: {e}");
            let message = "The CAPTCHA settings of the server are wrong";
            return Some((503, json_error("CAPTCHA_NOT_CONFIGURED", message)));
        }
    };
    let token = data["captchaToken"].as_str().unwrap_or_default();
    let reason = captcha.verify(token, Some(ctx.peer_ip)).err()?;
    tracing::warn!("[captcha] {route} rejected: {reason}");
    let message = "CAPTCHA verification failed";
    Some((400, json_error("CAPTCHA_FAILED", message)))
}
