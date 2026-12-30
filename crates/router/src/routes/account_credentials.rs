//! Routes that change how a user signs in: password change and reset, email
//! change, TOTP, and linked OAuth accounts.
//!
//! A route that replaces a credential writes the User row first and ends the
//! sessions second. A sign-in that read the old credential checks the row
//! again after it stored its session ([`create_session_if`]), and a route that
//! stores something for a session checks that session again after the write.
//! So nothing obtained through the old credential survives.

use super::account_status::refuse_sign_in;
use super::auth::{
    accept_invites_for_verified_email, audit, audit_sign_in, auth_link_base,
    claim_account_by_email_proof, code_refused, code_send_refused, create_session_with_device,
    lock_email_claim, merge_guest_into, pwned_password_error, rate_limited, refuse_delegated,
    request_user_agent, require_current_session, reserve_place, revoke_credentials,
    session_store_failure, stamp_user_fields, store_failure, totp_rate_limited,
    try_revoke_oidc_grants_for_user, GuestMerge,
};
use crate::{is_email_unverified, json_error, json_error_safe, redact_email, RouterContext};
use pylon_auth::audit::AuditAction;
use pylon_auth::code_policy::CodePurpose;
use pylon_auth::email_templates::{self, EmailTemplate};
use pylon_auth::rate_limit::AuthBucket;
use pylon_auth::trusted_device::{TrustedDevice, DEFAULT_TRUST_LIFETIME_SECS, TRUST_COOKIE_NAME};
use pylon_auth::verification::{TokenKind, VerificationError};
use pylon_auth::{Session, Unlink};
use pylon_http::HttpMethod;
use serde_json::{json, Value};
use std::collections::HashMap;

type Response = (u16, String);

/// How long after a sign-in a session proves the user is present, for an
/// account with nothing else to ask for.
const RECENT_SIGN_IN_SECS: u64 = 600;

const PASSWORD_CHANGED: &str =
    "The password of this account changed at the same time. Sign in again.";

pub(super) fn handle(
    ctx: &RouterContext,
    method: HttpMethod,
    url: &str,
    body: &str,
    auth_token: Option<&str>,
) -> Option<Response> {
    let answer = match (method, url) {
        (HttpMethod::Post, "/api/auth/password/change") => change_password(ctx, body, auth_token),
        (HttpMethod::Post, "/api/auth/password/reset/complete") => complete_reset(ctx, body),
        (HttpMethod::Post, "/api/auth/email/change/send-code") => {
            send_proof_code(ctx, body, auth_token, CodePurpose::EmailChange)
        }
        (HttpMethod::Post, "/api/auth/email/change/request") => {
            request_email_change(ctx, body, auth_token)
        }
        (HttpMethod::Post, "/api/auth/email/change/confirm") => {
            confirm_email_change(ctx, body, auth_token)
        }
        (HttpMethod::Post, "/api/auth/totp/enroll") => enroll_totp(ctx, body, auth_token),
        (HttpMethod::Post, "/api/auth/totp/enroll/send-code") => {
            send_proof_code(ctx, body, auth_token, CodePurpose::TotpEnroll)
        }
        (HttpMethod::Post, "/api/auth/totp/verify") => verify_totp(ctx, body, auth_token),
        (HttpMethod::Post, "/api/auth/totp/disable") => disable_totp(ctx, body),
        (HttpMethod::Get, "/api/auth/accounts") => list_accounts(ctx, auth_token),
        (HttpMethod::Delete, url) => {
            let id = url.strip_prefix("/api/auth/accounts/")?;
            unlink_account(ctx, auth_token, id)
        }
        _ => return None,
    };
    Some(answer.unwrap_or_else(|refused| refused))
}

// ─── Shared ─────────────────────────────────────────────────────────────

fn parse_body(body: &str) -> Result<Value, Response> {
    serde_json::from_str(body).map_err(|e| {
        (
            400,
            json_error_safe("INVALID_JSON", "Invalid request body", &format!("{e}")),
        )
    })
}

fn text<'a>(data: &'a Value, name: &str) -> &'a str {
    data.get(name).and_then(Value::as_str).unwrap_or("")
}

fn user_entity<'a>(ctx: &'a RouterContext) -> &'a str {
    &ctx.store.manifest().auth.user.entity
}

fn user_row(ctx: &RouterContext, user_id: &str) -> Result<Value, Response> {
    ctx.store
        .get_by_id(user_entity(ctx), user_id)
        .map_err(|e| store_failure(&e))?
        .ok_or_else(|| (401, json_error("AUTH_REQUIRED", "Login required")))
}

/// The user of a route that takes a session, not an API key or a JWT.
fn session_user(ctx: &RouterContext, refusal: &str) -> Result<String, Response> {
    let Some(user_id) = ctx.auth_ctx.user_id.clone() else {
        return Err((401, json_error("AUTH_REQUIRED", "Login required")));
    };
    match refuse_delegated(ctx, refusal) {
        Some(refused) => Err(refused),
        None => Ok(user_id),
    }
}

fn refuse(refused: Option<Response>) -> Result<(), Response> {
    refused.map_or(Ok(()), Err)
}

/// Store a session for a sign-in that relied on the values in `expected`, and
/// keep it only if the User row still has them. `None`: it does not, and the
/// session is gone. A deactivated account gets no session.
pub(super) fn create_session_if(
    ctx: &RouterContext,
    user_id: &str,
    expected: &[(&str, &Value)],
) -> Result<Option<Session>, Response> {
    refuse(refuse_sign_in(ctx, user_id))?;
    let session = create_session_with_device(ctx, user_id.to_string());
    let row = match ctx.store.get_by_id(user_entity(ctx), user_id) {
        Ok(row) => row,
        Err(e) => {
            ctx.session_store.revoke(&session.token);
            return Err(store_failure(&e));
        }
    };
    let unchanged = row.is_some_and(|row| {
        expected
            .iter()
            .all(|(name, value)| row.get(*name).unwrap_or(&Value::Null) == *value)
    });
    if unchanged {
        return Ok(Some(session));
    }
    ctx.session_store
        .try_revoke(&session.token)
        .map_err(|e| session_store_failure(&e))?;
    Ok(None)
}

/// [`create_session_if`], with a 409 when the row changed. For a sign-in with
/// something that names the account: an email address, a phone number or a
/// wallet.
pub(super) fn sign_in_if(
    ctx: &RouterContext,
    user_id: &str,
    field: &str,
    value: &Value,
) -> Result<Session, Response> {
    create_session_if(ctx, user_id, &[(field, value)])?.ok_or_else(account_changed)
}

