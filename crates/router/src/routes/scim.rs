//! `/scim/v2/*`: user provisioning by an identity provider (RFC 7644).
//!
//! Every request carries the bearer token `PYLON_SCIM_TOKEN`. The token is
//! for the whole app, so a deactivation covers the whole account, in every
//! organization the user belongs to.

use super::account_status;
use super::auth::{audit, stamp_user_fields};
use crate::{store_failure_status, RouterContext};
use pylon_auth::audit::AuditAction;
use pylon_auth::scim::{
    self, ScimEmail, ScimError, ScimFilter, ScimListResponse, ScimPatchRequest, ScimUser,
};
use pylon_http::{DataError, HttpMethod};
use serde_json::{json, Map, Value};

type Response = (u16, String);

const ACTIVE: &str = "scimActive";
const DEFAULT_PAGE: u64 = 100;
const MAX_PAGE: u64 = 1000;

pub(super) fn handle(
    ctx: &RouterContext,
    method: HttpMethod,
    url: &str,
    body: &str,
) -> Option<Response> {
    let rest = url.strip_prefix("/scim/v2/")?;
    let authorization = ctx
        .request_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        .map(|(_, v)| v.as_str());
    if !scim::check_bearer(authorization) {
        return Some(error(401, "missing or invalid SCIM bearer token"));
    }
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let answer = match (method, path.split_once('/').unwrap_or((path, ""))) {
        (HttpMethod::Get, ("ServiceProviderConfig", "")) => Ok(service_provider_config()),
        (HttpMethod::Get, ("ResourceTypes", "")) => Ok(resource_types()),
        (HttpMethod::Get, ("Schemas", "")) => Ok(schemas()),
        (HttpMethod::Get, ("Users", "")) => list_users(ctx, query),
        (HttpMethod::Post, ("Users", "")) => create_user(ctx, body),
        (HttpMethod::Get, ("Users", id)) => user_response(ctx, id),
        (HttpMethod::Patch, ("Users", id)) if !id.is_empty() => patch_user(ctx, id, body),
        (HttpMethod::Put, ("Users", id)) if !id.is_empty() => replace_user(ctx, id, body),
        (HttpMethod::Delete, ("Users", id)) if !id.is_empty() => {
            deactivate(ctx, id).map(|()| (204, String::new()))
        }
        _ => return None,
    };
    Some(answer.unwrap_or_else(|refused| refused))
}

// ─── Users ──────────────────────────────────────────────────────────────

fn create_user(ctx: &RouterContext, body: &str) -> Result<Response, Response> {
    let user: ScimUser = parse(body)?;
    let email = plausible_email(&user)?;
    require_active_field(ctx)?;
    if !ids_in_other_case(ctx, &email)?.is_empty() {
        return Err(email_taken());
    }
    let row = json!({
        "email": email,
        "displayName": user.pretty_display_name(),
        "scimId": user.id,
        "scimExternalId": user.external_id,
        ACTIVE: user.active,
        "createdAt": pylon_kernel::util::now_iso(),
    });
    let id = ctx
        .store
        .insert(entity(ctx), &declared(ctx, row))
        .map_err(|e| write_failure(ctx, &e, Some(&email), None))?;
    let mut created = user;
    created.id = Some(id);
    created.user_name = email;
    Ok((201, to_json(&created)))
}

fn list_users(ctx: &RouterContext, query: &str) -> Result<Response, Response> {
    let params = crate::parse_query(query);
    let number = |name: &str, default: u64| match params.get(name) {
        // RFC 7644 §3.4.2.4: a value under the minimum means the minimum.
        Some(raw) => raw
            .trim()
            .parse::<i64>()
            .map(|n| n.max(0) as u64)
            .map_err(|_| error(400, &format!("`{name}` must be a whole number"))),
        None => Ok(default),
    };
    let start = number("startIndex", 1)?.max(1);
    let count = number("count", DEFAULT_PAGE)?.min(MAX_PAGE);
    let mut filter = match params.get("filter").map(|f| f.trim()).unwrap_or("") {
        "" => Map::new(),
        raw => user_filter(ctx, raw)?,
    };
    // `userName` is the address. An account without one, of a phone sign-in
    // for example, is not a user the identity provider can match.
    filter
        .entry("email")
        .or_insert_with(|| json!({ "$gt": "" }));
    let entity = entity(ctx);
    let total = ctx
        .store
        .count_matching(entity, &Value::Object(filter.clone()))
        .map_err(|e| read_failure(&e))?;
    let rows = if count == 0 || start > total {
        Vec::new()
    } else {
        filter.insert("$order".into(), json!({ "id": "asc" }));
        filter.insert("$limit".into(), json!(count));
        filter.insert("$offset".into(), json!(start - 1));
        ctx.store
            .query_filtered(entity, &Value::Object(filter))
            .map_err(|e| read_failure(&e))?
    };
    let users = rows.iter().map(scim_user).collect();
    Ok((200, to_json(&ScimListResponse::page(users, start, total))))
}

