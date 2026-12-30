//! The mail with a password reset link.

use super::auth::{auth_link_base, guest_binding};
use crate::{LaterMail, RouterContext};
use pylon_auth::email_templates::{self, EmailTemplate};
use pylon_auth::verification::TokenKind;
use std::collections::HashMap;

/// The mail to `email` whose send [`CodeGuard::take_link_send`] recorded at
/// `now`. When it does not go out, that send is taken back, so the next
/// request sends a mail at once.
///
/// [`CodeGuard::take_link_send`]: pylon_auth::code_policy::CodeGuard::take_link_send
pub(super) fn new(ctx: &RouterContext, email: String, now: u64) -> LaterMail {
    let verification = ctx.verification.clone();
    let public_url = auth_link_base(ctx);
    // The guest that asked for the reset (GuestMerge::StartedBy).
    let guest = guest_binding(ctx);
    let guard = ctx.magic_codes.guard().clone();
    let send_key = format!("reset:{email}");
    LaterMail {
        make: Box::new(move || {
            let minted = verification.try_mint(TokenKind::PasswordReset, &email, None, guest)?;
            let url = format!("{public_url}/reset-password?token={}", minted.plaintext);
            let vars = HashMap::from([("url", url.as_str())]);
            let (subject, text) = email_templates::render(EmailTemplate::PasswordReset, &vars);
            Ok(pylon_kernel::EmailMessage::plain(&email, &subject, &text))
        }),
        failed: Box::new(move || guard.not_sent(&send_key, now)),
    }
}
