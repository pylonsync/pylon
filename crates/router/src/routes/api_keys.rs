//! `/api/auth/api-keys`: the signed-in user's API keys.
//!
//! - `POST /api/auth/api-keys`: mint a key; the answer is the only place the
//!   plaintext appears
//! - `GET /api/auth/api-keys`: list, without plaintexts
//! - `DELETE /api/auth/api-keys/:id`: revoke
//!
//! Only a session manages keys: an API key cannot mint another one.

use super::auth::{audit, refuse_delegated, require_current_session};
use crate::{json_error, json_error_safe, json_error_with_hint, RouterContext};
use pylon_auth::api_key::{check_expiry, ApiKey};
use pylon_auth::audit::AuditAction;
use pylon_http::HttpMethod;
use serde_json::{json, Value};

type Response = (u16, String);

/// Limits of the API keys one account can store.
const MAX_KEYS_PER_USER: usize = 100;
const MAX_NAME_BYTES: usize = 200;
const MAX_SCOPES_BYTES: usize = 4096;

const NEED_SESSION: &str = "API key management requires a session, not an API key or a JWT";

pub(super) fn handle(
    ctx: &RouterContext,
    method: HttpMethod,
    url: &str,
    body: &str,
    auth_token: Option<&str>,
) -> Option<Response> {
    let id = match url.strip_prefix("/api/auth/api-keys")? {
        "" => None,
        rest => Some(rest.strip_prefix('/')?),
    };
    let Some(user_id) = ctx.auth_ctx.user_id.as_deref() else {
        return Some((401, json_error("AUTH_REQUIRED", "Login required")));
    };
    if let Some(refused) = refuse_delegated(ctx, NEED_SESSION) {
        return Some(refused);
    }
    let answer = match (method, id) {
        (HttpMethod::Post, None) => create(ctx, user_id, body, auth_token),
        (HttpMethod::Get, None) => list(ctx, user_id),
        (HttpMethod::Delete, Some(id)) => revoke(ctx, user_id, id),
        _ => return None,
    };
    Some(answer.unwrap_or_else(|refused| refused))
}

fn create(
    ctx: &RouterContext,
    user_id: &str,
    body: &str,
    auth_token: Option<&str>,
) -> Result<Response, Response> {
    // The admin token has no session; it stands for the operator of the
    // deployment.
    let still_signed_in = || {
        if ctx.auth_ctx.is_admin_token() {
            return Ok(());
        }
        require_current_session(ctx, auth_token, NEED_SESSION).map(drop)
    };
    still_signed_in()?;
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
    let name = optional_text(&data, "name")?.unwrap_or("untitled");
    let scopes = optional_text(&data, "scopes")?;
    let expires_at = expiry(&data)?;
    if name.len() > MAX_NAME_BYTES || scopes.is_some_and(|s| s.len() > MAX_SCOPES_BYTES) {
        return Err((
            400,
            json_error(
                "API_KEY_TOO_LONG",
                "The API key name or scopes are too long",
            ),
        ));
    }
    let created = ctx.api_keys.create_within_limit(
        user_id.to_string(),
        name.to_string(),
        scopes.map(String::from),
        expires_at,
        MAX_KEYS_PER_USER,
    );
    let (plaintext, key) = match created {
        Ok(Some(created)) => created,
        Ok(None) => {
            return Err((
                409,
                json_error_with_hint(
                    "API_KEY_LIMIT",
                    "This account has the maximum number of API keys",
                    "Delete a key that you do not use, then try again",
                ),
            ))
        }
        // A key that was not stored must not be returned: it would look like
        // a credential and verify against nothing.
        Err(e) => {
            return Err((
                500,
                json_error_safe(
                    "API_KEY_PERSIST_FAILED",
                    "Could not persist the new API key — try again",
                    &format!("API key persist failed: {e}"),
                ),
            ))
        }
    };
    // Deleting a user ends their sessions, then deletes their keys. A session
    // that still works here means that sweep, if one is running, has yet to
    // reach this key.
    if let Err(refused) = still_signed_in() {
        if let Err(e) = ctx.api_keys.revoke(&key.id, user_id) {
            return Err(store_failed(&e));
        }
        return Err(refused);
    }
    log(ctx, AuditAction::ApiKeyCreate, user_id, &key.id, Some(&key));
    Ok((
        200,
        json!({
            // The client must show it once and forget it.
            "key": plaintext,
            "id": key.id,
            "prefix": key.prefix,
            "name": key.name,
            "scopes": key.scopes,
            "expires_at": key.expires_at,
            "created_at": key.created_at,
        })
        .to_string(),
    ))
}

fn list(ctx: &RouterContext, user_id: &str) -> Result<Response, Response> {
    let keys = ctx
        .api_keys
        .list_for_user(user_id)
        .map_err(|e| store_failed(&e))?;
    let keys: Vec<Value> = keys
        .iter()
        .map(|k| {
            json!({
                "id": k.id,
                "prefix": k.prefix,
                "name": k.name,
                "scopes": k.scopes,
                "expires_at": k.expires_at,
                "last_used_at": k.last_used_at,
                "created_at": k.created_at,
            })
        })
        .collect();
    Ok((200, Value::Array(keys).to_string()))
}

fn revoke(ctx: &RouterContext, user_id: &str, id: &str) -> Result<Response, Response> {
    let revoked = ctx
        .api_keys
        .revoke(id, user_id)
        .map_err(|e| store_failed(&e))?;
    if !revoked {
        return Err((404, json_error("NOT_FOUND", "API key not found")));
    }
    // End the connections that were opened with it.
    ctx.session_store.access_changed(user_id);
    log(ctx, AuditAction::ApiKeyRevoke, user_id, id, None);
    Ok((200, json!({ "revoked": true }).to_string()))
}

fn log(ctx: &RouterContext, action: AuditAction, user_id: &str, id: &str, key: Option<&ApiKey>) {
    let mut event = audit(ctx, action)
        .user(user_id.to_string())
        .meta("key_id", id.to_string());
    if let Some(expires_at) = key.and_then(|k| k.expires_at) {
        event = event.meta("expires_at", expires_at.to_string());
    }
    ctx.audit.log(event.build());
}

/// A field that is a string, `null` or absent.
fn optional_text<'a>(data: &'a Value, name: &str) -> Result<Option<&'a str>, Response> {
    match data.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err((
            400,
            json_error("INVALID_ARGS", &format!("`{name}` must be a string")),
        )),
    }
}

/// An expiry that cannot be applied is an error: a key without one never
/// ends.
fn expiry(data: &Value) -> Result<Option<u64>, Response> {
    let refused = |why: &str| (400, json_error("INVALID_EXPIRES_AT", why));
    match data.get("expires_at") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let at = value
                .as_u64()
                .ok_or_else(|| refused("`expires_at` must be a whole number of unix seconds"))?;
            check_expiry(at).map_err(refused)?;
            Ok(Some(at))
        }
    }
}

fn store_failed(e: &str) -> Response {
    tracing::error!("[auth] the API key store failed: {e}");
    (
        503,
        json_error(
            "API_KEY_STORE_FAILED",
            "The API keys could not be read or changed. Try again.",
        ),
    )
}