fn user_filter(ctx: &RouterContext, raw: &str) -> Result<Map<String, Value>, Response> {
    let filter = match scim::parse_filter(raw) {
        // An account without an address has no `userName`.
        Some(ScimFilter::UserName(name)) if name.trim().is_empty() => {
            json!({ "id": { "$in": [] } })
        }
        Some(ScimFilter::UserName(name)) => {
            let email = pylon_auth::normalize_email(&name);
            let exact = json!({ "email": { "$in": [&email, &name] } });
            let known = ctx
                .store
                .count_matching(entity(ctx), &exact)
                .map_err(|e| read_failure(&e))?;
            match known {
                0 => json!({ "id": { "$in": ids_in_other_case(ctx, &email)? } }),
                _ => exact,
            }
        }
        Some(ScimFilter::Id(id)) => json!({ "id": id }),
        Some(ScimFilter::ExternalId(id)) if declares(ctx, "scimExternalId") => {
            json!({ "scimExternalId": id })
        }
        Some(ScimFilter::ExternalId(_)) => {
            return Err(invalid_filter(
                "The User entity needs a `scimExternalId` string field to filter by `externalId`.",
            ))
        }
        None => {
            return Err(invalid_filter(
                "Supported filters: `userName eq \"...\"`, `externalId eq \"...\"` and `id eq \"...\"`.",
            ))
        }
    };
    match filter {
        Value::Object(filter) => Ok(filter),
        _ => Ok(Map::new()),
    }
}

/// The users whose address is `email` in other letter case: an app may have
/// stored it as it was typed. `email` is normalized. The database reads the
/// whole table for this, and returns the addresses of the same shape.
fn ids_in_other_case(ctx: &RouterContext, email: &str) -> Result<Vec<String>, Response> {
    let shape: String = email
        .chars()
        .map(|c| match c {
            '0'..='9' | '@' | '.' | '-' | '+' => c,
            // One character, whatever its case. Outside ASCII a letter can
            // have more characters in the other case.
            _ if c.is_ascii() => '_',
            _ => '%',
        })
        .collect();
    let mut ids = Vec::new();
    let mut after = String::new();
    loop {
        let filter = json!({
            "email": { "$like": shape },
            "id": { "$gt": after },
            "$order": { "id": "asc" },
        });
        let page = ctx
            .store
            .query_filtered(entity(ctx), &filter)
            .map_err(|e| read_failure(&e))?;
        let Some(last) = page.last().and_then(|row| row["id"].as_str()) else {
            return Ok(ids);
        };
        after = last.to_string();
        for row in &page {
            let (Some(id), Some(stored)) = (row["id"].as_str(), row["email"].as_str()) else {
                continue;
            };
            if stored != email && pylon_auth::normalize_email(stored) == email {
                ids.push(id.to_string());
            }
        }
    }
}

/// Every operation of the request in one update, or none of them.
fn patch_user(ctx: &RouterContext, id: &str, body: &str) -> Result<Response, Response> {
    let request: ScimPatchRequest = parse(body)?;
    let mut updates = Map::new();
    for op in &request.operations {
        let fields =
            scim::patch_op_updates(op).map_err(|e| scim_error(400, &e, Some("invalidValue")))?;
        updates.extend(fields.into_iter().map(|(name, v)| (name.to_string(), v)));
    }
    if updates.contains_key("scimExternalId") && !declares(ctx, "scimExternalId") {
        return Err(error(
            400,
            "The User entity needs a `scimExternalId` string field to keep `externalId`.",
        ));
    }
    if !updates.is_empty() {
        update_user(ctx, id, updates)?;
    }
    user_response(ctx, id)
}

