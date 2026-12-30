//! Changes to an org: create, rename and delete it, its members and its
//! invites. `auth.rs` checks the caller's session and finds the caller's role
//! first.
//!
//! Each change is one transaction in [`pylon_auth::org::OrgStore`]. After it,
//! the change is written to the audit log, and the open connections of a user
//! who lost a role or a membership are checked again.

use std::collections::HashMap;

use pylon_auth::audit::{AuditAction, AuditEventBuilder};
use pylon_auth::org::{MemberChangeError, OrgRole};
use pylon_auth::rate_limit::AuthBucket;
use serde_json::{json, Value};

use super::auth::{
    audit, auth_link_base, invite_accept_url, member_change_failure, rate_limited,
    refuse_operator_session,
};
use crate::{json_error, json_error_safe, redact_email, RouterContext};

type Response = (u16, String);

const MAX_ORG_NAME_CHARS: usize = 200;

/// An event of the org, whatever org the caller's session has selected.
fn org_event(ctx: &RouterContext, action: AuditAction, org_id: &str) -> AuditEventBuilder {
    audit(ctx, action).tenant(org_id.to_string())
}

fn parse_body(body: &str) -> Result<Value, Response> {
    serde_json::from_str(body).map_err(|e| {
        (
            400,
            json_error_safe("INVALID_JSON", "Invalid request body", &format!("{e}")),
        )
    })
}

/// The trimmed `name` of the body. `empty` is the error code without one.
fn org_name(data: &Value, empty: &str) -> Result<String, Response> {
    let name = data
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if name.is_empty() {
        return Err((400, json_error(empty, "name is required")));
    }
    if name.chars().count() > MAX_ORG_NAME_CHARS {
        return Err((
            400,
            json_error(
                "NAME_TOO_LONG",
                &format!("name can have at most {MAX_ORG_NAME_CHARS} characters"),
            ),
        ));
    }
    Ok(name.to_string())
}

/// A guest has no address and no credential, so a guest cannot own an org or
/// send mail for one.
fn refuse_guest(ctx: &RouterContext, message: &str) -> Result<(), Response> {
    if ctx.auth_ctx.is_guest {
        return Err((403, json_error("GUEST_NOT_ALLOWED", message)));
    }
    Ok(())
}

pub(super) fn create(ctx: &RouterContext, user_id: &str, body: &str) -> Result<Response, Response> {
    if let Some(refused) = refuse_operator_session(ctx, user_id) {
        return Err(refused);
    }
    refuse_guest(ctx, "Sign in before you create an organization")?;
    // A federated app mirrors orgs from its IdP; creating one here would make
    // a tenant the IdP knows nothing about.
    if ctx
        .orgs
        .federation()
        .is_some_and(|f| f.disable_local_create)
    {
        return Err((
            403,
            json_error(
                "ORG_FEDERATED",
                "Organizations are managed by the identity provider for this app. Create it there and sign in again.",
            ),
        ));
    }
    let name = org_name(&parse_body(body)?, "MISSING_NAME")?;
    let Some(org) = ctx.orgs.create(&name, user_id) else {
        return Err((
            500,
            json_error(
                "ORG_CREATE_FAILED",
                "Could not create org. Check the Org / OrgMember entities are declared in your manifest.",
            ),
        ));
    };
    ctx.audit.log(
        org_event(ctx, AuditAction::OrgCreate, &org.id)
            .user(user_id.to_string())
            .build(),
    );
    Ok((
        200,
        json!({
            "id": org.id,
            "name": org.name,
            "created_at": org.created_at,
            "role": "owner",
        })
        .to_string(),
    ))
}

pub(super) fn rename(
    ctx: &RouterContext,
    org_id: &str,
    caller_role: &OrgRole,
    body: &str,
) -> Result<Response, Response> {
    if !caller_role.can_manage_members() {
        return Err((
            403,
            json_error("FORBIDDEN", "Only owners and admins can rename an org"),
        ));
    }
    let name = org_name(&parse_body(body)?, "INVALID_NAME")?;
    if !ctx.orgs.rename(org_id, &name) {
        return Err((404, json_error("ORG_NOT_FOUND", "org not found")));
    }
    Ok((200, json!({ "id": org_id, "name": name }).to_string()))
}

/// Delete an org, then its SSO and SAML configs. When only the configs could
/// not be deleted the answer is an error, and [`finish_delete`] completes the
/// next request.
pub(super) fn delete(
    ctx: &RouterContext,
    org_id: &str,
    user_id: &str,
) -> Result<Response, Response> {
    let members = ctx.orgs.delete(org_id, user_id).map_err(|e| match e {
        MemberChangeError::OwnerOnly => (
            403,
            json_error("FORBIDDEN", "Only owners can delete an org"),
        ),
        MemberChangeError::NotAMember => (404, json_error("ORG_NOT_FOUND", "Org not found")),
        e => member_change_failure(&e),
    })?;
    ctx.audit.log(
        org_event(ctx, AuditAction::OrgDelete, org_id)
            .meta("members", members.len().to_string())
            .build(),
    );
    for member in &members {
        ctx.session_store.access_changed(member);
    }
    delete_sign_in_configs(ctx, org_id)?;
    Ok((200, json!({"deleted": true}).to_string()))
}

/// `DELETE` of an org that has no row: remove configs an earlier delete left.
/// `None` when nothing is left, so the caller answers as for any unknown org.
pub(super) fn finish_delete(ctx: &RouterContext, org_id: &str) -> Option<Response> {
    if !matches!(ctx.orgs.exists(org_id), Ok(false)) {
        return None;
    }
    match delete_sign_in_configs(ctx, org_id) {
        Ok(false) => None,
        Ok(true) => Some((200, json!({"deleted": true}).to_string())),
        Err(failed) => Some(failed),
    }
}