pub(super) fn account_changed() -> Response {
    (
        409,
        json_error(
            "ACCOUNT_CHANGED",
            "The account changed at the same time. Sign in and try again.",
        ),
    )
}

/// Void the reset links, the sign-in links and the live code that were sent to
/// `email`. Returns how many links it voided.
fn void_mailed_sign_ins(ctx: &RouterContext, email: &str) -> Result<usize, String> {
    if email.is_empty() {
        return Ok(0);
    }
    ctx.magic_codes.discard(email);
    ctx.verification.revoke_for_email(email)
}

struct EndedSignIns {
    sessions: usize,
    trusted_devices: usize,
    oidc_grants: usize,
    pending_tokens: usize,
}

/// End every sign-in of a user and what is pending for them. API keys,
/// passkeys and linked accounts stay. Sessions go first, so no session can add
/// to a store that is already clear.
fn end_sign_ins(ctx: &RouterContext, user_id: &str) -> Result<EndedSignIns, String> {
    // A code issued before the sessions end must not start one after it.
    ctx.session_handoff.revoke_for_user(user_id)?;
    let sessions = ctx.session_store.try_revoke_all_for_user(user_id)?;
    ctx.session_handoff.revoke_for_user(user_id)?;
    Ok(EndedSignIns {
        sessions,
        trusted_devices: ctx.trusted_devices.revoke_all_for_user(user_id)?,
        oidc_grants: try_revoke_oidc_grants_for_user(user_id)?,
        pending_tokens: ctx.verification.revoke_for_user(user_id)?,
    })
}

/// The answer when a credential changed but others could not be removed.
fn not_finished(user_id: &str, error: &str, message: &str) -> Response {
    tracing::error!("[auth] removing the other sign-ins of user {user_id} failed: {error}");
    (503, json_error("CREDENTIAL_STORE_FAILED", message))
}

fn clear_trust_cookie(ctx: &RouterContext) {
    ctx.add_response_header(
        "Set-Cookie",
        ctx.response_cookie_config()
            .clear_value_for(TRUST_COOKIE_NAME),
    );
}

fn send_mail(
    ctx: &RouterContext,
    to: &str,
    template: EmailTemplate,
    vars: &[(&str, &str)],
    brand: Option<String>,
) -> bool {
    let mut vars: HashMap<&str, &str> = vars.iter().copied().collect();
    if let Some(name) = brand.as_deref() {
        vars.insert("app_name", name);
    }
    let (subject, text) = email_templates::render(template, &vars);
    let mail = pylon_kernel::EmailMessage::plain(to, &subject, &text).with_from_name(brand.clone());
    match ctx.email.send(&mail) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(
                "[auth] {} mail to {} failed: {e}",
                template.env_key(),
                redact_email(to)
            );
            false
        }
    }
}

// ─── Password ───────────────────────────────────────────────────────────

/// `POST /api/auth/password/change`
/// `{currentPassword, newPassword, revokeCredentials?}`
///
/// Ends the user's other sessions, trusted devices, OIDC grants, pending
/// email changes, and the reset links, sign-in links and code in their mailbox.
/// API keys, passkeys and linked accounts go only with
/// `revokeCredentials: true`; the answer says how many remain.
fn change_password(
    ctx: &RouterContext,
    body: &str,
    auth_token: Option<&str>,
) -> Result<Response, Response> {
    let user_id = session_user(ctx, "Password change requires a session, not an API key")?;
    let data = parse_body(body)?;
    let new_password = data
        .get("newPassword")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            (
                400,
                json_error("MISSING_PASSWORD", "newPassword is required"),
            )
        })?;
    let revoke_all = data.get("revokeCredentials").and_then(Value::as_bool) == Some(true);
    refuse(rate_limited(
        ctx,
        AuthBucket::Login,
        Some(&user_id),
        "Too many password attempts",
    ))?;
    let row = user_row(ctx, &user_id)?;
    let stored_hash = text(&row, "passwordHash");
    if stored_hash.is_empty() {
        return Err((
            400,
            json_error(
                "NO_PASSWORD_SET",
                "This account has no password (signed in via OAuth). Set one first.",
            ),
        ));
    }
    if !pylon_auth::password::verify_password(text(&data, "currentPassword"), stored_hash) {
        return Err((
            401,
            json_error("WRONG_PASSWORD", "Current password is incorrect"),
        ));
    }
    if let Err(e) = pylon_auth::password::validate_length(new_password) {
        return Err((400, json_error("WEAK_PASSWORD", &e.to_string())));
    }
    refuse(pwned_password_error(new_password))?;
    let new_hash = json!(pylon_auth::password::hash_password(new_password));
    // The checks above take a while. The session must still be live, and
    // the password must still be the one that was verified: a reset or an
    // email proof in between replaced or removed it.
    require_current_session(ctx, auth_token, "Password change requires a session")?;
    let conflict = || (409, json_error("PASSWORD_CHANGED", PASSWORD_CHANGED));
    match ctx.store.update_if_matches(
        user_entity(ctx),
        &user_id,
        &json!({ "passwordHash": stored_hash }),
        &json!({ "passwordHash": new_hash }),
    ) {
        Ok(true) => {}
        Ok(false) => return Err(conflict()),
        Err(e) => return Err(store_failure(&e)),
    }
    const NOT_FINISHED: &str =
        "The password changed, but other sign-ins may still work. Sign in with the new password and change it again.";
    let ended =
        end_sign_ins(ctx, &user_id).map_err(|e| not_finished(&user_id, &e, NOT_FINISHED))?;
    let voided_links = void_mailed_sign_ins(ctx, text(&row, "email"))
        .map_err(|e| not_finished(&user_id, &e, NOT_FINISHED))?;
    let mut removed = Default::default();
    if revoke_all {
        removed = revoke_credentials(ctx, &user_id, None)
            .map_err(|e| not_finished(&user_id, &e.message, NOT_FINISHED))?;
    }
    let Some(session) = create_session_if(ctx, &user_id, &[("passwordHash", &new_hash)])? else {
        return Err(conflict());
    };
    ctx.maybe_set_session_cookie(&session.token);
    clear_trust_cookie(ctx);
    let sessions = ended.sessions + removed.sessions;
    let oidc_grants = ended.oidc_grants + removed.oidc_grants;
    ctx.audit.log(
        audit(ctx, AuditAction::PasswordChange)
            .user(user_id.clone())
            .meta("revoked_sessions", sessions.to_string())
            .meta("revoked_api_keys", removed.api_keys.to_string())
            .meta("revoked_passkeys", removed.passkeys.to_string())
            .meta("unlinked_accounts", removed.accounts.to_string())
            .build(),
    );
    // `null` when the store does not answer.
    let remaining_api_keys = ctx.api_keys.list_for_user(&user_id).ok().map(|k| k.len());
    Ok((
        200,
        json!({
            "changed": true,
            "revoked_sessions": sessions,
            "revoked_oidc_grants": oidc_grants,
            "revoked_trusted_devices": ended.trusted_devices + removed.trusted_devices,
            "revoked_api_keys": removed.api_keys,
            "revoked_passkeys": removed.passkeys,
            "unlinked_accounts": removed.accounts,
            "removed_connections": removed.connections,
            "revoked_pending_tokens": ended.pending_tokens + removed.pending_tokens + voided_links,
            "remaining_api_keys": remaining_api_keys,
            "remaining_passkeys": ctx.passkeys.list_for_user(&user_id).len(),
            "remaining_accounts": linked_accounts(ctx, &user_id).len(),
            "token": session.token,
            "user_id": user_id,
            "expires_at": session.expires_at,
        })
        .to_string(),
    ))
}

