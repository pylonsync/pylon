//! Saving an org's SSO or SAML config, and finding the org that signs in the
//! addresses of a domain.
//!
//! A domain belongs to one org. An org that proves a domain takes it from an
//! org that no longer exists or whose DNS proof is gone; see
//! [`pylon_auth::sso_domains`].

use std::time::Instant;

use pylon_auth::org_sso::{DomainConflictError, SsoStoreError};
use pylon_auth::rate_limit::AuthBucket;
use pylon_auth::sso_domains::{self, SsoDomainError, TxtLookup};
use serde_json::{json, Value};

use super::auth::{rate_limited, sso_domain_error_body};
use crate::{json_error, RouterContext};

type Response = (u16, String);

/// The `email_domains` of a config to save, each one proved by the org.
/// `deadline` ends the DNS checks.
pub(super) fn proven_domains(
    dns: &dyn TxtLookup,
    org_id: &str,
    data: &Value,
    deadline: Instant,
) -> Result<Vec<String>, Response> {
    let raw = data
        .get("email_domains")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let refused = |e: SsoDomainError| (400, sso_domain_error_body(&e));
    let domains =
        sso_domains::requested_domains(raw.iter().filter_map(Value::as_str)).map_err(refused)?;
    // No org may claim a free-mail domain, or one outside
    // PYLON_SSO_ALLOWED_DOMAINS when the operator set it.
    for domain in &domains {
        pylon_auth::org_sso::validate_claimable_domain(domain)
            .map_err(|e| (400, json_error(e.code(), &e.message())))?;
    }
    sso_domains::verify_all(dns, org_id, &domains, deadline).map_err(refused)?;
    Ok(domains)
}

/// When the DNS checks of one save must end.
pub(super) fn deadline() -> Instant {
    Instant::now() + sso_domains::VERIFY_ALL_TIMEOUT
}

/// Save a config with `upsert`, which gets the claims it may take from other
/// orgs. A conflict is settled by asking whether the other org still holds
/// the domain.
pub(super) fn save(
    ctx: &RouterContext,
    dns: &dyn TxtLookup,
    deadline: Instant,
    upsert: impl Fn(&[DomainConflictError]) -> Result<(), SsoStoreError>,
) -> Result<(), Response> {
    let mut release: Vec<DomainConflictError> = Vec::new();
    // Each turn releases one domain more.
    for _ in 0..=sso_domains::MAX_DOMAINS {
        let conflict = match upsert(&release) {
            Ok(()) => return Ok(()),
            Err(SsoStoreError::DomainClaimed(conflict)) => conflict,
            Err(SsoStoreError::Storage(e)) => {
                tracing::warn!("[org] saving an SSO config failed: {e}");
                return Err(not_saved());
            }
        };
        if release.contains(&conflict) || still_claimed(ctx, dns, deadline, &conflict)? {
            return Err((409, json_error(conflict.code(), &conflict.message())));
        }
        release.push(conflict);
    }
    Err(not_saved())
}

fn not_saved() -> Response {
    (
        503,
        json_error(
            "SSO_CONFIG_NOT_SAVED",
            "The server could not save the SSO settings. Try again",
        ),
    )
}

/// Whether the org of `conflict` exists and still proves the domain. When DNS
/// does not answer, the claim stands.
fn still_claimed(
    ctx: &RouterContext,
    dns: &dyn TxtLookup,
    deadline: Instant,
    conflict: &DomainConflictError,
) -> Result<bool, Response> {
    match ctx.orgs.exists(&conflict.claimed_by) {
        Ok(false) => return Ok(false),
        Ok(true) => {}
        Err(e) => {
            tracing::warn!("[org] reading an org failed: {} {}", e.code, e.message);
            return Err(not_saved());
        }
    }
    let proven = sso_domains::still_proven(dns, &conflict.claimed_by, &conflict.domain, deadline);
    Ok(proven.unwrap_or(true))
}

/// The answer for a config `delete`.
pub(super) fn deleted(result: Result<bool, String>) -> Response {
    match result {
        Ok(removed) => (200, json!({"deleted": removed}).to_string()),
        Err(e) => {
            tracing::warn!("[org] deleting an SSO config failed: {e}");
            (
                503,
                json_error(
                    "SSO_CONFIG_NOT_DELETED",
                    "The server could not delete the SSO settings. Try again",
                ),
            )
        }
    }
}

/// Refuse a sign-in to an org that has no row, before a user is created for
/// it.
pub(super) fn require_org(
    ctx: &RouterContext,
    org_id: &str,
) -> Result<(), (u16, &'static str, &'static str)> {
    match ctx.orgs.exists(org_id) {
        Ok(true) => Ok(()),
        Ok(false) => Err((404, "ORG_NOT_FOUND", "This organization does not exist")),
        Err(e) => {
            tracing::warn!("[org] reading an org failed: {} {}", e.code, e.message);
            Err((
                503,
                "ORG_CHECK_FAILED",
                "The server could not read the organization. Try again",
            ))
        }
    }
}

/// `GET /api/auth/sso/discover?email=`: the sign-in of the org that proves
/// the domain of `email`, OIDC before SAML. Says nothing about the user.
pub(super) fn discover(ctx: &RouterContext, dns: &dyn TxtLookup, email: &str) -> Response {
    let domain = email
        .rsplit_once('@')
        .map(|(_, d)| d.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|d| !d.is_empty());
    let Some(domain) = domain else {
        return (
            400,
            json_error("MISSING_EMAIL", "email query parameter is required"),
        );
    };
    if let Some(refused) = rate_limited(ctx, AuthBucket::SsoDiscover, None, "Too many requests") {
        return refused;
    }
    let claims = [
        ("oidc", "sso", ctx.org_sso.find_by_email_domain(&domain)),
        ("saml", "saml", ctx.saml.find_by_email_domain(&domain)),
    ];
    let mut unknown = false;
    for (kind, path, org_id) in claims {
        let Some(org_id) = org_id else { continue };
        match require_org(ctx, &org_id) {
            Ok(()) => {}
            Err((404, ..)) => continue,
            Err(_) => {
                unknown = true;
                continue;
            }
        }
        match sso_domains::proven_for_discovery(dns, &org_id, &domain) {
            Ok(true) => {
                return (
                    200,
                    json!({
                        "org_id": org_id,
                        "kind": kind,
                        "start_url": format!("/api/auth/orgs/{org_id}/{path}/start"),
                    })
                    .to_string(),
                )
            }
            Ok(false) => {}
            Err(e) => {
                tracing::warn!("[org] SSO discovery: {}", e.message());
                unknown = true;
            }
        }
    }
    if unknown {
        return (
            503,
            json_error(
                "SSO_DOMAIN_LOOKUP_FAILED",
                "The server could not check who owns this domain. Try again",
            ),
        );
    }
    (
        404,
        json_error(
            "NO_SSO_FOR_DOMAIN",
            "no org has SSO configured for that email domain",
        ),
    )
}