/// Returns whether there was a config.
fn delete_sign_in_configs(ctx: &RouterContext, org_id: &str) -> Result<bool, Response> {
    let oidc = ctx.org_sso.delete(org_id);
    let saml = ctx.saml.delete(org_id);
    match (oidc, saml) {
        (Ok(oidc), Ok(saml)) => Ok(oidc || saml),
        (Err(e), _) | (_, Err(e)) => {
            tracing::warn!("[org] deleting the SSO configs of a deleted org failed: {e}");
            Err((
                503,
                json_error(
                    "SSO_CONFIG_DELETE_FAILED",
                    "The org is deleted, but its SSO settings are not. Send the request again",
                ),
            ))
        }
    }
}

fn parse_role(ctx: &RouterContext, role: &str) -> Result<OrgRole, Response> {
    ctx.orgs.parse_role(role).ok_or_else(|| {
        (
            400,
            json_error(
                "BAD_ROLE",
                &format!(
                    "role must be one of: {}",
                    ctx.orgs.allowed_roles().join(", ")
                ),
            ),
        )
    })
}

pub(super) fn change_role(
    ctx: &RouterContext,
    org_id: &str,
    user_id: &str,
    target: &str,
    body: &str,
) -> Result<Response, Response> {
    let data: Value = serde_json::from_str(body).unwrap_or_default();
    let role = parse_role(ctx, data.get("role").and_then(Value::as_str).unwrap_or(""))?;
    let had = ctx
        .orgs
        .change_role(org_id, user_id, target, &role)
        .map_err(|e| member_change_failure(&e))?;
    if had != role.as_str() {
        ctx.audit.log(
            org_event(ctx, AuditAction::OrgRoleChange, org_id)
                .user(target.to_string())
                .meta("old_role", had)
                .meta("new_role", role.as_str().to_string())
                .build(),
        );
        ctx.session_store.access_changed(target);
    }
    Ok((
        200,
        json!({"updated": true, "role": role.as_str()}).to_string(),
    ))
}

pub(super) fn remove_member(
    ctx: &RouterContext,
    org_id: &str,
    user_id: &str,
    target: &str,
) -> Result<Response, Response> {
    let removed = ctx
        .orgs
        .remove_member(org_id, user_id, target)
        .map_err(|e| member_change_failure(&e))?;
    if removed {
        ctx.audit.log(
            org_event(ctx, AuditAction::OrgMemberRemove, org_id)
                .user(target.to_string())
                .build(),
        );
        ctx.session_store.access_changed(target);
    }
    Ok((200, json!({"removed": removed}).to_string()))
}

pub(super) fn send_invite(
    ctx: &RouterContext,
    org_id: &str,
    user_id: &str,
    caller_role: &OrgRole,
    body: &str,
) -> Result<Response, Response> {
    refuse_guest(ctx, "Sign in before you invite people")?;
    if !caller_role.can_manage_members() {
        return Err((403, json_error("FORBIDDEN", "Insufficient role")));
    }
    let data = parse_body(body)?;
    let email = data
        .get("email")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !pylon_auth::is_plausible_email(email) {
        return Err((400, json_error("INVALID_EMAIL", "valid email required")));
    }
    let role = parse_role(
        ctx,
        data.get("role").and_then(Value::as_str).unwrap_or("member"),
    )?;
    if let Some(refused) = rate_limited(ctx, AuthBucket::Invite, Some(user_id), "Too many invites")
    {
        return Err(refused);
    }
    if let Some(refused) = rate_limited(
        ctx,
        AuthBucket::InviteRecipient,
        Some(&pylon_auth::normalize_email(email)),
        "This address got too many invites in the last hour (PYLON_AUTH_INVITE_RECIPIENT_PER_HOUR)",
    ) {
        return Err(refused);
    }
    let org = ctx
        .orgs
        .get(org_id)
        .ok_or_else(|| (404, json_error("ORG_NOT_FOUND", "Org not found")))?;
    let invited = ctx
        .orgs
        .create_invite(org_id, email, role, user_id)
        .map_err(|e| member_change_failure(&e))?;
    ctx.audit.log(
        org_event(ctx, AuditAction::OrgInviteSend, org_id)
            .meta("invite_id", invited.invite.id.clone())
            .meta("role", invited.invite.role.as_str().to_string())
            .build(),
    );
    // A failed email is not an error: the inviter can copy the link from the
    // response.
    let accept_url = invite_accept_url(
        &auth_link_base(ctx),
        std::env::var("PYLON_INVITE_URL").ok().as_deref(),
        &invited.token,
    );
    let vars = HashMap::from([
        ("org_name", org.name.as_str()),
        ("url", accept_url.as_str()),
    ]);
    let (subject, body_text) = pylon_auth::email_templates::render(
        pylon_auth::email_templates::EmailTemplate::OrgInvite,
        &vars,
    );
    if let Err(e) = ctx.email.send(&pylon_kernel::EmailMessage::plain(
        email, &subject, &body_text,
    )) {
        tracing::warn!("[org] invite email to {} failed: {e}", redact_email(email));
    }
    Ok((
        200,
        json!({
            "id": invited.invite.id,
            "email": invited.invite.email,
            "role": invited.invite.role.as_str(),
            "expires_at": invited.invite.expires_at,
            "accept_url": accept_url,
            // For copy and paste in dev mode, where no email is sent.
            "token": ctx.is_dev.then_some(&invited.token),
        })
        .to_string(),
    ))
}