/// `POST /api/auth/password/reset/complete` `{token, newPassword}`
///
/// Account recovery: every credential somebody else may have added goes, and
/// only the new password and the inbox sign in.
fn complete_reset(ctx: &RouterContext, body: &str) -> Result<Response, Response> {
    let data = parse_body(body)?;
    let token = text(&data, "token");
    let new_password = text(&data, "newPassword");
    if token.is_empty() || new_password.is_empty() {
        return Err((
            400,
            json_error("MISSING_FIELD", "token + newPassword required"),
        ));
    }
    if let Err(e) = pylon_auth::password::validate_length(new_password) {
        return Err((400, json_error("WEAK_PASSWORD", &e.to_string())));
    }
    let invalid = |e: VerificationError| (401, json_error("INVALID_TOKEN", &e.to_string()));
    let gone = || {
        (
            404,
            json_error("USER_NOT_FOUND", "Account no longer exists"),
        )
    };
    let entity = user_entity(ctx);
    let account = |email: &str| {
        ctx.store
            .lookup(entity, "email", email)
            .map_err(|e| store_failure(&e))?
            .ok_or_else(gone)
    };
    // Anyone can send a made-up token. It must not cost a password hash.
    let mailed = ctx
        .verification
        .check(token, TokenKind::PasswordReset)
        .map_err(invalid)?;
    // A deactivated account keeps the token and everything it signs in with,
    // for a reactivation.
    refuse(refuse_sign_in(ctx, text(&account(&mailed.email)?, "id")))?;
    refuse(pwned_password_error(new_password))?;
    let new_hash = json!(pylon_auth::password::hash_password(new_password));
    // Again: a deactivation can come while the password is checked and
    // hashed. The update below refuses one that comes later.
    let row = account(&mailed.email)?;
    let user_id = text(&row, "id").to_string();
    refuse(refuse_sign_in(ctx, &user_id))?;
    if row["scimActive"] == false {
        return Err(account_changed());
    }
    let consumed = ctx
        .verification
        .consume(token, TokenKind::PasswordReset)
        .map_err(invalid)?;
    let claimed = claim_account_by_email_proof(ctx, &row).map_err(|e| store_failure(&e))?;

    let recovery = lock_email_claim(&user_id);
    // The address in the condition: an email change that finished in between
    // moved the account to another inbox. The same for a deactivation.
    let mut expected = json!({ "email": row["email"] });
    if let Some(active) = row.get("scimActive") {
        expected["scimActive"] = active.clone();
    }
    match ctx.store.update_if_matches(
        entity,
        &user_id,
        &expected,
        &json!({ "passwordHash": new_hash }),
    ) {
        Ok(true) => {}
        Ok(false) => {
            refuse(refuse_sign_in(ctx, &user_id))?;
            return Err(gone());
        }
        Err(e) => return Err(store_failure(&e)),
    }
    const NOT_FINISHED: &str =
        "The password changed, but other sign-ins may still work. Request a new reset link and try again.";
    let removed = revoke_credentials(ctx, &user_id, None)
        .map_err(|e| not_finished(&user_id, &e.message, NOT_FINISHED))?;
    let voided_links = void_mailed_sign_ins(ctx, &consumed.email)
        .map_err(|e| not_finished(&user_id, &e, NOT_FINISHED))?;
    let session = create_session_if(
        ctx,
        &user_id,
        &[("passwordHash", &new_hash), ("email", &row["email"])],
    )?
    .ok_or_else(|| (409, json_error("PASSWORD_CHANGED", PASSWORD_CHANGED)))?;
    drop(recovery);

    accept_invites_for_verified_email(ctx, &user_id, &consumed.email);
    ctx.maybe_set_session_cookie(&session.token);
    clear_trust_cookie(ctx);
    merge_guest_into(
        ctx,
        &session,
        GuestMerge::StartedBy(consumed.payload.as_deref()),
    );
    let sessions = claimed.sessions + removed.sessions;
    let oidc_grants = claimed.oidc_grants + removed.oidc_grants;
    let trusted_devices = claimed.trusted_devices + removed.trusted_devices;
    let api_keys = claimed.api_keys + removed.api_keys;
    let passkeys = claimed.passkeys + removed.passkeys;
    let accounts = claimed.accounts + removed.accounts;
    let connections = claimed.connections + removed.connections;
    let pending = claimed.pending_tokens + removed.pending_tokens + voided_links;
    ctx.audit.log(
        audit_sign_in(ctx, AuditAction::PasswordReset)
            .user(user_id.clone())
            .actor(user_id.clone())
            .meta("revoked_sessions", sessions.to_string())
            .meta("revoked_oidc_grants", oidc_grants.to_string())
            .meta("revoked_trusted_devices", trusted_devices.to_string())
            .meta("revoked_api_keys", api_keys.to_string())
            .meta("revoked_passkeys", passkeys.to_string())
            .meta("unlinked_accounts", accounts.to_string())
            .meta("removed_connections", connections.to_string())
            .build(),
    );
    Ok((
        200,
        json!({
            "reset": true,
            "revoked_sessions": sessions,
            "revoked_oidc_grants": oidc_grants,
            "revoked_trusted_devices": trusted_devices,
            "revoked_api_keys": api_keys,
            "revoked_passkeys": passkeys,
            "unlinked_accounts": accounts,
            "removed_connections": connections,
            "revoked_pending_tokens": pending,
            "token": session.token,
            "user_id": user_id,
            "expires_at": session.expires_at,
        })
        .to_string(),
    ))
}

// ─── Fresh proof ────────────────────────────────────────────────────────

