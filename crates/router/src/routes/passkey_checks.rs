//! What the passkey routes check besides the signature.

use crate::{json_error, RouterContext};
use pylon_auth::webauthn::{
    requires_user_verification, MAX_PASSKEYS_PER_USER, MAX_PASSKEY_NAME_BYTES,
};

/// The `userVerification` that the client passes to `navigator.credentials`.
/// A server does not start with a setting it cannot read, so an error counts
/// as the strict value.
pub(super) fn user_verification() -> &'static str {
    if requires_user_verification().unwrap_or(true) {
        "required"
    } else {
        "preferred"
    }
}

/// Refuse a passkey that was only touched, when the app requires more.
pub(super) fn refuse_unverified(user_verified: bool) -> Option<(u16, String)> {
    if user_verified || user_verification() == "preferred" {
        return None;
    }
    Some((
        401,
        json_error(
            "USER_VERIFICATION_REQUIRED",
            "Use a passkey that asks for a PIN, a fingerprint or your face",
        ),
    ))
}

pub(super) fn refuse_long_name(name: &str) -> Option<(u16, String)> {
    (name.len() > MAX_PASSKEY_NAME_BYTES).then(|| {
        let message = format!("Use a passkey name of at most {MAX_PASSKEY_NAME_BYTES} bytes");
        (400, json_error("INVALID_NAME", &message))
    })
}

pub(super) fn too_many() -> (u16, String) {
    let message = format!(
        "An account can have {MAX_PASSKEYS_PER_USER} passkeys. Remove one before you add another"
    );
    (409, json_error("TOO_MANY_PASSKEYS", &message))
}

pub(super) fn refuse_many_registrations(
    ctx: &RouterContext,
    user_id: &str,
) -> Option<(u16, String)> {
    super::auth::rate_limited(
        ctx,
        pylon_auth::rate_limit::AuthBucket::ChallengeIssue,
        Some(user_id),
        "Too many passkey registrations",
    )
}