fn replace_user(ctx: &RouterContext, id: &str, body: &str) -> Result<Response, Response> {
    let raw: Value = parse(body)?;
    let user: ScimUser = parse(body)?;
    let mut updates = json!({
        "email": plausible_email(&user)?,
        "displayName": user.pretty_display_name(),
    });
    // A request that leaves `active` out does not reactivate an account.
    if raw.get("active").is_some() {
        updates[ACTIVE] = user.active.into();
    }
    if let Some(external_id) = user.external_id {
        updates["scimExternalId"] = external_id.into();
    }
    if let Value::Object(updates) = declared(ctx, updates) {
        update_user(ctx, id, updates)?;
    }
    user_response(ctx, id)
}

fn deactivate(ctx: &RouterContext, id: &str) -> Result<(), Response> {
    update_user(ctx, id, Map::from_iter([(ACTIVE.into(), false.into())]))
}

/// Write `updates` and, when they deactivate the account, end its access. The
/// row is first: nothing that ends can start again after it.
fn update_user(ctx: &RouterContext, id: &str, updates: Map<String, Value>) -> Result<(), Response> {
    let active = updates.get(ACTIVE).and_then(Value::as_bool);
    if active.is_some() {
        require_active_field(ctx)?;
    }
    let was_active = is_active(&user_row(ctx, id)?);
    let email = updates.get("email").and_then(Value::as_str);
    let email = email.map(str::to_string);
    match ctx
        .store
        .update(entity(ctx), id, &Value::Object(updates))
        .map_err(|e| write_failure(ctx, &e, email.as_deref(), Some(id)))?
    {
        true => {}
        false => return Err(not_found()),
    }
    let Some(active) = active else {
        return Ok(());
    };
    if active != was_active {
        let action = match active {
            true => "account_reactivate",
            false => "account_deactivate",
        };
        ctx.audit.log(
            audit(ctx, AuditAction::Custom(action.into()))
                .user(id.to_string())
                .meta("by", "scim")
                .build(),
        );
    }
    if active {
        return Ok(());
    }
    // Also when the account was already inactive: the request may be the
    // second try after an error here.
    account_status::end_access(ctx, id).map_err(|e| {
        tracing::error!("[scim] ending the access of user {id} failed: {e}");
        error(
            503,
            "The user is deactivated, but some sessions may still be open. Send the request again.",
        )
    })
}

// ─── Rows ───────────────────────────────────────────────────────────────

fn entity<'a>(ctx: &'a RouterContext) -> &'a str {
    &ctx.store.manifest().auth.user.entity
}

fn declares(ctx: &RouterContext, field: &str) -> bool {
    let manifest = ctx.store.manifest();
    manifest
        .entities
        .iter()
        .find(|e| e.name == manifest.auth.user.entity)
        .is_some_and(|e| e.fields.iter().any(|f| f.name == field))
}

/// `row` without the optional SCIM fields that the User entity does not have.
fn declared(ctx: &RouterContext, row: Value) -> Value {
    let mut row = stamp_user_fields(ctx, row);
    if let Some(row) = row.as_object_mut() {
        row.retain(|name, _| {
            !matches!(name.as_str(), "scimId" | "scimExternalId") || declares(ctx, name)
        });
    }
    row
}

/// Without the field, a deactivation could not be stored.
fn require_active_field(ctx: &RouterContext) -> Result<(), Response> {
    if declares(ctx, ACTIVE) {
        return Ok(());
    }
    Err(error(
        501,
        "The User entity needs a `scimActive` boolean field.",
    ))
}

fn user_row(ctx: &RouterContext, id: &str) -> Result<Value, Response> {
    ctx.store
        .get_by_id(entity(ctx), id)
        .map_err(|e| read_failure(&e))?
        .ok_or_else(not_found)
}

fn user_response(ctx: &RouterContext, id: &str) -> Result<Response, Response> {
    Ok((200, to_json(&scim_user(&user_row(ctx, id)?))))
}

fn is_active(row: &Value) -> bool {
    row.get(ACTIVE).and_then(Value::as_bool).unwrap_or(true)
}

fn scim_user(row: &Value) -> ScimUser {
    let text = |name: &str| row.get(name).and_then(Value::as_str).map(String::from);
    let email = text("email").unwrap_or_default();
    ScimUser {
        id: text("id"),
        user_name: email.clone(),
        active: is_active(row),
        external_id: text("scimExternalId"),
        name: None,
        emails: vec![ScimEmail {
            value: email,
            primary: Some(true),
            kind: Some("work".into()),
        }],
        display_name: text("displayName"),
        schemas: vec!["urn:ietf:params:scim:schemas:core:2.0:User".into()],
    }
}