/// What a user must show, next to the session, to change the email address or
/// to turn TOTP on. A stolen session alone must not do either.
#[derive(Clone, Copy, PartialEq)]
enum FreshProof {
    Totp,
    Password,
    EmailCode,
    RecentSignIn,
}

impl FreshProof {
    /// The strongest proof the account can give.
    fn of(ctx: &RouterContext, row: &Value) -> Self {
        if totp_enabled(row) {
            Self::Totp
        } else if !text(row, "passwordHash").is_empty() {
            Self::Password
        } else if inbox_is_proven(ctx, row) {
            Self::EmailCode
        } else {
            Self::RecentSignIn
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Totp => "totp",
            Self::Password => "password",
            Self::EmailCode => "email_code",
            Self::RecentSignIn => "recent_sign_in",
        }
    }

    /// The body field that carries it.
    fn field(self) -> Option<&'static str> {
        match self {
            Self::Totp => Some("code"),
            Self::Password => Some("currentPassword"),
            Self::EmailCode => Some("emailCode"),
            Self::RecentSignIn => None,
        }
    }

    fn required(self, purpose: CodePurpose) -> Response {
        let step = match self {
            Self::Totp => "Enter a code from your authenticator app",
            Self::Password => "Enter your current password",
            Self::EmailCode => "Enter the code sent to your current email address",
            Self::RecentSignIn => "Sign in again",
        };
        let action = match purpose {
            CodePurpose::EmailChange => "change the email address",
            CodePurpose::TotpEnroll => "add an authenticator app",
        };
        self.refused(401, "PROOF_REQUIRED", &format!("{step} to {action}."))
    }

    fn refused(self, status: u16, code: &str, message: &str) -> Response {
        self.with_method((status, json_error(code, message)))
    }

    /// Add `method` to an error answer.
    fn with_method(self, (status, body): Response) -> Response {
        let mut value: Value = serde_json::from_str(&body).unwrap_or_default();
        value["error"]["method"] = json!(self.name());
        (status, value.to_string())
    }
}

/// Whether the address on the row has been proven. An app without an
/// `emailVerified` field cannot tell, and its address counts. A placeholder
/// address never does.
fn inbox_is_proven(ctx: &RouterContext, row: &Value) -> bool {
    let email = text(row, "email");
    if email.is_empty() || pylon_auth::is_placeholder_email(email) {
        return false;
    }
    let tracks_proof = ctx
        .store
        .manifest()
        .entities
        .iter()
        .filter(|e| e.name == user_entity(ctx))
        .any(|e| e.fields.iter().any(|f| f.name == "emailVerified"));
    !tracks_proof || !is_email_unverified(row)
}

/// Check the proof in `data`. A single-use proof is used up.
fn check_proof(
    ctx: &RouterContext,
    purpose: CodePurpose,
    session: &Session,
    row: &Value,
    data: &Value,
) -> Result<(), Response> {
    let method = FreshProof::of(ctx, row);
    let Some(field) = method.field() else {
        let age = crate::org_resync::now_secs().saturating_sub(session.created_at);
        return if age <= RECENT_SIGN_IN_SECS {
            Ok(())
        } else {
            Err(method.required(purpose))
        };
    };
    let given = match method {
        // A password may start or end with a space.
        FreshProof::Password => text(data, field),
        _ => text(data, field).trim(),
    };
    if given.is_empty() {
        return Err(method.required(purpose));
    }
    let user_id = session.user_id.as_str();
    refuse(rate_limited(
        ctx,
        AuthBucket::Login,
        Some(user_id),
        "Too many attempts",
    ))
    .map_err(|refused| method.with_method(refused))?;
    match method {
        FreshProof::Totp => {
            let accepted = accept_totp_code(ctx, user_id, &totp_secret(row)?, given)
                .map_err(|refused| method.with_method(refused))?
                || use_backup_code(ctx, user_id, row, given)?;
            if !accepted {
                return Err(method.refused(401, "INVALID_TOTP_CODE", "Wrong code"));
            }
        }
        FreshProof::Password => {
            if !pylon_auth::password::verify_password(given, text(row, "passwordHash")) {
                return Err(method.refused(401, "WRONG_PASSWORD", "Current password is incorrect"));
            }
        }
        FreshProof::EmailCode => ctx
            .magic_codes
            .try_verify_for(purpose, user_id, text(row, "email"), given, ctx.peer_ip)
            .map_err(|e| method.with_method(code_refused(e)))?,
        FreshProof::RecentSignIn => {}
    }
    Ok(())
}

/// `POST /api/auth/email/change/send-code` and
/// `POST /api/auth/totp/enroll/send-code` `{emailBrand?}`
///
/// Sends the `emailCode` for `purpose` to the CURRENT address.
fn send_proof_code(
    ctx: &RouterContext,
    body: &str,
    auth_token: Option<&str>,
    purpose: CodePurpose,
) -> Result<Response, Response> {
    let session = require_current_session(ctx, auth_token, "This code requires a session")?;
    let row = user_row(ctx, &session.user_id)?;
    let method = FreshProof::of(ctx, &row);
    if method != FreshProof::EmailCode {
        return Err(method.refused(
            400,
            "EMAIL_CODE_NOT_ACCEPTED",
            "This account confirms the change in another way.",
        ));
    }
    refuse(rate_limited(
        ctx,
        AuthBucket::Send,
        Some(&session.user_id),
        "Too many code requests",
    ))?;
    let email = text(&row, "email");
    let code = ctx
        .magic_codes
        .try_create_for(purpose, &session.user_id, email, ctx.peer_ip)
        .map_err(|e| code_send_refused(ctx, e, "A code was requested too recently."))?;
    let brand = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|data| email_templates::brand_from_body(&data));
    let template = match purpose {
        CodePurpose::EmailChange => EmailTemplate::EmailChangeCode,
        CodePurpose::TotpEnroll => EmailTemplate::TotpEnrollCode,
    };
    let sent = send_mail(ctx, email, template, &[("code", &code)], brand);
    if !sent && !ctx.is_dev {
        return Err((
            500,
            json_error("EMAIL_SEND_FAILED", "Could not send the code"),
        ));
    }
    let mut answer = json!({ "sent": true, "email": email, "codeLength": code.len() });
    if ctx.is_dev {
        answer["dev_code"] = json!(code);
    }
    Ok((200, answer.to_string()))
}

// ─── Email change ───────────────────────────────────────────────────────

/// `POST /api/auth/email/change/request`
/// `{newEmail, code? | currentPassword? | emailCode?}`
///
/// Sends a link to the new address. Nothing changes until the user opens it
/// while signed in. Without the proof the account needs
/// ([`FreshProof`]) the answer is 401 `PROOF_REQUIRED`.
fn request_email_change(
    ctx: &RouterContext,
    body: &str,
    auth_token: Option<&str>,
) -> Result<Response, Response> {
    const SESSION: &str = "Email change requires a session";
    let session = require_current_session(ctx, auth_token, SESSION)?;
    let user_id = session.user_id.as_str();
    let data = parse_body(body)?;
    let new_email = pylon_auth::normalize_email(text(&data, "newEmail"));
    if !pylon_auth::is_plausible_email(&new_email) {
        return Err((400, json_error("INVALID_EMAIL", "valid newEmail required")));
    }
    let row = user_row(ctx, user_id)?;
    // Before the proof, because the proof can use up a code. A request without
    // a good proof sends no mail and gives the place back.
    let send = reserve_place(
        ctx,
        AuthBucket::Send,
        Some(user_id),
        "Too many email-change requests",
    )?;
    check_proof(ctx, CodePurpose::EmailChange, &session, &row, &data)?;
    send.keep();
    let accepted = (200, json!({ "sent": true }).to_string());
    // The answer does not tell that the address belongs to somebody else, and
    // takes about as long.
    match ctx.store.lookup(user_entity(ctx), "email", &new_email) {
        Ok(None) => {}
        Ok(Some(_)) => {
            std::thread::sleep(std::time::Duration::from_millis(50));
            return Ok(accepted);
        }
        Err(e) => return Err(store_failure(&e)),
    }
    let storage = |e: String| {
        tracing::error!("[auth] email change of user {user_id}: {e}");
        (
            503,
            json_error(
                "EMAIL_CHANGE_FAILED",
                "Could not start the email change. Try again.",
            ),
        )
    };
    // Only the last request counts.
    let minted = ctx
        .verification
        .mint_only(
            TokenKind::EmailChange,
            &new_email,
            user_id,
            Some(new_email.clone()),
        )
        .map_err(storage)?;
    // Whatever ended the session also voided the pending changes, maybe before
    // this one was stored. A later one, from another session, stays.
    if let Err(refused) = require_current_session(ctx, auth_token, SESSION) {
        ctx.verification.discard_minted(&minted).map_err(storage)?;
        return Err(refused);
    }
    let confirm_url = format!(
        "{}/email-change/confirm?token={}",
        auth_link_base(ctx),
        minted.plaintext
    );
    let account = match text(&row, "email") {
        email if email.is_empty() || pylon_auth::is_placeholder_email(email) => {
            "without an email address"
        }
        email => email,
    };
    send_mail(
        ctx,
        &new_email,
        EmailTemplate::EmailChangeConfirm,
        &[("url", &confirm_url), ("account", account)],
        None,
    );
    Ok(accepted)
}

/// `POST /api/auth/email/change/confirm` `{token}`
///
/// Opening the link proves the new inbox, and the session proves the account.
/// Ends the user's other sign-ins and tells the old address.
fn confirm_email_change(
    ctx: &RouterContext,
    body: &str,
    auth_token: Option<&str>,
) -> Result<Response, Response> {
    const SESSION: &str =
        "Sign in to the account that asked for the email change, then open the link again.";
    let session = require_current_session(ctx, auth_token, SESSION)?;
    let data = parse_body(body)?;
    let token = text(&data, "token");
    if token.is_empty() {
        return Err((400, json_error("MISSING_TOKEN", "token required")));
    }
    let user_id = session.user_id.as_str();
    let change = lock_email_claim(user_id);
    let consumed = ctx
        .verification
        .consume_for_user(token, TokenKind::EmailChange, user_id)
        .map_err(|e| match e {
            VerificationError::WrongUser => (
                403,
                json_error(
                    "WRONG_ACCOUNT",
                    "Another account asked for this email change. Sign in to that account, then open the link again.",
                ),
            ),
            e => (401, json_error("INVALID_TOKEN", &e.to_string())),
        })?;
    let new_email = consumed.payload.filter(|e| !e.is_empty()).ok_or_else(|| {
        (
            400,
            json_error("INVALID_TOKEN", "token has no embedded user/email"),
        )
    })?;
    let gone = || {
        (
            404,
            json_error("USER_NOT_FOUND", "Account no longer exists"),
        )
    };
    let entity = user_entity(ctx);
    let row = ctx
        .store
        .get_by_id(entity, user_id)
        .map_err(|e| store_failure(&e))?
        .ok_or_else(gone)?;
    let old_email = row.get("email").cloned().unwrap_or(Value::Null);
    let updated = ctx
        .store
        .update_if_matches(
            entity,
            user_id,
            &json!({ "email": old_email }),
            &stamp_user_fields(
                ctx,
                json!({ "email": new_email, "emailVerified": pylon_kernel::util::now_iso() }),
            ),
        )
        .map_err(|e| (400, json_error(&e.code, &e.message)))?;
    if !updated {
        return Err(account_changed());
    }
    // A password reset on another server may have ended this session before
    // the write. The account then goes back to the address that was reset.
    if let Err(refused) = require_current_session(ctx, auth_token, SESSION) {
        let mut undo = json!({ "email": old_email });
        if let Some(verified) = row.get("emailVerified") {
            undo["emailVerified"] = verified.clone();
        }
        ctx.store
            .update_if_matches(entity, user_id, &json!({ "email": new_email }), &undo)
            .map_err(|e| store_failure(&e))?;
        return Err(refused);
    }
    let old_address = old_email.as_str().unwrap_or("");
    end_sign_ins(ctx, user_id)
        .and_then(|_| void_mailed_sign_ins(ctx, old_address))
        .map_err(|e| {
            not_finished(
                user_id,
                &e,
                "The email address changed, but other sessions may still work. Sign in and end your other sessions.",
            )
        })?;
    let new_email_value = json!(new_email);
    let password_hash = row.get("passwordHash").unwrap_or(&Value::Null);
    let session = create_session_if(
        ctx,
        user_id,
        &[("email", &new_email_value), ("passwordHash", password_hash)],
    )?
    .ok_or_else(account_changed)?;
    drop(change);

    accept_invites_for_verified_email(ctx, user_id, &new_email);
    ctx.maybe_set_session_cookie(&session.token);
    clear_trust_cookie(ctx);
    if !old_address.is_empty()
        && !pylon_auth::is_placeholder_email(old_address)
        && old_address != new_email
    {
        send_mail(
            ctx,
            old_address,
            EmailTemplate::EmailChanged,
            &[("new_email", &redact_email(&new_email))],
            None,
        );
    }
    ctx.audit.log(
        audit(ctx, AuditAction::EmailChange)
            .user(user_id.to_string())
            .build(),
    );
    Ok((
        200,
        json!({
            "changed": true, "email": new_email,
            "token": session.token, "user_id": user_id, "expires_at": session.expires_at,
        })
        .to_string(),
    ))
}