fn plausible_email(user: &ScimUser) -> Result<String, Response> {
    let email = user.primary_email();
    if pylon_auth::is_plausible_email(&email) {
        return Ok(email);
    }
    Err(scim_error(
        400,
        "`userName` or the primary email must be an email address.",
        Some("invalidValue"),
    ))
}

// ─── Answers ────────────────────────────────────────────────────────────

fn parse<T: serde::de::DeserializeOwned>(body: &str) -> Result<T, Response> {
    serde_json::from_str(body).map_err(|e| {
        scim_error(
            400,
            &format!("invalid SCIM JSON: {e}"),
            Some("invalidSyntax"),
        )
    })
}

fn to_json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn error(status: u16, detail: &str) -> Response {
    scim_error(status, detail, None)
}

fn scim_error(status: u16, detail: &str, kind: Option<&str>) -> Response {
    let error = ScimError::new(status, detail);
    let error = match kind {
        Some(kind) => error.kind(kind),
        None => error,
    };
    (status, to_json(&error))
}

fn invalid_filter(detail: &str) -> Response {
    scim_error(400, detail, Some("invalidFilter"))
}

fn not_found() -> Response {
    error(404, "user not found")
}

fn email_taken() -> Response {
    scim_error(
        409,
        "Another user has this email address.",
        Some("uniqueness"),
    )
}

fn read_failure(e: &DataError) -> Response {
    tracing::error!("[scim] reading users failed: {e}");
    let status = match store_failure_status(&e.code) {
        503 => 503,
        _ => 500,
    };
    error(status, "The users could not be read. Try again.")
}

/// A failed write: 409 when another user has `email`, else what the store
/// says.
fn write_failure(
    ctx: &RouterContext,
    e: &DataError,
    email: Option<&str>,
    id: Option<&str>,
) -> Response {
    let holder = email.and_then(|email| {
        let row = ctx.store.lookup(entity(ctx), "email", email).ok()??;
        row.get("id").and_then(Value::as_str).map(String::from)
    });
    if holder.is_some() && holder.as_deref() != id {
        return email_taken();
    }
    tracing::warn!("[scim] writing a user failed: {e}");
    match store_failure_status(&e.code) {
        status @ 400..=499 => error(status, &e.message),
        status => error(status, "The user could not be stored. Try again."),
    }
}

// ─── Service discovery ──────────────────────────────────────────────────

/// Okta and Azure AD read these three when the connection is set up.
fn service_provider_config() -> Response {
    let config = json!({
        "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ServiceProviderConfig"],
        "documentationUri": "https://docs.pylonsync.com/auth/scim",
        "patch": {"supported": true},
        "bulk": {"supported": false, "maxOperations": 0, "maxPayloadSize": 0},
        "filter": {"supported": true, "maxResults": MAX_PAGE},
        "changePassword": {"supported": false},
        "sort": {"supported": false},
        "etag": {"supported": false},
        "authenticationSchemes": [{
            "type": "oauthbearertoken",
            "name": "Bearer Token",
            "description": "OAuth bearer token (PYLON_SCIM_TOKEN env on the server)",
        }],
    });
    (200, config.to_string())
}

fn resource_types() -> Response {
    let types = json!({
        "schemas": ["urn:ietf:params:scim:api:messages:2.0:ListResponse"],
        "totalResults": 1,
        "Resources": [{
            "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ResourceType"],
            "id": "User",
            "name": "User",
            "endpoint": "/Users",
            "schema": "urn:ietf:params:scim:schemas:core:2.0:User",
        }],
    });
    (200, types.to_string())
}

fn schemas() -> Response {
    let schemas = json!({
        "schemas": ["urn:ietf:params:scim:api:messages:2.0:ListResponse"],
        "totalResults": 1,
        "Resources": [{
            "id": "urn:ietf:params:scim:schemas:core:2.0:User",
            "name": "User",
            "description": "Pylon User (SCIM 2.0)",
            "attributes": [
                {"name": "userName", "type": "string", "required": true, "uniqueness": "server"},
                {"name": "displayName", "type": "string", "required": false},
                {"name": "active", "type": "boolean", "required": false},
                {"name": "externalId", "type": "string", "required": false},
                {"name": "emails", "type": "complex", "multiValued": true},
            ],
        }],
    });
    (200, schemas.to_string())
}