// ─── TOTP (RFC 6238 — 6-digit, 30-second, HMAC-SHA1) ────────────────────
//
// Pylon does not ask for a code at sign-in; an app checks
// `User.totpVerified` itself and calls /totp/verify.

fn totp_enabled(row: &Value) -> bool {
    row.get("totpVerified").and_then(Value::as_bool) == Some(true)
}

fn unsealed_secret(blob: &str) -> Result<Vec<u8>, Response> {
    pylon_auth::totp::unseal_secret(blob)
        .ok()
        .and_then(|b32| pylon_auth::totp::base32_decode(&b32).ok())
        .filter(|secret| !secret.is_empty())
        .ok_or_else(|| {
            (
                500,
                json_error(
                    "TOTP_BAD_SECRET",
                    "Stored secret is corrupt or PYLON_TOTP_ENCRYPTION_KEY missing",
                ),
            )
        })
}

fn totp_secret(row: &Value) -> Result<Vec<u8>, Response> {
    unsealed_secret(text(row, "totpSecret"))
}

/// Check a TOTP code of `secret` and use it up. `false`: wrong. A code works
/// once for everything together, so somebody who saw the user type it cannot
/// send it again.
pub(super) fn accept_totp_code(
    ctx: &RouterContext,
    user_id: &str,
    secret: &[u8],
    code: &str,
) -> Result<bool, Response> {
    use pylon_auth::totp;
    let now = crate::org_resync::now_secs();
    let Some(step) = totp::matched_step(secret, code, now, 1) else {
        return Ok(false);
    };
    let key = totp::used_step_key(user_id, secret, step);
    match ctx.magic_codes.guard().use_once(&key, now) {
        Ok(true) => Ok(true),
        Ok(false) => Err((
            401,
            json_error(
                "INVALID_TOTP_CODE",
                "This code was used already. Wait for the next code in your authenticator app.",
            ),
        )),
        Err(e) => {
            tracing::error!("[auth] recording a used TOTP code failed: {e}");
            Err((
                503,
                json_error("TOTP_VERIFY_FAILED", "Could not check the code. Try again."),
            ))
        }
    }
}

/// End the trust of every browser that passed an authenticator that is gone.
fn forget_trusted_devices(ctx: &RouterContext, user_id: &str) -> Result<(), Response> {
    ctx.trusted_devices
        .revoke_all_for_user(user_id)
        .map_err(|e| {
            not_finished(
                user_id,
                &e,
                "The authenticator app changed, but trusted browsers may still skip the code. Remove your trusted devices.",
            )
        })?;
    clear_trust_cookie(ctx);
    Ok(())
}

/// The answer when the secret or the backup codes changed between the check
/// and the write.
fn totp_race(message: &str) -> Response {
    (409, json_error("TOTP_RACE", message))
}

/// Use up the backup code `code`. `false`: it is not one of the user's.
fn use_backup_code(
    ctx: &RouterContext,
    user_id: &str,
    row: &Value,
    code: &str,
) -> Result<bool, Response> {
    use sha2::{Digest, Sha256};
    let Some(stored) = row.get("totpBackupCodes").and_then(Value::as_array) else {
        return Ok(false);
    };
    let hash = format!("{:x}", Sha256::digest(code.as_bytes()));
    let matches = |stored: &&Value| {
        stored
            .as_str()
            .is_some_and(|s| pylon_auth::constant_time_eq(s.as_bytes(), hash.as_bytes()))
    };
    if !stored.iter().any(|s| matches(&s)) {
        return Ok(false);
    }
    let kept: Vec<_> = stored.iter().filter(|s| !matches(s)).collect();
    // The secret and the codes must still be the ones that were checked, so a
    // code works once.
    match ctx.store.update_if_matches(
        user_entity(ctx),
        user_id,
        &json!({ "totpSecret": row["totpSecret"], "totpBackupCodes": stored }),
        &json!({ "totpBackupCodes": kept }),
    ) {
        Ok(true) => Ok(true),
        Ok(false) => Err(totp_race("Backup codes changed. Try an unused code again.")),
        Err(_) => Err((
            500,
            json_error("TOTP_CONSUME_FAILED", "Could not consume backup code"),
        )),
    }
}

/// The TOTP fields of a user with `secret` (null for none), not confirmed yet.
/// Backup codes belong to one enrollment, so they go with the old secret.
fn totp_fields(ctx: &RouterContext, secret: Value) -> Value {
    let mut fields = json!({ "totpSecret": secret, "totpVerified": false });
    let has_codes = ctx.store.manifest().entities.iter().any(|e| {
        e.name == user_entity(ctx) && e.fields.iter().any(|f| f.name == "totpBackupCodes")
    });
    if has_codes {
        fields["totpBackupCodes"] = Value::Null;
    }
    fields
}

/// Turn TOTP off again when the session that turned it on, or stored its first
/// secret, ended in the meantime. Whoever ended it did not see that write.
fn undo_first_enrollment(
    ctx: &RouterContext,
    user_id: &str,
    secret: &Value,
    verified: bool,
) -> Result<(), Response> {
    ctx.store
        .update_if_matches(
            user_entity(ctx),
            user_id,
            &json!({ "totpSecret": secret, "totpVerified": verified }),
            &totp_fields(ctx, Value::Null),
        )
        .map(|_| ())
        .map_err(|e| store_failure(&e))
}

const ENROLLMENT: &str = "TOTP enrollment requires a session";

/// `POST /api/auth/totp/enroll` `{currentPassword? | emailCode? | code?}`
///
/// Returns a new secret. It counts once `/totp/verify` accepted a code from
/// it. The first enrollment needs the account's [`FreshProof`], or the answer
/// is 401 `PROOF_REQUIRED`. When TOTP is already on, `code` must be a current
/// code, and the old secret keeps working until then.
fn enroll_totp(
    ctx: &RouterContext,
    body: &str,
    auth_token: Option<&str>,
) -> Result<Response, Response> {
    let session = require_current_session(ctx, auth_token, ENROLLMENT)?;
    let user_id = session.user_id.clone();
    let row = user_row(ctx, &user_id)?;
    let enabled = totp_enabled(&row);
    let data: Value = serde_json::from_str(body).unwrap_or_default();
    if enabled {
        refuse(totp_rate_limited(ctx, &user_id))?;
        let code = text(&data, "code").trim();
        if !accept_totp_code(ctx, &user_id, &totp_secret(&row)?, code)? {
            return Err((
                401,
                json_error(
                    "INVALID_TOTP_CODE",
                    "TOTP is already enrolled — provide a current code to rotate the secret",
                ),
            ));
        }
    }
    let account = row
        .get("email")
        .and_then(Value::as_str)
        .unwrap_or(&user_id)
        .to_string();
    let issuer =
        std::env::var("PYLON_TOTP_ISSUER").unwrap_or_else(|_| ctx.store.manifest().name.clone());
    let secret_b32 = pylon_auth::totp::base32_encode(&pylon_auth::totp::generate_secret());
    // Encrypted at rest with PYLON_TOTP_ENCRYPTION_KEY. Production refuses to
    // store a secret without the key.
    let sealed = pylon_auth::totp::seal_secret_checked(&secret_b32, !ctx.is_dev)
        .map_err(|msg| (503, json_error("TOTP_ENCRYPTION_KEY_REQUIRED", &msg)))?;
    if !enabled {
        // Last, because it can use up an emailed code.
        check_proof(ctx, CodePurpose::TotpEnroll, &session, &row, &data)?;
    }
    if enabled {
        ctx.verification
            .store_pending_totp(&user_id, &sealed, text(&row, "totpSecret"))
            .map_err(|e| {
                tracing::error!("[auth] storing a pending TOTP secret failed: {e}");
                (
                    503,
                    json_error(
                        "TOTP_ENROLL_FAILED",
                        "Could not save the new secret. Try again.",
                    ),
                )
            })?;
    } else {
        let before = |name: &str| row.get(name).cloned().unwrap_or(Value::Null);
        let stored = ctx
            .store
            .update_if_matches(
                user_entity(ctx),
                &user_id,
                &json!({
                    "totpSecret": before("totpSecret"),
                    "totpVerified": before("totpVerified"),
                }),
                &totp_fields(ctx, json!(sealed)),
            )
            .map_err(|e| store_failure(&e))?;
        if !stored {
            return Err(totp_race("TOTP changed at the same time. Try again."));
        }
        if let Err(refused) = require_current_session(ctx, auth_token, ENROLLMENT) {
            undo_first_enrollment(ctx, &user_id, &json!(sealed), false)?;
            return Err(refused);
        }
    }
    Ok((
        200,
        json!({
            "secret": secret_b32,
            "url": pylon_auth::totp::provisioning_url(&issuer, &account, &secret_b32),
            "issuer": issuer,
            "account": account,
        })
        .to_string(),
    ))
}

/// If `code` comes from the pending secret of a re-enrollment, make that
/// secret the user's and forget the browsers that passed the old one.
/// Returns the new sealed secret.
fn finish_re_enrollment(
    ctx: &RouterContext,
    user_id: &str,
    row: &Value,
    code: &str,
) -> Result<Option<String>, Response> {
    let pending = ctx.verification.pending_totp(user_id).map_err(|e| {
        tracing::error!("[auth] reading a pending TOTP secret failed: {e}");
        (
            503,
            json_error("TOTP_VERIFY_FAILED", "Could not check the code. Try again."),
        )
    })?;
    let Some(pending) = pending else {
        return Ok(None);
    };
    let sealed = pending.sealed_secret();
    if !accept_totp_code(ctx, user_id, &unsealed_secret(sealed)?, code)? {
        return Ok(None);
    }
    let race = || totp_race("TOTP changed since this enrollment started. Start it again.");
    // The write below requires the same secret to be still there.
    if !pending.replaces(text(row, "totpSecret")) {
        return Err(race());
    }
    if !ctx.verification.consume_pending_totp(&pending.id) {
        return Err(race());
    }
    match ctx.store.update_if_matches(
        user_entity(ctx),
        user_id,
        &json!({ "totpSecret": row["totpSecret"], "totpVerified": true }),
        &json!({ "totpSecret": sealed }),
    ) {
        Ok(true) => {}
        Ok(false) => return Err(race()),
        Err(e) => return Err(store_failure(&e)),
    }
    forget_trusted_devices(ctx, user_id)?;
    Ok(Some(sealed.to_string()))
}

/// `POST /api/auth/totp/verify` `{code, trust_device?}`
///
/// Takes a TOTP code or a backup code (used up). Finishes an enrollment or a
/// re-enrollment when the code comes from its secret; `enrolled` says so.
fn verify_totp(
    ctx: &RouterContext,
    body: &str,
    auth_token: Option<&str>,
) -> Result<Response, Response> {
    const SESSION: &str = "TOTP verification requires a session";
    let user_id = session_user(ctx, SESSION)?;
    let data = parse_body(body)?;
    let code = text(&data, "code").trim();
    let row = user_row(ctx, &user_id)?;
    if text(&row, "totpSecret").is_empty() {
        return Err((
            400,
            json_error("TOTP_NOT_ENROLLED", "Call /api/auth/totp/enroll first"),
        ));
    }
    let secret = totp_secret(&row)?;
    refuse(totp_rate_limited(ctx, &user_id))?;
    // Before a backup code or a pending secret is used up.
    require_current_session(ctx, auth_token, SESSION)?;

    let enabled = totp_enabled(&row);
    let mut enrolled = false;
    let mut sealed = row["totpSecret"].clone();
    if accept_totp_code(ctx, &user_id, &secret, code)? {
        if !enabled {
            let stamped = ctx
                .store
                .update_if_matches(
                    user_entity(ctx),
                    &user_id,
                    &json!({ "totpSecret": row["totpSecret"] }),
                    &json!({ "totpVerified": true }),
                )
                .map_err(|e| store_failure(&e))?;
            if !stamped {
                return Err(totp_race("TOTP changed at the same time. Try again."));
            }
            if let Err(refused) = require_current_session(ctx, auth_token, SESSION) {
                undo_first_enrollment(ctx, &user_id, &row["totpSecret"], true)?;
                return Err(refused);
            }
            enrolled = true;
        }
    } else {
        let replaced = match enabled {
            true => finish_re_enrollment(ctx, &user_id, &row, code)?,
            false => None,
        };
        if let Some(new_secret) = replaced {
            sealed = json!(new_secret);
            enrolled = true;
        } else if !enabled || !use_backup_code(ctx, &user_id, &row, code)? {
            return Err((401, json_error("INVALID_TOTP_CODE", "Wrong code")));
        }
    }
    if enrolled {
        ctx.audit.log(
            audit(ctx, AuditAction::TotpEnroll)
                .user(user_id.clone())
                .build(),
        );
    }
    let marked = auth_token
        .map_or(Ok(false), |t| ctx.session_store.mark_second_factor(t))
        .map_err(|e| session_store_failure(&e))?;
    if !marked {
        return Err((401, json_error("AUTH_REQUIRED", SESSION)));
    }

    // `trust_device: true` stores a trusted device for this browser and sets
    // its cookie. An app reads `ctx.auth.isTrustedDevice` to skip its TOTP
    // step for 30 days.
    let trust_device = data.get("trust_device").and_then(Value::as_bool) == Some(true);
    if trust_device {
        let label = request_user_agent(ctx).map(pylon_auth::device::parse_user_agent);
        let device = TrustedDevice::mint(user_id.clone(), label, DEFAULT_TRUST_LIFETIME_SECS);
        let (id, token) = (device.id.clone(), device.token.clone());
        ctx.trusted_devices.create(device);
        // Whatever ended the session also removed the trusted devices, maybe
        // before this one was stored.
        if let Err(refused) = require_current_session(ctx, auth_token, SESSION) {
            ctx.trusted_devices.revoke_by_id(&id);
            return Err(refused);
        }
        // The same for whoever turned TOTP off or replaced the secret.
        if user_row(ctx, &user_id)?.get("totpSecret") != Some(&sealed) {
            ctx.trusted_devices.revoke_by_id(&id);
            return Err(totp_race("TOTP changed at the same time. Try again."));
        }
        ctx.add_response_header(
            "Set-Cookie",
            ctx.response_cookie_config().set_value_for(
                TRUST_COOKIE_NAME,
                &token,
                Some(DEFAULT_TRUST_LIFETIME_SECS),
            ),
        );
    }
    Ok((
        200,
        json!({ "verified": true, "enrolled": enrolled, "trust_device": trust_device }).to_string(),
    ))
}

/// `POST /api/auth/totp/disable` `{code}`
///
/// Also ends the trust of every browser.
fn disable_totp(ctx: &RouterContext, body: &str) -> Result<Response, Response> {
    let user_id = session_user(ctx, "TOTP disable requires a session")?;
    refuse(totp_rate_limited(ctx, &user_id))?;
    let data: Value = serde_json::from_str(body).unwrap_or_default();
    let row = user_row(ctx, &user_id)?;
    if !text(&row, "totpSecret").is_empty()
        && !accept_totp_code(
            ctx,
            &user_id,
            &totp_secret(&row)?,
            text(&data, "code").trim(),
        )?
    {
        return Err((
            401,
            json_error(
                "INVALID_TOTP_CODE",
                "Provide a current TOTP code to disable 2FA",
            ),
        ));
    }
    let disabled = ctx
        .store
        .update_if_matches(
            user_entity(ctx),
            &user_id,
            &json!({ "totpSecret": row.get("totpSecret").cloned().unwrap_or(Value::Null) }),
            &totp_fields(ctx, Value::Null),
        )
        .map_err(|e| (400, json_error(&e.code, &e.message)))?;
    if !disabled {
        return Err(totp_race("TOTP changed at the same time. Try again."));
    }
    // A pending secret counts only while the secret it replaces is there. So
    // one that stays here, or is stored right after, never works.
    if let Err(e) = ctx.verification.discard_pending_totp(&user_id) {
        tracing::warn!("[auth] voiding a pending TOTP secret failed: {e}");
    }
    forget_trusted_devices(ctx, &user_id)?;
    ctx.audit.log(
        audit(ctx, AuditAction::TotpDisable)
            .user(user_id.clone())
            .build(),
    );
    Ok((200, json!({ "disabled": true }).to_string()))
}

// ─── Linked OAuth accounts ──────────────────────────────────────────────

fn linked_accounts(ctx: &RouterContext, user_id: &str) -> Vec<pylon_auth::Account> {
    let mut accounts = ctx.account_store.find_for_user(user_id);
    accounts.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
    accounts
}

const LINKED_ACCOUNTS: &str = "Linked accounts require a session";

/// `GET /api/auth/accounts`
fn list_accounts(ctx: &RouterContext, auth_token: Option<&str>) -> Result<Response, Response> {
    let session = require_current_session(ctx, auth_token, LINKED_ACCOUNTS)?;
    let accounts: Vec<Value> = linked_accounts(ctx, &session.user_id)
        .iter()
        .map(|a| {
            json!({
                "id": a.id,
                "provider": a.provider_id,
                "account_id": a.account_id,
                "created_at": a.created_at,
            })
        })
        .collect();
    Ok((200, json!({ "accounts": accounts }).to_string()))
}

/// `DELETE /api/auth/accounts/<id>`
///
/// The provider can no longer sign in to the account. Sessions stay. Refused
/// for the last way to sign in.
fn unlink_account(
    ctx: &RouterContext,
    auth_token: Option<&str>,
    id: &str,
) -> Result<Response, Response> {
    let session = require_current_session(ctx, auth_token, LINKED_ACCOUNTS)?;
    let user_id = session.user_id.as_str();
    let not_found = || {
        (
            404,
            json_error("ACCOUNT_NOT_FOUND", "The account is not linked"),
        )
    };
    let account = linked_accounts(ctx, user_id)
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(not_found)?;
    let row = user_row(ctx, user_id)?;
    let has_phone = !text(&row, "phone").is_empty()
        && !matches!(
            row.get("phoneVerified"),
            None | Some(Value::Null | Value::Bool(false))
        );
    // The store counts the other links itself, in one step with the delete.
    // What is read here is not removed on condition that a link is left, so a
    // removal at the same time ends as if it came after this request.
    let has_other_way = !text(&row, "passwordHash").is_empty()
        || inbox_is_proven(ctx, &row)
        || has_phone
        || !text(&row, "walletAddress").is_empty()
        || !ctx.passkeys.list_for_user(user_id).is_empty();
    match ctx
        .account_store
        .unlink_unless_last(user_id, id, has_other_way)
    {
        Ok(Unlink::Removed) => {}
        Ok(Unlink::NotFound) => return Err(not_found()),
        Ok(Unlink::LastWay) => {
            return Err((
                409,
                json_error(
                    "LAST_SIGN_IN_METHOD",
                    "This is the only way to sign in to the account. Add another one first.",
                ),
            ))
        }
        Err(e) => {
            tracing::error!("[auth] removing a linked account of user {user_id} failed: {e}");
            return Err((
                503,
                json_error(
                    "CREDENTIAL_STORE_FAILED",
                    "Could not remove the linked account. Try again.",
                ),
            ));
        }
    }
    ctx.audit.log(
        audit(ctx, AuditAction::OauthUnlink)
            .user(user_id.to_string())
            .meta("provider", account.provider_id.clone())
            .build(),
    );
    Ok((200, json!({ "unlinked": true }).to_string()))
}
