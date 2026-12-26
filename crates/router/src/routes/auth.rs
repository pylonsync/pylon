//! `/api/auth/*` routes — sessions, OAuth, magic-link, password,
//! email verification, /me, /providers, /sessions, refresh.
//!
//! Returns `Some((status, body))` if this module owns the route, or
//! `None` to fall through to the next module. Behavior is identical
//! to the pre-split inline handlers in `lib.rs`; this is a pure
//! mechanical extraction so security audits can scope to one file.

use super::sign_in_browser::{
    bind_client, browser_callback, client_callback, oauth_start_url, start_url_on_callback_host,
    BrowserCallback, CallbackSite, ClientCallback, OTHER_BROWSER_CODE, OTHER_BROWSER_MESSAGE,
};
use crate::{
    complete_oauth_login_pkce, json_error, json_error_safe, json_error_with_hint, parse_query,
    redact_email, url_encode, RouterContext,
};
use pylon_http::HttpMethod;

/// Build an `AuditEventBuilder` pre-populated with the per-request
/// fields (peer IP, User-Agent header, current tenant). Caller adds
/// action-specific bits via `.user(...)`, `.failed(...)`, `.meta(...)`.
fn audit(
    ctx: &RouterContext,
    action: pylon_auth::audit::AuditAction,
) -> pylon_auth::audit::AuditEventBuilder {
    let mut b = pylon_auth::audit::AuditEventBuilder::new(action).ip(ctx.peer_ip);
    if let Some(ua) = request_user_agent(ctx) {
        b = b.user_agent(ua);
    }
    if let Some(tid) = ctx.auth_ctx.tenant_id.as_deref() {
        b = b.tenant(tid);
    }
    if let Some(uid) = ctx.auth_ctx.user_id.as_deref() {
        // Default actor = currently-logged-in user. Endpoints that
        // do "admin acts on user" override `.user(target)` after.
        b = b.actor(uid);
    }
    b
}

/// Extract the User-Agent header value (case-insensitive). Returns
/// None if absent or empty.
fn request_user_agent<'a>(ctx: &'a RouterContext) -> Option<&'a str> {
    ctx.request_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
        .map(|(_, v)| v.as_str())
        .filter(|s| !s.is_empty())
}

/// Resolve the OIDC `email_verified` claim from the app's User row.
///
/// Pylon's standard schema stores verification as an RFC 3339 datetime,
/// while custom schemas may use a boolean. Missing, false, malformed, and
/// otherwise unexpected values must remain unverified: password signup does
/// The `orgs` claim: every Org the user belongs to, as `{id, name, role}`.
///
/// This is what makes Pylon-to-Pylon federation map TENANTS and not just
/// users — the relying app can mirror a canonical org locally instead of
/// inventing an unrelated one. Reads through the same OrgStore the
/// /api/auth/orgs endpoint uses, so the claim can never disagree with what
/// the IdP's own dashboard shows. Empty array (not absent) when the user has
/// no orgs or the app doesn't declare the Org entities: the scope was
/// granted, so the claim should answer "none" rather than vanish.
fn oidc_orgs_claim(ctx: &RouterContext, user_id: &str) -> serde_json::Value {
    let list = ctx.orgs.list_for_user(user_id);
    serde_json::Value::Array(
        list.iter()
            .map(|(o, role)| {
                let mut entry = serde_json::json!({
                    "id": o.id,
                    "name": o.name,
                    "role": role.as_str(),
                });
                // `slug` when the org entity declares one — relying apps
                // build billing/portal links from it.
                if let Some(slug) = ctx.orgs.slug_of(&o.id) {
                    entry["slug"] = serde_json::Value::String(slug);
                }
                entry
            })
            .collect(),
    )
}

/// not prove that the caller controls the supplied address.
fn oidc_email_is_verified(user_row: Option<&serde_json::Value>) -> bool {
    match user_row.and_then(|row| row.get("emailVerified")) {
        Some(serde_json::Value::Bool(verified)) => *verified,
        Some(serde_json::Value::String(timestamp)) => {
            timestamp.is_ascii() && pylon_kernel::util::iso_to_epoch(timestamp).is_ok()
        }
        _ => false,
    }
}

/// Emit the email claims identically for id_tokens and userinfo responses.
fn insert_oidc_email_claims(
    claims: &mut serde_json::Map<String, serde_json::Value>,
    email: &str,
    verified: bool,
) {
    if email.is_empty() {
        return;
    }
    claims.insert("email".into(), serde_json::Value::String(email.to_string()));
    claims.insert("email_verified".into(), serde_json::Value::Bool(verified));
}

/// Mint a session pre-tagged with the parsed device label (so
/// `/api/auth/sessions` can show "Chrome on macOS" instead of the
/// raw User-Agent). Falls back to a no-device session for non-
/// browser callers without a UA header.
fn create_session_with_device(ctx: &RouterContext, user_id: String) -> pylon_auth::Session {
    let device = request_user_agent(ctx).map(pylon_auth::device::parse_user_agent);
    ctx.session_store.create_with_device(user_id, device)
}

// ---------------------------------------------------------------------------
// Platform (tenant) domains: OAuth sign-in on a customer's own host.
//
// The provider returns to this app's one registered callback, on its own
// host. When the sign-in started on a tenant host (`feedback.acme.com`), the
// callback hands the new sign-in to that host with a one-time code instead of
// setting a cookie the browser would keep for the wrong host. See
// pylon_auth::session_handoff for the security properties.
// ---------------------------------------------------------------------------

/// The host of `target` when it is an https URL on a ready platform (tenant)
/// domain of this app, lowercased without port. None for anything else,
/// including a URL with credentials in it.
fn tenant_redirect_host(ctx: &RouterContext, target: &str) -> Option<String> {
    let rest = target.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    if !(ctx.tenant_origin)(&format!("https://{authority}")) {
        return None;
    }
    Some(pylon_auth::session_handoff::normalize_host(authority))
}

/// This request's host, normalized the same way.
fn request_host_normalized(ctx: &RouterContext) -> Option<String> {
    ctx.request_host()
        .map(pylon_auth::session_handoff::normalize_host)
        .filter(|h| !h.is_empty())
}

/// A redirect target the sign-in routes may send the browser to: a trusted
/// origin (or a relative path), or an https URL on a ready tenant domain.
fn check_sign_in_redirect(ctx: &RouterContext, target: &str) -> Result<(), String> {
    match pylon_auth::validate_trusted_redirect(target, ctx.trusted_origins) {
        Ok(()) => Ok(()),
        Err(_) if tenant_redirect_host(ctx, target).is_some() => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Finish a browser OAuth sign-in. Normally: set the session cookie and
/// redirect to the callback. When the callback is on a tenant host other than
/// this one, revoke the session minted here and redirect to that host's
/// `/api/auth/handoff` with a one-time code, bound to the browser that
/// started the sign-in.
fn finish_browser_sign_in(
    ctx: &RouterContext,
    login: crate::OAuthLogin,
    state: &pylon_auth::OAuthState,
) -> Result<(), crate::OAuthError> {
    let session_token = login.session.token.as_str();
    if let Some(host) = tenant_redirect_host(ctx, &state.callback_url) {
        if request_host_normalized(ctx).as_deref() != Some(host.as_str()) {
            ctx.session_store.revoke(session_token);
            // The start endpoint sets the binding for every tenant callback.
            // Without one the handoff could be redeemed by anyone holding the
            // link, so refuse rather than hand off unbound.
            let Some(binding) = state.handoff_binding.as_deref() else {
                return Err(crate::OAuthError {
                    status: 400,
                    code: "HANDOFF_UNBOUND",
                    message: "Start the sign-in from the site you want to be signed in to.".into(),
                });
            };
            let code = ctx.session_handoff.create(
                &login.user_id,
                login.link,
                &host,
                &state.callback_url,
                Some(binding),
            );
            ctx.add_response_header(
                "Location",
                format!("https://{host}/api/auth/handoff?code={}", url_encode(&code)),
            );
            ctx.add_response_header("Cache-Control", "no-store".to_string());
            ctx.add_response_header("Referrer-Policy", "no-referrer".to_string());
            return Ok(());
        }
    }
    ctx.set_browser_session_cookie(session_token);
    ctx.add_response_header("Location", state.callback_url.clone());
    Ok(())
}

/// The callback URL registered with `provider`. Empty when it is not
/// configured.
fn oauth_redirect_uri(provider: &str) -> &'static str {
    pylon_auth::OAuthRegistry::shared()
        .get(provider)
        .map(|c| c.redirect_uri.as_str())
        .unwrap_or("")
}

/// Where to send a browser OAuth callback that must not finish here: back to
/// the start when it has to sign in again from this browser, or to the error
/// callback when another browser started it. `None` when it may finish.
///
/// A sign-in that hands off to a tenant host finishes there, where the cookie
/// is: `/api/auth/handoff` checks it before it creates a session.
fn other_browser_location(
    ctx: &RouterContext,
    provider: &str,
    state: &pylon_auth::OAuthState,
) -> Option<String> {
    if let Some(host) = tenant_redirect_host(ctx, &state.callback_url) {
        if request_host_normalized(ctx).as_deref() != Some(host.as_str()) {
            return None;
        }
    }
    let redirect_uri = oauth_redirect_uri(provider);
    match browser_callback(ctx, &CallbackSite::of(ctx, redirect_uri), state) {
        BrowserCallback::Finish => None,
        BrowserCallback::Restart => Some(start_url_on_callback_host(
            &oauth_start_url(redirect_uri, provider)
                .unwrap_or_else(|| format!("/api/auth/login/{provider}")),
            &state.callback_url,
            &state.error_callback_url,
        )),
        BrowserCallback::Refuse => {
            tracing::warn!("[oauth] callback {provider} refused: another browser started it");
            Some(sign_in_error_location(
                &state.error_callback_url,
                OTHER_BROWSER_CODE,
                OTHER_BROWSER_MESSAGE,
            ))
        }
    }
}

/// The redirect for a failed browser sign-in: the error callback with the
/// code and message appended.
fn sign_in_error_location(error_callback_url: &str, code: &str, message: &str) -> String {
    let sep = if error_callback_url.contains('?') {
        '&'
    } else {
        '?'
    };
    format!(
        "{error_callback_url}{sep}oauth_error={}&oauth_error_message={}",
        url_encode(code),
        url_encode(&truncate_chars(message, 500))
    )
}

/// Which guest session a completed sign-in may merge into the account.
#[derive(Debug, Clone, Copy)]
enum GuestMerge<'a> {
    /// The identity was proved in this request (password, magic code,
    /// passkey, SIWE, phone code, an id_token from a native app, a
    /// trusted mint): the caller's guest session merges.
    Caller,
    /// A link or redirect flow finished in this request. Its start
    /// recorded the guest session that began it (`None` when no guest
    /// did). The caller's guest session merges only when it is that one:
    /// an attacker who hands a victim their own magic link signs the victim
    /// in to the attacker's account but does not move the victim's guest
    /// rows into it.
    StartedBy(Option<&'a str>),
}

/// The guest user id of the caller, recorded when a link or redirect
/// flow starts (see [`GuestMerge::StartedBy`]).
fn guest_binding(ctx: &RouterContext) -> Option<String> {
    if ctx.auth_ctx.is_guest {
        ctx.auth_ctx.user_id.clone()
    } else {
        None
    }
}

/// Bookkeeping for a caller who just signed in as `user_id`: the guest
/// merge ([`maybe_merge_anonymous`]) and the SignIn audit record, plus an
/// AnonymousMerge record when a guest session was merged.
///
/// Every route that answers with a new session for a caller who proved an
/// identity calls this or [`merge_guest_into`], so a guest who signs in
/// keeps their rows and loses the guest token on every path. `merge` says
/// which guest session may merge.
fn complete_sign_in(
    ctx: &RouterContext,
    user_id: &str,
    method: &str,
    meta: &[(&str, &str)],
    merge: GuestMerge,
) {
    let mut event = audit(ctx, pylon_auth::audit::AuditAction::SignIn)
        .user(user_id.to_string())
        .actor(user_id.to_string())
        .meta("method", method.to_string());
    for (key, value) in meta {
        event = event.meta(key.to_string(), value.to_string());
    }
    let merged = maybe_merge_anonymous(ctx, user_id, merge);
    ctx.audit.log(event.build());
    log_guest_merge(ctx, user_id, merged);
}

/// The guest half of [`complete_sign_in`], for routes that write their own
/// audit record (sign-up, password reset) or already wrote the sign-in
/// record (the tenant-host hand-off after an OAuth callback).
fn merge_guest_into(ctx: &RouterContext, user_id: &str, merge: GuestMerge) {
    let merged = maybe_merge_anonymous(ctx, user_id, merge);
    log_guest_merge(ctx, user_id, merged);
}

fn log_guest_merge(
    ctx: &RouterContext,
    user_id: &str,
    merged: Option<(String, crate::merge::MergeResult)>,
) {
    if let Some((from, summary)) = merged {
        ctx.audit.log(
            audit(ctx, pylon_auth::audit::AuditAction::AnonymousMerge)
                .user(user_id.to_string())
                .actor(user_id.to_string())
                .meta("from_user_id", from)
                .meta("rows_updated", summary.rows_updated.to_string())
                .meta("entities", summary.entities_csv())
                .build(),
        );
    }
}

/// Wave-8 — `GET /api/auth/orgs/<org_id>/sso/start`. Reads the org's
/// SSO config, validates the caller-supplied callback URLs against
/// `PYLON_TRUSTED_ORIGINS`, mints a PKCE-protected state token, and
/// 302s to the IdP's authorization endpoint.
fn handle_org_sso_start(ctx: &RouterContext, org_id: &str, raw: &str) -> (u16, String) {
    let config = match ctx.org_sso.get(org_id) {
        Some(c) => c,
        None => {
            return (
                404,
                json_error("SSO_NOT_CONFIGURED", "org has no SSO configured"),
            )
        }
    };
    let query = raw.split_once('?').map(|(_, q)| q).unwrap_or("");
    let params = parse_query(query);
    let callback = match params.get("callback") {
        Some(c) if !c.is_empty() => c.clone(),
        _ => {
            return (
                400,
                json_error("MISSING_CALLBACK", "callback URL is required"),
            )
        }
    };
    let error_callback = params
        .get("error_callback")
        .cloned()
        .unwrap_or_else(|| callback.clone());
    // Reuse the global trusted-origins allowlist — same protection as
    // the regular OAuth start endpoint. Without this, an attacker can
    // direct the IdP redirect at any origin they control.
    if let Err(e) = pylon_auth::validate_trusted_redirect(&callback, ctx.trusted_origins) {
        return (
            403,
            json_error("UNTRUSTED_CALLBACK", &format!("callback rejected: {e}")),
        );
    }
    if let Err(e) = pylon_auth::validate_trusted_redirect(&error_callback, ctx.trusted_origins) {
        return (
            403,
            json_error(
                "UNTRUSTED_ERROR_CALLBACK",
                &format!("error_callback rejected: {e}"),
            ),
        );
    }
    // Build redirect URI matching the callback endpoint we'll hit.
    // Apps configure the IdP with this exact URL on their end.
    let redirect_uri = match build_sso_redirect_uri(ctx, org_id) {
        Some(u) => u,
        None => {
            return (
                500,
                json_error(
                    "REDIRECT_URI_UNAVAILABLE",
                    "set PYLON_PUBLIC_URL so SSO callbacks can reach the server",
                ),
            )
        }
    };
    let site = CallbackSite::of(ctx, &redirect_uri);
    if site.start_there(ctx, &params) {
        let start = redirect_uri.trim_end_matches("callback").to_string() + "start";
        ctx.add_response_header(
            "Location",
            start_url_on_callback_host(&start, &callback, &error_callback),
        );
        return (302, String::new());
    }
    let (_, browser_binding) = site.bind(ctx);
    let pkce = pylon_auth::generate_pkce();
    let state = pylon_auth::org_sso::random_state();
    // OIDC §3.1.2.1: nonce binds the id_token to this specific
    // AuthnRequest. The IdP echoes it in the id_token's `nonce` claim;
    // the callback rejects any id_token whose nonce doesn't match.
    let nonce = pylon_auth::org_sso::random_state();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    ctx.org_sso
        .save_state(pylon_auth::org_sso::OrgSsoStateRecord {
            state: state.clone(),
            org_id: org_id.to_string(),
            pkce_verifier: pkce.code_verifier,
            nonce: nonce.clone(),
            callback_url: callback,
            error_callback_url: error_callback,
            created_at: now,
            guest_binding: guest_binding(ctx),
            browser_binding: Some(browser_binding),
        });
    // OIDC authorization request: response_type=code, scope=openid email
    // profile, S256 PKCE, nonce per §3.1.2.1.
    let target = format!(
        "{auth}?response_type=code&client_id={cid}&redirect_uri={ruri}&scope={scope}&state={state}&nonce={nonce}&code_challenge={chal}&code_challenge_method=S256",
        auth = config.authorization_endpoint,
        cid = url_encode(&config.client_id),
        ruri = url_encode(&redirect_uri),
        scope = url_encode("openid email profile"),
        state = url_encode(&state),
        nonce = url_encode(&nonce),
        chal = url_encode(&pkce.code_challenge),
    );
    ctx.add_response_header("Location", target);
    (302, String::new())
}

/// Wave-8 — `GET /api/auth/orgs/<org_id>/sso/callback?code=…&state=…`.
/// Single-use state consumption + token exchange + userinfo fetch +
/// auto-join + session mint. On error: 302 to the operator-configured
/// `error_callback_url`.
fn handle_org_sso_callback(ctx: &RouterContext, org_id: &str, raw: &str) -> (u16, String) {
    let query = raw.split_once('?').map(|(_, q)| q).unwrap_or("");
    let params = parse_query(query);
    let state_token = match params.get("state") {
        Some(s) if !s.is_empty() => s.clone(),
        _ => {
            return (
                400,
                json_error("MISSING_STATE", "state parameter is required"),
            )
        }
    };
    let code = match params.get("code") {
        Some(c) if !c.is_empty() => c.clone(),
        _ => {
            return (
                400,
                json_error("MISSING_CODE", "code parameter is required"),
            )
        }
    };
    let state_record = match ctx.org_sso.take_state(&state_token, org_id) {
        Some(r) => r,
        None => {
            return (
                403,
                json_error(
                    "INVALID_SSO_STATE",
                    "state is unknown, expired, or for a different org",
                ),
            );
        }
    };
    let config = match ctx.org_sso.get(org_id) {
        Some(c) => c,
        None => {
            return (
                404,
                json_error("SSO_NOT_CONFIGURED", "org has no SSO configured"),
            )
        }
    };
    let redirect_uri = match build_sso_redirect_uri(ctx, org_id) {
        Some(u) => u,
        None => {
            return (
                500,
                json_error(
                    "REDIRECT_URI_UNAVAILABLE",
                    "set PYLON_PUBLIC_URL so SSO callbacks can reach the server",
                ),
            )
        }
    };
    if !CallbackSite::of(ctx, &redirect_uri).is_bound(ctx, state_record.browser_binding.as_deref())
    {
        tracing::warn!("[auth] org sso: callback refused: another browser started it");
        return sso_error_redirect(
            ctx,
            &state_record.error_callback_url,
            OTHER_BROWSER_CODE,
            OTHER_BROWSER_MESSAGE,
        );
    }
    let (email, name) = match pylon_auth::org_sso::complete_oidc_login(
        &config,
        &code,
        &state_record.pkce_verifier,
        &redirect_uri,
        &state_record.nonce,
    ) {
        Ok(v) => v,
        Err(e) => {
            return sso_error_redirect(
                ctx,
                &state_record.error_callback_url,
                e.code(),
                &e.message(),
            );
        }
    };
    // Canonicalize the IdP-supplied email so lookups intersect with
    // the user's password-signup row. See pylon_auth::normalize_email
    // for the rationale — without this, "Jane@x.com" via SSO and
    // "jane@x.com" via password create two rows.
    let email = pylon_auth::normalize_email(&email);
    let display_name = name.unwrap_or_else(|| email.clone());
    let user_id = match sso_sign_in_user(
        ctx,
        org_id,
        &config.email_domains,
        &pylon_auth::sso_domains::DohTxtLookup,
        &email,
        &display_name,
        &config.default_role,
    ) {
        Ok(id) => id,
        Err((code, message)) => {
            return sso_error_redirect(ctx, &state_record.error_callback_url, &code, &message)
        }
    };
    let session = create_session_with_device(ctx, user_id.clone());
    complete_sign_in(
        ctx,
        &user_id,
        "org_sso",
        &[("org_id", org_id)],
        GuestMerge::StartedBy(state_record.guest_binding.as_deref()),
    );
    ctx.set_browser_session_cookie(&session.token);
    ctx.add_response_header("Location", state_record.callback_url);
    (302, String::new())
}

/// The user an org's SSO assertion (OIDC or SAML) signs in as, created when
/// none has the email yet. The org joins them with its default role and
/// their pending invites are accepted.
///
/// The org owner chooses the IdP, so its `email` claim is only trusted for
/// a domain the org has proven it owns (pylon_auth::sso_domains). Without
/// that check, anyone could create an org, point it at an IdP they run, and
/// sign in as any user of the app by asserting that user's address.
pub(crate) fn sso_sign_in_user(
    ctx: &RouterContext,
    org_id: &str,
    org_domains: &[String],
    dns: &dyn pylon_auth::sso_domains::TxtLookup,
    email: &str,
    display_name: &str,
    default_role: &str,
) -> Result<String, (String, String)> {
    if let Err(e) = pylon_auth::sso_domains::check_sso_email(dns, org_id, org_domains, email) {
        tracing::warn!(
            "[auth] org sso: refused {} for org {}: {}",
            email,
            org_id,
            e.code()
        );
        return Err((e.code().to_string(), e.message()));
    }
    let now = pylon_kernel::util::now_iso();
    let user_entity = ctx.store.manifest().auth.user.entity.clone();
    let user_id = match ctx.store.lookup(&user_entity, "email", email) {
        Ok(Some(row)) => {
            let id = row["id"].as_str().unwrap_or("").to_string();
            claim_account_by_email_proof(ctx, &row).map_err(|e| (e.code, e.message))?;
            id
        }
        _ => ctx
            .store
            .insert(
                &user_entity,
                &stamp_user_fields(
                    ctx,
                    serde_json::json!({
                        "email": email,
                        "displayName": display_name,
                        "emailVerified": now,
                        "createdAt": now,
                    }),
                ),
            )
            .map_err(|e| {
                (
                    "USER_CREATE_FAILED".to_string(),
                    format!("{}: {}", e.code, e.message),
                )
            })?,
    };
    let role = ctx
        .orgs
        .parse_role(default_role)
        .unwrap_or(pylon_auth::org::OrgRole::Member);
    ctx.orgs
        .join_by_sso(org_id, &user_id, role)
        .map_err(|e| (e.code().to_string(), e.to_string()))?;
    accept_invites_for_verified_email(ctx, &user_id, email);
    Ok(user_id)
}

/// The 400 body for an SSO domain that failed verification. Carries the TXT
/// record to publish, so a dashboard can show it.
fn sso_domain_error_body(e: &pylon_auth::sso_domains::SsoDomainError) -> String {
    let mut body = serde_json::json!({
        "error": { "code": e.code(), "message": e.message() }
    });
    if let pylon_auth::sso_domains::SsoDomainError::DomainNotVerified {
        domain,
        record_name,
        record_value,
    } = e
    {
        body["error"]["domain"] = serde_json::json!(domain);
        body["error"]["record"] = serde_json::json!({
            "type": "TXT",
            "name": record_name,
            "value": record_value,
        });
    }
    body.to_string()
}

/// Build the SSO callback URL the IdP redirects to. Sources:
/// 1. `PYLON_PUBLIC_URL` env var (e.g. `https://api.pylonsync.com`) —
///    operator-set base. Required when the request didn't carry an
///    `Origin` or `X-Forwarded-Proto`/`X-Forwarded-Host` we trust.
fn build_sso_redirect_uri(ctx: &RouterContext, org_id: &str) -> Option<String> {
    let base = std::env::var("PYLON_PUBLIC_URL").ok()?;
    let trimmed = base.trim_end_matches('/');
    let _ = ctx;
    Some(format!("{trimmed}/api/auth/orgs/{org_id}/sso/callback"))
}

/// Base URL for user-facing auth EMAIL links (password reset, magic-link,
/// email-change confirm, org invite). Prefers the request's own `Origin` WHEN
/// it's a trusted origin, then falls back to `PYLON_PUBLIC_URL`.
///
/// Why prefer the request Origin: a reset/invite requested from the app's
/// Default custom domain (e.g. `https://www.notbehind.com`) should link back to
/// THAT domain — even when `PYLON_PUBLIC_URL` is stale against it (on Pylon
/// Cloud the secret lagged the Default domain for ~2 weeks). The browser sends
/// `Origin` on these POSTs and proxies pass it through unchanged, so it names
/// the domain the user is actually on.
///
/// Why the trusted-origin gate is mandatory: these links carry a valid,
/// redeemable token. Building the base from an UNVALIDATED Origin/Host would let
/// an attacker submit a reset for a victim with a spoofed origin and have the
/// token-bearing link point at their own domain (phishing / account takeover).
/// `validate_trusted_redirect` restricts the derived base to the operator's
/// explicit allowlist (+ loopback for dev); anything else falls back to the
/// env var. SSO/SAML callbacks intentionally do NOT use this — those must match
/// the fixed redirect_uri registered with the IdP.
/// `400 PWNED_PASSWORD` when HIBP lists `password` in a breach. The check
/// is skipped when `PYLON_DISABLE_HIBP=1`, and on an HIBP error or timeout:
/// sign-up and password changes keep working while the service is down,
/// and the skip is logged.
fn pwned_password_error(password: &str) -> Option<(u16, String)> {
    if std::env::var("PYLON_DISABLE_HIBP").ok().as_deref() == Some("1") {
        return None;
    }
    match pylon_auth::password::check_pwned(password) {
        Ok(0) => None,
        Ok(n) => Some((
            400,
            json_error_safe(
                "PWNED_PASSWORD",
                "This password has appeared in known data breaches. Choose a different one.",
                &format!("HIBP returned {n} occurrences"),
            ),
        )),
        Err(e) => {
            tracing::warn!("[auth] breached-password check skipped: {e}");
            None
        }
    }
}

/// `403 OPERATOR_SESSION` for a Studio operator (an `op_` id with no row
/// in the app's User entity): an operator runs the deployment and must not
/// create, own, or switch into the app's orgs. The runtime already treats
/// operator sessions as signed out outside Studio; this holds for Studio's
/// own calls too.
fn refuse_operator_session(ctx: &RouterContext, user_id: &str) -> Option<(u16, String)> {
    if !pylon_auth::operator::is_operator_user_id(user_id) {
        return None;
    }
    let has_user_row = ctx
        .store
        .get_by_id(&ctx.store.manifest().auth.user.entity, user_id)
        .ok()
        .flatten()
        .is_some();
    (!has_user_row).then(|| {
        (
            403,
            json_error(
                "OPERATOR_SESSION",
                "A Studio operator session is not a user of this app",
            ),
        )
    })
}

/// The link an invite email carries. `PYLON_INVITE_URL` points it at the
/// app's own accept page: `{token}` in it is replaced with the invite
/// token (otherwise `token=` is appended as a query parameter), and a path
/// is joined to `base`. Unset, the link is the built-in
/// `/api/auth/invites/<token>/accept`, which accepts for a signed-in user
/// and sends a signed-out one to the login page first.
fn invite_accept_url(base: &str, invite_url: Option<&str>, token: &str) -> String {
    let token = crate::url_encode(token);
    let Some(template) = invite_url.map(str::trim).filter(|t| !t.is_empty()) else {
        return format!("{base}/api/auth/invites/{token}/accept");
    };
    let url = if template.contains("{token}") {
        template.replace("{token}", &token)
    } else if template.contains('?') {
        format!("{template}&token={token}")
    } else {
        format!("{template}?token={token}")
    };
    if url.starts_with('/') {
        format!("{base}{url}")
    } else {
        url
    }
}

fn auth_link_base(ctx: &RouterContext) -> String {
    pick_auth_base(
        ctx.request_origin(),
        ctx.trusted_origins,
        &std::env::var("PYLON_PUBLIC_URL").unwrap_or_default(),
    )
}

/// Pure core of [`auth_link_base`] — extracted so the trust decision is
/// unit-testable without constructing a `RouterContext`. Returns the request
/// `origin` only when it passes `validate_trusted_redirect` (operator allowlist
/// + loopback); otherwise the operator's `env_url`. Trailing slashes trimmed.
fn pick_auth_base(origin: Option<&str>, trusted: &[String], env_url: &str) -> String {
    if let Some(origin) = origin {
        let o = origin.trim_end_matches('/');
        if pylon_auth::validate_trusted_redirect(o, trusted).is_ok() {
            return o.to_string();
        }
    }
    env_url.trim_end_matches('/').to_string()
}

fn sso_error_redirect(
    ctx: &RouterContext,
    error_url: &str,
    code: &str,
    msg: &str,
) -> (u16, String) {
    let sep = if error_url.contains('?') { '&' } else { '?' };
    let target = format!(
        "{error_url}{sep}sso_error={code}&sso_error_message={msg}",
        code = url_encode(code),
        msg = url_encode(&truncate_chars(msg, 200)),
    );
    ctx.add_response_header("Location", target);
    (302, String::new())
}

/// Wave-9 — `GET /api/auth/orgs/<org_id>/saml/start`. Builds an
/// AuthnRequest, encodes it for the HTTP-Redirect binding, 302s to
/// the IdP. Stores RelayState + the request_id for echo-check on
/// callback.
fn handle_saml_start(ctx: &RouterContext, org_id: &str, raw: &str) -> (u16, String) {
    let config = match ctx.saml.get(org_id) {
        Some(c) => c,
        None => {
            return (
                404,
                json_error("SAML_NOT_CONFIGURED", "org has no SAML SSO configured"),
            )
        }
    };
    let query = raw.split_once('?').map(|(_, q)| q).unwrap_or("");
    let params = parse_query(query);
    let callback = match params.get("callback") {
        Some(c) if !c.is_empty() => c.clone(),
        _ => {
            return (
                400,
                json_error("MISSING_CALLBACK", "callback URL is required"),
            )
        }
    };
    let error_callback = params
        .get("error_callback")
        .cloned()
        .unwrap_or_else(|| callback.clone());
    if let Err(e) = pylon_auth::validate_trusted_redirect(&callback, ctx.trusted_origins) {
        return (
            403,
            json_error("UNTRUSTED_CALLBACK", &format!("callback rejected: {e}")),
        );
    }
    // Validate error_callback's origin before it's persisted into
    // SamlStateRecord: otherwise any signature/audience failure on ACS
    // would 302 to an attacker-controlled URL, turning a
    // malformed-Response trigger into open-redirect / CSRF payload
    // delivery.
    if let Err(e) = pylon_auth::validate_trusted_redirect(&error_callback, ctx.trusted_origins) {
        return (
            403,
            json_error(
                "UNTRUSTED_ERROR_CALLBACK",
                &format!("error_callback rejected: {e}"),
            ),
        );
    }
    let acs_url = match build_saml_acs_url(org_id) {
        Some(u) => u,
        None => {
            return (
                500,
                json_error(
                    "ACS_URL_UNAVAILABLE",
                    "set PYLON_PUBLIC_URL so the IdP can POST to the ACS endpoint",
                ),
            );
        }
    };
    // Wave-9 P2 fix: refuse to fall back to acs_url when
    // PYLON_SAML_ENTITY_ID is unset. Audience drift between start and
    // ACS (operator changes PYLON_PUBLIC_URL between requests, or two
    // replicas hold different values) silently breaks every in-flight
    // login. Hard-fail at start time so operators see the misconfig.
    let sp_entity_id = match std::env::var("PYLON_SAML_ENTITY_ID") {
        Ok(v) if !v.is_empty() => v,
        _ => {
            return (
                500,
                json_error(
                    "SAML_ENTITY_ID_UNSET",
                    "set PYLON_SAML_ENTITY_ID — required for stable AudienceRestriction across deploys",
                ),
            );
        }
    };
    let site = CallbackSite::of(ctx, &acs_url);
    if site.start_there(ctx, &params) {
        let start = acs_url.trim_end_matches("acs").to_string() + "start";
        ctx.add_response_header(
            "Location",
            start_url_on_callback_host(&start, &callback, &error_callback),
        );
        return (302, String::new());
    }
    let (_, browser_binding) = site.bind(ctx);
    let (request_id, xml) =
        pylon_auth::saml::build_authn_request(&sp_entity_id, &config.idp_sso_url, &acs_url);
    use rand::RngCore;
    let mut rs_bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut rs_bytes);
    use base64::Engine;
    let relay_state = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rs_bytes);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    ctx.saml.save_state(pylon_auth::saml::SamlStateRecord {
        relay_state: relay_state.clone(),
        org_id: org_id.to_string(),
        request_id,
        callback_url: callback,
        error_callback_url: error_callback,
        created_at: now,
        guest_binding: guest_binding(ctx),
        browser_binding: Some(browser_binding),
    });
    let qs = pylon_auth::saml::encode_redirect_binding(&xml, &relay_state);
    let target = format!("{}?{qs}", config.idp_sso_url);
    ctx.add_response_header("Location", target);
    (302, String::new())
}

/// Wave-9 — `POST /api/auth/orgs/<org_id>/saml/acs`. The IdP POSTs the
/// SAMLResponse + RelayState here. Validates state + signature + all
/// SAML 2.0 conditions via samael, parses the assertion, looks up/
/// creates the User row, auto-joins the org, mints a session.
fn handle_saml_acs(ctx: &RouterContext, org_id: &str, body: &str) -> (u16, String) {
    let config = match ctx.saml.get(org_id) {
        Some(c) => c,
        None => {
            return (
                404,
                json_error("SAML_NOT_CONFIGURED", "org has no SAML SSO configured"),
            )
        }
    };
    let params = parse_form_body(body);
    let saml_response = match params.get("SAMLResponse") {
        Some(s) if !s.is_empty() => s.clone(),
        _ => {
            return (
                400,
                json_error(
                    "MISSING_SAML_RESPONSE",
                    "SAMLResponse form field is required",
                ),
            )
        }
    };
    let relay_state = match params.get("RelayState") {
        Some(s) if !s.is_empty() => s.clone(),
        _ => {
            return (
                400,
                json_error("MISSING_RELAY_STATE", "RelayState form field is required"),
            )
        }
    };
    let state_record = match ctx.saml.take_state(&relay_state, org_id) {
        Some(r) => r,
        None => {
            return (
                403,
                json_error(
                    "INVALID_SAML_STATE",
                    "RelayState is unknown, expired, or for a different org",
                ),
            );
        }
    };
    let acs_url = match build_saml_acs_url(org_id) {
        Some(u) => u,
        None => {
            return (
                500,
                json_error(
                    "ACS_URL_UNAVAILABLE",
                    "set PYLON_PUBLIC_URL so SAML can verify response Recipient",
                ),
            );
        }
    };
    // Wave-9 P2 fix: refuse to fall back to acs_url when
    // PYLON_SAML_ENTITY_ID is unset. Audience drift between start and
    // ACS (operator changes PYLON_PUBLIC_URL between requests, or two
    // replicas hold different values) silently breaks every in-flight
    // login. Hard-fail at start time so operators see the misconfig.
    let sp_entity_id = match std::env::var("PYLON_SAML_ENTITY_ID") {
        Ok(v) if !v.is_empty() => v,
        _ => {
            return (
                500,
                json_error(
                    "SAML_ENTITY_ID_UNSET",
                    "set PYLON_SAML_ENTITY_ID — required for stable AudienceRestriction across deploys",
                ),
            );
        }
    };
    if !CallbackSite::of(ctx, &acs_url).is_bound(ctx, state_record.browser_binding.as_deref()) {
        tracing::warn!("[auth] saml: response refused: another browser started the sign-in");
        return saml_error_redirect(
            ctx,
            &state_record.error_callback_url,
            OTHER_BROWSER_CODE,
            OTHER_BROWSER_MESSAGE,
        );
    }
    let assertion = match pylon_auth::saml::verify_and_parse_response(
        &config,
        &sp_entity_id,
        &acs_url,
        &saml_response,
        &state_record.request_id,
    ) {
        Ok(a) => a,
        Err(e) => {
            return saml_error_redirect(
                ctx,
                &state_record.error_callback_url,
                "SAML_RESPONSE_INVALID",
                &e,
            );
        }
    };
    // Canonicalize the SAML-supplied email so lookups intersect with
    // the user's password-signup / OAuth row. See
    // pylon_auth::normalize_email for the rationale.
    let canonical_email = pylon_auth::normalize_email(&assertion.email);
    let display_name = assertion
        .name
        .clone()
        .unwrap_or_else(|| canonical_email.clone());
    let user_id = match sso_sign_in_user(
        ctx,
        org_id,
        &config.email_domains,
        &pylon_auth::sso_domains::DohTxtLookup,
        &canonical_email,
        &display_name,
        &config.default_role,
    ) {
        Ok(id) => id,
        Err((code, message)) => {
            return saml_error_redirect(ctx, &state_record.error_callback_url, &code, &message)
        }
    };
    let session = create_session_with_device(ctx, user_id.clone());
    complete_sign_in(
        ctx,
        &user_id,
        "saml",
        &[("org_id", org_id)],
        GuestMerge::StartedBy(state_record.guest_binding.as_deref()),
    );
    ctx.set_browser_session_cookie(&session.token);
    ctx.add_response_header("Location", state_record.callback_url);
    (302, String::new())
}

fn build_saml_acs_url(org_id: &str) -> Option<String> {
    let base = std::env::var("PYLON_PUBLIC_URL").ok()?;
    let trimmed = base.trim_end_matches('/');
    Some(format!("{trimmed}/api/auth/orgs/{org_id}/saml/acs"))
}

fn saml_error_redirect(
    ctx: &RouterContext,
    error_url: &str,
    code: &str,
    msg: &str,
) -> (u16, String) {
    let sep = if error_url.contains('?') { '&' } else { '?' };
    let target = format!(
        "{error_url}{sep}saml_error={code}&saml_error_message={msg}",
        code = url_encode(code),
        msg = url_encode(&truncate_chars(msg, 200)),
    );
    ctx.add_response_header("Location", target);
    (302, String::new())
}

fn parse_form_body(body: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    for pair in body.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(form_decode(k), form_decode(v));
    }
    out
}

fn form_decode(s: &str) -> String {
    // application/x-www-form-urlencoded: + → space, %XX hex.
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            // Wave-9 P3 fix: original guard was `i + 2 < bytes.len()`
            // which leaves `%X` (one trailing hex digit, no second) and
            // `%` (no trailing hex at all) decoded as the literal `%`
            // byte while only advancing 1, so the partial sequence gets
            // re-parsed as data — RelayState comparisons could mismatch
            // under hostile encoding. Require both bytes available AND
            // both valid hex; on failure, push the literal `%` and
            // advance by 1 so the malformed escape still appears
            // verbatim (rather than getting silently dropped).
            b'%' if i + 2 < bytes.len()
                && bytes[i + 1].is_ascii_hexdigit()
                && bytes[i + 2].is_ascii_hexdigit() =>
            {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            _ => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

/// UTF-8-safe truncation. `&s[..n]` panics if `n` lands inside a
/// multi-byte char boundary; `s.chars().take(n)` is `O(n)` but always
/// valid. Used for error-message truncation in 302-redirect payloads
/// where samael / IdP responses can carry i18n cert subjects.
fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

#[cfg(test)]
mod auth_link_base_tests {
    use super::pick_auth_base;

    #[test]
    fn prefers_a_trusted_request_origin_over_the_env_url() {
        let trusted = vec!["https://www.notbehind.com".to_string()];
        // Reset requested from the Default custom domain → link back to it, even
        // though PYLON_PUBLIC_URL still points at the stale system domain.
        assert_eq!(
            pick_auth_base(
                Some("https://www.notbehind.com"),
                &trusted,
                "https://notbehind.pyln.dev",
            ),
            "https://www.notbehind.com",
        );
    }

    #[test]
    fn falls_back_to_env_url_for_untrusted_or_missing_origin() {
        let trusted = vec!["https://www.notbehind.com".to_string()];
        // SECURITY: an attacker-controlled Origin must NOT be used — the link
        // carries a redeemable token, so it falls back to the operator's URL.
        assert_eq!(
            pick_auth_base(Some("https://evil.example"), &trusted, "https://safe.app"),
            "https://safe.app",
        );
        // Non-browser caller (no Origin) → env URL.
        assert_eq!(
            pick_auth_base(None, &trusted, "https://safe.app"),
            "https://safe.app"
        );
    }

    #[test]
    fn trims_trailing_slashes_on_both_paths() {
        let trusted = vec!["https://www.notbehind.com".to_string()];
        assert_eq!(
            pick_auth_base(Some("https://www.notbehind.com/"), &trusted, "x"),
            "https://www.notbehind.com",
        );
        assert_eq!(
            pick_auth_base(None, &trusted, "https://safe.app/"),
            "https://safe.app"
        );
    }
}

#[cfg(test)]
mod truncate_chars_tests {
    use super::truncate_chars;

    #[test]
    fn truncates_on_a_char_boundary_without_panicking() {
        // A naive `&s[..max]` panics here: byte index `max` would land inside
        // the 3-byte '€'. truncate_chars must cut on a CHAR boundary.
        let s = "€".repeat(600); // 600 chars, 1800 bytes
        let out = truncate_chars(&s, 500);
        assert_eq!(out.chars().count(), 500);
        assert!(out.is_char_boundary(out.len()), "result is valid UTF-8");
        // Shorter-than-limit strings pass through untouched.
        assert_eq!(truncate_chars("ok", 500), "ok");
    }
}

/// Per-IP cap on minting guest sessions (`/api/auth/guest` and its alias
/// `/api/auth/anonymous`). Both routes share one bucket, so an alias can't
/// double the allowance. `ctx.peer_ip` is the client IP after the
/// runtime's trusted-proxy resolution. The cap is
/// `PYLON_AUTH_GUEST_IP_PER_MIN` (default 120 per minute), keyed by /64 for IPv6.
fn guest_issue_rate_limited(ctx: &RouterContext) -> Option<(u16, String)> {
    warn_on_shared_guest_address(ctx);
    let rl = pylon_auth::rate_limit::AuthRateLimiter::shared();
    match rl.check(
        pylon_auth::rate_limit::AuthBucket::GuestIssue,
        ctx.peer_ip,
        None,
    ) {
        pylon_auth::rate_limit::RateLimitDecision::Allow => None,
        pylon_auth::rate_limit::RateLimitDecision::Deny { retry_after_secs } => {
            ctx.add_response_header("Retry-After", retry_after_secs.to_string());
            Some((
                429,
                json_error_with_hint(
                    "RATE_LIMITED",
                    "Too many guest sessions from this address",
                    &format!("Try again in {retry_after_secs}s"),
                ),
            ))
        }
    }
}

/// Warn (at most every 10 minutes) when a production guest session is
/// minted for a loopback or private address. That address is a reverse
/// proxy or a shared NAT, so every client behind it shares one guest cap.
fn warn_on_shared_guest_address(ctx: &RouterContext) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST_WARNED: AtomicU64 = AtomicU64::new(0);
    if ctx.is_dev || !pylon_auth::rate_limit::is_non_public_ip(ctx.peer_ip) {
        return;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let last = LAST_WARNED.load(Ordering::Relaxed);
    if now.saturating_sub(last) < 600
        || LAST_WARNED
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    tracing::warn!(
        "[auth] guest session minted for {}, a private or loopback address. Behind a \
         reverse proxy every client shares that address and one guest-session cap \
         (PYLON_AUTH_GUEST_IP_PER_MIN). Set PYLON_TRUST_PROXY_HOPS or \
         PYLON_CLIENT_IP_HEADER so limits key on the real client.",
        ctx.peer_ip
    );
}

/// If the request arrived under a guest session whose user_id differs
/// from `to_user_id`, transfer ownership of every `id(<user_entity>)`
/// row from the guest to the authenticated user and revoke the guest
/// session. Returns `(from_user_id, summary)` when a merge ran, `None`
/// otherwise (no guest session, or the same id).
///
/// Side effects beyond the row updates:
/// - Revokes the guest session token so a leaked guest cookie can't
///   later impersonate the (now empty) guest user_id.
/// - Does NOT delete the guest user row. Apps may have FK constraints
///   that prevent deletion, and an orphan guest row with zero
///   referencing entities is harmless.
fn maybe_merge_anonymous(
    ctx: &RouterContext,
    to_user_id: &str,
    merge: GuestMerge,
) -> Option<(String, crate::merge::MergeResult)> {
    if !ctx.auth_ctx.is_guest {
        return None;
    }
    let from_user_id = ctx.auth_ctx.user_id.as_deref()?.to_string();
    if from_user_id == to_user_id {
        return None;
    }
    if let GuestMerge::StartedBy(started_by) = merge {
        if started_by != Some(from_user_id.as_str()) {
            return None;
        }
    }
    let user_entity = ctx.store.manifest().auth.user.entity.clone();
    let summary = crate::merge::transfer_user_ownership(
        ctx.store,
        ctx.change_log,
        ctx.notifier,
        &from_user_id,
        to_user_id,
        &user_entity,
    );
    // Revoke the guest session regardless of whether rows moved — the
    // guest cookie is no longer needed and leaving it valid is a small
    // session-fixation surface.
    ctx.session_store.revoke_all_for_user(&from_user_id);
    Some((from_user_id, summary))
}

/// The caller just proved control of `email` (a magic code or link, an
/// email verification code, a password-reset link, or an identity
/// provider's assertion): accept every pending invite addressed to it.
fn accept_invites_for_verified_email(ctx: &RouterContext, user_id: &str, email: &str) {
    for m in ctx.orgs.accept_pending_for_verified_email(user_id, email) {
        audit_invite_accept(ctx, user_id, &m.org_id, "verified_email");
    }
}

/// Record an accepted invite. `method` names the route that accepted it.
fn audit_invite_accept(ctx: &RouterContext, user_id: &str, org_id: &str, method: &str) {
    ctx.audit.log(
        audit(ctx, pylon_auth::audit::AuditAction::OrgInviteAccept)
            .user(user_id.to_string())
            .actor(user_id.to_string())
            .tenant(org_id.to_string())
            .meta("method", method)
            .build(),
    );
}

/// `User` fields that identify or authenticate a sign-in other than by email.
const SIGN_IN_USER_FIELDS: [&str; 6] = [
    "passwordHash",
    "totpSecret",
    "totpBackupCodes",
    "phone",
    "phoneVerified",
    "walletAddress",
];

/// Record that the caller proved control of `row`'s email address, for a
/// sign-in that found the row by that address. Call it before minting the
/// session.
///
/// Linked accounts go before sessions: an OAuth sign-in that runs at the same
/// time looks for its link again once it has a session.
///
/// Anyone can register an address they do not own, so until the first proof
/// every credential on the row may belong to somebody else. The first proof
/// removes them all (password, second factor, phone, wallet, sessions, API
/// keys, passkeys, linked accounts, connected third-party accounts, trusted
/// devices, OIDC grants, pending email changes) and stamps `emailVerified`.
///
/// Credentials stay when the request already carries a session of this user:
/// one person then holds both the account and the inbox.
///
/// `emailVerified` is written after them, so a failure part way leaves the
/// row unverified and the next sign-in runs this again. Connections go once
/// more after it: a connect request that ran at the same time stores its row
/// only while the address is unproven (`connections::AccountState`). Claims of one user run one
/// at a time (see [`lock_email_claim`]), on a fresh read of the row: of
/// two proofs that arrive together, the second must not end the session the
/// first one made. No-op for a verified row,
/// and for a User entity without an `emailVerified` field, where a first proof
/// cannot be told from a later one.
pub(crate) fn claim_account_by_email_proof(
    ctx: &RouterContext,
    row: &serde_json::Value,
) -> Result<(), pylon_http::DataError> {
    let manifest = ctx.store.manifest();
    let entity = manifest.auth.user.entity.as_str();
    let fields = manifest
        .entities
        .iter()
        .find(|e| e.name == entity)
        .map(|e| e.fields.as_slice())
        .unwrap_or_default();
    let Some(verified_field) = fields.iter().find(|f| f.name == "emailVerified") else {
        return Ok(());
    };
    if !crate::is_email_unverified(row) {
        return Ok(());
    }
    let user_id = row.get("id").and_then(|v| v.as_str()).unwrap_or("");
    if user_id.is_empty() {
        return Err(pylon_http::DataError {
            code: "INVALID_USER_ROW".into(),
            message: "User row has no id".into(),
        });
    }

    let _claim = lock_email_claim(user_id);
    let Some(row) = ctx.store.get_by_id(entity, user_id)? else {
        return Err(pylon_http::DataError {
            code: "USER_NOT_FOUND".into(),
            message: "Account no longer exists".into(),
        });
    };
    if !crate::is_email_unverified(&row) {
        return Ok(());
    }

    let holds_session = holds_session_of(ctx, user_id);
    if !holds_session {
        remove_credentials(ctx, &row, user_id, fields)?;
    }

    ctx.store.update(
        entity,
        user_id,
        &serde_json::json!({ "emailVerified": verified_value(verified_field) }),
    )?;
    if !holds_session {
        crate::delete_user_connections(ctx.store, user_id)?;
    }
    Ok(())
}

/// The account a caller who proved `row`'s phone number signs in to, for a
/// row found by that number. `None`: the number belongs to no account.
///
/// Phone sign-in stamps `phoneVerified` on the accounts it creates. A number
/// without it was written some other way and says nothing about who holds the
/// account:
///
/// - The request carries a session of the account: the number is theirs, and
///   gets its stamp.
/// - The account has no other sign-in identity (`email`, `walletAddress`): it
///   was made for this number. The proof removes every credential on it, as
///   [`claim_account_by_email_proof`] does, and stamps it.
/// - Otherwise the account belongs to somebody else. The number is taken off
///   it.
fn claim_account_by_phone_proof(
    ctx: &RouterContext,
    row: &serde_json::Value,
    fields: &[pylon_kernel::ManifestField],
) -> Result<Option<String>, pylon_http::DataError> {
    let empty = |row: &serde_json::Value, name: &str| match row.get(name) {
        None | Some(serde_json::Value::Null | serde_json::Value::Bool(false)) => true,
        Some(serde_json::Value::String(s)) => s.is_empty(),
        Some(_) => false,
    };
    let entity = ctx.store.manifest().auth.user.entity.as_str();
    let user_id = row.get("id").and_then(|v| v.as_str()).unwrap_or("");
    if !empty(row, "phoneVerified") {
        return Ok(Some(user_id.to_string()));
    }
    let _claim = lock_email_claim(user_id);
    let Some(current) = ctx.store.get_by_id(entity, user_id)? else {
        return Ok(None);
    };
    if current.get("phone") != row.get("phone") {
        return Ok(None);
    }
    if !empty(&current, "phoneVerified") {
        return Ok(Some(user_id.to_string()));
    }
    let field = |name: &str| fields.iter().find(|f| f.name == name);
    if !holds_session_of(ctx, user_id) {
        if !empty(&current, "email") || !empty(&current, "walletAddress") {
            let cleared = cleared_value(field("phone"), user_id).unwrap_or_default();
            ctx.store
                .update(entity, user_id, &serde_json::json!({ "phone": cleared }))?;
            return Ok(None);
        }
        let mut others = current.clone();
        others["phone"] = serde_json::Value::Null;
        remove_credentials(ctx, &others, user_id, fields)?;
    }
    if let Some(stamp) = field("phoneVerified").map(verified_value) {
        ctx.store.update(
            entity,
            user_id,
            &serde_json::json!({ "phoneVerified": stamp }),
        )?;
    }
    Ok(Some(user_id.to_string()))
}

/// Whether the request carries a session of `user_id`, not an API key or a
/// JWT.
fn holds_session_of(ctx: &RouterContext, user_id: &str) -> bool {
    ctx.auth_ctx.is_authenticated()
        && !ctx.auth_ctx.is_api_key_auth()
        && !ctx.auth_ctx.is_jwt_auth()
        && ctx.auth_ctx.user_id.as_deref() == Some(user_id)
}

/// The value of an `emailVerified` or `phoneVerified` field proven now.
pub(crate) fn verified_value(field: &pylon_kernel::ManifestField) -> serde_json::Value {
    if field.field_type == "bool" {
        serde_json::json!(true)
    } else {
        serde_json::json!(pylon_kernel::util::now_iso())
    }
}

/// Runs the claims of one user one at a time in this process.
fn lock_email_claim(user_id: &str) -> std::sync::MutexGuard<'static, ()> {
    use std::hash::{Hash, Hasher};
    static LOCKS: [std::sync::Mutex<()>; 64] = [const { std::sync::Mutex::new(()) }; 64];
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    user_id.hash(&mut hasher);
    let slot = hasher.finish() as usize % LOCKS.len();
    LOCKS[slot].lock().unwrap_or_else(|e| e.into_inner())
}

/// The value that empties a credential field. `None` leaves the field alone:
/// a required date or number has no empty value, and none of those fields
/// signs anybody in.
fn cleared_value(
    field: Option<&pylon_kernel::ManifestField>,
    user_id: &str,
) -> Option<serde_json::Value> {
    match field {
        Some(f) if !f.optional => match f.field_type.as_str() {
            "string" | "richtext" if f.unique => {
                Some(serde_json::json!(format!("removed:{user_id}")))
            }
            "string" | "richtext" => Some(serde_json::json!("")),
            "bool" => Some(serde_json::json!(false)),
            _ => None,
        },
        _ => Some(serde_json::Value::Null),
    }
}

/// The 429 for a caller over the limit of `bucket`, which counts per IP and,
/// with `account`, per account.
fn rate_limited(
    ctx: &RouterContext,
    bucket: pylon_auth::rate_limit::AuthBucket,
    account: Option<&str>,
    message: &str,
) -> Option<(u16, String)> {
    use pylon_auth::rate_limit::{AuthRateLimiter, RateLimitDecision};
    match AuthRateLimiter::shared().check(bucket, ctx.peer_ip, account) {
        RateLimitDecision::Allow => None,
        RateLimitDecision::Deny { retry_after_secs } => {
            ctx.add_response_header("Retry-After", retry_after_secs.to_string());
            Some((
                429,
                json_error_with_hint(
                    "RATE_LIMITED",
                    message,
                    &format!("Try again in {retry_after_secs}s"),
                ),
            ))
        }
    }
}

/// [`rate_limited`] for a guess of the user's TOTP code.
fn totp_rate_limited(ctx: &RouterContext, user_id: &str) -> Option<(u16, String)> {
    rate_limited(
        ctx,
        pylon_auth::rate_limit::AuthBucket::Login,
        Some(user_id),
        "Too many TOTP attempts",
    )
}

/// How many of each credential [`revoke_credentials`] removed.
struct RevokedCredentials {
    sessions: usize,
    api_keys: usize,
    passkeys: usize,
    accounts: usize,
    trusted_devices: usize,
    oidc_grants: usize,
}

/// Remove every credential Pylon's own stores hold for a user. Fails when a
/// store cannot be cleared; calling it again finishes the job.
///
/// Sessions go first, so no request that needs one can store a new
/// credential in a store that is already clear: such a request checks its
/// session again after the write. They go once more at the end, for a sign-in
/// that read another credential before it went.
///
/// `caller_token` is the session of a caller who may have to retry. It stays
/// until everything else is gone, and the stores it can write to are cleared
/// again after it.
fn revoke_credentials(
    ctx: &RouterContext,
    user_id: &str,
    caller_token: Option<&str>,
) -> Result<RevokedCredentials, pylon_http::DataError> {
    let failed = |store: &str, e: String| {
        tracing::error!("[auth] removing the {store} of user {user_id} failed: {e}");
        pylon_http::DataError {
            code: "CREDENTIAL_STORE_FAILED".into(),
            message: "Temporary storage error; please retry".into(),
        }
    };
    let mut sessions = 0;
    match caller_token {
        None => {
            sessions += ctx
                .session_store
                .try_revoke_all_for_user(user_id)
                .map_err(|e| failed("sessions", e))?;
        }
        Some(caller) => {
            for session in ctx.session_store.list_for_user(user_id) {
                if session.token != caller
                    && ctx
                        .session_store
                        .try_revoke(&session.token)
                        .map_err(|e| failed("sessions", e))?
                {
                    sessions += 1;
                }
            }
        }
    }
    // What a session can create.
    let clear_created = || {
        let api_keys = ctx
            .api_keys
            .delete_for_user(user_id)
            .map_err(|e| failed("API keys", e))?;
        let passkeys = ctx
            .passkeys
            .delete_for_user(user_id)
            .map_err(|e| failed("passkeys", e))?;
        ctx.verification
            .revoke_for_user(user_id)
            .map_err(|e| failed("verification tokens", e))?;
        crate::delete_user_connections(ctx.store, user_id)?;
        Ok::<_, pylon_http::DataError>((api_keys, passkeys))
    };
    let (mut api_keys, mut passkeys) = clear_created()?;
    let accounts = ctx
        .account_store
        .delete_for_user(user_id)
        .map_err(|e| failed("linked accounts", e))?;
    let trusted_devices = ctx
        .trusted_devices
        .revoke_all_for_user(user_id)
        .map_err(|e| failed("trusted devices", e))?;
    let oidc_grants =
        try_revoke_oidc_grants_for_user(user_id).map_err(|e| failed("OIDC grants", e))?;
    sessions += ctx
        .session_store
        .try_revoke_all_for_user(user_id)
        .map_err(|e| failed("sessions", e))?;
    if caller_token.is_some() {
        let (late_keys, late_passkeys) = clear_created()?;
        api_keys += late_keys;
        passkeys += late_passkeys;
    }
    Ok(RevokedCredentials {
        sessions,
        api_keys,
        passkeys,
        accounts,
        trusted_devices,
        oidc_grants,
    })
}

/// Remove everything that can sign in as `row`'s user, or turn into something
/// that can.
fn remove_credentials(
    ctx: &RouterContext,
    row: &serde_json::Value,
    user_id: &str,
    fields: &[pylon_kernel::ManifestField],
) -> Result<(), pylon_http::DataError> {
    let entity = ctx.store.manifest().auth.user.entity.as_str();
    // The credentials on the row go before the sessions, so nobody can
    // sign in again between the two.
    let mut cleared = serde_json::Map::new();
    for name in SIGN_IN_USER_FIELDS {
        if row.get(name).map_or(true, |v| v.is_null()) {
            continue;
        }
        let field = fields.iter().find(|f| f.name == name);
        if let Some(empty) = cleared_value(field, user_id) {
            cleared.insert(name.into(), empty);
        }
    }
    if row.get("totpVerified").and_then(|v| v.as_bool()) == Some(true) {
        cleared.insert("totpVerified".into(), serde_json::json!(false));
    }
    let cleared_fields = cleared.keys().cloned().collect::<Vec<_>>().join(",");
    if !cleared.is_empty() {
        ctx.store
            .update(entity, user_id, &serde_json::Value::Object(cleared))?;
    }
    let revoked = revoke_credentials(ctx, user_id, None)?;
    let removed = revoked.sessions + revoked.api_keys + revoked.passkeys + revoked.accounts;
    if !cleared_fields.is_empty() || removed > 0 {
        ctx.audit.log(
            audit(
                ctx,
                pylon_auth::audit::AuditAction::Custom("email_proof_reset".into()),
            )
            .user(user_id.to_string())
            .actor(user_id.to_string())
            .meta("cleared_fields", cleared_fields)
            .meta("revoked_sessions", revoked.sessions.to_string())
            .meta("revoked_api_keys", revoked.api_keys.to_string())
            .meta("removed_passkeys", revoked.passkeys.to_string())
            .meta("removed_accounts", revoked.accounts.to_string())
            .build(),
        );
    }
    Ok(())
}

/// Whether a SIWE message signed for `domain` is for this app: the host of
/// `PYLON_PUBLIC_URL`, `PYLON_CANONICAL_HOST`, a `PYLON_TRUSTED_HOSTS` or
/// `PYLON_TRUSTED_ORIGINS` entry, a platform (tenant) domain, or loopback in
/// dev mode. The request's own `Host` header is chosen by the caller and
/// proves nothing about where the user signed.
fn siwe_domain_is_trusted(
    domain: &str,
    config: &crate::public_url::PublicOriginConfig,
    trusted_origins: &[String],
    tenant_origin: impl Fn(&str) -> bool,
    is_dev: bool,
) -> bool {
    let domain = domain.to_ascii_lowercase();
    crate::public_url::is_valid_authority(&domain)
        && (config.allows_host(&domain)
            || trusted_origins
                .iter()
                .flat_map(|o| crate::public_url::configured_hosts(o))
                .any(|h| h == domain)
            || tenant_origin(&format!("https://{domain}"))
            || (is_dev && crate::public_url::is_loopback_host(&domain)))
}

/// The 403 for a caller that authenticated with an API key or a JWT, on a
/// route that issues or manages credentials. An API key can be scoped and
/// revoked, and a JWT ends with its session; a credential obtained through
/// one of them would escape that.
fn refuse_delegated(ctx: &RouterContext, message: &str) -> Option<(u16, String)> {
    if ctx.auth_ctx.is_api_key_auth() {
        Some((403, json_error("API_KEY_AUTH_FORBIDDEN", message)))
    } else if ctx.auth_ctx.is_jwt_auth() {
        Some((403, json_error("JWT_AUTH_FORBIDDEN", message)))
    } else {
        None
    }
}

/// The caller's session, for a route that issues another credential to its
/// user: a second session, a JWT, an API key, a passkey, an OIDC code, an
/// email change.
///
/// The request's identity was resolved before its body was read, which can
/// take two minutes, and other servers can revoke a session. So the stored
/// session is read again here: a credential must not come out of a session
/// that ended in the meantime. Refuses API keys, JWTs, guests, the admin
/// token and Studio operators, who are not users of the app.
fn require_current_session(
    ctx: &RouterContext,
    auth_token: Option<&str>,
    message: &str,
) -> Result<pylon_auth::Session, (u16, String)> {
    if let Some(refused) = refuse_delegated(ctx, message) {
        return Err(refused);
    }
    let session = auth_token
        .filter(|_| ctx.auth_ctx.is_authenticated())
        .and_then(|token| ctx.session_store.get_current(token))
        .filter(|s| Some(&s.user_id) == ctx.auth_ctx.user_id.as_ref())
        .ok_or_else(|| (401, json_error("AUTH_REQUIRED", message)))?;
    match refuse_operator_session(ctx, &session.user_id) {
        Some(refused) => Err(refused),
        None => Ok(session),
    }
}

/// Store the caller's active org. `Some` is the error response.
fn select_tenant(
    ctx: &RouterContext,
    token: &str,
    tenant_id: Option<String>,
) -> Option<(u16, String)> {
    match ctx.session_store.try_set_tenant(token, tenant_id) {
        Ok(true) => None,
        Ok(false) => Some((
            401,
            json_error("AUTH_REQUIRED", "Selecting an org requires a session"),
        )),
        Err(e) => Some(session_store_failure(&e)),
    }
}

/// The answer when a session change could not be stored.
fn session_store_failure(e: &str) -> (u16, String) {
    tracing::error!("[auth] session store: {e}");
    (
        503,
        json_error(
            "SESSION_STORE_FAILED",
            "The session change was not saved. Try again.",
        ),
    )
}

/// The signed-in user's email when it is verified (`emailVerified` on the
/// User row is `true` or a valid timestamp). Errors when there is no
/// session, no email, or no verification; a User entity without an `emailVerified` field can never
/// be verified here.
fn verified_email(ctx: &RouterContext) -> Result<(String, String), (u16, String)> {
    let user_id = ctx
        .auth_ctx
        .user_id
        .clone()
        .ok_or_else(|| (401, json_error("AUTH_REQUIRED", "Login required")))?;
    let row = ctx
        .store
        .get_by_id(&ctx.store.manifest().auth.user.entity, &user_id)
        .ok()
        .flatten()
        .ok_or_else(|| (401, json_error("AUTH_REQUIRED", "Login required")))?;
    let email = row
        .get("email")
        .and_then(|v| v.as_str())
        .ok_or_else(|| (400, json_error("NO_EMAIL", "Account has no email")))?;
    if !oidc_email_is_verified(Some(&row)) {
        return Err((
            403,
            json_error(
                "EMAIL_NOT_VERIFIED",
                "Verify your email address first. The User entity needs an `emailVerified` datetime field to record it.",
            ),
        ));
    }
    Ok((user_id, pylon_auth::normalize_email(email)))
}

/// Optional fields the auth routes stamp on the User row for
/// convenience. An app's User entity may leave any of them out, so a write
/// drops the ones the entity does not declare. Other fields (`email`,
/// `passwordHash`) pass through, so a missing essential field still fails
/// loudly.
const OPTIONAL_USER_STAMPS: &[&str] = &[
    "displayName",
    "avatarColor",
    "emailVerified",
    "createdAt",
    "updatedAt",
];

/// `row` without the [`OPTIONAL_USER_STAMPS`] the User entity does not
/// declare. A verification time becomes `true` for a boolean `emailVerified`
/// or `phoneVerified`.
fn stamp_user_fields(ctx: &RouterContext, row: serde_json::Value) -> serde_json::Value {
    let manifest = ctx.store.manifest();
    let Some(user) = manifest
        .entities
        .iter()
        .find(|e| e.name == manifest.auth.user.entity)
    else {
        return row;
    };
    let serde_json::Value::Object(mut obj) = row else {
        return row;
    };
    obj.retain(|k, _| {
        !OPTIONAL_USER_STAMPS.contains(&k.as_str()) || user.fields.iter().any(|f| &f.name == k)
    });
    for name in ["emailVerified", "phoneVerified"] {
        let Some(field) = user.fields.iter().find(|f| f.name == name) else {
            continue;
        };
        if obj.get(name).is_some_and(|v| v.is_string()) && field.field_type == "bool" {
            obj.insert(name.into(), verified_value(field));
        }
    }
    serde_json::Value::Object(obj)
}

pub(crate) fn handle(
    ctx: &RouterContext,
    method: HttpMethod,
    url: &str,
    body: &str,
    auth_token: Option<&str>,
) -> Option<(u16, String)> {
    // POST /api/auth/session
    //
    // Mints a session for an arbitrary user_id. This is a privileged operation
    // — there is NO credential check here, only an admin/dev gate. Production
    // code must go through `/api/auth/magic/verify` or the OAuth callback.
    // Historically this route was ungated and any caller could become any
    // user. Now: dev mode OR admin token required.
    if url == "/api/auth/session" && method == HttpMethod::Post {
        if !ctx.is_dev && !ctx.auth_ctx.is_unscoped_admin() {
            return Some((
                403,
                json_error(
                    "FORBIDDEN",
                    "/api/auth/session requires global admin auth in non-dev mode",
                ),
            ));
        }
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe(
                        "INVALID_JSON",
                        "Invalid request body",
                        &format!("Invalid JSON: {e}"),
                    ),
                ));
            }
        };
        let user_id = match data.get("user_id").and_then(|v| v.as_str()) {
            Some(id) => id.to_string(),
            None => return Some((400, json_error("MISSING_USER_ID", "user_id is required"))),
        };
        let session = ctx.session_store.create(user_id);
        return Some((
            201,
            serde_json::json!({"token": session.token, "user_id": session.user_id}).to_string(),
        ));
    }

    // GET /api/auth/me
    //
    // Cheap session/identity probe. Returns just the AuthContext
    // (`{ user_id, is_admin, roles, tenant_id }`) — no DB hit, no
    // entity fetch. Use this when all you need is "is the caller
    // signed in?" or "are they an admin?" — middleware, route gates,
    // permission checks. For the full `{ session, user }` payload
    // (with the User row from the DB), call /api/auth/session.
    //
    // AuthContext comes from the runtime's pre-route resolution —
    // calling session_store.resolve here would miss the
    // PYLON_ADMIN_TOKEN bearer-auth branch.
    if url == "/api/auth/me" && method == HttpMethod::Get {
        // Pick up orgs created upstream since sign-in. Runs on its own
        // thread and is throttled per user, so this response never
        // waits on the IdP and never depends on the result.
        #[cfg(not(target_arch = "wasm32"))]
        if let (Some(resync), Some(uid), false) = (
            ctx.org_resync,
            ctx.auth_ctx.user_id.as_deref(),
            ctx.auth_ctx.is_guest,
        ) {
            resync.spawn_if_due(uid);
        }
        let mut body = serde_json::to_value(ctx.auth_ctx)
            .ok()
            .and_then(|v| match v {
                serde_json::Value::Object(m) => Some(m),
                _ => None,
            })
            .unwrap_or_default();
        body.insert(
            "avatar_url".into(),
            avatar_url_for_user(ctx, ctx.auth_ctx.user_id.as_deref())
                .map(serde_json::Value::String)
                .unwrap_or(serde_json::Value::Null),
        );
        return Some((200, serde_json::Value::Object(body).to_string()));
    }

    // GET /api/auth/session
    //
    // Better-auth's `getSession()` shape: returns both the session
    // (auth context) AND the User row in a single round-trip. The
    // SDK uses this for layout/dashboard reads; /api/auth/me stays
    // available for the cheap session-only probe.
    //
    // - User row is fetched by id from the manifest's User entity
    //   (conventionally named "User"; configurable user-entity is
    //   a follow-up).
    // - Sensitive fields stripped: `passwordHash`, anything starting
    //   with `_` (framework-internal columns), and manifest fields marked
    //   `serverOnly`. Apps wanting a custom projection can still expose a
    //   TS `getMe` function and call it alongside this endpoint.
    // - Returns `user: null` when the caller is anonymous, a guest,
    //   or the User row was deleted out from under the session.
    // - Adds `operator: { username }` when the session belongs to a Studio
    //   operator.
    if url == "/api/auth/session" && method == HttpMethod::Get {
        let auth_cfg = &ctx.store.manifest().auth;
        let user_entity = &auth_cfg.user.entity;
        let mut body = serde_json::Map::new();
        let session_value = serde_json::to_value(ctx.auth_ctx).unwrap_or(serde_json::Value::Null);
        body.insert("session".into(), session_value);
        let user_value = ctx
            .auth_ctx
            .user_id
            .as_deref()
            .filter(|_| !ctx.auth_ctx.is_guest)
            .and_then(|uid| ctx.store.get_by_id(user_entity, uid).ok().flatten())
            .map(|row| {
                crate::project_row_for_wire(ctx.store.manifest(), &auth_cfg.user, user_entity, row)
            })
            .unwrap_or(serde_json::Value::Null);
        body.insert("user".into(), user_value);
        // A Studio operator has no User row. The response names the operator
        // so Studio can show who is signed in. Only the operator's own
        // session gets it.
        if let Some(operator) = ctx
            .auth_ctx
            .user_id
            .as_deref()
            .and_then(|uid| pylon_auth::operator::find_by_user_id(ctx.account_store, uid))
        {
            body.insert(
                "operator".into(),
                serde_json::json!({ "username": operator.username }),
            );
        }
        body.insert(
            "avatar_url".into(),
            avatar_url_for_user(ctx, ctx.auth_ctx.user_id.as_deref())
                .map(serde_json::Value::String)
                .unwrap_or(serde_json::Value::Null),
        );
        return Some((200, serde_json::Value::Object(body).to_string()));
    }

    // POST /api/auth/guest
    if url == "/api/auth/guest" && method == HttpMethod::Post {
        if let Some(denied) = guest_issue_rate_limited(ctx) {
            return Some(denied);
        }
        let session = ctx.session_store.create_guest();
        ctx.maybe_set_session_cookie(&session.token);
        return Some((
            201,
            serde_json::json!({"token": session.token, "user_id": session.user_id, "guest": true})
                .to_string(),
        ));
    }

    // POST /api/auth/upgrade
    //
    // Swap a guest session's anonymous id for a real user id. Same hole as
    // /api/auth/session if ungated: a caller holding a guest token can
    // upgrade to anyone. Gate: admin auth, or dev mode, with the same
    // rationale as session mint. Real upgrade should flow through magic-code
    // verify or OAuth callback, which consume the previous guest token and
    // issue a fresh user token server-side.
    if url == "/api/auth/upgrade" && method == HttpMethod::Post {
        if !ctx.is_dev && !ctx.auth_ctx.is_unscoped_admin() {
            return Some((
                403,
                json_error(
                    "FORBIDDEN",
                    "/api/auth/upgrade requires global admin auth in non-dev mode",
                ),
            ));
        }
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe(
                        "INVALID_JSON",
                        "Invalid request body",
                        &format!("Invalid JSON: {e}"),
                    ),
                ));
            }
        };
        let user_id = match data.get("user_id").and_then(|v| v.as_str()) {
            Some(id) => id.to_string(),
            None => return Some((400, json_error("MISSING_USER_ID", "user_id is required"))),
        };
        if let Some(token) = auth_token {
            if ctx.session_store.upgrade(token, user_id.clone()) {
                return Some((
                    200,
                    serde_json::json!({"upgraded": true, "user_id": user_id}).to_string(),
                ));
            }
        }
        return Some((
            400,
            json_error("UPGRADE_FAILED", "No valid session to upgrade"),
        ));
    }

    // POST /api/auth/select-org
    //
    // Switch the caller's active tenant (organization). The server does a
    // membership check against OrgMember before committing — a client can't
    // impersonate an org it doesn't belong to. Pass `{ orgId: null }` to
    // leave all orgs (back to the login lobby).
    if url == "/api/auth/select-org" && method == HttpMethod::Post {
        let token = match auth_token {
            Some(t) => t,
            None => return Some((401, json_error("UNAUTHENTICATED", "missing bearer token"))),
        };
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(id) => id,
            None => return Some((401, json_error("UNAUTHENTICATED", "anonymous session"))),
        };
        if let Some(refused) = refuse_operator_session(ctx, user_id) {
            return Some(refused);
        }
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe(
                        "INVALID_JSON",
                        "Invalid request body",
                        &format!("Invalid JSON: {e}"),
                    ),
                ));
            }
        };
        let target = data.get("orgId").and_then(|v| {
            if v.is_null() {
                Some(String::new())
            } else {
                v.as_str().map(String::from)
            }
        });
        let target = match target {
            Some(t) => t,
            None => {
                return Some((
                    400,
                    json_error("MISSING_ORG_ID", "orgId is required (or null)"),
                ));
            }
        };
        if target.is_empty() {
            // Clear the active org — the user is dropping out of all tenants.
            if let Some(failed) = select_tenant(ctx, token, None) {
                return Some(failed);
            }
            // Push session-changed over WS so every tab connected as
            // this user refreshes immediately. App code calling
            // /api/auth/select-org via raw fetch no longer needs the
            // manual notifySessionChanged() step — the SDK's
            // SyncEngine handles the envelope (refreshResolvedSession
            // + replica reset on tenant flip). The local-mutation
            // path AND the cluster bus both fan out.
            ctx.notifier.notify_session_changed(user_id, None);
            return Some((200, serde_json::json!({"tenantId": null}).to_string()));
        }
        // Resolve through OrgStore so renamed membership entities and the
        // manifest role allowlist are applied consistently.
        if ctx.org_role(&target, user_id).is_some() {
            if let Some(failed) = select_tenant(ctx, token, Some(target.clone())) {
                return Some(failed);
            }
            ctx.notifier.notify_session_changed(user_id, Some(&target));
            return Some((200, serde_json::json!({"tenantId": target}).to_string()));
        }
        return Some((
            403,
            json_error(
                "NOT_A_MEMBER",
                "you are not a member of the target organization",
            ),
        ));
    }

    // POST /api/auth/magic/send
    if url == "/api/auth/magic/send" && method == HttpMethod::Post {
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe(
                        "INVALID_JSON",
                        "Invalid request body",
                        &format!("Invalid JSON: {e}"),
                    ),
                ));
            }
        };
        let email = match data.get("email").and_then(|v| v.as_str()) {
            // Canonicalize the same way password/register does so a
            // user who alternates between "Jane@x.com" and "jane@x.com"
            // gets the same magic code (and lookup later hits the same
            // row). See pylon_auth::normalize_email rationale.
            Some(e) => pylon_auth::normalize_email(e),
            None => return Some((400, json_error("MISSING_EMAIL", "email is required"))),
        };
        if !pylon_auth::is_plausible_email(&email) {
            return Some((
                400,
                json_error("INVALID_EMAIL", "email must be well-formed"),
            ));
        }
        // Rate limit FIRST so an attacker who lacks a valid CAPTCHA
        // token can't bypass the per-IP cap by intentionally tripping
        // the CAPTCHA-fail path repeatedly.
        let rl = pylon_auth::rate_limit::AuthRateLimiter::shared();
        if let pylon_auth::rate_limit::RateLimitDecision::Deny { retry_after_secs } = rl.check(
            pylon_auth::rate_limit::AuthBucket::Send,
            ctx.peer_ip,
            Some(&email),
        ) {
            return Some((
                429,
                json_error_with_hint(
                    "RATE_LIMITED",
                    "Too many sign-in requests",
                    &format!("Try again in {retry_after_secs}s"),
                ),
            ));
        }
        // Optional CAPTCHA gate. When PYLON_CAPTCHA_PROVIDER+SECRET
        // are set, the request must include `captchaToken`. Skipped
        // entirely when unconfigured so existing apps keep working.
        if let Some(cfg) = pylon_auth::captcha::CaptchaConfig::from_env() {
            let token = data
                .get("captchaToken")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if let Err(reason) = cfg.verify(token, Some(ctx.peer_ip)) {
                tracing::warn!("[captcha] magic/send rejected: {reason}");
                return Some((
                    400,
                    json_error("CAPTCHA_FAILED", "CAPTCHA verification failed"),
                ));
            }
        }
        if let Some(refused) = refuse_disposable_sign_up(ctx, &email) {
            return Some(refused);
        }
        let code = match ctx.magic_codes.try_create(&email) {
            Ok(c) => c,
            Err(pylon_auth::MagicCodeError::Throttled { retry_after_secs }) => {
                return Some((
                    429,
                    json_error_with_hint(
                        "RATE_LIMITED",
                        "A sign-in code was requested too recently.",
                        &format!("Try again in {retry_after_secs} seconds."),
                    ),
                ));
            }
            Err(pylon_auth::MagicCodeError::Locked { retry_after_secs }) => {
                return Some(code_locked(retry_after_secs));
            }
            Err(e) => {
                return Some((
                    500,
                    json_error(
                        "EMAIL_SEND_FAILED",
                        &format!("Could not issue code: {:?}", e),
                    ),
                ));
            }
        };
        // `emailBrand` names the product in the mail, for an app that
        // signs people in for several (pylon_auth::email_templates).
        let brand = pylon_auth::email_templates::brand_from_body(&data);
        let mut vars = std::collections::HashMap::new();
        vars.insert("code", code.as_str());
        if let Some(name) = brand.as_deref() {
            vars.insert("app_name", name);
        }
        let (subject, body_text) = pylon_auth::email_templates::render(
            pylon_auth::email_templates::EmailTemplate::MagicCode,
            &vars,
        );
        if let Err(e) = ctx.email.send(
            &pylon_kernel::EmailMessage::plain(&email, &subject, &body_text)
                .with_from_name(brand.clone()),
        ) {
            if !ctx.is_dev {
                tracing::warn!(
                    "[email] Failed to send magic code to {}: {e}",
                    redact_email(&email)
                );
                return Some((
                    500,
                    json_error("EMAIL_SEND_FAILED", "Could not send sign-in email"),
                ));
            }
        }
        let code_length = ctx.magic_codes.code_length();
        if ctx.is_dev {
            return Some((
                200,
                serde_json::json!({
                    "sent": true,
                    "email": email,
                    "codeLength": code_length,
                    "dev_code": code,
                })
                .to_string(),
            ));
        }
        return Some((
            200,
            serde_json::json!({"sent": true, "email": email, "codeLength": code_length})
                .to_string(),
        ));
    }

    // POST /api/auth/magic/verify
    if url == "/api/auth/magic/verify" && method == HttpMethod::Post {
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe(
                        "INVALID_JSON",
                        "Invalid request body",
                        &format!("Invalid JSON: {e}"),
                    ),
                ));
            }
        };
        let email_owned;
        let email = match data.get("email").and_then(|v| v.as_str()) {
            // Canonicalize so the verify path looks up the same row
            // the send path stamped — without this, a user who typed
            // "Jane@x.com" on send + "jane@x.com" on verify hit two
            // different magic-code buckets.
            Some(e) => {
                email_owned = pylon_auth::normalize_email(e);
                email_owned.as_str()
            }
            None => return Some((400, json_error("MISSING_EMAIL", "email is required"))),
        };
        let code = match data.get("code").and_then(|v| v.as_str()) {
            Some(c) => c,
            None => return Some((400, json_error("MISSING_CODE", "code is required"))),
        };
        match ctx.magic_codes.try_verify(email, code) {
            Ok(()) => {
                let now = pylon_kernel::util::now_iso();
                let user_id = match ctx.store.lookup(
                    &ctx.store.manifest().auth.user.entity,
                    "email",
                    email,
                ) {
                    Ok(Some(row)) => {
                        let id = row["id"].as_str().unwrap_or("").to_string();
                        if let Err(e) = claim_account_by_email_proof(ctx, &row) {
                            return Some(store_failure(&e));
                        }
                        id
                    }
                    _ => {
                        if let Some(refused) = refuse_disposable_account(email) {
                            return Some(refused);
                        }
                        // A failed insert used to fall back to the email
                        // address as the user id. That mints a session for a
                        // user row that does not exist: every
                        // `auth.userId == data.userId` policy then compares
                        // against an email, account deletion cannot find the
                        // row, and the address leaks into logs and into any
                        // billing provider keyed on the user id. The usual
                        // cause is a User entity whose field types do not
                        // match what is stamped here, which is exactly the
                        // thing a silent fallback hides.
                        match ctx.store.insert(
                            &ctx.store.manifest().auth.user.entity,
                            &stamp_user_fields(
                                ctx,
                                serde_json::json!({
                                    "email": email,
                                    "displayName": email,
                                    "emailVerified": now,
                                    "createdAt": now,
                                }),
                            ),
                        ) {
                            Ok(id) => id,
                            Err(e) => {
                                tracing::error!(
                                    "[auth] magic-code login: could not create the {} row for {}: {}",
                                    ctx.store.manifest().auth.user.entity,
                                    email,
                                    e
                                );
                                return Some((
                                    500,
                                    json_error(
                                        "USER_CREATE_FAILED",
                                        "Could not create the account.",
                                    ),
                                ));
                            }
                        }
                    }
                };
                accept_invites_for_verified_email(ctx, &user_id, &email.to_string());
                let session = create_session_with_device(ctx, user_id.clone());
                ctx.maybe_set_session_cookie(&session.token);
                complete_sign_in(ctx, &user_id, "magic_code", &[], GuestMerge::Caller);
                return Some((
                    200,
                    serde_json::json!({"token": session.token, "user_id": user_id, "expires_at": session.expires_at}).to_string(),
                ));
            }
            Err(pylon_auth::MagicCodeError::TooManyAttempts) => {
                return Some((
                    429,
                    json_error(
                        "RATE_LIMITED",
                        "Too many verification attempts. Request a new code.",
                    ),
                ));
            }
            Err(pylon_auth::MagicCodeError::Locked { retry_after_secs }) => {
                return Some(code_locked(retry_after_secs));
            }
            Err(_) => {}
        }
        return Some((401, json_error("INVALID_CODE", "Invalid or expired code")));
    }

    // POST /api/auth/email/send-verification
    //
    // Issues a code (PYLON_AUTH_CODE_LENGTH digits, 6 by default) to the
    // *current session's* email address and
    // ships it via the EmailSender hook. Authenticated only — the email
    // is read from the User row keyed by `ctx.auth_ctx.user_id`, never from
    // the request body, so a logged-in caller can't trigger a code for
    // someone else's address.
    if url == "/api/auth/email/send-verification" && method == HttpMethod::Post {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(id) => id,
            None => return Some((401, json_error("UNAUTHORIZED", "Sign in required"))),
        };
        let user = match ctx
            .store
            .get_by_id(&ctx.store.manifest().auth.user.entity, user_id)
        {
            Ok(Some(u)) => u,
            _ => return Some((404, json_error("USER_NOT_FOUND", "User not found"))),
        };
        let email = match user.get("email").and_then(|v| v.as_str()) {
            Some(e) => e.to_string(),
            None => {
                return Some((
                    400,
                    json_error("MISSING_EMAIL", "User has no email on file"),
                ));
            }
        };
        let code = match ctx.magic_codes.try_create(&email) {
            Ok(c) => c,
            Err(pylon_auth::MagicCodeError::Throttled { retry_after_secs }) => {
                return Some((
                    429,
                    json_error_with_hint(
                        "RATE_LIMITED",
                        "A verification code was requested too recently.",
                        &format!("Try again in {retry_after_secs} seconds."),
                    ),
                ));
            }
            Err(pylon_auth::MagicCodeError::Locked { retry_after_secs }) => {
                return Some(code_locked(retry_after_secs));
            }
            Err(e) => {
                return Some((
                    500,
                    json_error(
                        "EMAIL_SEND_FAILED",
                        &format!("Could not issue code: {:?}", e),
                    ),
                ));
            }
        };
        // An account service for several products names the product in
        // the mail (`emailBrand`, see pylon_auth::email_templates). The
        // body is optional here.
        let brand = serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|data| pylon_auth::email_templates::brand_from_body(&data));
        let mut vars = std::collections::HashMap::from([("code", code.as_str())]);
        if let Some(name) = brand.as_deref() {
            vars.insert("app_name", name);
        }
        let (subject, body_text) = pylon_auth::email_templates::render(
            pylon_auth::email_templates::EmailTemplate::EmailVerify,
            &vars,
        );
        if let Err(e) = ctx.email.send(
            &pylon_kernel::EmailMessage::plain(&email, &subject, &body_text)
                .with_from_name(brand.clone()),
        ) {
            if !ctx.is_dev {
                tracing::warn!(
                    "[email] Failed to send verification code to {}: {e}",
                    redact_email(&email)
                );
                return Some((
                    500,
                    json_error("EMAIL_SEND_FAILED", "Could not send verification email"),
                ));
            }
        }
        let code_length = ctx.magic_codes.code_length();
        if ctx.is_dev {
            return Some((
                200,
                serde_json::json!({
                    "sent": true,
                    "email": email,
                    "codeLength": code_length,
                    "dev_code": code,
                })
                .to_string(),
            ));
        }
        return Some((
            200,
            serde_json::json!({"sent": true, "email": email, "codeLength": code_length})
                .to_string(),
        ));
    }

    // POST /api/auth/email/verify
    if url == "/api/auth/email/verify" && method == HttpMethod::Post {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(id) => id,
            None => return Some((401, json_error("UNAUTHORIZED", "Sign in required"))),
        };
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe(
                        "INVALID_JSON",
                        "Invalid request body",
                        &format!("Invalid JSON: {e}"),
                    ),
                ));
            }
        };
        let code = match data.get("code").and_then(|v| v.as_str()) {
            Some(c) => c,
            None => return Some((400, json_error("MISSING_CODE", "code is required"))),
        };
        let user = match ctx
            .store
            .get_by_id(&ctx.store.manifest().auth.user.entity, user_id)
        {
            Ok(Some(u)) => u,
            _ => return Some((404, json_error("USER_NOT_FOUND", "User not found"))),
        };
        let email = match user.get("email").and_then(|v| v.as_str()) {
            Some(e) => e.to_string(),
            None => {
                return Some((
                    400,
                    json_error("MISSING_EMAIL", "User has no email on file"),
                ));
            }
        };
        match ctx.magic_codes.try_verify(&email, code) {
            Ok(()) => {
                // RFC 3339 / ISO 8601 — what the storage layer's
                // datetime columns expect. Earlier versions formatted
                // this as "<unix_seconds>Z" (e.g. "1715200712Z"),
                // which the storage adapter silently rejected. The
                // `let _ =` below then swallowed the rejection, so
                // verify returned success while emailVerified stayed
                // null forever. Bug: users could "verify" any number
                // of times and still be flagged unverified.
                let now = pylon_kernel::util::now_iso();
                accept_invites_for_verified_email(ctx, user_id, &email);
                let manifest = ctx.store.manifest();
                let verified = manifest
                    .entities
                    .iter()
                    .find(|e| e.name == manifest.auth.user.entity)
                    .and_then(|e| e.fields.iter().find(|f| f.name == "emailVerified"))
                    .map_or_else(|| serde_json::json!(now), verified_value);
                // Schemas without an emailVerified field will reject
                // the unknown column. Schemas with it (recommended)
                // accept the update. Log + return failures so a
                // misconfigured schema doesn't ship as a silent
                // forever-unverified state — the prior `let _ =`
                // pattern was the original bug.
                if let Err(e) = ctx.store.update(
                    &ctx.store.manifest().auth.user.entity,
                    user_id,
                    &serde_json::json!({ "emailVerified": verified }),
                ) {
                    tracing::warn!(
                        "[auth] email/verify: failed to persist emailVerified for user {}: {}",
                        user_id,
                        e
                    );
                    return Some((
                        500,
                        json_error_safe(
                            "PERSIST_FAILED",
                            "Email code accepted but the verified flag couldn't be saved. Check the User entity has an `emailVerified` datetime field.",
                            &format!("{e}"),
                        ),
                    ));
                }
                return Some((
                    200,
                    serde_json::json!({"verified": true, "emailVerified": now}).to_string(),
                ));
            }
            Err(pylon_auth::MagicCodeError::TooManyAttempts) => {
                return Some((
                    429,
                    json_error(
                        "RATE_LIMITED",
                        "Too many verification attempts. Request a new code.",
                    ),
                ));
            }
            Err(pylon_auth::MagicCodeError::Locked { retry_after_secs }) => {
                return Some(code_locked(retry_after_secs));
            }
            Err(_) => {}
        }
        return Some((401, json_error("INVALID_CODE", "Invalid or expired code")));
    }

    // POST /api/auth/password/register
    if url == "/api/auth/password/register" && method == HttpMethod::Post {
        if ctx.store.manifest().auth.password.sign_up_disabled {
            return Some((
                403,
                json_error(
                    "PASSWORD_SIGN_UP_DISABLED",
                    "This app does not create accounts with a password. Sign up another way.",
                ),
            ));
        }
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe(
                        "INVALID_JSON",
                        "Invalid request body",
                        &format!("Invalid JSON: {e}"),
                    ),
                ));
            }
        };
        let email = match data.get("email").and_then(|v| v.as_str()) {
            Some(e) => e.trim().to_lowercase(),
            None => return Some((400, json_error("MISSING_EMAIL", "email is required"))),
        };
        if !pylon_auth::is_plausible_email(&email) {
            return Some((
                400,
                json_error("INVALID_EMAIL", "email must be well-formed"),
            ));
        }
        // Disposable / throwaway email blocker. Operators who don't want
        // this set PYLON_EMAIL_BLOCKLIST_DISABLED=1. Refused at signup
        // because every downstream gate (org create, payment) would
        // otherwise re-litigate it — block once at the identity boundary.
        if let Some(refused) = refuse_disposable_account(&email) {
            return Some(refused);
        }
        let password = match data.get("password").and_then(|v| v.as_str()) {
            Some(p) => p,
            None => return Some((400, json_error("MISSING_PASSWORD", "password is required"))),
        };
        if let Err(e) = pylon_auth::password::validate_length(password) {
            return Some((400, json_error("WEAK_PASSWORD", &e.to_string())));
        }
        // Before the CAPTCHA check, the breach lookup and the hash, which all
        // cost more than this.
        if let Some(refused) = rate_limited(
            ctx,
            pylon_auth::rate_limit::AuthBucket::SignUp,
            Some(&email),
            "Too many sign-up requests",
        ) {
            return Some(refused);
        }
        // CAPTCHA gate (no-op when unconfigured).
        if let Some(cfg) = pylon_auth::captcha::CaptchaConfig::from_env() {
            let token = data
                .get("captchaToken")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if let Err(reason) = cfg.verify(token, Some(ctx.peer_ip)) {
                tracing::warn!("[captcha] password/register rejected: {reason}");
                return Some((
                    400,
                    json_error("CAPTCHA_FAILED", "CAPTCHA verification failed"),
                ));
            }
        }
        if let Some(err) = pwned_password_error(password) {
            return Some(err);
        }
        let display_name = data
            .get("displayName")
            .and_then(|v| v.as_str())
            .unwrap_or(email.as_str())
            .to_string();

        if let Ok(Some(_)) =
            ctx.store
                .lookup(&ctx.store.manifest().auth.user.entity, "email", &email)
        {
            return Some((409, json_error("EMAIL_TAKEN", "Email already registered")));
        }

        let hash = pylon_auth::password::hash_password(password);
        let now = pylon_kernel::util::now_iso();

        let palette = [
            "#8b5cf6", "#6366f1", "#3b82f6", "#06b6d4", "#10b981", "#84cc16", "#eab308", "#f97316",
            "#ef4444", "#ec4899",
        ];
        let mut hash_val: i32 = 0;
        for b in email.as_bytes() {
            hash_val = hash_val.wrapping_mul(31).wrapping_add(*b as i32);
        }
        let avatar_color = palette[(hash_val.unsigned_abs() as usize) % palette.len()];

        let user_id = match ctx.store.insert(
            &ctx.store.manifest().auth.user.entity,
            &stamp_user_fields(
                ctx,
                serde_json::json!({
                    "email": email,
                    "displayName": display_name,
                    "avatarColor": avatar_color,
                    "passwordHash": hash,
                    "createdAt": now,
                }),
            ),
        ) {
            Ok(id) => id,
            Err(e) => return Some(store_failure(&e)),
        };

        // Mint + send a verification code immediately so the user has
        // it waiting in their inbox by the time the dashboard mounts.
        // Failures are non-fatal — the account exists, the user can
        // re-trigger via /api/auth/email/send-verification. Don't make
        // a slow / flaky email transport block account creation.
        //
        // The dev_code echoes back in dev mode (PYLON_DEV_MODE=true) so
        // local testing doesn't require an email transport at all.
        let mut dev_code: Option<String> = None;
        match ctx.magic_codes.try_create(&email) {
            Ok(code) => {
                let brand = pylon_auth::email_templates::brand_from_body(&data);
                let mut vars = std::collections::HashMap::from([("code", code.as_str())]);
                if let Some(name) = brand.as_deref() {
                    vars.insert("app_name", name);
                }
                let (subject, body_text) = pylon_auth::email_templates::render(
                    pylon_auth::email_templates::EmailTemplate::EmailVerify,
                    &vars,
                );
                if let Err(e) = ctx.email.send(
                    &pylon_kernel::EmailMessage::plain(&email, &subject, &body_text)
                        .with_from_name(brand.clone()),
                ) {
                    tracing::warn!(
                        "[auth] post-register verification email to {} failed: {e}",
                        redact_email(&email)
                    );
                }
                if ctx.is_dev {
                    dev_code = Some(code);
                }
            }
            Err(e) => {
                tracing::warn!(
                    "[auth] post-register magic-code mint for {} failed: {:?}",
                    redact_email(&email),
                    e
                );
            }
        }

        let session = create_session_with_device(ctx, user_id.clone());
        ctx.maybe_set_session_cookie(&session.token);
        merge_guest_into(ctx, &user_id, GuestMerge::Caller);
        let mut response = serde_json::json!({
            "token": session.token,
            "user_id": user_id,
            "expires_at": session.expires_at,
            "verification_email_sent": true,
        });
        if let Some(c) = dev_code {
            response["dev_code"] = serde_json::Value::String(c);
        }
        return Some((200, response.to_string()));
    }

    // POST /api/auth/password/login
    if url == "/api/auth/password/login" && method == HttpMethod::Post {
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe(
                        "INVALID_JSON",
                        "Invalid request body",
                        &format!("Invalid JSON: {e}"),
                    ),
                ));
            }
        };
        let email = match data.get("email").and_then(|v| v.as_str()) {
            Some(e) => e.trim().to_lowercase(),
            None => return Some((400, json_error("MISSING_EMAIL", "email is required"))),
        };
        let password = match data.get("password").and_then(|v| v.as_str()) {
            Some(p) => p,
            None => return Some((400, json_error("MISSING_PASSWORD", "password is required"))),
        };

        // Rate limit BEFORE the password compare so we don't burn
        // Argon2 cycles on a brute force attempt.
        let rl = pylon_auth::rate_limit::AuthRateLimiter::shared();
        if let pylon_auth::rate_limit::RateLimitDecision::Deny { retry_after_secs } = rl.check(
            pylon_auth::rate_limit::AuthBucket::Login,
            ctx.peer_ip,
            Some(&email),
        ) {
            return Some((
                429,
                json_error_with_hint(
                    "RATE_LIMITED",
                    "Too many login attempts",
                    &format!("Try again in {retry_after_secs}s"),
                ),
            ));
        }

        let row = ctx
            .store
            .lookup(&ctx.store.manifest().auth.user.entity, "email", &email)
            .ok()
            .flatten();
        let (user_id, stored_hash): (Option<String>, Option<String>) = match row {
            Some(r) => (
                r.get("id").and_then(|v| v.as_str()).map(String::from),
                r.get("passwordHash")
                    .and_then(|v| v.as_str())
                    .map(String::from),
            ),
            None => (None, None),
        };

        let matched = match &stored_hash {
            Some(h) if !h.is_empty() => pylon_auth::password::verify_password(password, h),
            _ => {
                let _ = pylon_auth::password::verify_password(
                    password,
                    pylon_auth::password::dummy_hash(),
                );
                false
            }
        };

        if !matched {
            ctx.audit.log(
                audit(ctx, pylon_auth::audit::AuditAction::SignInFailed)
                    .user(user_id.clone().unwrap_or_else(|| email.clone()))
                    .failed("WRONG_PASSWORD")
                    .meta("method", "password")
                    .build(),
            );
            return Some((
                401,
                json_error("INVALID_CREDENTIALS", "Email or password is incorrect"),
            ));
        }

        let user_id = match user_id {
            Some(id) => id,
            None => {
                return Some((
                    500,
                    json_error("USER_NOT_FOUND", "Authenticated but user missing"),
                ));
            }
        };
        let session = create_session_with_device(ctx, user_id.clone());
        ctx.maybe_set_session_cookie(&session.token);
        complete_sign_in(ctx, &user_id, "password", &[], GuestMerge::Caller);
        return Some((
            200,
            serde_json::json!({
                "token": session.token,
                "user_id": user_id,
                "expires_at": session.expires_at,
            })
            .to_string(),
        ));
    }

    // GET /api/auth/providers
    if url == "/api/auth/providers" && method == HttpMethod::Get {
        let registry = pylon_auth::OAuthRegistry::shared();
        // Iterate the configured ids — order isn't stable across calls
        // but the frontend doesn't need it to be (it sorts by display
        // name). Sorting here would mask provider-list churn that's
        // useful in logs, so keep it as-is.
        let mut providers: Vec<serde_json::Value> = registry
            .ids()
            .filter_map(|id| {
                registry.get(id).map(|c| {
                    serde_json::json!({
                        "provider": id,
                        "auth_url": c.auth_url(),
                    })
                })
            })
            .collect();
        // Stable order in the response so the FE list doesn't reshuffle
        // every login page hit (HashMap iteration is unspecified).
        providers.sort_by(|a, b| {
            a.get("provider")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .cmp(b.get("provider").and_then(|v| v.as_str()).unwrap_or(""))
        });
        return Some((
            200,
            serde_json::to_string(&providers).unwrap_or_else(|_| "[]".into()),
        ));
    }

    // GET /api/auth/login/:provider?callback=<url>[&error_callback=<url>][&redirect=1]
    //
    // The frontend MUST pass `callback` — the URL pylon should 302 the
    // browser to after a successful OAuth handshake. Optional
    // `error_callback` is where failures land (defaults to `callback`,
    // with `?oauth_error=…&oauth_error_message=…` appended). Both URLs
    // must have origins listed in `PYLON_TRUSTED_ORIGINS` — same
    // pattern as better-auth's `trustedOrigins`. No env-var fallback;
    // an unconfigured trusted-origins list is a 400 from this route.
    if let Some(provider_raw) = url.strip_prefix("/api/auth/login/") {
        let provider = provider_raw.split('?').next().unwrap_or(provider_raw);
        if method == HttpMethod::Get {
            let registry = pylon_auth::OAuthRegistry::shared();
            let Some(config) = registry.get(provider) else {
                return Some((
                    404,
                    json_error_with_hint(
                        "PROVIDER_NOT_FOUND",
                        &format!("OAuth provider \"{provider}\" is not configured"),
                        &format!(
                            "Set PYLON_OAUTH_{}_CLIENT_ID + PYLON_OAUTH_{}_CLIENT_SECRET (and _REDIRECT). For OIDC IdPs (Auth0, Okta, Keycloak) also set PYLON_OAUTH_{}_OIDC_ISSUER.",
                            provider.to_ascii_uppercase(),
                            provider.to_ascii_uppercase(),
                            provider.to_ascii_uppercase(),
                        ),
                    ),
                ));
            };

            let query = provider_raw.split_once('?').map(|(_, q)| q).unwrap_or("");
            let params = parse_query(query);
            let callback = match params.get("callback").map(String::as_str) {
                Some(s) if !s.is_empty() => s.to_string(),
                _ => {
                    return Some((
                        400,
                        json_error_with_hint(
                            "MISSING_CALLBACK",
                            "GET /api/auth/login/:provider requires a `callback` query parameter",
                            "Add ?callback=<your-success-url>&error_callback=<your-failure-url>; both origins must be in PYLON_TRUSTED_ORIGINS",
                        ),
                    ));
                }
            };
            // error_callback defaults to callback — the frontend can
            // disambiguate via the `?oauth_error=` query param appended
            // on failure.
            let error_callback = params
                .get("error_callback")
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| callback.clone());

            // Trusted-origins gate. Both URLs validated against the
            // same allowlist so an attacker can't sneak a redirect
            // through one parameter that they couldn't through the
            // other.
            for (kind, target) in [("callback", &callback), ("error_callback", &error_callback)] {
                if let Err(err) = check_sign_in_redirect(ctx, target) {
                    tracing::warn!(
                        "[oauth] rejected {kind}={target:?} for provider {provider}: {err}"
                    );
                    return Some((
                        403,
                        json_error_with_hint(
                            "UNTRUSTED_REDIRECT",
                            &format!("OAuth {kind} redirect rejected: {err}"),
                            "Add the redirect's origin (scheme://host[:port]) to manifest.auth.trustedOrigins (or PYLON_TRUSTED_ORIGINS — comma-separated). Loopback (http://localhost[:port], 127.0.0.1, [::1]) is always trusted.",
                        ),
                    ));
                }
            }

            let want_redirect = params
                .get("redirect")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            let tenant_host = tenant_redirect_host(ctx, &callback);
            let site = match &tenant_host {
                Some(host) => CallbackSite::tenant(host),
                None => CallbackSite::of(ctx, &config.redirect_uri),
            };
            if let (true, None, Some(start)) = (
                want_redirect,
                &tenant_host,
                oauth_start_url(&config.redirect_uri, provider),
            ) {
                if site.start_there(ctx, &params) {
                    ctx.add_response_header(
                        "Location",
                        start_url_on_callback_host(&start, &callback, &error_callback),
                    );
                    return Some((302, String::new()));
                }
            }

            // PKCE: when the provider requires it (Twitter/X, Kick), the
            // auth helper mints a verifier; we stash it on the state
            // record so the callback can replay it on token exchange.
            let (auth_url, pkce_verifier) = match config.auth_url_with_pkce("") {
                Ok((u, v)) => (u, v),
                Err(e) => {
                    return Some((
                        500,
                        json_error(
                            "OAUTH_PROVIDER_BROKEN",
                            &format!("provider {provider} misconfigured: {e}"),
                        ),
                    ));
                }
            };
            // A sign-in that returns to a tenant host must start ON that
            // host, where the cookie now binds it to this browser. The
            // handoff after the callback redeems only with it.
            if let Some(host) = &tenant_host {
                if request_host_normalized(ctx).as_deref() != Some(host.as_str()) {
                    return Some((
                        400,
                        json_error(
                            "HANDOFF_WRONG_START_HOST",
                            &format!("Start a sign-in that returns to {host} from {host}."),
                        ),
                    ));
                }
            }
            let (handoff_binding, client) = if want_redirect || tenant_host.is_some() {
                (Some(site.bind(ctx).1), None)
            } else {
                (None, Some(bind_client(ctx, &site)))
            };
            let (client_value, client_binding) = client.unzip();
            let state = ctx.oauth_state.create_with_binding(
                provider,
                &callback,
                &error_callback,
                pkce_verifier,
                handoff_binding,
                client_binding,
                guest_binding(ctx),
            );
            // auth_url_with_pkce was given an empty state placeholder
            // because we mint the random state token AFTER the URL.
            // Append it now.
            let auth_url = format!("{auth_url}&state={}", url_encode(&state));
            if want_redirect {
                ctx.add_response_header("Location", auth_url);
                return Some((302, String::new()));
            }
            let mut body = serde_json::json!({"redirect": auth_url, "state": state});
            if let Some(value) = client_value {
                body["binding"] = value.into();
            }
            return Some((200, body.to_string()));
        }
    }

    // GET /api/auth/handoff?code=… — the second half of an OAuth sign-in
    // that returns to a platform (tenant) host. Runs ON the tenant host:
    // redeems the one-time code the callback minted, sets the session cookie
    // here, and redirects to the page the sign-in started from.
    if let Some(rest) = url.strip_prefix("/api/auth/handoff") {
        if method == HttpMethod::Get && (rest.is_empty() || rest.starts_with('?')) {
            let params = parse_query(rest.trim_start_matches('?'));
            let Some(code) = params.get("code").filter(|c| !c.is_empty()) else {
                return Some((400, json_error("MISSING_CODE", "code is required")));
            };
            let Some(host) = ctx.request_host() else {
                return Some((400, json_error("MISSING_HOST", "Host header is required")));
            };
            // The cookie stays until it expires: another tab may still be
            // signing in with it.
            let binding = CallbackSite::tenant(host).cookie(ctx);
            // No caching, and no Referer carrying the code.
            ctx.add_response_header("Cache-Control", "no-store".to_string());
            ctx.add_response_header("Referrer-Policy", "no-referrer".to_string());
            use pylon_auth::session_handoff::HandoffError;
            let record = match ctx.session_handoff.redeem(code, host, binding.as_deref()) {
                Ok(r) => r,
                Err(HandoffError::Invalid) => {
                    return Some((
                        400,
                        json_error(
                            "HANDOFF_INVALID",
                            "This sign-in link expired or was already used. Sign in again.",
                        ),
                    ));
                }
                Err(HandoffError::WrongHost) => {
                    return Some((
                        400,
                        json_error(
                            "HANDOFF_WRONG_HOST",
                            "This sign-in link is for a different site.",
                        ),
                    ));
                }
                Err(HandoffError::OtherBrowser) => {
                    return Some((
                        403,
                        json_error(
                            "HANDOFF_OTHER_BROWSER",
                            "Finish signing in in the browser where you started.",
                        ),
                    ));
                }
            };
            // The domain may have been detached since the callback.
            if tenant_redirect_host(ctx, &record.redirect_url).is_none() {
                return Some((
                    403,
                    json_error(
                        "HANDOFF_HOST_NOT_TRUSTED",
                        "This site no longer accepts sign-ins.",
                    ),
                ));
            }
            let session = create_session_with_device(ctx, record.user_id.clone());
            let link = &record.link;
            if let Err(e) = crate::require_link(ctx, &session, &link.provider, &link.account_id) {
                return Some((e.status, json_error(e.code, &e.message)));
            }
            // The sign-in record was written at the callback; the guest
            // session to merge is the one on this (tenant) host.
            merge_guest_into(ctx, &record.user_id, GuestMerge::Caller);
            ctx.set_browser_session_cookie(&session.token);
            ctx.add_response_header("Location", record.redirect_url);
            return Some((302, String::new()));
        }
    }

    // /api/auth/callback/:provider
    if let Some(provider_raw) = url.strip_prefix("/api/auth/callback/") {
        let provider = provider_raw.split('?').next().unwrap_or(provider_raw);

        // POST: SDK / programmatic flow OR Apple's `response_mode=form_post`
        // browser callback (Apple POSTs the redirect URL with a
        // form-encoded body when name/email scopes are requested).
        // Detect Apple by Content-Type header — the SDK flow always
        // sends JSON, the Apple flow sends form-urlencoded.
        if method == HttpMethod::Post {
            let is_form_post = ctx.request_headers.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case("content-type")
                    && v.to_ascii_lowercase()
                        .starts_with("application/x-www-form-urlencoded")
            });

            let (state, code, binding, dev_email, dev_name, is_browser) = if is_form_post {
                // Apple form-post callback. Body is
                // `state=…&code=…&id_token=…[&user=…]`.
                let params = parse_query(body);
                let state = params.get("state").map(|s| s.as_str().to_string());
                let code = params.get("code").map(|s| s.as_str().to_string());
                (state, code, None, None, None, true)
            } else {
                let data: serde_json::Value = match serde_json::from_str(body) {
                    Ok(v) => v,
                    Err(e) => {
                        return Some((
                            400,
                            json_error_safe(
                                "INVALID_JSON",
                                "Invalid request body",
                                &format!("Invalid JSON: {e}"),
                            ),
                        ));
                    }
                };
                let state = data.get("state").and_then(|v| v.as_str()).map(String::from);
                let code = data.get("code").and_then(|v| v.as_str()).map(String::from);
                let dev_email = data.get("email").and_then(|v| v.as_str()).map(String::from);
                let dev_name = data.get("name").and_then(|v| v.as_str()).map(String::from);
                let binding = data
                    .get("binding")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                (state, code, binding, dev_email, dev_name, false)
            };

            let state_record = match state
                .as_deref()
                .and_then(|s| ctx.oauth_state.validate(s, provider))
            {
                Some(r) => r,
                None => {
                    return Some((
                        403,
                        json_error(
                            "OAUTH_INVALID_STATE",
                            "Invalid or missing OAuth state parameter",
                        ),
                    ));
                }
            };

            // Before anything is exchanged, created or linked. A form post
            // without a code is the provider's error answer and signs nobody
            // in.
            let mut client = ClientCallback::Finish;
            if is_browser {
                if let Some(location) = code
                    .is_some()
                    .then(|| other_browser_location(ctx, provider, &state_record))
                    .flatten()
                {
                    ctx.add_response_header("Location", location);
                    return Some((302, String::new()));
                }
            } else {
                client = client_callback(
                    ctx,
                    &CallbackSite::of(ctx, oauth_redirect_uri(provider)),
                    &state_record,
                    binding.as_deref(),
                );
                if client == ClientCallback::Refuse {
                    return Some((
                        403,
                        json_error_with_hint(
                            OTHER_BROWSER_CODE,
                            OTHER_BROWSER_MESSAGE,
                            "Request the start URL with credentials: \"include\", or send the `binding` value from its answer with `code` and `state`.",
                        ),
                    ));
                }
            }

            let result = complete_oauth_login_pkce(
                ctx,
                provider,
                code.as_deref(),
                state_record.pkce_verifier.as_deref(),
                dev_email.as_deref(),
                dev_name.as_deref(),
            );

            // Browser-flow form_post callbacks (Apple) need to land
            // back on the user-supplied callback URL with a session
            // cookie set, just like the GET browser callback path.
            if is_browser {
                return Some(match result {
                    Ok(login) => {
                        complete_sign_in(
                            ctx,
                            &login.user_id,
                            &format!("oauth:{provider}"),
                            &[],
                            GuestMerge::StartedBy(state_record.guest_binding.as_deref()),
                        );
                        if let Err(err) = finish_browser_sign_in(ctx, login, &state_record) {
                            ctx.add_response_header(
                                "Location",
                                sign_in_error_location(
                                    &state_record.error_callback_url,
                                    err.code,
                                    &err.message,
                                ),
                            );
                        }
                        (302, String::new())
                    }
                    Err(err) => {
                        tracing::warn!(
                            "[oauth] form_post callback {} failed: {} {}",
                            provider,
                            err.code,
                            err.message
                        );
                        let sep = if state_record.error_callback_url.contains('?') {
                            '&'
                        } else {
                            '?'
                        };
                        let target = format!(
                            "{}{}oauth_error={}&oauth_error_message={}",
                            state_record.error_callback_url,
                            sep,
                            url_encode(err.code),
                            url_encode(&err.message)
                        );
                        ctx.add_response_header("Location", target);
                        (302, String::new())
                    }
                });
            }

            return Some(match result {
                Ok(login) => {
                    complete_sign_in(
                        ctx,
                        &login.user_id,
                        &format!("oauth:{provider}"),
                        &[],
                        GuestMerge::StartedBy(state_record.guest_binding.as_deref()),
                    );
                    if client == ClientCallback::Finish {
                        ctx.maybe_set_session_cookie(&login.session.token);
                    }
                    (
                        200,
                        serde_json::json!({
                            "token": login.session.token,
                            "user_id": login.user_id,
                            "provider": provider,
                            "expires_at": login.session.expires_at,
                        })
                        .to_string(),
                    )
                }
                Err(err) => (err.status, json_error(err.code, &err.message)),
            });
        }

        // GET: browser flow. State validation gives us the callback
        // URLs the start endpoint stored. No env-var lookup needed.
        //
        // CRITICAL: every arm here must `return Some(...)` directly.
        // Earlier code built `Some((302, ...))` as the value of the
        // match without returning, then a stray `let _ = ...` line
        // discarded it — every browser OAuth callback fell through
        // silently and produced no response. (Caught by codex P1
        // review of 0.3.9.)
        if method == HttpMethod::Get {
            let query = provider_raw.split_once('?').map(|(_, q)| q).unwrap_or("");
            let params = parse_query(query);
            let state_token = params.get("state").map(String::as_str);
            let code = params.get("code").map(String::as_str);

            // Validate state ONCE (single-use take) and capture the
            // stored callback URLs. We use them for both the success
            // 302 and the failure 302 — the start endpoint already
            // validated both URLs against PYLON_TRUSTED_ORIGINS.
            let state_record = match state_token.and_then(|s| ctx.oauth_state.validate(s, provider))
            {
                Some(s) => s,
                None => {
                    return Some((
                        403,
                        json_error(
                            "OAUTH_INVALID_STATE",
                            "Invalid, expired, or already-consumed OAuth state. Restart the sign-in flow.",
                        ),
                    ));
                }
            };

            // Before anything is exchanged, created or linked. A callback
            // without a code is the provider's error answer and signs nobody
            // in.
            if let Some(location) = code
                .is_some()
                .then(|| other_browser_location(ctx, provider, &state_record))
                .flatten()
            {
                ctx.add_response_header("Location", location);
                return Some((302, String::new()));
            }

            match complete_oauth_login_pkce(
                ctx,
                provider,
                code,
                state_record.pkce_verifier.as_deref(),
                None,
                None,
            ) {
                Ok(login) => {
                    complete_sign_in(
                        ctx,
                        &login.user_id,
                        &format!("oauth:{provider}"),
                        &[],
                        GuestMerge::StartedBy(state_record.guest_binding.as_deref()),
                    );
                    if let Err(err) = finish_browser_sign_in(ctx, login, &state_record) {
                        ctx.add_response_header(
                            "Location",
                            sign_in_error_location(
                                &state_record.error_callback_url,
                                err.code,
                                &err.message,
                            ),
                        );
                    }
                    return Some((302, String::new()));
                }
                Err(err) => {
                    tracing::warn!(
                        "[oauth] callback {} failed: {} {}",
                        provider,
                        err.code,
                        err.message
                    );
                    // Char-safe truncation — `&err.message[..500]` panics when
                    // byte 500 lands inside a multi-byte UTF-8 char. Use the
                    // same helper the rest of this file already uses.
                    let msg = truncate_chars(&err.message, 500);
                    let sep = if state_record.error_callback_url.contains('?') {
                        '&'
                    } else {
                        '?'
                    };
                    let target = format!(
                        "{}{}oauth_error={}&oauth_error_message={}",
                        state_record.error_callback_url,
                        sep,
                        url_encode(err.code),
                        url_encode(&msg)
                    );
                    ctx.add_response_header("Location", target);
                    return Some((302, String::new()));
                }
            }
        }
    }

    let _ = body; // Suppress unused-warning for arms that don't read body.

    // DELETE /api/auth/session
    if url == "/api/auth/session" && method == HttpMethod::Delete {
        // Capture the resolved user_id BEFORE revoking — revoke takes
        // the token, and post-revoke we have no way to look up which
        // user the (now-gone) token belonged to. The push wakes any
        // OTHER tabs of the same user that were still connected on
        // the now-revoked session — they get a session-changed
        // envelope, their SyncEngine refreshes, /api/auth/me returns
        // anonymous, replica resets. Without this push the other
        // tabs would keep showing the old user's rows until their
        // next pull cycle.
        let user_id = ctx.auth_ctx.user_id.clone();
        if let Some(token) = auth_token {
            // On a failure the cookie stays, so the user can sign out again.
            if let Err(e) = ctx.session_store.try_revoke(token) {
                return Some(session_store_failure(&e));
            }
        }
        ctx.add_response_header("Set-Cookie", ctx.response_cookie_config().clear_value());
        if let Some(uid) = user_id.as_deref() {
            ctx.notifier.notify_session_changed(uid, None);
        }
        return Some((200, serde_json::json!({"revoked": true}).to_string()));
    }

    // POST /api/auth/native/steam — sign in with a Steam session ticket.
    //
    // Body: { "ticket": "<hex>" }, the bytes a game got from
    // `ISteamUser::GetAuthTicketForWebApi(PYLON_STEAM_IDENTITY)`, as hex.
    // Steam's AuthenticateUserTicket Web API checks the ticket for this
    // app id and identity (see pylon_auth::steam). The account is the
    // player's SteamID64. Steam gives no email, so the account link is the
    // only way back to the user: no join by email, and a new User row gets
    // a unique placeholder address under the reserved `.invalid` TLD.
    //
    // 404 when Steam sign-in is not configured. 502 when Steam cannot be
    // reached: the route fails closed.
    if url == "/api/auth/native/steam" {
        if method != HttpMethod::Post {
            return Some((405, json_error("METHOD_NOT_ALLOWED", "POST only")));
        }
        let Some(config) = pylon_auth::steam::SteamConfig::from_env() else {
            return Some((
                404,
                json_error(
                    "PROVIDER_NOT_FOUND",
                    "Steam sign-in is not configured on this server (PYLON_STEAM_WEB_API_KEY, PYLON_STEAM_APP_ID, PYLON_STEAM_IDENTITY)",
                ),
            ));
        };
        let rl = pylon_auth::rate_limit::AuthRateLimiter::shared();
        if let pylon_auth::rate_limit::RateLimitDecision::Deny { retry_after_secs } = rl.check(
            pylon_auth::rate_limit::AuthBucket::Verify,
            ctx.peer_ip,
            None,
        ) {
            return Some((
                429,
                json_error_with_hint(
                    "RATE_LIMITED",
                    "Too many sign-in attempts",
                    &format!("Try again in {retry_after_secs}s"),
                ),
            ));
        }
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe(
                        "INVALID_JSON",
                        "Invalid request body",
                        &format!("Invalid JSON: {e}"),
                    ),
                ));
            }
        };
        let ticket = match data.get("ticket").and_then(|v| v.as_str()) {
            Some(t) if pylon_auth::steam::ticket_is_well_formed(t) => t,
            Some(_) => {
                return Some((
                    400,
                    json_error("INVALID_TICKET", "ticket must be the session ticket as hex"),
                ));
            }
            None => return Some((400, json_error("MISSING_FIELD", "ticket is required"))),
        };
        let steam = match pylon_auth::steam::verify_ticket(&config, ticket) {
            Ok(id) => id,
            Err(pylon_auth::steam::SteamError::Unavailable(why)) => {
                tracing::warn!("[auth] Steam AuthenticateUserTicket unavailable: {why}");
                return Some((
                    502,
                    json_error(
                        "PROVIDER_UNAVAILABLE",
                        "Could not reach Steam to check the ticket; try again",
                    ),
                ));
            }
            Err(pylon_auth::steam::SteamError::Banned) => {
                return Some((
                    403,
                    json_error("ACCOUNT_BANNED", "This Steam account is banned"),
                ));
            }
            Err(err) => {
                tracing::warn!("[auth] Steam ticket rejected: {err}");
                return Some((
                    401,
                    json_error("INVALID_TICKET", "The Steam ticket was not accepted"),
                ));
            }
        };
        let userinfo = pylon_auth::UserInfo {
            provider: "steam".to_string(),
            provider_account_id: steam.steam_id.clone(),
            email: pylon_auth::steam::placeholder_email(&steam.steam_id),
            email_verified: false,
            name: Some(format!("Steam {}", steam.steam_id)),
            avatar_url: None,
            orgs: None,
        };
        let tokens = pylon_auth::TokenSet {
            access_token: String::new(),
            refresh_token: None,
            id_token: None,
            expires_at: None,
            scope: None,
            refresh_token_expires_at: None,
        };
        return Some(
            match crate::complete_login_without_email(ctx, "steam", &userinfo, &tokens) {
                Ok((user_id, session)) => {
                    complete_sign_in(ctx, &user_id, "oauth:steam", &[], GuestMerge::Caller);
                    ctx.maybe_set_session_cookie(&session.token);
                    (
                        200,
                        serde_json::json!({
                            "token": session.token,
                            "user_id": user_id,
                            "expires_at": session.expires_at,
                            "provider": "steam",
                            "steam_id": steam.steam_id,
                        })
                        .to_string(),
                    )
                }
                Err(err) => (err.status, json_error(err.code, &err.message)),
            },
        );
    }

    // POST /api/auth/federated/<provider> — sign in to a federated app with
    // an id_token from its Pylon IdP, without a browser. A native app signs
    // in to the IdP (Apple, Google, email code), trades that session at the
    // IdP's `/oidc/token` (token exchange) for an id_token addressed to this
    // app's client id, and posts it here.
    //
    // The token is verified against the IdP's published keys: signature,
    // `iss` (the issuer's discovery document), `aud` (this app's client
    // id), expiry. The sign-in then runs the same path as the browser
    // callback, including the org federation mirror from the `orgs` claim,
    // so the user lands with the same workspaces as on the web.
    //
    // Body: { "id_token": "<jwt>", "access_token"?: "<IdP access token>",
    // "expires_in"?: <seconds> }. The access token is stored on the account
    // link so the periodic org resync can read the IdP's userinfo, as after
    // a browser sign-in.
    //
    // 404 unless `<provider>` is configured with PYLON_OAUTH_<NAME>_OIDC_ISSUER.
    if let Some(provider_name) = url
        .strip_prefix("/api/auth/federated/")
        .filter(|p| !p.is_empty() && !p.contains('/'))
    {
        if method != HttpMethod::Post {
            return Some((405, json_error("METHOD_NOT_ALLOWED", "POST only")));
        }
        let registry = pylon_auth::OAuthRegistry::shared();
        let (client_id, issuer) = match registry
            .get(provider_name)
            .and_then(|c| c.oidc_issuer.clone().map(|i| (c.client_id.clone(), i)))
        {
            Some(found) => found,
            None => {
                return Some((
                    404,
                    json_error(
                        "PROVIDER_NOT_FOUND",
                        &format!("\"{provider_name}\" is not an OIDC provider on this server"),
                    ),
                ));
            }
        };
        let rl = pylon_auth::rate_limit::AuthRateLimiter::shared();
        if let pylon_auth::rate_limit::RateLimitDecision::Deny { retry_after_secs } = rl.check(
            pylon_auth::rate_limit::AuthBucket::Verify,
            ctx.peer_ip,
            None,
        ) {
            return Some((
                429,
                json_error_with_hint(
                    "RATE_LIMITED",
                    "Too many sign-in attempts",
                    &format!("Try again in {retry_after_secs}s"),
                ),
            ));
        }
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe(
                        "INVALID_JSON",
                        "Invalid request body",
                        &format!("Invalid JSON: {e}"),
                    ),
                ));
            }
        };
        let id_token = match data.get("id_token").and_then(|v| v.as_str()) {
            Some(t) if !t.is_empty() => t,
            _ => return Some((400, json_error("MISSING_FIELD", "id_token is required"))),
        };
        let spec = match pylon_auth::provider::oidc_cache::resolve(&issuer) {
            Ok(pylon_auth::provider::ResolvedSpec::Oidc(spec)) => spec,
            Ok(_) | Err(_) => {
                tracing::warn!("[auth] federated {provider_name}: discovery for {issuer} failed");
                return Some((
                    502,
                    json_error(
                        "PROVIDER_KEYS_UNAVAILABLE",
                        "Could not load the identity provider's settings; try again",
                    ),
                ));
            }
        };
        let Some(jwks_uri) = spec.jwks_uri.clone() else {
            return Some((
                502,
                json_error(
                    "PROVIDER_KEYS_UNAVAILABLE",
                    "The identity provider publishes no signing keys",
                ),
            ));
        };
        let claims = match pylon_auth::native_id_token::verify_issuer_id_token(
            &spec.issuer,
            &jwks_uri,
            id_token,
            std::slice::from_ref(&client_id),
        ) {
            Ok(c) => c,
            Err(pylon_auth::native_id_token::NativeTokenError::Jwks(msg)) => {
                tracing::warn!("[auth] federated {provider_name} JWKS unavailable: {msg}");
                return Some((
                    502,
                    json_error(
                        "PROVIDER_KEYS_UNAVAILABLE",
                        "Could not load the identity provider's signing keys; try again",
                    ),
                ));
            }
            Err(err) => {
                tracing::warn!("[auth] federated {provider_name} id_token rejected: {err}");
                return Some((
                    401,
                    json_error("INVALID_ID_TOKEN", "The sign-in token was not accepted"),
                ));
            }
        };
        let sub = claims
            .get("sub")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let email = claims
            .get("email")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let email_verified = matches!(
            claims.get("email_verified"),
            Some(serde_json::Value::Bool(true))
        );
        if sub.is_empty() || email.is_empty() {
            return Some((
                401,
                json_error(
                    "INVALID_ID_TOKEN",
                    "The sign-in token has no subject or email",
                ),
            ));
        }
        // An unverified address must not join an existing account by email.
        if !email_verified {
            return Some((
                401,
                json_error(
                    "EMAIL_NOT_VERIFIED",
                    "The account's email address is not verified",
                ),
            ));
        }
        let userinfo = pylon_auth::UserInfo {
            provider: provider_name.to_string(),
            provider_account_id: sub.to_string(),
            email: email.to_string(),
            email_verified,
            name: claims
                .get("name")
                .and_then(|v| v.as_str())
                .map(String::from),
            avatar_url: claims
                .get("picture")
                .and_then(|v| v.as_str())
                .map(String::from),
            orgs: pylon_auth::parse_external_orgs(claims.get("orgs")),
        };
        // When the access token expires: `expires_in` from the body (the
        // token exchange answer carries it), else the id_token's own `exp`,
        // which a Pylon IdP sets earlier than the access token's. Never
        // "no expiry": `ctx.auth.providerToken` would then hand out the
        // token after the IdP stopped accepting it.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let access_expires_at = data
            .get("expires_in")
            .and_then(|v| v.as_u64())
            .map(|secs| now.saturating_add(secs))
            .or_else(|| claims.get("exp").and_then(|v| v.as_u64()));
        let tokens = pylon_auth::TokenSet {
            access_token: data
                .get("access_token")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            refresh_token: None,
            id_token: Some(id_token.to_string()),
            expires_at: access_expires_at,
            scope: None,
            refresh_token_expires_at: None,
        };
        return Some(
            match crate::complete_login_from_userinfo(ctx, provider_name, &userinfo, &tokens) {
                Ok((user_id, session)) => {
                    complete_sign_in(
                        ctx,
                        &user_id,
                        &format!("oauth:{provider_name}"),
                        &[],
                        GuestMerge::Caller,
                    );
                    ctx.maybe_set_session_cookie(&session.token);
                    (
                        200,
                        serde_json::json!({
                            "token": session.token,
                            "user_id": user_id,
                            "expires_at": session.expires_at,
                            "provider": provider_name,
                        })
                        .to_string(),
                    )
                }
                Err(err) => (err.status, json_error(err.code, &err.message)),
            },
        );
    }

    // POST /api/auth/native/<apple|google> — sign in with an id_token the
    // platform SDK handed a native app (Sign in with Apple, Google
    // Sign-In). The token never went through a back-channel exchange, so
    // it is verified here against the provider's JWKS: signature, issuer,
    // audience (the app's configured bundle ids / client ids), expiry.
    // Then it joins the same account-link + session path as the browser
    // OAuth callback, including the anonymous-guest merge.
    //
    // Body: { "id_token": "<jwt>", "name"?: "Jane Doe" } — Apple only
    // reveals the name to the app on the FIRST sign-in and never puts it
    // in the token, so the app forwards it.
    //
    // 404 when no audience is configured for the provider
    // (PYLON_APPLE_NATIVE_CLIENT_IDS / PYLON_GOOGLE_NATIVE_CLIENT_IDS, or
    // the OAuth client id), so an unconfigured server never accepts a
    // token minted for some other app.
    if let Some(provider_name) = url
        .strip_prefix("/api/auth/native/")
        .filter(|p| !p.is_empty() && !p.contains('/'))
    {
        if method != HttpMethod::Post {
            return Some((405, json_error("METHOD_NOT_ALLOWED", "POST only")));
        }
        let provider = match pylon_auth::native_id_token::NativeProvider::parse(provider_name) {
            Some(p) => p,
            None => {
                return Some((
                    404,
                    json_error(
                        "PROVIDER_NOT_FOUND",
                        "Native sign-in supports \"apple\", \"google\", and \"steam\"",
                    ),
                ));
            }
        };
        let audiences = provider.configured_audiences();
        if audiences.is_empty() {
            return Some((
                404,
                json_error(
                    "PROVIDER_NOT_FOUND",
                    &format!(
                        "Native {} sign-in is not configured on this server",
                        provider.name()
                    ),
                ),
            ));
        }
        let rl = pylon_auth::rate_limit::AuthRateLimiter::shared();
        if let pylon_auth::rate_limit::RateLimitDecision::Deny { retry_after_secs } = rl.check(
            pylon_auth::rate_limit::AuthBucket::Verify,
            ctx.peer_ip,
            None,
        ) {
            return Some((
                429,
                json_error_with_hint(
                    "RATE_LIMITED",
                    "Too many sign-in attempts",
                    &format!("Try again in {retry_after_secs}s"),
                ),
            ));
        }
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe(
                        "INVALID_JSON",
                        "Invalid request body",
                        &format!("Invalid JSON: {e}"),
                    ),
                ));
            }
        };
        let id_token = match data.get("id_token").and_then(|v| v.as_str()) {
            Some(t) if !t.is_empty() => t,
            _ => {
                return Some((400, json_error("MISSING_FIELD", "id_token is required")));
            }
        };
        let identity =
            match pylon_auth::native_id_token::verify_id_token(provider, id_token, &audiences) {
                Ok(id) => id,
                Err(pylon_auth::native_id_token::NativeTokenError::Jwks(msg)) => {
                    tracing::warn!("[auth] native {} JWKS unavailable: {msg}", provider.name());
                    return Some((
                        502,
                        json_error(
                            "PROVIDER_KEYS_UNAVAILABLE",
                            "Could not load the provider's signing keys; try again",
                        ),
                    ));
                }
                Err(err) => {
                    tracing::warn!("[auth] native {} id_token rejected: {err}", provider.name());
                    return Some((
                        401,
                        json_error("INVALID_ID_TOKEN", "The sign-in token was not accepted"),
                    ));
                }
            };
        let name = data
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or(identity.name.clone());
        let userinfo = pylon_auth::UserInfo {
            provider: provider.name().to_string(),
            provider_account_id: identity.sub.clone(),
            email: identity.email.clone(),
            email_verified: identity.email_verified,
            name,
            avatar_url: identity.picture.clone(),
            orgs: None,
        };
        // No OAuth access token exists on this path; the Account row keeps
        // the id_token so the link is inspectable.
        let tokens = pylon_auth::TokenSet {
            access_token: String::new(),
            refresh_token: None,
            id_token: Some(id_token.to_string()),
            expires_at: None,
            scope: None,
            refresh_token_expires_at: None,
        };
        return Some(
            match crate::complete_login_from_userinfo(ctx, provider.name(), &userinfo, &tokens) {
                Ok((user_id, session)) => {
                    complete_sign_in(
                        ctx,
                        &user_id,
                        &format!("oauth:{}", provider.name()),
                        &[],
                        GuestMerge::Caller,
                    );
                    ctx.maybe_set_session_cookie(&session.token);
                    (
                        200,
                        serde_json::json!({
                            "token": session.token,
                            "user_id": user_id,
                            "expires_at": session.expires_at,
                            "provider": provider.name(),
                        })
                        .to_string(),
                    )
                }
                Err(err) => (err.status, json_error(err.code, &err.message)),
            },
        );
    }

    // POST /api/auth/native-session — mint a fresh server-stored
    // session token for the currently-authenticated user.
    //
    // Use case: desktop / CLI / native-mobile handoff. The browser
    // user is already signed in (cookie), opens an `/auth/desktop`
    // page that POSTs here, and gets back a token the native app can
    // store + send as `Authorization: Bearer <token>` on HTTP and as
    // the `bearer.<token>` Sec-WebSocket-Protocol on WS. Both auth
    // paths funnel through `SessionStore.resolve`, so one token works
    // everywhere — JWTs from /api/auth/jwt only work for HTTP.
    //
    // Authz: cookie session must already be valid. No admin token
    // required (unlike POST /api/auth/session which can mint a session
    // for ANY user_id and is therefore admin-gated). Here we mint a
    // session for the SAME user the cookie already represents — no
    // privilege escalation.
    //
    // The minted session has its own SessionStore row, revokable
    // independently of the browser cookie that minted it.
    if url == "/api/auth/native-session" && method == HttpMethod::Post {
        if !ctx.auth_ctx.is_authenticated() {
            return Some((401, json_error("AUTH_REQUIRED", "Login required")));
        }
        const MESSAGE: &str = "A new session token requires a signed-in session";
        let parent = match require_current_session(ctx, auth_token, MESSAGE) {
            Ok(session) => session,
            Err(refused) => return Some(refused),
        };
        let Some(session) = ctx.session_store.create_from(&parent.token) else {
            return Some((401, json_error("AUTH_REQUIRED", MESSAGE)));
        };
        return Some((
            201,
            serde_json::json!({
                "token": session.token,
                "user_id": session.user_id,
                "expires_at": session.expires_at,
            })
            .to_string(),
        ));
    }

    // POST /api/auth/sessions/trusted-mint
    //
    // Server-to-server "sign this email in" endpoint. The canonical use
    // case is Stripe Checkout success: the buyer's email has been
    // verified by Stripe (they paid + confirmed delivery), and forcing
    // them through a password form or magic-link roundtrip between
    // "paid" and "in the dashboard" measurably hurts conversion.
    //
    // Trust model: HMAC-SHA256 over `<timestamp>.<body>` with
    // PYLON_TRUSTED_SECRET, hex-encoded in X-Pylon-Trusted-Signature.
    // Timestamp must be within ±5 min of server clock (replay window).
    // Same scheme as Stripe webhook signatures, deliberately.
    //
    // Opt-in: returns 404 when PYLON_TRUSTED_SECRET is unset, so plain
    // Pylon installs don't accidentally ship a signing surface that
    // does nothing. Operators have to opt in by setting the secret
    // and that act is visible in env audits.
    //
    // What it does NOT do:
    //   - Bypass auth-locked accounts. If the User row carries any of
    //     `disabledAt`, `bannedAt`, `lockedAt`, or `_deletedAt` as a
    //     non-null value, the endpoint returns 403 — same shape an
    //     app's policy layer would enforce on a real sign-in.
    //   - Auto-select an org / tenant. The minted session is exactly
    //     what `/api/auth/magic/verify` would mint — apps drive
    //     `/api/auth/select-org` after the user lands.
    //   - Expose `pk.*` API key auth. The endpoint is HMAC-gated, not
    //     session-gated; an API key context has no relevance here.
    if url == "/api/auth/sessions/trusted-mint" && method == HttpMethod::Post {
        // Opt-in env gate. The endpoint must not exist on installs
        // that haven't deliberately configured it — 404 (not 501) so
        // route scanners can't tell the difference between "feature
        // unsupported" and "feature disabled here". Empty string is
        // treated as unset so `PYLON_TRUSTED_SECRET=` in a .env file
        // doesn't accidentally turn it on.
        let secret = match std::env::var("PYLON_TRUSTED_SECRET").ok() {
            Some(s) if !s.is_empty() => s,
            _ => return None,
        };
        // Headers (case-insensitive). The runtime lowercases header
        // names before populating `request_headers`, but other
        // request_user_agent uses eq_ignore_ascii_case so we match
        // that style here for resilience.
        let header_value = |name: &str| -> Option<&str> {
            ctx.request_headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        };
        let timestamp =
            match header_value("x-pylon-trusted-timestamp").and_then(|s| s.parse::<u64>().ok()) {
                Some(t) => t,
                None => {
                    return Some((
                        401,
                        json_error(
                            "MISSING_TIMESTAMP",
                            "X-Pylon-Trusted-Timestamp header missing or not a unix timestamp",
                        ),
                    ));
                }
            };
        let signature = match header_value("x-pylon-trusted-signature") {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => {
                return Some((
                    401,
                    json_error(
                        "MISSING_SIGNATURE",
                        "X-Pylon-Trusted-Signature header missing",
                    ),
                ));
            }
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Err(e) = pylon_auth::trusted_mint::verify_signature(
            &secret,
            timestamp,
            body.as_bytes(),
            &signature,
            now,
        ) {
            // Audit the failed attempt before responding, so a leaked
            // signing-secret attempt is forensically reconstructible.
            // The actor is unknown (we don't trust the body until the
            // sig is good) so this lands as an unattributed event.
            ctx.audit.log(
                audit(ctx, pylon_auth::audit::AuditAction::SignInFailed)
                    .failed(format!("trusted_mint:{e}"))
                    .meta("method", "trusted_mint")
                    .build(),
            );
            let (code, msg) = match e {
                pylon_auth::trusted_mint::TrustedMintError::MissingTimestamp => {
                    ("MISSING_TIMESTAMP", e.to_string())
                }
                pylon_auth::trusted_mint::TrustedMintError::MissingSignature => {
                    ("MISSING_SIGNATURE", e.to_string())
                }
                pylon_auth::trusted_mint::TrustedMintError::StaleTimestamp => {
                    ("STALE_TIMESTAMP", e.to_string())
                }
                pylon_auth::trusted_mint::TrustedMintError::BadSignature => {
                    ("BAD_SIGNATURE", e.to_string())
                }
                // Should be unreachable — we checked the secret above
                // before calling verify_signature — but map it
                // explicitly so a refactor can't silently regress.
                pylon_auth::trusted_mint::TrustedMintError::SecretNotConfigured => {
                    ("NOT_CONFIGURED", e.to_string())
                }
            };
            return Some((401, json_error(code, &msg)));
        }
        // Signature verified. Now we can trust the body.
        //
        // Helper: every rejection past this point gets a SignInFailed
        // audit event with `method=trusted_mint`. Without this, an
        // attacker who steals the secret can probe email enumeration
        // (USER_NOT_FOUND vs ACCOUNT_LOCKED vs 200) silently —
        // Tinybird/Loki alerts on `sign_in_failed` rate spikes won't
        // fire.
        let intent_for_audit =
            |intent: &Option<String>| intent.clone().unwrap_or_else(|| "unspecified".into());
        let audit_failed = |code: &str, user: Option<&str>, intent: &Option<String>| {
            let mut b = audit(ctx, pylon_auth::audit::AuditAction::SignInFailed)
                .failed(format!("trusted_mint:{code}"))
                .meta("method", "trusted_mint")
                .meta("intent", intent_for_audit(intent));
            if let Some(uid) = user {
                if !uid.is_empty() {
                    b = b.user(uid.to_string());
                }
            }
            ctx.audit.log(b.build());
        };

        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                audit_failed("invalid_json", None, &None);
                return Some((
                    400,
                    json_error_safe(
                        "INVALID_JSON",
                        "Invalid request body",
                        &format!("Invalid JSON: {e}"),
                    ),
                ));
            }
        };
        // Read `intent` first so post-body audit events carry it even
        // for downstream rejections.
        let intent = data
            .get("intent")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let email = match data.get("email").and_then(|v| v.as_str()) {
            Some(e) => e.trim().to_lowercase(),
            None => {
                audit_failed("missing_email", None, &intent);
                return Some((400, json_error("MISSING_EMAIL", "email is required")));
            }
        };
        if !pylon_auth::is_plausible_email(&email) {
            audit_failed("invalid_email", None, &intent);
            return Some((
                400,
                json_error("INVALID_EMAIL", "email must be well-formed"),
            ));
        }
        let create_if_missing = data
            .get("createIfMissing")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        // Treat empty/whitespace-only displayName as absent so the
        // email fallback fires. Otherwise `displayName=""` writes an
        // empty string on the user row — visually broken in any UI
        // that renders the name.
        let display_name = data
            .get("displayName")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let user_entity = ctx.store.manifest().auth.user.entity.clone();
        // ISO-8601 timestamp from the kernel helper. A raw
        // `format!("{}Z", unix_secs)` is NOT valid ISO-8601 —
        // `new Date("1716177600Z")` returns Invalid Date, and the
        // storage adapter silently drops unparseable datetime values,
        // leaving emailVerified null forever. Documented footgun
        // (see auth/email-verification).
        let now_iso = pylon_kernel::util::now_iso();

        let existing = ctx
            .store
            .lookup(&user_entity, "email", &email)
            .ok()
            .flatten();
        let (user_id, created) = match existing {
            Some(row) => {
                // Refuse to mint a session for a user the app has
                // marked inaccessible. The framework doesn't enforce
                // these columns — they're conventional — but if the
                // app sets them we honor them as a courtesy. Apps
                // wanting stricter checks should layer their own
                // policy in front of the endpoint.
                let existing_id = row.get("id").and_then(|v| v.as_str()).unwrap_or("");
                for column in ["disabledAt", "bannedAt", "lockedAt", "_deletedAt"] {
                    if !row.get(column).map_or(true, |v| v.is_null()) {
                        audit_failed(&format!("account_{column}"), Some(existing_id), &intent);
                        return Some((
                            403,
                            json_error(
                                "ACCOUNT_LOCKED",
                                "User account is locked, disabled, banned, or deleted",
                            ),
                        ));
                    }
                }
                if existing_id.is_empty() {
                    audit_failed("invalid_user_row", None, &intent);
                    return Some((
                        500,
                        json_error(
                            "INVALID_USER_ROW",
                            "User row has no id — schema misconfiguration",
                        ),
                    ));
                }
                let id = existing_id.to_string();
                // The caller has out-of-band proof of email control
                // (Stripe / their own verified IDP).
                if let Err(e) = claim_account_by_email_proof(ctx, &row) {
                    audit_failed("email_proof_failed", Some(&id), &intent);
                    return Some(store_failure(&e));
                }
                (id, false)
            }
            None => {
                if !create_if_missing {
                    audit_failed("user_not_found", None, &intent);
                    return Some((
                        400,
                        json_error(
                            "USER_NOT_FOUND",
                            "No user with that email; pass createIfMissing=true to provision one",
                        ),
                    ));
                }
                // Only populate columns the manifest declares — apps
                // may run on stripped-down User schemas (just email +
                // id) or extended ones with our standard auth
                // metadata. The magic-link verify path makes the same
                // assumption implicitly; doing the field-set check
                // explicitly avoids 500-on-extra-field errors on
                // minimal schemas.
                let user_fields: std::collections::HashSet<&str> = ctx
                    .store
                    .manifest()
                    .entities
                    .iter()
                    .find(|e| e.name == user_entity)
                    .map(|e| e.fields.iter().map(|f| f.name.as_str()).collect())
                    .unwrap_or_default();
                let mut row = serde_json::Map::new();
                row.insert("email".into(), serde_json::Value::String(email.clone()));
                if user_fields.contains("displayName") {
                    row.insert(
                        "displayName".into(),
                        serde_json::Value::String(
                            display_name.clone().unwrap_or_else(|| email.clone()),
                        ),
                    );
                }
                if user_fields.contains("emailVerified") {
                    row.insert(
                        "emailVerified".into(),
                        serde_json::Value::String(now_iso.clone()),
                    );
                }
                if user_fields.contains("createdAt") {
                    row.insert(
                        "createdAt".into(),
                        serde_json::Value::String(now_iso.clone()),
                    );
                }
                let row = stamp_user_fields(ctx, serde_json::Value::Object(row));
                let id = match ctx.store.insert(&user_entity, &row) {
                    Ok(id) => id,
                    Err(e) => {
                        audit_failed(&format!("user_insert_failed:{}", e.code), None, &intent);
                        return Some((
                            500,
                            json_error_safe(
                                "USER_INSERT_FAILED",
                                "Could not provision user",
                                &format!("insert {}: {}", user_entity, e.message),
                            ),
                        ));
                    }
                };
                ctx.audit.log(
                    audit(ctx, pylon_auth::audit::AuditAction::SignUp)
                        .user(id.clone())
                        .actor(id.clone())
                        .meta("method", "trusted_mint")
                        .meta("intent", intent_for_audit(&intent))
                        .build(),
                );
                (id, true)
            }
        };

        let session = create_session_with_device(ctx, user_id.clone());
        // Always emit Set-Cookie — the canonical use case is a
        // server-side proxy (Next.js route handler, Stripe success
        // redirect) forwarding the response to a browser. Such a
        // proxy doesn't carry an Origin header, so the gated
        // `maybe_set_session_cookie` would silently skip the cookie,
        // breaking the documented flow. Mirrors the OAuth-callback
        // path which uses the same primitive for the same reason.
        ctx.set_browser_session_cookie(&session.token);
        complete_sign_in(
            ctx,
            &user_id,
            "trusted_mint",
            &[("intent", intent_for_audit(&intent).as_str())],
            GuestMerge::Caller,
        );
        return Some((
            200,
            serde_json::json!({
                "userId": user_id,
                "created": created,
                "token": session.token,
                "expiresAt": session.expires_at,
            })
            .to_string(),
        ));
    }

    // POST /api/auth/jwt — exchange the current session for a JWT-shaped
    // token (HS256 signed with PYLON_JWT_SECRET). Useful for edge runtimes
    // that can't tolerate a session-store round-trip on every request.
    // Requires PYLON_JWT_SECRET to be set; 501 otherwise.
    if url == "/api/auth/jwt" && method == HttpMethod::Post {
        if !ctx.auth_ctx.is_authenticated() {
            return Some((401, json_error("AUTH_REQUIRED", "Login required")));
        }
        let session = match require_current_session(ctx, auth_token, "A JWT requires a session") {
            Ok(session) => session,
            Err(refused) => return Some(refused),
        };
        let secret = match std::env::var("PYLON_JWT_SECRET").ok() {
            Some(s) if !s.is_empty() => s,
            _ => {
                return Some((
                    501,
                    json_error_with_hint(
                        "JWT_NOT_CONFIGURED",
                        "JWT-shaped sessions are disabled",
                        "Set PYLON_JWT_SECRET (32+ random bytes) to enable; optional PYLON_JWT_ISSUER for validation",
                    ),
                ));
            }
        };
        let issuer = std::env::var("PYLON_JWT_ISSUER").unwrap_or_else(|_| "pylon".into());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let lifetime = std::env::var("PYLON_JWT_LIFETIME_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(60 * 60); // 1 hour default
        let claims = pylon_auth::jwt::JwtClaims {
            sub: session.user_id,
            iat: now,
            exp: now + lifetime,
            iss: issuer,
            tenant_id: ctx.auth_ctx.tenant_id.clone(),
            roles: ctx.auth_ctx.roles.clone(),
            session_id: Some(session.id),
        };
        let token = pylon_auth::jwt::mint(secret.as_bytes(), &claims);
        return Some((
            200,
            serde_json::json!({"token": token, "expires_at": claims.exp}).to_string(),
        ));
    }

    // POST /api/auth/refresh
    if url == "/api/auth/refresh" && method == HttpMethod::Post {
        let old = match auth_token {
            Some(t) => t,
            None => return Some((401, json_error("AUTH_REQUIRED", "No session to refresh"))),
        };
        match ctx.session_store.refresh(old) {
            Err(e) => return Some(session_store_failure(&e)),
            Ok(Some(session)) => {
                return Some((
                    200,
                    serde_json::json!({
                        "token": session.token,
                        "user_id": session.user_id,
                        "expires_at": session.expires_at,
                    })
                    .to_string(),
                ));
            }
            Ok(None) => {
                return Some((
                    401,
                    json_error("SESSION_EXPIRED", "Session is expired or invalid"),
                ));
            }
        }
    }

    // POST /api/auth/oauth/refresh/<provider>
    //
    // Wave 8 — surface the AccountStore::ensure_fresh_access_token
    // helper so apps can guarantee a non-stale OAuth access token
    // before calling the provider's API. Common pattern:
    //
    //   const { access_token } = await pylon.fetch(
    //     "/api/auth/oauth/refresh/google", { method: "POST" });
    //   await fetch("https://gmail.googleapis.com/...",
    //     { headers: { Authorization: `Bearer ${access_token}` }});
    //
    // The endpoint is an idempotent no-op when the cached token still
    // has > 60s of life — won't burn provider rate-limit budget on
    // every request.
    if let Some(provider_raw) = url.strip_prefix("/api/auth/oauth/refresh/") {
        if method == HttpMethod::Post {
            // Auth check FIRST. The original ordering (provider-empty
            // check before auth) leaked nothing exploitable but
            // violated the principle that anonymous callers shouldn't
            // be able to discriminate routes via 400 vs 401.
            let user_id = match require_current_session(
                ctx,
                auth_token,
                "A provider access token requires a signed-in session",
            ) {
                Ok(session) => session.user_id,
                Err(refused) => return Some(refused),
            };
            let provider = provider_raw.split('?').next().unwrap_or(provider_raw);
            if provider.is_empty() {
                return Some((
                    400,
                    json_error("MISSING_PROVIDER", "provider name is required"),
                ));
            }
            // The user can have at most one account row per provider
            // (it's the natural key on AccountBackend), so finding by
            // user_id + provider is unambiguous. find_for_user filters
            // client-side; for at most a handful of accounts per user
            // that's fine.
            let account = ctx
                .account_store
                .find_for_user(&user_id)
                .into_iter()
                .find(|a| a.provider_id == provider);
            let account = match account {
                Some(a) => a,
                None => {
                    return Some((
                        404,
                        json_error("ACCOUNT_NOT_FOUND", "no linked account for that provider"),
                    ));
                }
            };
            // 60-second buffer: refresh if the access token expires in
            // <= 60s. Tunable via PYLON_OAUTH_REFRESH_BUFFER_SECS env if
            // an app needs longer (e.g. provider has slow propagation).
            let buffer = std::env::var("PYLON_OAUTH_REFRESH_BUFFER_SECS")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(60);
            match ctx.account_store.ensure_fresh_access_token(
                &account.provider_id,
                &account.account_id,
                buffer,
            ) {
                Ok(refreshed) => {
                    return Some((
                        200,
                        serde_json::json!({
                            "access_token": refreshed.access_token,
                            "expires_at": refreshed.access_token_expires_at,
                            "scope": refreshed.scope,
                            "provider": refreshed.provider_id,
                        })
                        .to_string(),
                    ));
                }
                Err(err) => {
                    let status = match err {
                        pylon_auth::RefreshError::AccountNotFound => 404,
                        pylon_auth::RefreshError::NoRefreshToken => 400,
                        pylon_auth::RefreshError::ProviderNotConfigured => 501,
                        pylon_auth::RefreshError::RefreshFailed(_) => 502,
                    };
                    return Some((status, json_error(err.code(), &err.message())));
                }
            }
        }
    }

    // GET /api/auth/sessions
    if url == "/api/auth/sessions" && method == HttpMethod::Get {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u,
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        let list = ctx.session_store.list_for_user(user_id);
        let sanitized: Vec<serde_json::Value> = list
            .iter()
            .map(|s| {
                serde_json::json!({
                    "token_prefix": &s.token[..s.token.len().min(8)],
                    "user_id": s.user_id,
                    "device": s.device,
                    "created_at": s.created_at,
                    "expires_at": s.expires_at,
                })
            })
            .collect();
        return Some((
            200,
            serde_json::to_string(&sanitized).unwrap_or_else(|_| "[]".into()),
        ));
    }

    // DELETE /api/auth/sessions
    if url == "/api/auth/sessions" && method == HttpMethod::Delete {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u,
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        let n = match ctx.session_store.try_revoke_all_for_user(user_id) {
            Ok(n) => n,
            Err(e) => return Some(session_store_failure(&e)),
        };
        // Signing out everywhere also signs out of the apps that use this
        // app as their identity provider.
        let oidc_grants = revoke_oidc_grants_for_user(user_id);
        return Some((
            200,
            serde_json::json!({"revoked_count": n, "revoked_oidc_grants": oidc_grants}).to_string(),
        ));
    }

    // ─── API keys ───────────────────────────────────────────────────────
    //
    // POST /api/auth/api-keys           — mint a new key (returns the
    //                                     plaintext exactly once)
    // GET  /api/auth/api-keys           — list (no plaintext, prefix only)
    // DELETE /api/auth/api-keys/:id     — revoke
    /// Limits of the API keys one account can store.
    const MAX_API_KEYS_PER_USER: usize = 100;
    const MAX_API_KEY_NAME_BYTES: usize = 200;
    const MAX_API_KEY_SCOPES_BYTES: usize = 4096;

    const API_KEYS_NEED_SESSION: &str =
        "API key management requires a session, not an API key or a JWT";
    if url == "/api/auth/api-keys" {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u,
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        if let Some(refused) = refuse_delegated(ctx, API_KEYS_NEED_SESSION) {
            return Some(refused);
        }
        if method == HttpMethod::Post {
            // The admin token has no session; it stands for the operator of
            // the deployment.
            if !ctx.auth_ctx.is_admin_token() {
                if let Err(refused) =
                    require_current_session(ctx, auth_token, API_KEYS_NEED_SESSION)
                {
                    return Some(refused);
                }
            }
            let data: serde_json::Value = match serde_json::from_str(body) {
                Ok(v) => v,
                Err(e) => {
                    return Some((
                        400,
                        json_error_safe(
                            "INVALID_JSON",
                            "Invalid request body",
                            &format!("Invalid JSON: {e}"),
                        ),
                    ));
                }
            };
            let name = data
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("untitled")
                .to_string();
            let scopes = data
                .get("scopes")
                .and_then(|v| v.as_str())
                .map(String::from);
            let expires_at = data.get("expires_at").and_then(|v| v.as_u64());
            if name.len() > MAX_API_KEY_NAME_BYTES
                || scopes
                    .as_ref()
                    .is_some_and(|s| s.len() > MAX_API_KEY_SCOPES_BYTES)
            {
                return Some((
                    400,
                    json_error(
                        "API_KEY_TOO_LONG",
                        "The API key name or scopes are too long",
                    ),
                ));
            }
            // A key that failed to persist must NOT be returned — the
            // plaintext would look like a live credential but verify
            // against nothing (every use 401s INVALID_API_KEY). Seen in
            // production when the store's PG connection died: mint kept
            // "succeeding" while every minted key was silently dropped.
            let created = ctx.api_keys.create_within_limit(
                user_id.to_string(),
                name,
                scopes,
                expires_at,
                MAX_API_KEYS_PER_USER,
            );
            let (plaintext, key) = match created {
                Ok(Some(v)) => v,
                Ok(None) => {
                    return Some((
                        409,
                        json_error_with_hint(
                            "API_KEY_LIMIT",
                            "This account has the maximum number of API keys",
                            "Delete a key that you do not use, then try again",
                        ),
                    ));
                }
                Err(e) => {
                    return Some((
                        500,
                        json_error_safe(
                            "API_KEY_PERSIST_FAILED",
                            "Could not persist the new API key — try again",
                            &format!("API key persist failed: {e}"),
                        ),
                    ));
                }
            };
            // Deleting a user ends their sessions, then deletes their keys.
            // A session that still works here means that sweep, if one is
            // running, has yet to reach this key.
            if !ctx.auth_ctx.is_admin_token() {
                if let Err(refused) =
                    require_current_session(ctx, auth_token, API_KEYS_NEED_SESSION)
                {
                    ctx.api_keys.revoke(&key.id);
                    return Some(refused);
                }
            }
            return Some((
                200,
                serde_json::json!({
                    // ONLY shown here. Frontend MUST display & forget.
                    "key": plaintext,
                    "id": key.id,
                    "prefix": key.prefix,
                    "name": key.name,
                    "scopes": key.scopes,
                    "expires_at": key.expires_at,
                    "created_at": key.created_at,
                })
                .to_string(),
            ));
        }
        if method == HttpMethod::Get {
            let list = ctx.api_keys.list_for_user(user_id);
            let payload: Vec<serde_json::Value> = list
                .iter()
                .map(|k| {
                    serde_json::json!({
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
            return Some((
                200,
                serde_json::to_string(&payload).unwrap_or_else(|_| "[]".into()),
            ));
        }
    }
    if let Some(id) = url.strip_prefix("/api/auth/api-keys/") {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u,
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        if let Some(refused) = refuse_delegated(ctx, API_KEYS_NEED_SESSION) {
            return Some(refused);
        }
        if method == HttpMethod::Delete {
            // Only the caller's own keys.
            match ctx
                .api_keys
                .list_for_user(user_id)
                .iter()
                .find(|k| k.id == id)
            {
                Some(_) => {
                    let revoked = ctx.api_keys.revoke(id);
                    return Some((200, serde_json::json!({"revoked": revoked}).to_string()));
                }
                None => return Some((404, json_error("NOT_FOUND", "API key not found"))),
            }
        }
    }

    // ─── Password change (logged in) ───────────────────────────────────
    if url == "/api/auth/password/change" && method == HttpMethod::Post {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u.to_string(),
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        // P2 fix (codex Wave-2): API key auth cannot change passwords —
        // a leaked key shouldn't be able to lock the user out by
        // changing the password. Real session required.
        if let Some(refused) =
            refuse_delegated(ctx, "Password change requires a session, not an API key")
        {
            return Some(refused);
        }
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe(
                        "INVALID_JSON",
                        "Invalid request body",
                        &format!("Invalid JSON: {e}"),
                    ),
                ));
            }
        };
        let current = data
            .get("currentPassword")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let new_password = match data.get("newPassword").and_then(|v| v.as_str()) {
            Some(p) => p,
            None => {
                return Some((
                    400,
                    json_error("MISSING_PASSWORD", "newPassword is required"),
                ));
            }
        };
        if let Some(refused) = rate_limited(
            ctx,
            pylon_auth::rate_limit::AuthBucket::Login,
            Some(&user_id),
            "Too many password attempts",
        ) {
            return Some(refused);
        }
        // Pull current row to verify old password (security rule:
        // session compromise alone shouldn't let an attacker change
        // the password and lock the user out).
        let row = match ctx
            .store
            .get_by_id(&ctx.store.manifest().auth.user.entity, &user_id)
        {
            Ok(Some(r)) => r,
            _ => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        let stored_hash = row
            .get("passwordHash")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if stored_hash.is_empty() {
            return Some((
                400,
                json_error(
                    "NO_PASSWORD_SET",
                    "This account has no password (signed in via OAuth). Set one first.",
                ),
            ));
        }
        if !pylon_auth::password::verify_password(current, stored_hash) {
            return Some((
                401,
                json_error("WRONG_PASSWORD", "Current password is incorrect"),
            ));
        }
        if let Err(e) = pylon_auth::password::validate_length(new_password) {
            return Some((400, json_error("WEAK_PASSWORD", &e.to_string())));
        }
        if let Some(err) = pwned_password_error(new_password) {
            return Some(err);
        }
        let new_hash = pylon_auth::password::hash_password(new_password);
        // The checks above take a while. The session must still be live, and
        // the password must still be the one that was verified: a reset or an
        // email proof in between replaced or removed it.
        if let Err(refused) =
            require_current_session(ctx, auth_token, "Password change requires a session")
        {
            return Some(refused);
        }
        const PASSWORD_CHANGED: &str =
            "The password of this account changed at the same time. Sign in again.";
        let user_entity = &ctx.store.manifest().auth.user.entity;
        match ctx.store.update_if_matches(
            user_entity,
            &user_id,
            &serde_json::json!({ "passwordHash": stored_hash }),
            &serde_json::json!({ "passwordHash": new_hash }),
        ) {
            Ok(true) => {}
            Ok(false) => return Some((409, json_error("PASSWORD_CHANGED", PASSWORD_CHANGED))),
            Err(e) => return Some(store_failure(&e)),
        }
        // P1 fix (codex Wave-2): revoke ALL other sessions on
        // password change — better-auth pattern. A stolen session
        // shouldn't survive the password change that's meant to
        // contain its blast radius. We then re-mint a fresh session
        // for THIS request so the user isn't logged out of their
        // own password-change tab.
        let total_revoked = ctx.session_store.revoke_all_for_user(&user_id);
        let oidc_grants = revoke_oidc_grants_for_user(&user_id);
        let session = create_session_with_device(ctx, user_id.clone());
        // A reset or an email proof writes the row first and ends the
        // sessions second. If the row still has the new password, one that
        // runs later finds this session.
        let current = match ctx.store.get_by_id(user_entity, &user_id) {
            Ok(row) => row,
            Err(e) => {
                ctx.session_store.revoke(&session.token);
                return Some(store_failure(&e));
            }
        };
        if current.is_none_or(|row| row["passwordHash"] != new_hash.as_str()) {
            ctx.session_store.revoke(&session.token);
            return Some((409, json_error("PASSWORD_CHANGED", PASSWORD_CHANGED)));
        }
        ctx.maybe_set_session_cookie(&session.token);
        return Some((
            200,
            serde_json::json!({
                "changed": true,
                "revoked_sessions": total_revoked,
                "revoked_oidc_grants": oidc_grants,
                "token": session.token,
                "expires_at": session.expires_at,
            })
            .to_string(),
        ));
    }

    // ─── TOTP (RFC 6238 — 6-digit, 30-second, HMAC-SHA1) ──────────────
    //
    // Two-step enrollment: POST /enroll returns a fresh secret +
    // provisioning URL (NOT yet active); POST /verify with a code from
    // the user's authenticator app finalizes it. Subsequent password /
    // magic-code logins don't auto-enforce TOTP — apps gate that
    // themselves by checking `User.totpVerified`. This matches
    // better-auth's "you bring the gate" stance.
    if url == "/api/auth/totp/enroll" && method == HttpMethod::Post {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u.to_string(),
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        if let Some(refused) = refuse_delegated(ctx, "TOTP enrollment requires a session") {
            return Some(refused);
        }
        // Fetch user row to derive the QR account label (their email).
        let row = match ctx
            .store
            .get_by_id(&ctx.store.manifest().auth.user.entity, &user_id)
        {
            Ok(Some(r)) => r,
            _ => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        // If TOTP is already verified, require a current TOTP code to
        // re-enroll. Defends against a session-cookie-only attacker
        // silently rotating the secret to one they control. Same posture
        // as password change requiring the current password.
        let already_verified = row
            .get("totpVerified")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if already_verified {
            if let Some(refused) = totp_rate_limited(ctx, &user_id) {
                return Some(refused);
            }
            let data: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
            let code = data.get("code").and_then(|v| v.as_str()).unwrap_or("");
            let stored_blob = row.get("totpSecret").and_then(|v| v.as_str()).unwrap_or("");
            let secret_b32 = pylon_auth::totp::unseal_secret(stored_blob).unwrap_or_default();
            let secret = pylon_auth::totp::base32_decode(&secret_b32).unwrap_or_default();
            if !pylon_auth::totp::verify_now(&secret, code) {
                return Some((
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
            .and_then(|v| v.as_str())
            .unwrap_or(&user_id)
            .to_string();
        let issuer = std::env::var("PYLON_TOTP_ISSUER")
            .unwrap_or_else(|_| ctx.store.manifest().name.clone());

        let secret = pylon_auth::totp::generate_secret();
        let secret_b32 = pylon_auth::totp::base32_encode(&secret);
        let url_otp = pylon_auth::totp::provisioning_url(&issuer, &account, &secret_b32);
        // Persist the secret as PENDING (totpVerified=false), encrypted
        // at rest with PYLON_TOTP_ENCRYPTION_KEY (fail closed in production
        // so 2FA seeds are never silently stored in plaintext).
        let sealed = match pylon_auth::totp::seal_secret_checked(&secret_b32, !ctx.is_dev) {
            Ok(s) => s,
            Err(msg) => {
                return Some((503, json_error("TOTP_ENCRYPTION_KEY_REQUIRED", &msg)));
            }
        };
        match ctx.store.update(
            &ctx.store.manifest().auth.user.entity,
            &user_id,
            &stamp_user_fields(
                ctx,
                serde_json::json!({
                    "totpSecret": sealed,
                    "totpVerified": false,
                }),
            ),
        ) {
            Ok(_) => {}
            Err(e) => return Some(store_failure(&e)),
        }
        return Some((
            200,
            serde_json::json!({
                "secret": secret_b32,
                "url": url_otp,
                // Apps MAY render the QR code themselves; expose the
                // raw bytes too for non-web clients.
                "issuer": issuer,
                "account": account,
            })
            .to_string(),
        ));
    }

    if url == "/api/auth/totp/verify" && method == HttpMethod::Post {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u.to_string(),
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        if let Some(refused) = refuse_delegated(ctx, "TOTP verification requires a session") {
            return Some(refused);
        }
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe("INVALID_JSON", "Invalid request body", &format!("{e}")),
                ));
            }
        };
        let code = data
            .get("code")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let row = match ctx
            .store
            .get_by_id(&ctx.store.manifest().auth.user.entity, &user_id)
        {
            Ok(Some(r)) => r,
            _ => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        let secret_blob = match row.get("totpSecret").and_then(|v| v.as_str()) {
            Some(s) if !s.is_empty() => s,
            _ => {
                return Some((
                    400,
                    json_error("TOTP_NOT_ENROLLED", "Call /api/auth/totp/enroll first"),
                ));
            }
        };
        let secret_b32 = match pylon_auth::totp::unseal_secret(secret_blob) {
            Ok(s) => s,
            Err(_) => {
                return Some((
                    500,
                    json_error(
                        "TOTP_BAD_SECRET",
                        "Stored secret is corrupt or PYLON_TOTP_ENCRYPTION_KEY missing",
                    ),
                ))
            }
        };
        let secret = match pylon_auth::totp::base32_decode(&secret_b32) {
            Ok(s) => s,
            Err(_) => {
                return Some((
                    500,
                    json_error("TOTP_BAD_SECRET", "Stored secret is corrupt"),
                ))
            }
        };
        // Per-account rate limit on verify so backup-code brute
        // force can't churn through 10 codes in a second.
        let rl = pylon_auth::rate_limit::AuthRateLimiter::shared();
        if let pylon_auth::rate_limit::RateLimitDecision::Deny { retry_after_secs } = rl.check(
            pylon_auth::rate_limit::AuthBucket::Login,
            ctx.peer_ip,
            Some(&user_id),
        ) {
            return Some((
                429,
                json_error_with_hint(
                    "RATE_LIMITED",
                    "Too many TOTP attempts",
                    &format!("Try again in {retry_after_secs}s"),
                ),
            ));
        }
        // Accept either the current 6-digit TOTP code OR one of the
        // hashed backup codes (consumed on use). Backup codes are
        // typically formatted XXXX-XXXX so they're easy to spot.
        let mut backup_consumed: Option<usize> = None;
        let totp_ok = pylon_auth::totp::verify_now(&secret, &code);
        if !totp_ok {
            // Try backup codes.
            if let Some(stored) = row.get("totpBackupCodes").and_then(|v| v.as_array()) {
                use sha2::{Digest, Sha256};
                let mut h = Sha256::new();
                h.update(code.as_bytes());
                let candidate = h.finalize();
                use std::fmt::Write;
                let mut hex = String::with_capacity(64);
                for b in candidate {
                    let _ = write!(hex, "{b:02x}");
                }
                for (i, hash) in stored.iter().enumerate() {
                    if let Some(s) = hash.as_str() {
                        if pylon_auth::constant_time_eq(s.as_bytes(), hex.as_bytes()) {
                            backup_consumed = Some(i);
                            break;
                        }
                    }
                }
            }
        }
        if !totp_ok && backup_consumed.is_none() {
            return Some((401, json_error("INVALID_TOTP_CODE", "Wrong code")));
        }
        // Compare the secret and code set under the database write lock.
        // A concurrent consumption, rotation, or enrollment must reject this snapshot.
        if let Some(idx) = backup_consumed {
            let stored = row["totpBackupCodes"]
                .as_array()
                .expect("matched backup array");
            let consumed = &stored[idx];
            let kept: Vec<_> = stored.iter().filter(|hash| *hash != consumed).collect();
            let expected = serde_json::json!({
                "totpSecret": secret_blob,
                "totpBackupCodes": stored,
            });
            match ctx.store.update_if_matches(
                &ctx.store.manifest().auth.user.entity,
                &user_id,
                &expected,
                &serde_json::json!({"totpBackupCodes": kept}),
            ) {
                Ok(true) => {}
                Ok(false) => {
                    return Some((
                        409,
                        json_error(
                            "TOTP_RACE",
                            "Backup codes changed. Try an unused code again.",
                        ),
                    ))
                }
                Err(_) => {
                    return Some((
                        500,
                        json_error("TOTP_CONSUME_FAILED", "Could not consume backup code"),
                    ))
                }
            }
        }
        let was_verified = row
            .get("totpVerified")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !was_verified {
            // Stamp on first successful verify so the app knows
            // enrollment is finalized.
            match ctx.store.update(
                &ctx.store.manifest().auth.user.entity,
                &user_id,
                &stamp_user_fields(ctx, serde_json::json!({"totpVerified": true})),
            ) {
                Ok(_) => {}
                Err(e) => return Some((400, json_error(&e.code, &e.message))),
            }
        }
        // Wave-7 E. Optional `trust_device: true` body field: mint a
        // trusted-device record bound to this user + set the
        // `pylon_trusted_device` cookie. Apps that gate sensitive flows
        // on TOTP can then skip the prompt for 30 days from this
        // browser by checking `ctx.auth.isTrustedDevice`. Skipped
        // silently when false/absent — opt-in.
        let trust_requested = data
            .get("trust_device")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mut trust_minted: Option<String> = None;
        if trust_requested {
            let label = request_user_agent(ctx).map(pylon_auth::device::parse_user_agent);
            let device = pylon_auth::trusted_device::TrustedDevice::mint(
                user_id.clone(),
                label,
                pylon_auth::trusted_device::DEFAULT_TRUST_LIFETIME_SECS,
            );
            trust_minted = Some(device.token.clone());
            ctx.trusted_devices.create(device);
            // Cookie shape mirrors the session cookie (HttpOnly, Secure
            // when applicable, SameSite=Lax). Built from the existing
            // CookieConfig knobs so secure/SameSite/path stay in lockstep
            // with sessions — operators don't have to configure two
            // sets of cookie attributes.
            if let Some(token) = &trust_minted {
                let cookie_value = ctx.response_cookie_config().set_value_for(
                    pylon_auth::trusted_device::TRUST_COOKIE_NAME,
                    token,
                    Some(pylon_auth::trusted_device::DEFAULT_TRUST_LIFETIME_SECS),
                );
                ctx.add_response_header("Set-Cookie", cookie_value);
            }
        }
        return Some((
            200,
            serde_json::json!({
                "verified": true,
                "enrolled": !was_verified,
                "trust_device": trust_minted.is_some(),
            })
            .to_string(),
        ));
    }

    // GET /api/auth/trusted-devices — list current user's trusted
    // browsers. Each entry has the random token (used for revoke), the
    // device label (parsed UA), created_at + expires_at. Useful for an
    // "active devices" account-settings page.
    if url == "/api/auth/trusted-devices" && method == HttpMethod::Get {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u.to_string(),
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        if let Some(refused) = refuse_delegated(ctx, "Trusted devices require a session") {
            return Some(refused);
        }
        let devices = ctx.trusted_devices.list_for_user(&user_id);
        return Some((
            200,
            serde_json::json!({
                // Notably absent: `token`. The cookie value MUST stay
                // server-side. Returning it would let dashboard XSS
                // exfiltrate trust tokens equivalent to stealing the
                // cookie itself. `id` is the management handle.
                "devices": devices
                    .into_iter()
                    .map(|d| serde_json::json!({
                        "id": d.id,
                        "label": d.label,
                        "created_at": d.created_at,
                        "expires_at": d.expires_at,
                    }))
                    .collect::<Vec<_>>(),
            })
            .to_string(),
        ));
    }

    // DELETE /api/auth/trusted-devices — revoke ALL of the current
    // user's trusted devices. The "log everything else out of TOTP" big
    // red button.
    if url == "/api/auth/trusted-devices" && method == HttpMethod::Delete {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u.to_string(),
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        if let Some(refused) = refuse_delegated(ctx, "Trusted devices require a session") {
            return Some(refused);
        }
        let removed = match ctx.trusted_devices.revoke_all_for_user(&user_id) {
            Ok(n) => n,
            Err(e) => {
                tracing::error!("[auth] revoking trusted devices failed: {e}");
                return Some((
                    503,
                    json_error(
                        "TRUSTED_DEVICE_STORE_FAILED",
                        "Temporary storage error; please retry",
                    ),
                ));
            }
        };
        // Clear the trust cookie on the current request so the browser
        // doesn't keep presenting a now-revoked token.
        ctx.add_response_header(
            "Set-Cookie",
            ctx.cookie_config
                .clear_value_for(pylon_auth::trusted_device::TRUST_COOKIE_NAME),
        );
        return Some((200, serde_json::json!({"revoked": removed}).to_string()));
    }

    // DELETE /api/auth/trusted-devices/<id> — revoke a single trusted-
    // device record. The id is the public-facing handle returned by
    // GET /api/auth/trusted-devices; the secret token (the cookie value)
    // is never exposed to the client. Only succeeds when the record's
    // user_id matches the caller — preventing one user from revoking
    // another's trust by guessing ids.
    if url.starts_with("/api/auth/trusted-devices/") && method == HttpMethod::Delete {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u.to_string(),
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        if let Some(refused) = refuse_delegated(ctx, "Trusted devices require a session") {
            return Some(refused);
        }
        let id = &url["/api/auth/trusted-devices/".len()..];
        if id.is_empty() {
            return Some((400, json_error("MISSING_ID", "trust device id is required")));
        }
        // Object-level auth: only the owner can revoke. Look up first
        // so cross-user revoke attempts return 404 identical to "doesn't
        // exist" — defense against id enumeration via response timing
        // (both paths run find_by_id then short-circuit at the same
        // point).
        let owned = ctx
            .trusted_devices
            .find_by_id(id)
            .map(|d| d.user_id == user_id)
            .unwrap_or(false);
        if !owned {
            return Some((404, json_error("NOT_FOUND", "trusted device not found")));
        }
        let removed = ctx.trusted_devices.revoke_by_id(id);
        return Some((200, serde_json::json!({"revoked": removed}).to_string()));
    }

    if url == "/api/auth/totp/disable" && method == HttpMethod::Post {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u.to_string(),
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        if let Some(refused) = refuse_delegated(ctx, "TOTP disable requires a session") {
            return Some(refused);
        }
        if let Some(refused) = totp_rate_limited(ctx, &user_id) {
            return Some(refused);
        }
        // Require a current code to disable — defends against a
        // session-cookie-only attacker silently turning off 2FA.
        let data: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
        let code = data.get("code").and_then(|v| v.as_str()).unwrap_or("");
        let row = match ctx
            .store
            .get_by_id(&ctx.store.manifest().auth.user.entity, &user_id)
        {
            Ok(Some(r)) => r,
            _ => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        if let Some(secret_blob) = row.get("totpSecret").and_then(|v| v.as_str()) {
            if !secret_blob.is_empty() {
                let secret_b32 = pylon_auth::totp::unseal_secret(secret_blob).unwrap_or_default();
                let secret = pylon_auth::totp::base32_decode(&secret_b32).unwrap_or_default();
                if !pylon_auth::totp::verify_now(&secret, code) {
                    return Some((
                        401,
                        json_error(
                            "INVALID_TOTP_CODE",
                            "Provide a current TOTP code to disable 2FA",
                        ),
                    ));
                }
            }
        }
        match ctx.store.update(
            &ctx.store.manifest().auth.user.entity,
            &user_id,
            &stamp_user_fields(
                ctx,
                serde_json::json!({"totpSecret": null, "totpVerified": false}),
            ),
        ) {
            Ok(_) => {}
            Err(e) => return Some((400, json_error(&e.code, &e.message))),
        }
        return Some((200, serde_json::json!({"disabled": true}).to_string()));
    }

    // ─── Email-domain → SSO discovery (unauthenticated) ──────────────────
    //
    // GET /api/auth/sso/discover?email=user@acme.com
    //   Returns the org_id + SSO start URL for the IdP that owns the
    //   email's domain. Lets a sign-in form route the user to their
    //   org's SSO without prompting for the org slug. Tries OIDC first,
    //   then SAML; first match wins.
    //
    // 404 when no org claims the domain. The response NEVER reveals
    // anything about the user — it's purely a per-domain routing hint.
    if url.starts_with("/api/auth/sso/discover") && method == HttpMethod::Get {
        let query = url.split_once('?').map(|(_, q)| q).unwrap_or("");
        let params = parse_query(query);
        let email = params.get("email").cloned().unwrap_or_default();
        let domain = email
            .rsplit_once('@')
            .map(|(_, d)| d.to_ascii_lowercase())
            .filter(|d| !d.is_empty());
        let domain = match domain {
            Some(d) => d,
            None => {
                return Some((
                    400,
                    json_error("MISSING_EMAIL", "email query parameter is required"),
                ));
            }
        };
        if let Some(org_id) = ctx.org_sso.find_by_email_domain(&domain) {
            return Some((
                200,
                serde_json::json!({
                    "org_id": org_id,
                    "kind": "oidc",
                    "start_url": format!("/api/auth/orgs/{org_id}/sso/start"),
                })
                .to_string(),
            ));
        }
        if let Some(org_id) = ctx.saml.find_by_email_domain(&domain) {
            return Some((
                200,
                serde_json::json!({
                    "org_id": org_id,
                    "kind": "saml",
                    "start_url": format!("/api/auth/orgs/{org_id}/saml/start"),
                })
                .to_string(),
            ));
        }
        return Some((
            404,
            json_error(
                "NO_SSO_FOR_DOMAIN",
                "no org has SSO configured for that email domain",
            ),
        ));
    }

    // ─── Per-org SAML 2.0 public endpoints (unauthenticated) ────────────
    //
    // GET  /api/auth/orgs/<org_id>/saml/start
    //   Build an unsigned AuthnRequest, encode for HTTP-Redirect binding,
    //   302 to the IdP's SingleSignOnService.
    // POST /api/auth/orgs/<org_id>/saml/acs
    //   AssertionConsumerService — the IdP POSTs the SAMLResponse here.
    //   `handle_saml_acs` verifies the signature and the SAML conditions
    //   with samael before it mints a session.
    if let Some(rest) = url.strip_prefix("/api/auth/orgs/") {
        let path = rest.split('?').next().unwrap_or(rest);
        if let Some(org_id) = path.strip_suffix("/saml/start") {
            if method == HttpMethod::Get {
                return Some(handle_saml_start(ctx, org_id, rest));
            }
        }
        if let Some(org_id) = path.strip_suffix("/saml/acs") {
            if method == HttpMethod::Post {
                return Some(handle_saml_acs(ctx, org_id, body));
            }
        }
    }

    // ─── Per-org SSO public endpoints (unauthenticated) ────────────────
    //
    // GET /api/auth/orgs/<org_id>/sso/start
    //   Mints a fresh PKCE-protected state record + redirects the
    //   browser to the org's IdP authorization endpoint. Public — the
    //   user is signing in, they don't have a session yet.
    // GET /api/auth/orgs/<org_id>/sso/callback
    //   Validates the state, exchanges the code at the org's IdP,
    //   fetches userinfo, looks up or creates the User row, auto-joins
    //   them to the org with the configured default role, and mints a
    //   session.
    if let Some(rest) = url.strip_prefix("/api/auth/orgs/") {
        let path = rest.split('?').next().unwrap_or(rest);
        // Two suffixes — /sso/start and /sso/callback. The bare /sso
        // CRUD endpoints below need an authenticated caller and live
        // in the auth-required block.
        if let Some(org_id) = path.strip_suffix("/sso/start") {
            if method == HttpMethod::Get {
                return Some(handle_org_sso_start(ctx, org_id, rest));
            }
        }
        if let Some(org_id) = path.strip_suffix("/sso/callback") {
            if method == HttpMethod::Get {
                return Some(handle_org_sso_callback(ctx, org_id, rest));
            }
        }
    }

    // POST /api/auth/orgs/refresh
    //
    // Re-run the federation mirror now with a fresh `orgs` claim from the
    // IdP. Matched before the /api/auth/orgs/:id routes below.
    #[cfg(not(target_arch = "wasm32"))]
    if url.split('?').next() == Some("/api/auth/orgs/refresh") && method == HttpMethod::Post {
        return Some(handle_org_refresh(ctx));
    }

    // ─── Organizations + invites ───────────────────────────────────────
    //
    // POST   /api/auth/orgs                          create org
    // GET    /api/auth/orgs                          list user's orgs
    // GET    /api/auth/orgs/:id                      org details
    // DELETE /api/auth/orgs/:id                      delete (owner only)
    // GET    /api/auth/orgs/:id/members              list members
    // PUT    /api/auth/orgs/:id/members/:user_id     change role (admin+)
    // DELETE /api/auth/orgs/:id/members/:user_id     remove member (admin+)
    // POST   /api/auth/orgs/:id/invites              send email invite
    // GET    /api/auth/orgs/:id/invites              list pending invites
    // DELETE /api/auth/orgs/:id/invites/:invite_id   revoke invite
    // POST   /api/auth/invites/:token/accept         accept (sets membership)
    if url == "/api/auth/orgs" {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u.to_string(),
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        // Wave-4 codex P1: block API-key auth from org management.
        // A leaked API key shouldn't be able to create/delete orgs or
        // manage members. Real session required.
        if let Some(refused) = refuse_delegated(ctx, "Org management requires a session") {
            return Some(refused);
        }
        if method == HttpMethod::Post {
            if let Some(refused) = refuse_operator_session(ctx, &user_id) {
                return Some(refused);
            }
            // A federated app mirrors orgs from its IdP; creating one here
            // would make a tenant the IdP knows nothing about.
            if let Some(fed) = ctx.orgs.federation() {
                if fed.disable_local_create {
                    return Some((
                        403,
                        json_error(
                            "ORG_FEDERATED",
                            "Organizations are managed by the identity provider for this app. Create it there and sign in again.",
                        ),
                    ));
                }
            }
            let data: serde_json::Value = match serde_json::from_str(body) {
                Ok(v) => v,
                Err(e) => {
                    return Some((
                        400,
                        json_error_safe("INVALID_JSON", "Invalid request body", &format!("{e}")),
                    ));
                }
            };
            let name = data
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if name.is_empty() {
                return Some((400, json_error("MISSING_NAME", "name is required")));
            }
            let org = match ctx.orgs.create(name, &user_id) {
                Some(org) => org,
                None => {
                    return Some((
                        500,
                        json_error(
                            "ORG_CREATE_FAILED",
                            "Could not create org. Check the Org / OrgMember entities are declared in your manifest.",
                        ),
                    ));
                }
            };
            return Some((
                200,
                serde_json::json!({
                    "id": org.id,
                    "name": org.name,
                    "created_at": org.created_at,
                    "role": "owner",
                })
                .to_string(),
            ));
        }
        if method == HttpMethod::Get {
            let list = ctx.orgs.list_for_user(&user_id);
            let payload: Vec<serde_json::Value> = list
                .iter()
                .map(|(o, role)| {
                    serde_json::json!({
                        "id": o.id,
                        "name": o.name,
                        "role": role.as_str(),
                        "created_at": o.created_at,
                    })
                })
                .collect();
            return Some((
                200,
                serde_json::to_string(&payload).unwrap_or_else(|_| "[]".into()),
            ));
        }
    }

    if let Some(rest) = url.strip_prefix("/api/auth/orgs/") {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u.to_string(),
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        if let Some(refused) = refuse_delegated(ctx, "Org management requires a session") {
            return Some(refused);
        }
        let parts: Vec<&str> = rest.splitn(4, '/').collect();
        let org_id = parts[0];

        // Caller must be a member to do anything below.
        let caller_role = match ctx.org_role(org_id, &user_id) {
            Some(r) => r,
            None => return Some((404, json_error("ORG_NOT_FOUND", "Org not found"))),
        };

        match parts.as_slice() {
            // /api/auth/orgs/:id
            [_id] if method == HttpMethod::Get => {
                let org = match ctx.orgs.get(org_id) {
                    Some(o) => o,
                    None => return Some((404, json_error("ORG_NOT_FOUND", "Org not found"))),
                };
                return Some((
                    200,
                    serde_json::json!({
                        "id": org.id,
                        "name": org.name,
                        "created_at": org.created_at,
                        "role": caller_role.as_str(),
                    })
                    .to_string(),
                ));
            }
            [_id] if method == HttpMethod::Patch => {
                if !caller_role.can_manage_members() {
                    return Some((
                        403,
                        json_error("FORBIDDEN", "Only owners and admins can rename an org"),
                    ));
                }
                let data: serde_json::Value = match serde_json::from_str(body) {
                    Ok(v) => v,
                    Err(e) => {
                        return Some((
                            400,
                            json_error_safe(
                                "INVALID_JSON",
                                "Invalid request body",
                                &format!("{e}"),
                            ),
                        ));
                    }
                };
                let name = data
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if name.is_empty() {
                    return Some((400, json_error("INVALID_NAME", "name is required")));
                }
                if !ctx.orgs.rename(org_id, name) {
                    return Some((404, json_error("ORG_NOT_FOUND", "org not found")));
                }
                return Some((
                    200,
                    serde_json::json!({ "id": org_id, "name": name }).to_string(),
                ));
            }
            [_id] if method == HttpMethod::Delete => {
                if !caller_role.can_delete_org() {
                    return Some((
                        403,
                        json_error("FORBIDDEN", "Only owners can delete an org"),
                    ));
                }
                let removed = ctx.orgs.delete(org_id);
                return Some((200, serde_json::json!({"deleted": removed}).to_string()));
            }
            // ───── Wave-8 per-org SSO config CRUD ─────
            // GET /api/auth/orgs/:id/sso — any member sees the redacted
            // config (so the dashboard "SSO is active" badge works).
            [_id, "sso"] if method == HttpMethod::Get => {
                return Some(match ctx.org_sso.get(org_id) {
                    Some(cfg) => {
                        let r = cfg.redacted();
                        (
                            200,
                            serde_json::json!({
                                "configured": true,
                                "issuer_url": r.issuer_url,
                                "client_id": r.client_id,
                                "default_role": r.default_role,
                                "email_domains": r.email_domains,
                                "authorization_endpoint": r.authorization_endpoint,
                                "token_endpoint": r.token_endpoint,
                                "userinfo_endpoint": r.userinfo_endpoint,
                                "jwks_uri": r.jwks_uri,
                                "created_at": r.created_at,
                                "updated_at": r.updated_at,
                            })
                            .to_string(),
                        )
                    }
                    None => (200, serde_json::json!({"configured": false}).to_string()),
                });
            }
            // PUT /api/auth/orgs/:id/sso — owner-only. Discovers the
            // IdP, encrypts the secret, persists.
            [_id, "sso"] if method == HttpMethod::Put => {
                if !caller_role.can_delete_org() {
                    return Some((
                        403,
                        json_error("FORBIDDEN", "Only owners can configure SSO"),
                    ));
                }
                let data: serde_json::Value = match serde_json::from_str(body) {
                    Ok(v) => v,
                    Err(e) => {
                        return Some((
                            400,
                            json_error_safe(
                                "INVALID_JSON",
                                "Invalid request body",
                                &format!("{e}"),
                            ),
                        ))
                    }
                };
                let issuer = data
                    .get("issuer_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let client_id = data
                    .get("client_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let client_secret = data
                    .get("client_secret")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if issuer.is_empty() || client_id.is_empty() || client_secret.is_empty() {
                    return Some((
                        400,
                        json_error(
                            "MISSING_FIELDS",
                            "issuer_url + client_id + client_secret are all required",
                        ),
                    ));
                }
                let default_role = data
                    .get("default_role")
                    .and_then(|v| v.as_str())
                    .unwrap_or("member")
                    .to_string();
                if default_role.eq_ignore_ascii_case("owner") {
                    // Hard rule — auto-joining as owner via IdP would
                    // let an IdP misconfiguration silently hand over
                    // control of the org.
                    return Some((
                        400,
                        json_error(
                            "BAD_DEFAULT_ROLE",
                            "default_role must be `member` or `admin`, never `owner`",
                        ),
                    ));
                }
                let email_domains: Vec<String> = data
                    .get("email_domains")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str())
                            .map(|s| s.to_ascii_lowercase())
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .unwrap_or_default();
                // Wave-8 P1 fix: enforce free-mail blocklist + operator
                // PYLON_SSO_ALLOWED_DOMAINS allowlist before persisting.
                // Without this, an org owner could claim `gmail.com`
                // and intercept domain-detection sign-ins for every
                // Gmail user on a multi-tenant Pylon deployment.
                for d in &email_domains {
                    if let Err(e) = pylon_auth::org_sso::validate_claimable_domain(d) {
                        return Some((400, json_error(e.code(), &e.message())));
                    }
                }
                // The org's IdP may only vouch for addresses on domains the
                // org owns, so a domain is saved only with its DNS proof.
                // This also stops an org from claiming a domain it does not
                // own to block the real owner's claim.
                for d in &email_domains {
                    if let Err(e) = pylon_auth::sso_domains::verify_domain_ownership(
                        &pylon_auth::sso_domains::DohTxtLookup,
                        org_id,
                        d,
                    ) {
                        return Some((400, sso_domain_error_body(&e)));
                    }
                }
                let endpoints = match pylon_auth::org_sso::discover_endpoints(&issuer) {
                    Ok(e) => e,
                    Err(e) => {
                        return Some((
                            400,
                            json_error_safe(
                                "DISCOVERY_FAILED",
                                "Could not load IdP discovery doc",
                                &e,
                            ),
                        ))
                    }
                };
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let existing_created_at =
                    ctx.org_sso.get(org_id).map(|c| c.created_at).unwrap_or(now);
                // seal_secret can fail when PYLON_SSO_ENCRYPTION_KEY
                // is set but the underlying ChaCha20-Poly1305 seal
                // returns an error. Surface as 500 instead of silently
                // persisting the secret in the clear.
                let sealed_secret = match pylon_auth::org_sso::seal_secret(&client_secret) {
                    Ok(s) => s,
                    Err(e) => {
                        return Some((
                            500,
                            json_error_safe(
                                "SSO_SECRET_SEAL_FAILED",
                                "Could not encrypt the SSO client_secret",
                                &e,
                            ),
                        ));
                    }
                };
                let cfg = pylon_auth::org_sso::OrgSsoConfig {
                    org_id: org_id.to_string(),
                    issuer_url: issuer,
                    client_id,
                    client_secret_sealed: sealed_secret,
                    default_role,
                    email_domains,
                    authorization_endpoint: endpoints.authorization_endpoint,
                    token_endpoint: endpoints.token_endpoint,
                    userinfo_endpoint: endpoints.userinfo_endpoint,
                    jwks_uri: endpoints.jwks_uri,
                    created_at: existing_created_at,
                    updated_at: now,
                };
                if let Err(e) = ctx.org_sso.upsert(cfg) {
                    return Some((409, json_error(e.code(), &e.message())));
                }
                return Some((200, serde_json::json!({"configured": true}).to_string()));
            }
            // DELETE /api/auth/orgs/:id/sso — owner-only.
            [_id, "sso"] if method == HttpMethod::Delete => {
                if !caller_role.can_delete_org() {
                    return Some((
                        403,
                        json_error("FORBIDDEN", "Only owners can delete SSO config"),
                    ));
                }
                let removed = ctx.org_sso.delete(org_id);
                return Some((200, serde_json::json!({"deleted": removed}).to_string()));
            }
            // ───── Wave-9 per-org SAML 2.0 config CRUD ─────
            [_id, "saml"] if method == HttpMethod::Get => {
                return Some(match ctx.saml.get(org_id) {
                    Some(cfg) => (
                        200,
                        serde_json::json!({
                            "configured": true,
                            "idp_entity_id": cfg.idp_entity_id,
                            "idp_sso_url": cfg.idp_sso_url,
                            "default_role": cfg.default_role,
                            "email_domains": cfg.email_domains,
                            "email_attribute": cfg.email_attribute,
                            "name_attribute": cfg.name_attribute,
                            "created_at": cfg.created_at,
                            "updated_at": cfg.updated_at,
                        })
                        .to_string(),
                    ),
                    None => (200, serde_json::json!({"configured": false}).to_string()),
                });
            }
            [_id, "saml"] if method == HttpMethod::Put => {
                if !caller_role.can_delete_org() {
                    return Some((
                        403,
                        json_error("FORBIDDEN", "Only owners can configure SAML"),
                    ));
                }
                let data: serde_json::Value = match serde_json::from_str(body) {
                    Ok(v) => v,
                    Err(e) => {
                        return Some((
                            400,
                            json_error_safe(
                                "INVALID_JSON",
                                "Invalid request body",
                                &format!("{e}"),
                            ),
                        ));
                    }
                };
                let idp_entity_id = data
                    .get("idp_entity_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let idp_sso_url = data
                    .get("idp_sso_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let idp_x509_cert_pem = data
                    .get("idp_x509_cert_pem")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if idp_entity_id.is_empty()
                    || idp_sso_url.is_empty()
                    || idp_x509_cert_pem.is_empty()
                {
                    return Some((
                        400,
                        json_error(
                            "MISSING_FIELDS",
                            "idp_entity_id + idp_sso_url + idp_x509_cert_pem are all required",
                        ),
                    ));
                }
                if !idp_sso_url.starts_with("https://") {
                    return Some((
                        400,
                        json_error("INSECURE_SSO_URL", "idp_sso_url must use https://"),
                    ));
                }
                let default_role = data
                    .get("default_role")
                    .and_then(|v| v.as_str())
                    .unwrap_or("member")
                    .to_string();
                if default_role.eq_ignore_ascii_case("owner") {
                    return Some((
                        400,
                        json_error(
                            "BAD_DEFAULT_ROLE",
                            "default_role must be `member` or `admin`, never `owner`",
                        ),
                    ));
                }
                let email_attribute = data
                    .get("email_attribute")
                    .and_then(|v| v.as_str())
                    .unwrap_or("http://schemas.xmlsoap.org/ws/2005/05/identity/claims/emailaddress")
                    .to_string();
                let name_attribute = data
                    .get("name_attribute")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let email_domains: Vec<String> = data
                    .get("email_domains")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str())
                            .map(|s| s.to_ascii_lowercase())
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .unwrap_or_default();
                // Wave-8 P1 fix: enforce free-mail blocklist + operator
                // PYLON_SSO_ALLOWED_DOMAINS allowlist before persisting.
                // Without this, an org owner could claim `gmail.com`
                // and intercept domain-detection sign-ins for every
                // Gmail user on a multi-tenant Pylon deployment.
                for d in &email_domains {
                    if let Err(e) = pylon_auth::org_sso::validate_claimable_domain(d) {
                        return Some((400, json_error(e.code(), &e.message())));
                    }
                }
                // The org's IdP may only vouch for addresses on domains the
                // org owns, so a domain is saved only with its DNS proof.
                // This also stops an org from claiming a domain it does not
                // own to block the real owner's claim.
                for d in &email_domains {
                    if let Err(e) = pylon_auth::sso_domains::verify_domain_ownership(
                        &pylon_auth::sso_domains::DohTxtLookup,
                        org_id,
                        d,
                    ) {
                        return Some((400, sso_domain_error_body(&e)));
                    }
                }
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let existing_created = ctx.saml.get(org_id).map(|c| c.created_at).unwrap_or(now);
                let cfg = pylon_auth::saml::SamlConfig {
                    org_id: org_id.to_string(),
                    idp_entity_id,
                    idp_sso_url,
                    idp_x509_cert_pem,
                    default_role,
                    email_domains,
                    email_attribute,
                    name_attribute,
                    created_at: existing_created,
                    updated_at: now,
                };
                if let Err(e) = ctx.saml.upsert(cfg) {
                    return Some((409, json_error(e.code(), &e.message())));
                }
                return Some((200, serde_json::json!({"configured": true}).to_string()));
            }
            [_id, "saml"] if method == HttpMethod::Delete => {
                if !caller_role.can_delete_org() {
                    return Some((
                        403,
                        json_error("FORBIDDEN", "Only owners can delete SAML config"),
                    ));
                }
                let removed = ctx.saml.delete(org_id);
                return Some((200, serde_json::json!({"deleted": removed}).to_string()));
            }
            // /api/auth/orgs/:id/members
            [_id, "members"] if method == HttpMethod::Get => {
                // Join each member's identity from the User entity. The caller
                // is a confirmed member of this org (gate above), so surfacing
                // co-members' email + name is expected — and the only way a
                // "who's on my team" UI can show anything but raw ids (the User
                // read policy blocks reading other users via sync/entity APIs,
                // so this trusted server-side join is the right surface).
                let user_entity = ctx.store.manifest().auth.user.entity.clone();
                let list = ctx.orgs.list_members(org_id);
                let payload: Vec<serde_json::Value> = list
                    .iter()
                    .map(|m| {
                        let user = ctx.store.get_by_id(&user_entity, &m.user_id).ok().flatten();
                        let email = user
                            .as_ref()
                            .and_then(|u| u.get("email"))
                            .and_then(|v| v.as_str())
                            .map(String::from);
                        let name = user
                            .as_ref()
                            .and_then(|u| {
                                u.get("displayName")
                                    .or_else(|| u.get("name"))
                                    .or_else(|| u.get("fullName"))
                            })
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(String::from);
                        serde_json::json!({
                            "user_id": m.user_id,
                            "role": m.role.as_str(),
                            "joined_at": m.joined_at,
                            "email": email,
                            "name": name,
                            "avatar_url": avatar_url_for_user(ctx, Some(&m.user_id)),
                        })
                    })
                    .collect();
                return Some((
                    200,
                    serde_json::to_string(&payload).unwrap_or_else(|_| "[]".into()),
                ));
            }
            // /api/auth/orgs/:id/members/:user_id
            [_id, "members", target_user] if method == HttpMethod::Put => {
                if !caller_role.can_manage_members() {
                    return Some((403, json_error("FORBIDDEN", "Insufficient role")));
                }
                let data: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
                let role_str = data.get("role").and_then(|v| v.as_str()).unwrap_or("");
                let role = match ctx.orgs.parse_role(role_str) {
                    Some(r) => r,
                    None => {
                        return Some((
                            400,
                            json_error(
                                "BAD_ROLE",
                                &format!(
                                    "role must be one of: {}",
                                    ctx.orgs.allowed_roles().join(", ")
                                ),
                            ),
                        ))
                    }
                };
                return Some(
                    match ctx.orgs.change_role(org_id, &user_id, target_user, &role) {
                        Ok(()) => (
                            200,
                            serde_json::json!({"updated": true, "role": role.as_str()}).to_string(),
                        ),
                        Err(e) => member_change_failure(&e),
                    },
                );
            }
            [_id, "members", target_user] if method == HttpMethod::Delete => {
                return Some(
                    match ctx.orgs.remove_member(org_id, &user_id, target_user) {
                        Ok(removed) => (200, serde_json::json!({"removed": removed}).to_string()),
                        Err(e) => member_change_failure(&e),
                    },
                );
            }
            // /api/auth/orgs/:id/invites
            [_id, "invites"] if method == HttpMethod::Post => {
                if !caller_role.can_manage_members() {
                    return Some((403, json_error("FORBIDDEN", "Insufficient role")));
                }
                let data: serde_json::Value = match serde_json::from_str(body) {
                    Ok(v) => v,
                    Err(e) => {
                        return Some((
                            400,
                            json_error_safe(
                                "INVALID_JSON",
                                "Invalid request body",
                                &format!("{e}"),
                            ),
                        ));
                    }
                };
                let email = data
                    .get("email")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if email.is_empty() || !email.contains('@') {
                    return Some((400, json_error("INVALID_EMAIL", "valid email required")));
                }
                let role_str = data
                    .get("role")
                    .and_then(|v| v.as_str())
                    .unwrap_or("member");
                let role = match ctx.orgs.parse_role(role_str) {
                    Some(role) => role,
                    None => {
                        return Some((
                            400,
                            json_error(
                                "BAD_ROLE",
                                &format!(
                                    "role must be one of: {}",
                                    ctx.orgs.allowed_roles().join(", ")
                                ),
                            ),
                        ))
                    }
                };
                if let Some(refused) = rate_limited(
                    ctx,
                    pylon_auth::rate_limit::AuthBucket::Invite,
                    Some(&user_id),
                    "Too many invites",
                ) {
                    return Some(refused);
                }
                let invited = match ctx.orgs.create_invite(org_id, email, role, &user_id) {
                    Ok(inv) => inv,
                    Err(e) => return Some(member_change_failure(&e)),
                };
                // Best-effort email — failure to send still returns
                // success because the inviter can copy the link from
                // the response (apps can hide it in production).
                let org = match ctx.orgs.get(org_id) {
                    Some(o) => o,
                    None => {
                        return Some((
                            404,
                            json_error(
                                "ORG_NOT_FOUND",
                                "Org disappeared between membership check and invite create",
                            ),
                        ));
                    }
                };
                let accept_url = invite_accept_url(
                    &auth_link_base(ctx),
                    std::env::var("PYLON_INVITE_URL").ok().as_deref(),
                    &invited.token,
                );
                let mut vars = std::collections::HashMap::new();
                vars.insert("org_name", org.name.as_str());
                vars.insert("url", accept_url.as_str());
                let (subject, body_text) = pylon_auth::email_templates::render(
                    pylon_auth::email_templates::EmailTemplate::OrgInvite,
                    &vars,
                );
                if let Err(e) = ctx.email.send(&pylon_kernel::EmailMessage::plain(
                    email, &subject, &body_text,
                )) {
                    tracing::warn!("[org] invite email to {} failed: {e}", redact_email(email));
                }
                return Some((
                    200,
                    serde_json::json!({
                        "id": invited.invite.id,
                        "email": invited.invite.email,
                        "role": invited.invite.role.as_str(),
                        "expires_at": invited.invite.expires_at,
                        "accept_url": accept_url,
                        // Plaintext token so the inviter can copy/paste
                        // when email isn't configured (dev mode).
                        "token": if ctx.is_dev { Some(&invited.token) } else { None },
                    })
                    .to_string(),
                ));
            }
            [_id, "invites"] if method == HttpMethod::Get => {
                if !caller_role.can_manage_members() {
                    return Some((403, json_error("FORBIDDEN", "Insufficient role")));
                }
                let list = ctx.orgs.pending_invites(org_id);
                let payload: Vec<serde_json::Value> = list
                    .iter()
                    .map(|i| {
                        serde_json::json!({
                            "id": i.id,
                            "email": i.email,
                            "role": i.role.as_str(),
                            "token_prefix": i.token_prefix,
                            "invited_by": i.invited_by,
                            "created_at": i.created_at,
                            "expires_at": i.expires_at,
                        })
                    })
                    .collect();
                return Some((
                    200,
                    serde_json::to_string(&payload).unwrap_or_else(|_| "[]".into()),
                ));
            }
            [_id, "invites", invite_id] if method == HttpMethod::Delete => {
                if !caller_role.can_manage_members() {
                    return Some((403, json_error("FORBIDDEN", "Insufficient role")));
                }
                // Wave-4 codex P2: object-level auth — verify the
                // invite actually belongs to THIS org. The URL claim
                // (org_id) wasn't matched against the row before;
                // a global revoke_invite(invite_id) lets an admin
                // of org A revoke any invite_id they happen to know
                // even when it's for org B.
                match ctx
                    .orgs
                    .list_invites(org_id)
                    .into_iter()
                    .find(|i| i.id == *invite_id)
                {
                    Some(_) => {
                        let revoked = ctx.orgs.revoke_invite(invite_id);
                        return Some((200, serde_json::json!({"revoked": revoked}).to_string()));
                    }
                    None => {
                        return Some((404, json_error("NOT_FOUND", "Invite not found in this org")))
                    }
                }
            }
            _ => {}
        }
    }

    // GET /api/auth/invites/:token/accept — the link the invite EMAIL
    // carries. Browsers navigate with GET, so this arm must never answer
    // bare JSON: a signed-out click bounces to /login with a `next` that
    // resumes the accept after sign-in, and every outcome for a signed-in
    // click is a redirect. The token is the capability (standard for
    // emailed invite links); the accept itself is idempotent-safe:
    //  - Ok            → membership created, land on the app root.
    //  - AlreadyMember → the email matched (accept_invite checks email
    //    BEFORE membership) and they're in — clicking twice must not
    //    strand the user on an error page. Same success redirect.
    //  - AlreadyAccepted → fires before the email check, so it covers
    //    both the invitee re-clicking a used link AND a stranger holding
    //    one. Neutral root redirect (`invite=already_accepted`) — no
    //    membership was granted here either way, so nothing to leak.
    //  - Everything else → /login?invite_error=<code>, where the app's
    //    login page can render the failure.
    // The JSON POST below is unchanged — programmatic accepts (and app
    // landing pages like /invite/:token) keep their exact contract.
    // GET /api/auth/invites/mine — pending invites for the signed-in
    // user's verified email, across orgs.
    if url == "/api/auth/invites/mine" && method == HttpMethod::Get {
        let (_, email) = match verified_email(ctx) {
            Ok(v) => v,
            Err(e) => return Some(e),
        };
        let payload: Vec<serde_json::Value> = ctx
            .orgs
            .pending_invites_for_email(&email)
            .iter()
            .map(|i| {
                serde_json::json!({
                    "id": i.id,
                    "org_id": i.org_id,
                    "email": i.email,
                    "role": i.role.as_str(),
                    "invited_by": i.invited_by,
                    "created_at": i.created_at,
                    "expires_at": i.expires_at,
                })
            })
            .collect();
        return Some((
            200,
            serde_json::to_string(&payload).unwrap_or_else(|_| "[]".into()),
        ));
    }

    // POST /api/auth/invites/by-id/:id/accept — accept an invite addressed
    // to the signed-in user's verified email, without the emailed token.
    if let Some(invite_id) = url
        .strip_prefix("/api/auth/invites/by-id/")
        .and_then(|r| r.strip_suffix("/accept"))
    {
        if method != HttpMethod::Post {
            return Some((405, json_error("METHOD_NOT_ALLOWED", "POST only")));
        }
        let (user_id, email) = match verified_email(ctx) {
            Ok(v) => v,
            Err(e) => return Some(e),
        };
        return Some(
            match ctx.orgs.accept_invite_by_id(invite_id, &user_id, &email) {
                Ok(m) => {
                    audit_invite_accept(ctx, &user_id, &m.org_id, "invite_id");
                    (
                        200,
                        serde_json::json!({ "org_id": m.org_id, "role": m.role.as_str() })
                            .to_string(),
                    )
                }
                Err(e) => (
                    accept_error_status(&e),
                    json_error(e.code(), &e.to_string()),
                ),
            },
        );
    }

    if let Some(rest) = url.strip_prefix("/api/auth/invites/") {
        if let Some(token) = rest.strip_suffix("/accept") {
            if let Some(refused) = refuse_delegated(ctx, "Accepting an invite requires a session") {
                return Some(refused);
            }
            if method == HttpMethod::Get {
                let base = auth_link_base(ctx);
                let redirect = |ctx: &RouterContext, target: String| {
                    ctx.add_response_header("Location", target);
                    Some((302, String::new()))
                };
                let Some(user_id) = ctx.auth_ctx.user_id.as_deref().map(str::to_string) else {
                    return redirect(
                        ctx,
                        format!("{base}/login?next=/api/auth/invites/{token}/accept"),
                    );
                };
                let email = match ctx
                    .store
                    .get_by_id(&ctx.store.manifest().auth.user.entity, &user_id)
                {
                    Ok(Some(row)) => match row.get("email").and_then(|v| v.as_str()) {
                        Some(e) => e.to_string(),
                        None => {
                            return redirect(ctx, format!("{base}/login?invite_error=NO_EMAIL"))
                        }
                    },
                    _ => return redirect(ctx, format!("{base}/login?invite_error=AUTH_REQUIRED")),
                };
                return match ctx.orgs.accept_invite(token, &user_id, &email) {
                    Ok(m) => {
                        audit_invite_accept(ctx, &user_id, &m.org_id, "invite_link");
                        redirect(ctx, format!("{base}/?invite=accepted"))
                    }
                    Err(pylon_auth::org::AcceptError::AlreadyMember) => {
                        redirect(ctx, format!("{base}/?invite=accepted"))
                    }
                    Err(pylon_auth::org::AcceptError::AlreadyAccepted) => {
                        redirect(ctx, format!("{base}/?invite=already_accepted"))
                    }
                    Err(e) => redirect(ctx, format!("{base}/login?invite_error={}", e.code())),
                };
            }
            if method == HttpMethod::Post {
                let user_id = match ctx.auth_ctx.user_id.as_deref() {
                    Some(u) => u.to_string(),
                    None => {
                        return Some((
                            401,
                            json_error("AUTH_REQUIRED", "Login required to accept an invite"),
                        ))
                    }
                };
                // Pull the user's email from their row to verify the invite.
                let row = match ctx
                    .store
                    .get_by_id(&ctx.store.manifest().auth.user.entity, &user_id)
                {
                    Ok(Some(r)) => r,
                    _ => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
                };
                let email = match row.get("email").and_then(|v| v.as_str()) {
                    Some(e) => e,
                    None => return Some((400, json_error("NO_EMAIL", "Account has no email"))),
                };
                match ctx.orgs.accept_invite(token, &user_id, email) {
                    Ok(m) => {
                        audit_invite_accept(ctx, &user_id, &m.org_id, "invite_token");
                        return Some((
                            200,
                            serde_json::json!({
                                "org_id": m.org_id,
                                "role": m.role.as_str(),
                            })
                            .to_string(),
                        ));
                    }
                    Err(e) => {
                        return Some((
                            accept_error_status(&e),
                            json_error(e.code(), &e.to_string()),
                        ));
                    }
                }
            }
        }
    }

    // ─── Phone / SMS sign-in ──────────────────────────────────────────
    if url == "/api/auth/phone/send-code" && method == HttpMethod::Post {
        let data: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
        let phone = data.get("phone").and_then(|v| v.as_str()).unwrap_or("");
        if let Some(refused) = rate_limited(
            ctx,
            pylon_auth::rate_limit::AuthBucket::Send,
            pylon_auth::phone::normalize(phone).as_deref(),
            "Too many sign-in requests",
        ) {
            return Some(refused);
        }
        if let Some(cfg) = pylon_auth::captcha::CaptchaConfig::from_env() {
            let token = data
                .get("captchaToken")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if cfg.verify(token, Some(ctx.peer_ip)).is_err() {
                return Some((400, json_error("CAPTCHA_FAILED", "CAPTCHA failed")));
            }
        }
        let code = match ctx.phone_codes.try_create(phone) {
            Ok(c) => c,
            Err(pylon_auth::phone::PhoneCodeError::Throttled { retry_after_secs }) => {
                return Some((
                    429,
                    json_error_with_hint(
                        "RATE_LIMITED",
                        "Code requested too recently",
                        &format!("Try again in {retry_after_secs}s"),
                    ),
                ));
            }
            Err(pylon_auth::phone::PhoneCodeError::Locked { retry_after_secs }) => {
                return Some(code_locked(retry_after_secs));
            }
            Err(pylon_auth::phone::PhoneCodeError::InvalidPhone) => {
                return Some((
                    400,
                    json_error("INVALID_PHONE", "Phone must be E.164 (+15551234567)"),
                ));
            }
            Err(pylon_auth::phone::PhoneCodeError::StorageError) => {
                return Some((
                    503,
                    json_error(
                        "PHONE_CODE_FAILED",
                        "Could not persist sign-in code; please retry",
                    ),
                ));
            }
            Err(e) => return Some((500, json_error("PHONE_CODE_FAILED", &e.to_string()))),
        };
        let mut sent = false;
        if let Some(twilio) = pylon_auth::phone::TwilioSmsTransport::from_env() {
            use pylon_auth::phone::SmsSender;
            let body_text = pylon_auth::sms_templates::render_sign_in_code(&code);
            if let Err(e) = twilio.send_sms(phone, &body_text) {
                tracing::warn!("[phone] twilio send failed: {e}");
            } else {
                sent = true;
            }
        }
        // The code goes back in the response only to a dev caller on this
        // machine (`ctx.is_dev`). Returning it because the SMS did not go
        // out would hand any caller a sign-in code for any phone number.
        let code_length = ctx.phone_codes.code_length();
        if ctx.is_dev {
            let mut response =
                serde_json::json!({"sent": sent, "phone": phone, "codeLength": code_length});
            response["dev_code"] = serde_json::Value::String(code);
            return Some((200, response.to_string()));
        }
        if !sent {
            return Some((
                503,
                json_error(
                    "SMS_NOT_SENT",
                    "Could not send the sign-in code. Check the SMS provider (PYLON_TWILIO_*) configuration.",
                ),
            ));
        }
        return Some((
            200,
            serde_json::json!({"sent": true, "phone": phone, "codeLength": code_length})
                .to_string(),
        ));
    }

    if url == "/api/auth/phone/verify" && method == HttpMethod::Post {
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe("INVALID_JSON", "Invalid request body", &format!("{e}")),
                ))
            }
        };
        let phone = data.get("phone").and_then(|v| v.as_str()).unwrap_or("");
        let code = data.get("code").and_then(|v| v.as_str()).unwrap_or("");
        let display_name = data
            .get("displayName")
            .and_then(|v| v.as_str())
            .map(String::from);
        if let Some(refused) = rate_limited(
            ctx,
            pylon_auth::rate_limit::AuthBucket::Verify,
            None,
            "Too many sign-in attempts",
        ) {
            return Some(refused);
        }
        let manifest = ctx.store.manifest();
        let user_fields = manifest
            .entities
            .iter()
            .find(|e| e.name == manifest.auth.user.entity)
            .map(|e| e.fields.as_slice())
            .unwrap_or_default();
        if !user_fields.iter().any(|f| f.name == "phoneVerified") {
            return Some((
                501,
                json_error(
                    "PHONE_SIGN_IN_NOT_SET_UP",
                    "Phone sign-in needs a phoneVerified field on the User entity.",
                ),
            ));
        }
        if let Err(e) = ctx.phone_codes.try_verify(phone, code) {
            if let pylon_auth::phone::PhoneCodeError::Locked { retry_after_secs } = e {
                return Some(code_locked(retry_after_secs));
            }
            let http_code = match e {
                pylon_auth::phone::PhoneCodeError::TooManyAttempts => 429,
                pylon_auth::phone::PhoneCodeError::InvalidPhone => 400,
                pylon_auth::phone::PhoneCodeError::StorageError => 503,
                _ => 401,
            };
            let err_code = if matches!(e, pylon_auth::phone::PhoneCodeError::StorageError) {
                "PHONE_VERIFY_FAILED"
            } else {
                "INVALID_CODE"
            };
            return Some((http_code, json_error(err_code, &e.to_string())));
        }
        let normalized = pylon_auth::phone::normalize(phone).expect("verified above");
        let entity = &ctx.store.manifest().auth.user.entity;
        let user_id = loop {
            let row = match ctx.store.lookup(entity, "phone", &normalized) {
                Ok(row) => row,
                Err(e) => return Some(store_failure(&e)),
            };
            if let Some(row) = row {
                match claim_account_by_phone_proof(ctx, &row, user_fields) {
                    Ok(Some(user_id)) => break user_id,
                    // Taken off that account; another may hold it.
                    Ok(None) => continue,
                    Err(e) => return Some(store_failure(&e)),
                }
            }
            let now = pylon_kernel::util::now_iso();
            let dn = display_name.unwrap_or_else(|| normalized.clone());
            match ctx.store.insert(
                entity,
                &stamp_user_fields(
                    ctx,
                    serde_json::json!({
                        "phone": normalized,
                        "displayName": dn,
                        "phoneVerified": now.clone(),
                        "createdAt": now,
                    }),
                ),
            ) {
                Ok(id) => break id,
                Err(e) => return Some((400, json_error(&e.code, &e.message))),
            }
        };
        let session = create_session_with_device(ctx, user_id.clone());
        ctx.maybe_set_session_cookie(&session.token);
        complete_sign_in(ctx, &user_id, "phone", &[], GuestMerge::Caller);
        return Some((
            200,
            serde_json::json!({
                "token": session.token, "user_id": user_id, "expires_at": session.expires_at
            })
            .to_string(),
        ));
    }

    // ─── SIWE — Sign-In With Ethereum ─────────────────────────────────
    if let Some(rest) = url.strip_prefix("/api/auth/siwe/nonce") {
        if method == HttpMethod::Get {
            // Rate limit BEFORE allocating a NonceStore slot — the
            // store keeps expired entries past TTL by design
            // (nonce-bombing protection: an attacker who knows a
            // victim's pending nonce must NOT be able to invalidate
            // it by re-posting an expired copy). The background
            // sweeper only evicts after a grace window, so without
            // a cap an attacker could grow the map unbounded by
            // issuing nonces for fresh random addresses.
            let rl = pylon_auth::rate_limit::AuthRateLimiter::shared();
            if let pylon_auth::rate_limit::RateLimitDecision::Deny { retry_after_secs } = rl.check(
                pylon_auth::rate_limit::AuthBucket::NonceIssue,
                ctx.peer_ip,
                None,
            ) {
                return Some((
                    429,
                    json_error_with_hint(
                        "RATE_LIMITED",
                        "Too many nonce requests",
                        &format!("Try again in {retry_after_secs}s"),
                    ),
                ));
            }
            let q = rest.trim_start_matches('?');
            let params = parse_query(q);
            let addr = params.get("address").map(|s| s.as_str()).unwrap_or("");
            if !addr.starts_with("0x") || addr.len() != 42 {
                return Some((
                    400,
                    json_error("INVALID_ADDRESS", "address must be 0x + 40 hex chars"),
                ));
            }
            let nonce = match ctx.siwe.issue(addr) {
                Ok(n) => n,
                Err(e) => {
                    tracing::error!(error = %e, "[siwe] failed to store nonce");
                    return Some((
                        503,
                        json_error(
                            "SIWE_NONCE_FAILED",
                            "Could not issue sign-in nonce; please retry",
                        ),
                    ));
                }
            };
            return Some((200, serde_json::json!({"nonce": nonce}).to_string()));
        }
    }
    if url == "/api/auth/siwe/verify" && method == HttpMethod::Post {
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe("INVALID_JSON", "Invalid body", &format!("{e}")),
                ))
            }
        };
        let message_text = data.get("message").and_then(|v| v.as_str()).unwrap_or("");
        let sig_hex = data.get("signature").and_then(|v| v.as_str()).unwrap_or("");
        let display_name = data
            .get("displayName")
            .and_then(|v| v.as_str())
            .map(String::from);
        let parsed = match pylon_auth::siwe::parse_message(message_text) {
            Ok(m) => m,
            Err(e) => return Some((400, json_error("SIWE_BAD_MESSAGE", &e.to_string()))),
        };
        if !siwe_domain_is_trusted(
            &parsed.domain,
            &crate::public_url::PublicOriginConfig::from_env(),
            ctx.trusted_origins,
            ctx.tenant_origin,
            ctx.is_dev,
        ) {
            return Some((
                401,
                json_error_with_hint(
                    "SIWE_VERIFY_FAILED",
                    &pylon_auth::siwe::SiweError::DomainMismatch.to_string(),
                    "Set PYLON_PUBLIC_URL to the app's URL, or add the sign-in page's origin to PYLON_TRUSTED_ORIGINS",
                ),
            ));
        }
        let recovered = match pylon_auth::siwe::verify(ctx.siwe, &parsed, sig_hex, &parsed.domain) {
            Ok(addr) => addr,
            Err(e) => return Some((401, json_error("SIWE_VERIFY_FAILED", &e.to_string()))),
        };
        let entity = &ctx.store.manifest().auth.user.entity;
        let user_id = match ctx.store.lookup(entity, "walletAddress", &recovered) {
            Ok(Some(row)) => row
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            _ => {
                let now = pylon_kernel::util::now_iso();
                let dn = display_name.unwrap_or_else(|| {
                    format!("{}…{}", &recovered[..6], &recovered[recovered.len() - 4..])
                });
                match ctx.store.insert(
                    entity,
                    &serde_json::json!({
                        "walletAddress": recovered,
                        "displayName": dn,
                        "createdAt": now,
                    }),
                ) {
                    Ok(id) => id,
                    Err(e) => return Some((400, json_error(&e.code, &e.message))),
                }
            }
        };
        let session = create_session_with_device(ctx, user_id.clone());
        ctx.maybe_set_session_cookie(&session.token);
        complete_sign_in(ctx, &user_id, "siwe", &[], GuestMerge::Caller);
        return Some((
            200,
            serde_json::json!({
                "token": session.token, "user_id": user_id, "address": recovered,
                "expires_at": session.expires_at
            })
            .to_string(),
        ));
    }

    // ─── WebAuthn / passkeys ──────────────────────────────────────────
    // Helper for the WebAuthn handlers below: resolve the rp_id +
    // origin from env, refusing to fall back to localhost when the
    // process isn't running in dev mode. A production deploy that
    // accidentally hits the localhost defaults would let an attacker
    // host a malicious origin under the same name and pass the
    // origin-equality check on register/login finish — surface the
    // misconfiguration loudly instead of silently allowing it.
    //
    // This local fn is defined inside the same module-level handler
    // so it lives next to its only callers; alternative would be to
    // promote it to a shared util, but every other route in this
    // file inlines its env-derived constants the same way.
    fn webauthn_rp_id_and_origin() -> Result<(String, String), String> {
        let rp_id_env = std::env::var("PYLON_WEBAUTHN_RP_ID");
        let origin_env = std::env::var("PYLON_WEBAUTHN_ORIGIN");
        // FAIL-CLOSED on unset PYLON_DEV_MODE. Pre-fix the default
        // was `true` (dev mode), which meant a production deploy
        // that forgot to set RP_ID/ORIGIN AND forgot to set
        // PYLON_DEV_MODE=false silently fell back to `localhost` /
        // `https://localhost` — letting an attacker who hosted a
        // malicious origin pass the origin-equality check during
        // finish steps. The only way to land at the localhost path
        // now is an explicit `PYLON_DEV_MODE=true`.
        let dev = std::env::var("PYLON_DEV_MODE")
            .map(|v| v == "1" || v == "true")
            .unwrap_or(false);
        match (rp_id_env, origin_env, dev) {
            (Ok(rp), Ok(o), _) => Ok((rp, o)),
            (_, _, true) => Ok(("localhost".to_string(), "https://localhost".to_string())),
            _ => Err(
                "PYLON_WEBAUTHN_RP_ID and PYLON_WEBAUTHN_ORIGIN must both be set in production"
                    .into(),
            ),
        }
    }

    if url == "/api/auth/passkey/register/begin" && method == HttpMethod::Post {
        if let Some(refused) = refuse_delegated(ctx, "Passkey management requires a session") {
            return Some(refused);
        }
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u.to_string(),
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        let row = ctx
            .store
            .get_by_id(&ctx.store.manifest().auth.user.entity, &user_id)
            .ok()
            .flatten();
        let user_name = row
            .as_ref()
            .and_then(|r| r.get("email"))
            .and_then(|v| v.as_str())
            .unwrap_or(&user_id)
            .to_string();
        let (rp_id, _) = match webauthn_rp_id_and_origin() {
            Ok(p) => p,
            Err(reason) => return Some((500, json_error("WEBAUTHN_NOT_CONFIGURED", &reason))),
        };
        let challenge = match ctx.passkeys.mint_challenge(
            user_id.clone(),
            pylon_auth::webauthn::ChallengeKind::Registration,
        ) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(error = %e, "[passkey] failed to store registration challenge");
                return Some((
                    503,
                    json_error(
                        "PASSKEY_CHALLENGE_FAILED",
                        "Could not start passkey registration; please retry",
                    ),
                ));
            }
        };
        return Some((
            200,
            serde_json::json!({
                "challenge": challenge, "rpId": rp_id, "userId": user_id, "userName": user_name
            })
            .to_string(),
        ));
    }
    if url == "/api/auth/passkey/register/finish" && method == HttpMethod::Post {
        if let Err(refused) =
            require_current_session(ctx, auth_token, "Passkey management requires a session")
        {
            return Some(refused);
        }
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u.to_string(),
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe("INVALID_JSON", "Invalid body", &format!("{e}")),
                ))
            }
        };
        let name = data
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("passkey")
            .to_string();
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        let client_data = match data
            .get("clientDataJSON")
            .and_then(|v| v.as_str())
            .map(|s| URL_SAFE_NO_PAD.decode(s))
        {
            Some(Ok(b)) => b,
            _ => {
                return Some((
                    400,
                    json_error("MISSING_FIELD", "clientDataJSON (base64url) is required"),
                ))
            }
        };
        let attestation_object = match data
            .get("attestationObject")
            .and_then(|v| v.as_str())
            .map(|s| URL_SAFE_NO_PAD.decode(s))
        {
            Some(Ok(b)) => b,
            _ => {
                return Some((
                    400,
                    json_error("MISSING_FIELD", "attestationObject (base64url) is required"),
                ))
            }
        };
        let (rp_id, origin) = match webauthn_rp_id_and_origin() {
            Ok(p) => p,
            Err(reason) => return Some((500, json_error("WEBAUTHN_NOT_CONFIGURED", &reason))),
        };
        // verify_registration:
        //   - parses + validates clientDataJSON (type, origin)
        //   - consumes the matching Registration challenge
        //     (single-use, 5-min expiry)
        //   - parses attestationObject CBOR (only fmt=none accepted)
        //   - validates authData RP-ID hash + UP/AT flags
        //   - extracts credentialId + COSE public key from the
        //     attested credential data
        //   - verifies the COSE key uses ES256 or Ed25519
        //
        // Pre-fix the route accepted the client's `publicKey` string
        // directly, trusting it to match the authenticator's actual
        // key. A malicious client could register an attacker-
        // controlled key alongside a stolen credentialId, then later
        // forge assertions against it. The attestation parsing here
        // is what makes WebAuthn registration actually secure.
        let outcome = match pylon_auth::webauthn::verify_registration(
            ctx.passkeys,
            &client_data,
            &attestation_object,
            &origin,
            &rp_id,
        ) {
            Ok(o) => o,
            Err(pylon_auth::webauthn::WebauthnError::StorageError) => {
                return Some((
                    503,
                    json_error(
                        "PASSKEY_STORE_FAILED",
                        "Temporary storage error; please retry registration",
                    ),
                ));
            }
            Err(e) => return Some((401, json_error("PASSKEY_REGISTER_FAILED", &e.to_string()))),
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let cred_id = outcome.credential_id.clone();
        if let Err(e) = ctx.passkeys.store_passkey(pylon_auth::webauthn::Passkey {
            id: outcome.credential_id,
            user_id,
            public_key: outcome.public_key_cose,
            sign_count: outcome.sign_count,
            name,
            created_at: now,
            last_used_at: None,
        }) {
            if e == pylon_auth::webauthn::CREDENTIAL_TAKEN {
                return Some((
                    409,
                    json_error("PASSKEY_TAKEN", "Another account uses this passkey"),
                ));
            }
            tracing::error!(error = %e, "[passkey] failed to store registered passkey");
            return Some((
                500,
                json_error(
                    "PASSKEY_STORE_FAILED",
                    "Could not save passkey; please retry registration",
                ),
            ));
        }
        // Removing a user's credentials ends their sessions first and deletes
        // their passkeys second. A session that still works here means that
        // the delete, if one is running, has yet to reach this passkey.
        if let Err(refused) =
            require_current_session(ctx, auth_token, "Passkey management requires a session")
        {
            ctx.passkeys.delete(&cred_id);
            return Some(refused);
        }
        return Some((
            200,
            serde_json::json!({"registered": true, "id": cred_id}).to_string(),
        ));
    }
    if url == "/api/auth/passkey/login/begin" && method == HttpMethod::Post {
        let rl = pylon_auth::rate_limit::AuthRateLimiter::shared();
        if let pylon_auth::rate_limit::RateLimitDecision::Deny { retry_after_secs } = rl.check(
            pylon_auth::rate_limit::AuthBucket::ChallengeIssue,
            ctx.peer_ip,
            None,
        ) {
            ctx.add_response_header("Retry-After", retry_after_secs.to_string());
            return Some((
                429,
                json_error_with_hint(
                    "RATE_LIMITED",
                    "Too many passkey sign-in attempts",
                    &format!("Try again in {retry_after_secs}s"),
                ),
            ));
        }
        let (rp_id, _) = match webauthn_rp_id_and_origin() {
            Ok(p) => p,
            Err(reason) => return Some((500, json_error("WEBAUTHN_NOT_CONFIGURED", &reason))),
        };
        let challenge = match ctx.passkeys.mint_challenge(
            String::new(),
            pylon_auth::webauthn::ChallengeKind::Assertion,
        ) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(error = %e, "[passkey] failed to store login challenge");
                return Some((
                    503,
                    json_error(
                        "PASSKEY_CHALLENGE_FAILED",
                        "Could not start passkey sign-in; please retry",
                    ),
                ));
            }
        };
        return Some((
            200,
            serde_json::json!({"challenge": challenge, "rpId": rp_id}).to_string(),
        ));
    }
    if url == "/api/auth/passkey/login/finish" && method == HttpMethod::Post {
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe("INVALID_JSON", "Invalid body", &format!("{e}")),
                ))
            }
        };
        let cred_id = data
            .get("credentialId")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        let auth_data = URL_SAFE_NO_PAD
            .decode(
                data.get("authenticatorData")
                    .and_then(|v| v.as_str())
                    .unwrap_or(""),
            )
            .unwrap_or_default();
        let client_data = URL_SAFE_NO_PAD
            .decode(
                data.get("clientDataJSON")
                    .and_then(|v| v.as_str())
                    .unwrap_or(""),
            )
            .unwrap_or_default();
        let sig = URL_SAFE_NO_PAD
            .decode(data.get("signature").and_then(|v| v.as_str()).unwrap_or(""))
            .unwrap_or_default();
        let (expected_rp_id, expected_origin) = match webauthn_rp_id_and_origin() {
            Ok(p) => p,
            Err(reason) => return Some((500, json_error("WEBAUTHN_NOT_CONFIGURED", &reason))),
        };
        let input = pylon_auth::webauthn::AssertionInput {
            credential_id: cred_id,
            authenticator_data: &auth_data,
            client_data_json: &client_data,
            signature: &sig,
            user_handle: None,
        };
        let key = match pylon_auth::webauthn::verify_assertion(
            ctx.passkeys,
            &input,
            &expected_origin,
            &expected_rp_id,
            None,
        ) {
            Ok(k) => k,
            Err(pylon_auth::webauthn::WebauthnError::StorageError) => {
                return Some((
                    503,
                    json_error(
                        "PASSKEY_STORE_FAILED",
                        "Temporary storage error; please retry sign-in",
                    ),
                ));
            }
            Err(e) => return Some((401, json_error("PASSKEY_VERIFY_FAILED", &e.to_string()))),
        };
        match ctx
            .store
            .get_by_id(&ctx.store.manifest().auth.user.entity, &key.user_id)
        {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Some((
                    401,
                    json_error("PASSKEY_VERIFY_FAILED", "Account no longer exists"),
                ))
            }
            Err(e) => return Some(store_failure(&e)),
        }
        let session = ctx.session_store.create(key.user_id.clone());
        ctx.maybe_set_session_cookie(&session.token);
        complete_sign_in(ctx, &key.user_id, "passkey", &[], GuestMerge::Caller);
        return Some((
            200,
            serde_json::json!({
                "token": session.token, "user_id": key.user_id, "expires_at": session.expires_at
            })
            .to_string(),
        ));
    }
    if url == "/api/auth/passkey/keys" && method == HttpMethod::Get {
        if let Some(refused) = refuse_delegated(ctx, "Passkey management requires a session") {
            return Some(refused);
        }
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u.to_string(),
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        let payload: Vec<serde_json::Value> = ctx
            .passkeys
            .list_for_user(&user_id)
            .iter()
            .map(|k| {
                serde_json::json!({
                    "id": k.id, "name": k.name, "created_at": k.created_at,
                    "last_used_at": k.last_used_at,
                })
            })
            .collect();
        return Some((
            200,
            serde_json::to_string(&payload).unwrap_or_else(|_| "[]".into()),
        ));
    }
    if let Some(id) = url.strip_prefix("/api/auth/passkey/keys/") {
        if method == HttpMethod::Delete {
            if let Some(refused) = refuse_delegated(ctx, "Passkey management requires a session") {
                return Some(refused);
            }
            let user_id = match ctx.auth_ctx.user_id.as_deref() {
                Some(u) => u.to_string(),
                None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
            };
            match ctx.passkeys.get_passkey(id) {
                Ok(Some(k)) if k.user_id == user_id => {
                    let removed = ctx.passkeys.delete(id);
                    return Some((200, serde_json::json!({"deleted": removed}).to_string()));
                }
                Err(e) => {
                    tracing::error!(error = %e, "[passkey] failed to load passkey for delete");
                    return Some((
                        503,
                        json_error(
                            "PASSKEY_STORE_FAILED",
                            "Temporary storage error; please retry",
                        ),
                    ));
                }
                _ => return Some((404, json_error("NOT_FOUND", "Passkey not found"))),
            }
        }
    }

    // ─── SCIM 2.0 ─────────────────────────────────────────────────────
    // Bearer-token gated via PYLON_SCIM_TOKEN. Apps that don't
    // configure this env var get a 503 — refusing silently would
    // leave the surface looking broken.
    //
    // Format a User row as a SCIM response body. Used by PATCH +
    // PUT (both return the post-update resource) so the SCIM ↔ Pylon
    // field translation stays in one place. Falls back to a minimal
    // shape if the row vanished between the write + re-read.
    fn scim_user_response_from_row(id: &str, row: Option<serde_json::Value>) -> (u16, String) {
        let row = row.unwrap_or_else(|| serde_json::json!({"id": id}));
        let email = row
            .get("email")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let user = pylon_auth::scim::ScimUser {
            id: Some(id.to_string()),
            user_name: email.clone(),
            active: row
                .get("scimActive")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            name: None,
            emails: vec![pylon_auth::scim::ScimEmail {
                value: email,
                primary: Some(true),
                kind: Some("work".into()),
            }],
            display_name: row
                .get("displayName")
                .and_then(|v| v.as_str())
                .map(String::from),
            schemas: vec!["urn:ietf:params:scim:schemas:core:2.0:User".into()],
        };
        (200, serde_json::to_string(&user).unwrap_or_default())
    }
    if let Some(rest) = url.strip_prefix("/scim/v2/") {
        let auth = ctx
            .request_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            .map(|(_, v)| v.as_str());
        if !pylon_auth::scim::check_bearer(auth) {
            return Some((
                401,
                serde_json::to_string(&pylon_auth::scim::ScimError::new(
                    401,
                    "missing or invalid SCIM bearer token",
                ))
                .unwrap_or_default(),
            ));
        }
        let entity = &ctx.store.manifest().auth.user.entity;
        // Strip query string off the path for matching; SCIM list +
        // service-discovery routes accept `?filter=...` / `?count=...`
        // that the splitn below would otherwise glue to the resource
        // name.
        let path_only = rest.split('?').next().unwrap_or(rest);
        let query_string: &str = rest.split_once('?').map(|(_, q)| q).unwrap_or("");
        let parts: Vec<&str> = path_only.splitn(2, '/').collect();
        match (parts.as_slice(), method) {
            // SCIM service discovery — Okta + Azure AD probe these
            // immediately after entering the SCIM connector URL.
            // Returning ServiceProviderConfig + ResourceTypes +
            // Schemas with our supported feature flags makes the
            // "test connection" step in their UIs green.
            (["ServiceProviderConfig"], HttpMethod::Get) => {
                let cfg = serde_json::json!({
                    "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ServiceProviderConfig"],
                    "documentationUri": "https://docs.pylonsync.com/auth/scim",
                    "patch": {"supported": true},
                    // PUT IS supported but tagged as "replace" in
                    // SCIM-speak; we use the standard meaning.
                    "bulk": {"supported": false, "maxOperations": 0, "maxPayloadSize": 0},
                    // We accept `userName eq` filters only — flagged
                    // honestly so IdPs that need richer filters know
                    // upfront.
                    "filter": {"supported": true, "maxResults": 1000},
                    "changePassword": {"supported": false},
                    "sort": {"supported": false},
                    "etag": {"supported": false},
                    "authenticationSchemes": [{
                        "type": "oauthbearertoken",
                        "name": "Bearer Token",
                        "description": "OAuth bearer token (PYLON_SCIM_TOKEN env on the server)",
                    }],
                });
                return Some((200, cfg.to_string()));
            }
            (["ResourceTypes"], HttpMethod::Get) => {
                let resp = serde_json::json!({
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
                return Some((200, resp.to_string()));
            }
            (["Schemas"], HttpMethod::Get) => {
                let resp = serde_json::json!({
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
                            {"name": "emails", "type": "complex", "multiValued": true},
                        ],
                    }],
                });
                return Some((200, resp.to_string()));
            }
            // POST /scim/v2/Users
            (["Users"], HttpMethod::Post) => {
                let scim_user: pylon_auth::scim::ScimUser = match serde_json::from_str(body) {
                    Ok(u) => u,
                    Err(e) => {
                        return Some((
                            400,
                            serde_json::to_string(&pylon_auth::scim::ScimError::new(
                                400,
                                &format!("invalid SCIM JSON: {e}"),
                            ))
                            .unwrap_or_default(),
                        ))
                    }
                };
                let now = pylon_kernel::util::now_iso();
                let row = serde_json::json!({
                    "email": scim_user.primary_email(),
                    "displayName": scim_user.pretty_display_name(),
                    "scimId": scim_user.id,
                    "scimActive": scim_user.active,
                    "createdAt": now,
                });
                match ctx.store.insert(entity, &row) {
                    Ok(id) => {
                        let mut response = scim_user;
                        response.id = Some(id);
                        return Some((201, serde_json::to_string(&response).unwrap_or_default()));
                    }
                    Err(e) => {
                        return Some((
                            409,
                            serde_json::to_string(&pylon_auth::scim::ScimError::new(
                                409, &e.message,
                            ))
                            .unwrap_or_default(),
                        ))
                    }
                }
            }
            (["Users"], HttpMethod::Get) => {
                // Parse the `filter` query param, if present. IdPs
                // POST a "does this user exist?" probe as
                // `GET /scim/v2/Users?filter=userName eq "alice@..."`
                // before they create the row — without this filter
                // they'd get back every user every time.
                let filter_param: Option<String> =
                    crate::parse_query(query_string).get("filter").cloned();
                // SCIM emails are case-insensitive per RFC 7643 §2.4;
                // lowercase the filter value so `Alice@X.com` matches
                // a stored `alice@x.com`. Pre-fix an IdP probing user
                // existence with mixed-case `userName eq` would 404
                // a row that exists in pylon.
                let username_filter: Option<String> = filter_param
                    .as_deref()
                    .and_then(pylon_auth::scim::parse_username_eq_filter)
                    .map(|s| s.to_ascii_lowercase());
                let list = ctx.store.list(entity).unwrap_or_default();
                let users: Vec<pylon_auth::scim::ScimUser> = list
                    .iter()
                    .filter_map(|row| {
                        let email = row.get("email").and_then(|v| v.as_str())?.to_string();
                        // Apply filter if present — case-insensitive.
                        if let Some(want) = username_filter.as_deref() {
                            if email.to_ascii_lowercase() != want {
                                return None;
                            }
                        }
                        let id = row.get("id").and_then(|v| v.as_str()).map(String::from);
                        let active = row
                            .get("scimActive")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(true);
                        let display_name = row
                            .get("displayName")
                            .and_then(|v| v.as_str())
                            .map(String::from);
                        Some(pylon_auth::scim::ScimUser {
                            id,
                            user_name: email.clone(),
                            active,
                            name: None,
                            emails: vec![pylon_auth::scim::ScimEmail {
                                value: email,
                                primary: Some(true),
                                kind: Some("work".into()),
                            }],
                            display_name,
                            schemas: vec!["urn:ietf:params:scim:schemas:core:2.0:User".into()],
                        })
                    })
                    .collect();
                return Some((
                    200,
                    serde_json::to_string(&pylon_auth::scim::ScimListResponse::new(users))
                        .unwrap_or_default(),
                ));
            }
            (["Users", id], HttpMethod::Patch) => {
                // SCIM partial update — Okta + Azure AD send this for
                // every user mutation after the initial POST.
                let req: pylon_auth::scim::ScimPatchRequest = match serde_json::from_str(body) {
                    Ok(r) => r,
                    Err(e) => {
                        return Some((
                            400,
                            serde_json::to_string(&pylon_auth::scim::ScimError::new(
                                400,
                                &format!("invalid PATCH JSON: {e}"),
                            ))
                            .unwrap_or_default(),
                        ))
                    }
                };
                // Reject the patch if ANY op is unsupported — partial
                // success would leave the IdP and pylon in disagreement
                // about whether the update landed. SCIM spec
                // §3.5.2.1: "If the target location does not exist,
                // the attribute and value are added." We don't go
                // that far yet, but at least we surface failures
                // explicitly instead of silently dropping ops.
                let mut updates = serde_json::Map::new();
                for op in &req.operations {
                    match pylon_auth::scim::patch_op_to_field_update(op) {
                        Ok((col, val)) => {
                            updates.insert(col.to_string(), val);
                        }
                        Err(reason) => {
                            return Some((
                                400,
                                serde_json::to_string(&pylon_auth::scim::ScimError::new(
                                    400, &reason,
                                ))
                                .unwrap_or_default(),
                            ))
                        }
                    }
                }
                if updates.is_empty() {
                    // PATCH with zero ops is a no-op success per spec
                    // §3.5.2 — return the current user state.
                    let row = ctx.store.get_by_id(entity, id).ok().flatten();
                    return Some(scim_user_response_from_row(id, row));
                }
                if let Err(e) = ctx
                    .store
                    .update(entity, id, &serde_json::Value::Object(updates))
                {
                    return Some((
                        500,
                        serde_json::to_string(&pylon_auth::scim::ScimError::new(500, &e.message))
                            .unwrap_or_default(),
                    ));
                }
                let row = ctx.store.get_by_id(entity, id).ok().flatten();
                return Some(scim_user_response_from_row(id, row));
            }
            (["Users", id], HttpMethod::Put) => {
                // SCIM full-replace. Body is a complete ScimUser.
                let scim_user: pylon_auth::scim::ScimUser = match serde_json::from_str(body) {
                    Ok(u) => u,
                    Err(e) => {
                        return Some((
                            400,
                            serde_json::to_string(&pylon_auth::scim::ScimError::new(
                                400,
                                &format!("invalid SCIM JSON: {e}"),
                            ))
                            .unwrap_or_default(),
                        ))
                    }
                };
                let update = serde_json::json!({
                    "email": scim_user.primary_email(),
                    "displayName": scim_user.pretty_display_name(),
                    "scimActive": scim_user.active,
                });
                if let Err(e) = ctx.store.update(entity, id, &update) {
                    return Some((
                        500,
                        serde_json::to_string(&pylon_auth::scim::ScimError::new(500, &e.message))
                            .unwrap_or_default(),
                    ));
                }
                let row = ctx.store.get_by_id(entity, id).ok().flatten();
                return Some(scim_user_response_from_row(id, row));
            }
            (["Users", id], HttpMethod::Get) => {
                let row = match ctx.store.get_by_id(entity, id) {
                    Ok(Some(r)) => r,
                    _ => {
                        return Some((
                            404,
                            serde_json::to_string(&pylon_auth::scim::ScimError::new(
                                404,
                                "user not found",
                            ))
                            .unwrap_or_default(),
                        ))
                    }
                };
                let email = row
                    .get("email")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let user = pylon_auth::scim::ScimUser {
                    id: Some(id.to_string()),
                    user_name: email.clone(),
                    active: row
                        .get("scimActive")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true),
                    name: None,
                    emails: vec![pylon_auth::scim::ScimEmail {
                        value: email,
                        primary: Some(true),
                        kind: Some("work".into()),
                    }],
                    display_name: row
                        .get("displayName")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    schemas: vec!["urn:ietf:params:scim:schemas:core:2.0:User".into()],
                };
                return Some((200, serde_json::to_string(&user).unwrap_or_default()));
            }
            (["Users", id], HttpMethod::Delete) => {
                // SCIM DELETE = soft delete (set scimActive=false). Hard
                // delete left to the host app's account-deletion flow.
                let _ = ctx
                    .store
                    .update(entity, id, &serde_json::json!({"scimActive": false}));
                return Some((204, String::new()));
            }
            _ => {}
        }
    }

    // ─── OIDC Provider — discovery + JWKS only (auth-code flow Wave 6) ─
    // Apps that want pylon as their IdP get the discovery doc + JWKS
    // for free. Token issuance reuses the existing JWT mint.
    if url == "/.well-known/openid-configuration" && method == HttpMethod::Get {
        let issuer = std::env::var("PYLON_OIDC_ISSUER").unwrap_or_else(|_| {
            ctx.request_headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("host"))
                .map(|(_, v)| format!("https://{v}"))
                .unwrap_or_else(|| "http://localhost:4321".into())
        });
        let doc = pylon_auth::oidc_provider::DiscoveryDoc::for_issuer(&issuer);
        return Some((200, serde_json::to_string(&doc).unwrap_or_default()));
    }
    if url == "/oidc/jwks" && method == HttpMethod::Get {
        // JWKS now sourced from the real RSA keystore — pylon
        // generates a 2048-bit signing key on first start (when
        // PYLON_OIDC_ISSUER is set) and persists it at
        // PYLON_OIDC_KEY_PATH (defaults to a 0600-perm PEM next to
        // the SQLite db). Pre-fix the operator had to manually
        // paste base64url(n) + base64url(e) into env vars from a
        // pre-generated key — a footgun that produced silent
        // mismatches between the published JWKS and the actual
        // signing key.
        //
        // Apps that haven't opted into IdP mode (PYLON_OIDC_ISSUER
        // unset) get an empty `keys` array — the documented
        // "no asymmetric verification keys published" shape.
        let jwks = match pylon_auth::oidc_provider::keystore_or_init() {
            Some(store) => store.jwks(),
            None => pylon_auth::oidc_provider::Jwks { keys: vec![] },
        };
        return Some((200, serde_json::to_string(&jwks).unwrap_or_default()));
    }

    // ─── OIDC Provider — auth-code + PKCE flow ─────────────────────────
    //
    // GET /oidc/authorize — initiate auth-code flow. Requires the
    // user to be authenticated; if not, 302s to PYLON_LOGIN_URL?next=
    // the original /oidc/authorize URL (default /login). The app's
    // own login page completes session establishment then redirects
    // the browser back here.
    //
    // POST /oidc/token — exchange a code for {access_token, id_token}.
    // Validates: client auth (constant-time secret compare),
    // code/redirect_uri binding, PKCE S256 verifier. Public clients
    // (no client_secret) MUST send code_verifier.
    //
    // GET /oidc/userinfo — bearer-protected user claims. Resolves
    // the opaque access_token to a user_id, projects the User row
    // through the standard auth.user.expose/hide config (same
    // protection /api/auth/session uses against passwordHash leaks).
    if url.starts_with("/oidc/authorize") && method == HttpMethod::Get {
        let provider = match pylon_auth::oidc_provider::provider_or_init() {
            Some(p) => p,
            None => {
                return Some((
                    404,
                    json_error(
                        "OIDC_NOT_CONFIGURED",
                        "set PYLON_OIDC_ISSUER to enable IdP mode",
                    ),
                ))
            }
        };
        let query = url.split_once('?').map(|(_, q)| q).unwrap_or("");
        let q = crate::parse_query(query);
        let response_type = q.get("response_type").map(String::as_str).unwrap_or("");
        let client_id = q.get("client_id").map(String::as_str).unwrap_or("");
        let redirect_uri = q.get("redirect_uri").map(String::as_str).unwrap_or("");
        let scope = q.get("scope").map(String::as_str).unwrap_or("");
        let state = q.get("state").map(String::as_str).unwrap_or("");
        let code_challenge = q.get("code_challenge").map(String::as_str).unwrap_or("");
        let code_challenge_method = q
            .get("code_challenge_method")
            .map(String::as_str)
            .unwrap_or("");
        let nonce = q.get("nonce").map(String::as_str).unwrap_or("");

        // Phase 1: validate identity of the request (client_id +
        // redirect_uri) before doing anything user-visible. A bad
        // client_id or unregistered redirect_uri MUST produce a
        // direct error response (not a redirect) — RFC 6749 §3.1.2.4.
        // Otherwise an attacker who controls a malicious redirect_uri
        // can frame an error in the URL as if it came from the
        // legitimate IdP.
        let client = match provider.find_client(client_id) {
            Some(c) => c,
            None => return Some((400, json_error("invalid_client", "unknown client_id"))),
        };
        if !client.is_registered_redirect(redirect_uri) {
            return Some((
                400,
                json_error(
                    "invalid_redirect_uri",
                    "redirect_uri does not match any registered URI for this client",
                ),
            ));
        }
        // Phase 2: errors from here on out get redirected to the
        // (now-validated) redirect_uri with OAuth `error` +
        // `error_description` + `state` params, per RFC 6749 §4.1.2.1.
        let redirect_err = |code: &str, desc: &str| -> Option<(u16, String)> {
            let mut url = format!(
                "{}?error={}&error_description={}",
                redirect_uri,
                crate::url_encode(code),
                crate::url_encode(desc),
            );
            if !state.is_empty() {
                url.push_str(&format!("&state={}", crate::url_encode(state)));
            }
            ctx.add_response_header("Location", url);
            Some((302, String::new()))
        };
        if response_type != "code" {
            return redirect_err(
                "unsupported_response_type",
                "pylon only supports response_type=code",
            );
        }
        // RFC 6749 §3.1: the authorization endpoint's query is
        // application/x-www-form-urlencoded, so clients (Better Auth,
        // for one) send `scope=openid+email`. parse_query keeps `+`
        // literal on purpose (state tokens), so split on it here —
        // `+` can never appear inside a scope token (§3.3 NQCHAR).
        let scopes: Vec<&str> = scope
            .split(|c: char| c.is_whitespace() || c == '+')
            .filter(|s| !s.is_empty())
            .collect();
        if !scopes.contains(&"openid") {
            return redirect_err("invalid_scope", "openid scope is required");
        }
        // PKCE is mandatory — pylon-as-IdP refuses no-PKCE
        // authorize requests entirely. Plain method also rejected.
        if code_challenge.is_empty() || code_challenge_method != "S256" {
            return redirect_err(
                "invalid_request",
                "PKCE S256 (code_challenge + code_challenge_method=S256) is required",
            );
        }
        // Phase 3: caller's session. Without a signed-in session (also for
        // a guest, an API key or a JWT), 302 to the app's login page with
        // `next` set so the browser comes back here after auth.
        let user_id = match require_current_session(ctx, auth_token, "Login required") {
            Ok(session) => session.user_id,
            Err(_) => {
                let login_base =
                    std::env::var("PYLON_LOGIN_URL").unwrap_or_else(|_| "/login".to_string());
                let next = format!("/oidc/authorize?{}", query.trim_start_matches('?'));
                let target = if login_base.contains('?') {
                    format!("{login_base}&next={}", crate::url_encode(&next))
                } else {
                    format!("{login_base}?next={}", crate::url_encode(&next))
                };
                ctx.add_response_header("Location", target);
                return Some((302, String::new()));
            }
        };

        // Phase 4: mint the auth code, redirect back to the client.
        let code = pylon_auth::oidc_provider::mint_random_token();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        provider
            .auth_codes
            .put(pylon_auth::oidc_provider::AuthCode {
                code: code.clone(),
                user_id,
                client_id: client.client_id.clone(),
                redirect_uri: redirect_uri.to_string(),
                scopes: scopes.iter().map(|s| s.to_string()).collect(),
                nonce: if nonce.is_empty() {
                    None
                } else {
                    Some(nonce.to_string())
                },
                code_challenge: Some(code_challenge.to_string()),
                code_challenge_method: Some("S256".into()),
                expires_at: now + 10 * 60, // 10-minute auth-code TTL per OAuth 2.1
            });
        let mut redirect = format!("{}?code={}", redirect_uri, crate::url_encode(&code),);
        if !state.is_empty() {
            redirect.push_str(&format!("&state={}", crate::url_encode(state)));
        }
        ctx.add_response_header("Location", redirect);
        return Some((302, String::new()));
    }

    if url == "/oidc/token" && method == HttpMethod::Post {
        let provider = match pylon_auth::oidc_provider::provider_or_init() {
            Some(p) => p,
            None => {
                return Some((
                    404,
                    json_error(
                        "OIDC_NOT_CONFIGURED",
                        "set PYLON_OIDC_ISSUER to enable IdP mode",
                    ),
                ))
            }
        };
        // /token bodies are application/x-www-form-urlencoded per
        // RFC 6749 §4.1.3. Reuse the existing query-string parser.
        let form = crate::parse_query(body);
        let grant_type = form.get("grant_type").map(String::as_str).unwrap_or("");
        if grant_type == pylon_auth::oidc_provider::TOKEN_EXCHANGE_GRANT {
            return Some(oidc_token_exchange(ctx, &provider, &form));
        }
        if grant_type == "refresh_token" {
            return Some(oidc_refresh_grant(ctx, &provider, &form));
        }
        if grant_type != "authorization_code" {
            return Some((
                400,
                json_error(
                    "unsupported_grant_type",
                    "pylon supports grant_type=authorization_code, refresh_token, and token exchange (RFC 8693)",
                ),
            ));
        }
        let code_param = form.get("code").map(String::as_str).unwrap_or("");
        let redirect_uri = form.get("redirect_uri").map(String::as_str).unwrap_or("");
        let code_verifier = form.get("code_verifier").map(String::as_str).unwrap_or("");

        // Authenticate client BEFORE consuming the auth code. A bad
        // client_secret must not burn a single-use code that the
        // legitimate client could otherwise still redeem.
        let client = match oidc_authenticate_client(ctx, &provider, &form) {
            Ok(c) => c,
            Err(e) => return Some(e),
        };
        // Consume the code (single-use, expiry checked).
        let stored = match provider.auth_codes.take(code_param) {
            Some(c) => c,
            None => {
                return Some((
                    400,
                    json_error(
                        "invalid_grant",
                        "auth code unknown, expired, or already used",
                    ),
                ))
            }
        };
        // Code MUST be bound to this client and this redirect_uri —
        // RFC 6749 §4.1.3. Without these checks an attacker who
        // somehow obtained a code (e.g. via a referer leak from a
        // legitimate redirect_uri) could redeem it from a different
        // client or against a different redirect_uri.
        if stored.client_id != client.client_id {
            return Some((
                400,
                json_error("invalid_grant", "code was issued to a different client"),
            ));
        }
        if stored.redirect_uri != redirect_uri {
            return Some((
                400,
                json_error(
                    "invalid_grant",
                    "redirect_uri does not match the one used at /authorize",
                ),
            ));
        }
        // PKCE verifier check — every authorize required a challenge
        // so the take() above ALWAYS returned a code with one.
        let challenge = stored.code_challenge.as_deref().unwrap_or_default();
        let method = stored.code_challenge_method.as_deref().unwrap_or("S256");
        if !pylon_auth::oidc_provider::verify_pkce(method, code_verifier, challenge) {
            return Some((400, json_error("invalid_grant", "PKCE verifier mismatch")));
        }

        return Some(mint_oidc_tokens(
            ctx,
            &provider,
            OidcMint {
                client_id: &client.client_id,
                user_id: &stored.user_id,
                scopes: &stored.scopes,
                refresh_scopes: Some(&stored.scopes),
                grant_id: None,
                nonce: stored.nonce.as_deref(),
            },
        ));
    }

    // POST /oidc/revoke — RFC 7009. The client authenticates as at
    // /oidc/token; the token may be an access or a refresh token, and the
    // whole grant it belongs to is revoked. Unknown tokens, and tokens of
    // other clients, still get 200 (§2.2) so the endpoint does not tell a
    // caller which tokens exist.
    if url == "/oidc/revoke" && method == HttpMethod::Post {
        let provider = match pylon_auth::oidc_provider::provider_or_init() {
            Some(p) => p,
            None => {
                return Some((
                    404,
                    json_error(
                        "OIDC_NOT_CONFIGURED",
                        "set PYLON_OIDC_ISSUER to enable IdP mode",
                    ),
                ))
            }
        };
        let form = crate::parse_query(body);
        let client = match oidc_authenticate_client(ctx, &provider, &form) {
            Ok(c) => c,
            Err(e) => return Some(e),
        };
        let token = form.get("token").map(String::as_str).unwrap_or("");
        if token.is_empty() {
            return Some((400, json_error("invalid_request", "token is required")));
        }
        return match provider.revoke_token(&client.client_id, token) {
            Ok(n) => {
                if n > 0 {
                    tracing::info!(
                        "[oidc] client \"{}\" revoked a grant ({} tokens)",
                        client.client_id,
                        n
                    );
                }
                Some((200, "{}".into()))
            }
            Err(e) => {
                tracing::error!("[oidc] token revocation failed: {e}");
                // §2.2.1: the server could not revoke; the client may retry.
                Some((
                    503,
                    json_error("temporarily_unavailable", "could not revoke the token"),
                ))
            }
        };
    }

    if url == "/oidc/userinfo" && method == HttpMethod::Get {
        let provider = match pylon_auth::oidc_provider::provider_or_init() {
            Some(p) => p,
            None => {
                return Some((
                    404,
                    json_error(
                        "OIDC_NOT_CONFIGURED",
                        "set PYLON_OIDC_ISSUER to enable IdP mode",
                    ),
                ))
            }
        };
        let bearer = ctx
            .request_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            .and_then(|(_, v)| v.strip_prefix("Bearer "))
            .map(|s| s.trim().to_string());
        let token = match bearer {
            Some(t) if !t.is_empty() => t,
            _ => {
                return Some((
                    401,
                    json_error("invalid_token", "missing bearer access_token"),
                ))
            }
        };
        let access = match provider.lookup_access_token(&token) {
            Ok(Some(a)) => a,
            Ok(None) => {
                return Some((
                    401,
                    json_error("invalid_token", "access_token unknown or expired"),
                ))
            }
            Err(e) => {
                tracing::error!("[oidc] token store lookup failed: {e}");
                return Some((
                    500,
                    json_error("server_error", "could not read the token store"),
                ));
            }
        };
        let user_entity = &ctx.store.manifest().auth.user.entity;
        let row = match ctx
            .store
            .get_by_id(user_entity, &access.user_id)
            .ok()
            .flatten()
        {
            Some(r) => r,
            None => return Some((404, json_error("user_not_found", "user no longer exists"))),
        };
        let email_verified = oidc_email_is_verified(Some(&row));
        // Project the row through auth.user.expose/hide (same path
        // /api/auth/session uses) so passwordHash + underscore-
        // prefixed secrets never leak via userinfo.
        let auth_user = &ctx.store.manifest().auth.user;
        let projected = crate::maybe_project_user_row(user_entity, row, auth_user);
        let email = projected
            .get("email")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let mut response = serde_json::Map::new();
        response.insert(
            "sub".into(),
            serde_json::Value::String(access.user_id.clone()),
        );
        if access.scopes.iter().any(|s| s == "email") {
            insert_oidc_email_claims(&mut response, email, email_verified);
        }
        if access.scopes.iter().any(|s| s == "profile") {
            if let Some(name) = projected
                .get("displayName")
                .or_else(|| projected.get("name"))
                .and_then(|v| v.as_str())
            {
                response.insert("name".into(), serde_json::Value::String(name.into()));
            }
        }
        if access.scopes.iter().any(|s| s == "orgs") {
            response.insert("orgs".into(), oidc_orgs_claim(ctx, &access.user_id));
        }
        return Some((200, serde_json::Value::Object(response).to_string()));
    }

    // ─── Stripe billing ────────────────────────────────────────────────
    //
    // POST /api/billing/checkout — mint a Stripe Checkout Session for
    //   the authenticated user. Body: `{ priceIds: [...], mode:
    //   "subscription"|"payment", successUrl, cancelUrl }`.
    // POST /api/billing/webhook — Stripe sends events here. Pylon
    //   verifies signature; an app-defined plugin hook
    //   (`plugin_hooks.on_billing_event`) handles the parsed event.
    if url == "/api/billing/checkout" && method == HttpMethod::Post {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u.to_string(),
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        let cfg = match pylon_auth::stripe::StripeConfig::from_env() {
            Some(c) => c,
            None => {
                return Some((
                    501,
                    json_error_with_hint(
                        "STRIPE_NOT_CONFIGURED",
                        "Stripe billing is disabled",
                        "Set PYLON_STRIPE_API_KEY (sk_test_… or sk_live_…) to enable",
                    ),
                ));
            }
        };
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe("INVALID_JSON", "Invalid request body", &format!("{e}")),
                ));
            }
        };
        let price_ids: Vec<&str> = data
            .get("priceIds")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
            .unwrap_or_default();
        if price_ids.is_empty() {
            return Some((400, json_error("MISSING_PRICES", "priceIds is required")));
        }
        let mode = match data
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("subscription")
        {
            "payment" => pylon_auth::stripe::CheckoutMode::Payment,
            _ => pylon_auth::stripe::CheckoutMode::Subscription,
        };
        let success_url = data
            .get("successUrl")
            .and_then(|v| v.as_str())
            .unwrap_or("/billing/success");
        let cancel_url = data
            .get("cancelUrl")
            .and_then(|v| v.as_str())
            .unwrap_or("/billing/cancel");
        // Pull existing customer id from the user row (or create
        // one). Apps should add `stripeCustomerId: string?` to their
        // User entity.
        let row = ctx
            .store
            .get_by_id(&ctx.store.manifest().auth.user.entity, &user_id)
            .ok()
            .flatten();
        let mut customer_id = row
            .as_ref()
            .and_then(|r| r.get("stripeCustomerId"))
            .and_then(|v| v.as_str())
            .map(String::from);
        if customer_id.is_none() {
            let email = row
                .as_ref()
                .and_then(|r| r.get("email"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match cfg.create_customer(email, None) {
                Ok(c) => {
                    let _ = ctx.store.update(
                        &ctx.store.manifest().auth.user.entity,
                        &user_id,
                        &stamp_user_fields(ctx, serde_json::json!({"stripeCustomerId": c.id})),
                    );
                    customer_id = Some(c.id);
                }
                Err(e) => {
                    tracing::warn!("[stripe] customer create failed: {e}");
                    return Some((
                        502,
                        json_error("STRIPE_FAILED", "Could not create Stripe customer"),
                    ));
                }
            }
        }
        match cfg.create_checkout(
            customer_id.as_deref(),
            &price_ids,
            mode,
            success_url,
            cancel_url,
        ) {
            Ok(s) => {
                return Some((
                    200,
                    serde_json::json!({"url": s.url, "id": s.id}).to_string(),
                ))
            }
            Err(e) => {
                tracing::warn!("[stripe] checkout create failed: {e}");
                return Some((
                    502,
                    json_error("STRIPE_FAILED", "Could not create checkout session"),
                ));
            }
        }
    }
    if url == "/api/billing/webhook" && method == HttpMethod::Post {
        let cfg = match pylon_auth::stripe::StripeConfig::from_env() {
            Some(c) => c,
            None => return Some((501, json_error("STRIPE_NOT_CONFIGURED", "Stripe disabled"))),
        };
        let secret = match cfg.webhook_secret {
            Some(s) => s,
            None => {
                return Some((
                    501,
                    json_error("WEBHOOK_NOT_CONFIGURED", "Set PYLON_STRIPE_WEBHOOK_SECRET"),
                ))
            }
        };
        let sig_header = ctx
            .request_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("stripe-signature"))
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        // body.as_bytes() is safe here because Stripe webhooks are
        // always JSON, JSON is always UTF-8, and the upstream
        // read_to_string preserves UTF-8 byte-for-byte. If a future
        // protocol carries non-UTF-8 bodies past read_to_string,
        // this assumption breaks — switch the dispatcher to bytes.
        let event =
            match pylon_auth::stripe::verify_webhook(&secret, body.as_bytes(), sig_header, now) {
                Ok(e) => e,
                Err(e) => {
                    tracing::warn!("[stripe] webhook verify failed: {e}");
                    return Some((400, json_error("WEBHOOK_INVALID", &e.to_string())));
                }
            };
        // For now we just log + return 200. A future hook lets apps
        // react via plugin (`plugin_hooks.on_billing_event`).
        tracing::info!("[stripe] event: {event:?}");
        return Some((200, serde_json::json!({"received": true}).to_string()));
    }

    // ─── Audit log (read-only) ────────────────────────────────────────
    //
    // GET /api/auth/audit?limit=100  — events where the current
    //   user is subject OR actor.
    // GET /api/auth/audit/tenant?limit=100 — events for the current
    //   active tenant. App's policy layer should gate this to admins.
    // Wave-7 codex P3: split into two EXACT-prefix matches so
    // `/api/auth/auditx` doesn't accidentally route here. Without
    // this, `strip_prefix("/api/auth/audit")` happily matches
    // `/api/auth/auditx` and gives back current-user audit data.
    let audit_path = if url == "/api/auth/audit" || url.starts_with("/api/auth/audit?") {
        Some(("user", url.split_once('?').map(|(_, q)| q).unwrap_or("")))
    } else if url == "/api/auth/audit/tenant" || url.starts_with("/api/auth/audit/tenant?") {
        Some(("tenant", url.split_once('?').map(|(_, q)| q).unwrap_or("")))
    } else {
        None
    };
    if let Some((scope, q)) = audit_path {
        if method == HttpMethod::Get {
            let user_id = match ctx.auth_ctx.user_id.as_deref() {
                Some(u) => u.to_string(),
                None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
            };
            let params = parse_query(q);
            // Cap limit at 1000 here; the backend caps again at 10k
            // for raw queries. Defense in depth.
            let limit = params
                .get("limit")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(100)
                .min(1000);
            let events = if scope == "tenant" {
                let Some(tid) = ctx.auth_ctx.tenant_id.as_deref() else {
                    return Some((400, json_error("NO_ACTIVE_TENANT", "Select an org first")));
                };
                // Wave-7 codex P2: tenant audit is org-wide and
                // includes IPs, UAs, reasons, metadata — way too
                // sensitive for any member to read. Require the
                // caller to have an admin/owner role in the active
                // org. Apps that have their own RBAC layer can
                // override by giving everyone admin (their call).
                let role = ctx.org_role(tid, &user_id);
                let is_admin = role.map(|r| r.can_manage_members()).unwrap_or(false);
                if !is_admin && !ctx.auth_ctx.is_admin {
                    return Some((
                        403,
                        json_error(
                            "FORBIDDEN",
                            "Tenant audit requires admin or owner role in the active org",
                        ),
                    ));
                }
                ctx.audit.find_for_tenant(tid, limit)
            } else {
                ctx.audit.find_for_user(&user_id, limit)
            };
            let payload: Vec<serde_json::Value> = events
                .iter()
                .map(|e| {
                    serde_json::json!({
                        "id": e.id,
                        "created_at": e.created_at,
                        "action": e.action.as_str(),
                        "user_id": e.user_id,
                        "actor_id": e.actor_id,
                        "tenant_id": e.tenant_id,
                        "ip": e.ip,
                        "user_agent": e.user_agent,
                        "success": e.success,
                        "reason": e.reason,
                        "metadata": e.metadata,
                    })
                })
                .collect();
            return Some((
                200,
                serde_json::to_string(&payload).unwrap_or_else(|_| "[]".into()),
            ));
        }
    }

    // ─── Password reset (forgot password) ─────────────────────────────
    //
    // Two-step: request mints a token + emails a reset URL; complete
    // verifies the token + sets the new password + revokes other
    // sessions. Request always returns 200 — never reveal whether
    // an email is registered (account-enumeration defense).
    if url == "/api/auth/password/reset/request" && method == HttpMethod::Post {
        let data: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
        let email = data
            .get("email")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_lowercase();
        if email.is_empty() {
            return Some((400, json_error("MISSING_EMAIL", "email is required")));
        }
        // Each request stores a token under this text.
        if !pylon_auth::is_plausible_email(&email) {
            return Some((
                400,
                json_error("INVALID_EMAIL", "email must be well-formed"),
            ));
        }
        // Rate limit BEFORE the lookup so we don't leak existence
        // via response timing under load.
        let rl = pylon_auth::rate_limit::AuthRateLimiter::shared();
        if let pylon_auth::rate_limit::RateLimitDecision::Deny { retry_after_secs } = rl.check(
            pylon_auth::rate_limit::AuthBucket::Send,
            ctx.peer_ip,
            Some(&email),
        ) {
            return Some((
                429,
                json_error_with_hint(
                    "RATE_LIMITED",
                    "Too many reset requests",
                    &format!("Try again in {retry_after_secs}s"),
                ),
            ));
        }
        // Wave-6 codex P1: equalize timing across "registered" /
        // "not registered" paths so an attacker can't enumerate
        // accounts via response time. Two parts:
        //   1. ALWAYS mint a token (cheap HMAC; constant time
        //      regardless of whether the email exists). For the
        //      not-registered case the token is unconnected to any
        //      User row so it can never be redeemed — but it
        //      consumes the same compute path as the real one.
        //   2. ALWAYS pad the response with a fixed micro-sleep so
        //      the lookup's variance (cache hit vs miss) can't
        //      leak via wallclock either.
        let entity = &ctx.store.manifest().auth.user.entity;
        let registered = matches!(ctx.store.lookup(entity, "email", &email), Ok(Some(_)));
        // Mint regardless — discarded for non-registered.
        // The payload carries the guest that asked for the reset
        // (GuestMerge::StartedBy).
        let minted = ctx.verification.mint(
            pylon_auth::verification::TokenKind::PasswordReset,
            &email,
            None,
            guest_binding(ctx),
        );
        if registered {
            let public_url = auth_link_base(ctx);
            let reset_url = format!("{public_url}/reset-password?token={}", minted.plaintext);
            let mut vars = std::collections::HashMap::new();
            vars.insert("url", reset_url.as_str());
            let (subject, body_text) = pylon_auth::email_templates::render(
                pylon_auth::email_templates::EmailTemplate::PasswordReset,
                &vars,
            );
            if let Err(e) = ctx.email.send(&pylon_kernel::EmailMessage::plain(
                &email, &subject, &body_text,
            )) {
                tracing::warn!("[auth] reset email to {} failed: {e}", redact_email(&email));
            }
        } else {
            // Pad with a single equivalent SMTP-like delay so the
            // wallclock looks similar. Real email sends are
            // 10-200ms; we sleep 50ms as a reasonable middle.
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // Always 200 — frontend says "if an account exists, we sent a link."
        return Some((200, serde_json::json!({"sent": true}).to_string()));
    }
    if url == "/api/auth/password/reset/complete" && method == HttpMethod::Post {
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe("INVALID_JSON", "Invalid body", &format!("{e}")),
                ))
            }
        };
        let token = data.get("token").and_then(|v| v.as_str()).unwrap_or("");
        let new_password = data
            .get("newPassword")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if token.is_empty() || new_password.is_empty() {
            return Some((
                400,
                json_error("MISSING_FIELD", "token + newPassword required"),
            ));
        }
        if let Err(e) = pylon_auth::password::validate_length(new_password) {
            return Some((400, json_error("WEAK_PASSWORD", &e.to_string())));
        }
        if let Some(err) = pwned_password_error(new_password) {
            return Some(err);
        }
        let consumed = match ctx
            .verification
            .consume(token, pylon_auth::verification::TokenKind::PasswordReset)
        {
            Ok(t) => t,
            Err(e) => return Some((401, json_error("INVALID_TOKEN", &e.to_string()))),
        };
        let entity = &ctx.store.manifest().auth.user.entity;
        let row = match ctx.store.lookup(entity, "email", &consumed.email) {
            Ok(Some(r)) => r,
            _ => {
                return Some((
                    404,
                    json_error("USER_NOT_FOUND", "Account no longer exists"),
                ))
            }
        };
        let user_id = row
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        if let Err(e) = claim_account_by_email_proof(ctx, &row) {
            return Some(store_failure(&e));
        }
        let new_hash = pylon_auth::password::hash_password(new_password);
        if let Err(e) = ctx.store.update(
            entity,
            &user_id,
            &serde_json::json!({"passwordHash": new_hash}),
        ) {
            return Some(store_failure(&e));
        }
        // Revoke ALL existing sessions — same posture as password change.
        let revoked = ctx.session_store.revoke_all_for_user(&user_id);
        let oidc_grants = revoke_oidc_grants_for_user(&user_id);
        accept_invites_for_verified_email(ctx, &user_id, &consumed.email);
        let session = create_session_with_device(ctx, user_id.clone());
        ctx.maybe_set_session_cookie(&session.token);
        merge_guest_into(
            ctx,
            &user_id,
            GuestMerge::StartedBy(consumed.payload.as_deref()),
        );
        ctx.audit.log(
            audit(ctx, pylon_auth::audit::AuditAction::PasswordReset)
                .user(user_id.clone())
                .actor(user_id.clone())
                .meta("revoked_sessions", revoked.to_string())
                .meta("revoked_oidc_grants", oidc_grants.to_string())
                .build(),
        );
        return Some((
            200,
            serde_json::json!({
                "reset": true, "revoked_sessions": revoked,
                "token": session.token, "user_id": user_id, "expires_at": session.expires_at,
            })
            .to_string(),
        ));
    }
    // ─── Magic links ──────────────────────────────────────────────────
    //
    // Like magic codes but the user clicks a URL instead of typing
    // a code. /send mints + emails; /verify takes the token
    // (via either the GET `?token=` browser flow or POST JSON body)
    // and mints a session.
    if url == "/api/auth/magic-link/send" && method == HttpMethod::Post {
        let data: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
        let email = data
            .get("email")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_lowercase();
        if !pylon_auth::is_plausible_email(&email) {
            return Some((400, json_error("INVALID_EMAIL", "valid email required")));
        }
        let rl = pylon_auth::rate_limit::AuthRateLimiter::shared();
        if let pylon_auth::rate_limit::RateLimitDecision::Deny { retry_after_secs } = rl.check(
            pylon_auth::rate_limit::AuthBucket::Send,
            ctx.peer_ip,
            Some(&email),
        ) {
            return Some((
                429,
                json_error_with_hint(
                    "RATE_LIMITED",
                    "Too many sign-in requests",
                    &format!("Try again in {retry_after_secs}s"),
                ),
            ));
        }
        // Optional CAPTCHA gate.
        if let Some(cfg) = pylon_auth::captcha::CaptchaConfig::from_env() {
            let token = data
                .get("captchaToken")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if cfg.verify(token, Some(ctx.peer_ip)).is_err() {
                return Some((400, json_error("CAPTCHA_FAILED", "CAPTCHA failed")));
            }
        }
        if let Some(refused) = refuse_disposable_sign_up(ctx, &email) {
            return Some(refused);
        }
        // The payload carries the guest that asked for the link
        // (GuestMerge::StartedBy).
        let minted = ctx.verification.mint(
            pylon_auth::verification::TokenKind::MagicLink,
            &email,
            None,
            guest_binding(ctx),
        );
        let public_url = auth_link_base(ctx);
        let verify_url = format!(
            "{public_url}/api/auth/magic-link/verify?token={}",
            minted.plaintext
        );
        let mut vars = std::collections::HashMap::new();
        vars.insert("url", verify_url.as_str());
        let (subject, body_text) = pylon_auth::email_templates::render(
            pylon_auth::email_templates::EmailTemplate::MagicLink,
            &vars,
        );
        if let Err(e) = ctx.email.send(&pylon_kernel::EmailMessage::plain(
            &email, &subject, &body_text,
        )) {
            tracing::warn!(
                "[auth] magic-link email to {} failed: {e}",
                redact_email(&email)
            );
            if !ctx.is_dev {
                return Some((500, json_error("EMAIL_SEND_FAILED", "Could not send email")));
            }
        }
        let mut response = serde_json::json!({"sent": true});
        if ctx.is_dev {
            response["dev_token"] = serde_json::Value::String(minted.plaintext);
            response["dev_url"] = serde_json::Value::String(verify_url);
        }
        return Some((200, response.to_string()));
    }
    if let Some(rest) = url.strip_prefix("/api/auth/magic-link/verify") {
        if method == HttpMethod::Get || method == HttpMethod::Post {
            // Token can come from `?token=` (GET browser click) or body (POST SDK).
            let token = if method == HttpMethod::Get {
                let q = rest.trim_start_matches('?');
                parse_query(q).get("token").cloned().unwrap_or_default()
            } else {
                let data: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
                data.get("token")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            if token.is_empty() {
                return Some((400, json_error("MISSING_TOKEN", "token required")));
            }
            let consumed = match ctx
                .verification
                .consume(&token, pylon_auth::verification::TokenKind::MagicLink)
            {
                Ok(t) => t,
                Err(e) => return Some((401, json_error("INVALID_TOKEN", &e.to_string()))),
            };
            let entity = &ctx.store.manifest().auth.user.entity;
            let user_id = match ctx.store.lookup(entity, "email", &consumed.email) {
                Ok(Some(row)) => {
                    if let Err(e) = claim_account_by_email_proof(ctx, &row) {
                        return Some(store_failure(&e));
                    }
                    row.get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string()
                }
                _ => {
                    if let Some(refused) = refuse_disposable_account(&consumed.email) {
                        return Some(refused);
                    }
                    let now = pylon_kernel::util::now_iso();
                    match ctx.store.insert(
                        entity,
                        &serde_json::json!({
                            "email": consumed.email,
                            "displayName": consumed.email,
                            "emailVerified": now.clone(),
                            "createdAt": now,
                        }),
                    ) {
                        Ok(id) => id,
                        Err(e) => return Some((400, json_error(&e.code, &e.message))),
                    }
                }
            };
            accept_invites_for_verified_email(ctx, &user_id, &consumed.email);
            let session = create_session_with_device(ctx, user_id.clone());
            ctx.maybe_set_session_cookie(&session.token);
            complete_sign_in(
                ctx,
                &user_id,
                "magic_link",
                &[],
                GuestMerge::StartedBy(consumed.payload.as_deref()),
            );
            // Browser flow → 302 to dashboard; SDK flow → JSON.
            if method == HttpMethod::Get {
                let dashboard = std::env::var("PYLON_DASHBOARD_URL").unwrap_or_else(|_| "/".into());
                ctx.add_response_header("Location", dashboard);
                return Some((302, String::new()));
            }
            return Some((
                200,
                serde_json::json!({
                    "token": session.token, "user_id": user_id, "expires_at": session.expires_at
                })
                .to_string(),
            ));
        }
    }
    // ─── Email change ─────────────────────────────────────────────────
    //
    // POST /api/auth/email/change/request {newEmail}  (auth required)
    //   → mints a token bound to (currentUserId, newEmail), emails
    //     the link to NEW email. New email isn't applied yet — the
    //     verify step is what swaps it.
    // POST /api/auth/email/change/confirm {token}   (auth required)
    //   → applies the change, revokes other sessions. The caller must be
    //     signed in as the user who asked for it: opening the link proves the
    //     inbox, and the session proves the account.
    if url == "/api/auth/email/change/request" && method == HttpMethod::Post {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u.to_string(),
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        if let Err(refused) =
            require_current_session(ctx, auth_token, "Email change requires a session")
        {
            return Some(refused);
        }
        // Wave-6 codex P2: rate limit email-change-request so an
        // authenticated user can't email-bomb arbitrary addresses
        // through the change-confirm send path.
        let rl = pylon_auth::rate_limit::AuthRateLimiter::shared();
        if let pylon_auth::rate_limit::RateLimitDecision::Deny { retry_after_secs } = rl.check(
            pylon_auth::rate_limit::AuthBucket::Send,
            ctx.peer_ip,
            Some(&user_id),
        ) {
            return Some((
                429,
                json_error_with_hint(
                    "RATE_LIMITED",
                    "Too many email-change requests",
                    &format!("Try again in {retry_after_secs}s"),
                ),
            ));
        }
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe("INVALID_JSON", "Invalid body", &format!("{e}")),
                ))
            }
        };
        let new_email = data
            .get("newEmail")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_lowercase();
        if new_email.is_empty() || !new_email.contains('@') {
            return Some((400, json_error("INVALID_EMAIL", "valid newEmail required")));
        }
        let entity = &ctx.store.manifest().auth.user.entity;
        // Wave-6 codex P2: equalize timing — taken-email path
        // returned BEFORE the email send, vs free-email path doing
        // the send. Now both paths skip the send when taken but
        // pad with a 50ms sleep to mask the wallclock difference.
        let taken = matches!(ctx.store.lookup(entity, "email", &new_email), Ok(Some(_)));
        if taken {
            std::thread::sleep(std::time::Duration::from_millis(50));
            return Some((200, serde_json::json!({"sent": true}).to_string()));
        }
        let minted = ctx.verification.mint(
            pylon_auth::verification::TokenKind::EmailChange,
            &new_email,
            Some(user_id.clone()),
            Some(new_email.clone()),
        );
        let public_url = auth_link_base(ctx);
        let confirm_url = format!(
            "{public_url}/email-change/confirm?token={}",
            minted.plaintext
        );
        let account = ctx
            .store
            .get_by_id(entity, &user_id)
            .ok()
            .flatten()
            .and_then(|row| row.get("email")?.as_str().map(str::to_string))
            .filter(|email| !email.is_empty())
            .unwrap_or_else(|| "without an email address".into());
        let mut vars = std::collections::HashMap::new();
        vars.insert("url", confirm_url.as_str());
        vars.insert("account", account.as_str());
        let (subject, body_text) = pylon_auth::email_templates::render(
            pylon_auth::email_templates::EmailTemplate::EmailChangeConfirm,
            &vars,
        );
        if let Err(e) = ctx.email.send(&pylon_kernel::EmailMessage::plain(
            &new_email, &subject, &body_text,
        )) {
            tracing::warn!(
                "[auth] email-change confirm to {} failed: {e}",
                redact_email(&new_email)
            );
        }
        return Some((200, serde_json::json!({"sent": true}).to_string()));
    }
    if url == "/api/auth/email/change/confirm" && method == HttpMethod::Post {
        let session = match require_current_session(
            ctx,
            auth_token,
            "Sign in to the account that asked for the email change, then open the link again.",
        ) {
            Ok(session) => session,
            Err(refused) => return Some(refused),
        };
        let data: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe("INVALID_JSON", "Invalid body", &format!("{e}")),
                ))
            }
        };
        let token = data.get("token").and_then(|v| v.as_str()).unwrap_or("");
        if token.is_empty() {
            return Some((400, json_error("MISSING_TOKEN", "token required")));
        }
        let consumed = match ctx.verification.consume_for_user(
            token,
            pylon_auth::verification::TokenKind::EmailChange,
            &session.user_id,
        ) {
            Ok(t) => t,
            Err(pylon_auth::verification::VerificationError::WrongUser) => {
                return Some((
                    403,
                    json_error(
                        "WRONG_ACCOUNT",
                        "Another account asked for this email change. Sign in to that account, then open the link again.",
                    ),
                ))
            }
            Err(e) => return Some((401, json_error("INVALID_TOKEN", &e.to_string()))),
        };
        let user_id = consumed.user_id.unwrap_or_default();
        let new_email = consumed.payload.unwrap_or_default();
        if user_id.is_empty() || new_email.is_empty() {
            return Some((
                400,
                json_error("INVALID_TOKEN", "token has no embedded user/email"),
            ));
        }
        let entity = &ctx.store.manifest().auth.user.entity;
        let now = pylon_kernel::util::now_iso();
        match ctx.store.update(
            entity,
            &user_id,
            &stamp_user_fields(
                ctx,
                serde_json::json!({
                    "email": new_email, "emailVerified": now,
                }),
            ),
        ) {
            Ok(true) => {}
            Ok(false) => {
                return Some((
                    404,
                    json_error("USER_NOT_FOUND", "Account no longer exists"),
                ))
            }
            Err(e) => return Some((400, json_error(&e.code, &e.message))),
        }
        // Revoke other sessions on email change — same blast-radius
        // posture as password change.
        ctx.session_store.revoke_all_for_user(&user_id);
        revoke_oidc_grants_for_user(&user_id);
        accept_invites_for_verified_email(ctx, &user_id, &new_email);
        let session = create_session_with_device(ctx, user_id.clone());
        ctx.maybe_set_session_cookie(&session.token);
        return Some((
            200,
            serde_json::json!({
                "changed": true, "email": new_email,
                "token": session.token, "user_id": user_id, "expires_at": session.expires_at,
            })
            .to_string(),
        ));
    }
    // ─── TOTP backup codes ────────────────────────────────────────────
    //
    // POST /api/auth/totp/backup-codes/regenerate (auth required)
    //   → mints 10 codes, hashes them, returns plaintext exactly once.
    //     Replaces any prior set.
    // The /api/auth/totp/verify endpoint accepts EITHER a current
    // 6-digit TOTP code OR one backup code (consumed on use).
    if url == "/api/auth/totp/backup-codes/regenerate" && method == HttpMethod::Post {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u.to_string(),
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        if let Some(refused) = refuse_delegated(ctx, "Backup codes require a session") {
            return Some(refused);
        }
        // A session alone must not authorize replacement of the second factor.
        let row = match ctx
            .store
            .get_by_id(&ctx.store.manifest().auth.user.entity, &user_id)
        {
            Ok(Some(row)) => row,
            _ => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        if row.get("totpVerified").and_then(|v| v.as_bool()) != Some(true) {
            return Some((
                400,
                json_error("TOTP_NOT_ENROLLED", "Verify TOTP enrollment first"),
            ));
        }
        let rl = pylon_auth::rate_limit::AuthRateLimiter::shared();
        if let pylon_auth::rate_limit::RateLimitDecision::Deny { retry_after_secs } = rl.check(
            pylon_auth::rate_limit::AuthBucket::Login,
            ctx.peer_ip,
            Some(&user_id),
        ) {
            return Some((
                429,
                json_error_with_hint(
                    "RATE_LIMITED",
                    "Too many TOTP attempts",
                    &format!("Try again in {retry_after_secs}s"),
                ),
            ));
        }
        let secret = row
            .get("totpSecret")
            .and_then(|v| v.as_str())
            .and_then(|blob| pylon_auth::totp::unseal_secret(blob).ok())
            .and_then(|value| pylon_auth::totp::base32_decode(&value).ok());
        let secret = match secret {
            Some(secret) if !secret.is_empty() => secret,
            _ => {
                return Some((
                    500,
                    json_error("TOTP_BAD_SECRET", "Stored secret is unavailable"),
                ))
            }
        };
        let data: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
        let code = data
            .get("code")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if !pylon_auth::totp::verify_now(&secret, code) {
            return Some((
                401,
                json_error(
                    "INVALID_TOTP_CODE",
                    "Provide a current TOTP code to replace backup codes",
                ),
            ));
        }
        // 10 random codes, formatted XXXX-XXXX (8 alphanumeric chars
        // with a dash for readability — Google's standard).
        use rand::Rng;
        let mut rng = rand::thread_rng();
        const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let codes: Vec<String> = (0..10)
            .map(|_| {
                let raw: String = (0..8)
                    .map(|_| CHARS[rng.gen_range(0..CHARS.len())] as char)
                    .collect();
                format!("{}-{}", &raw[..4], &raw[4..])
            })
            .collect();
        // Store the SHA-256 hashes (HMAC w/ pepper would be even
        // better, but matching the existing api-key pattern).
        use sha2::{Digest, Sha256};
        let hashes: Vec<String> = codes
            .iter()
            .map(|c| {
                let mut h = Sha256::new();
                h.update(c.as_bytes());
                let out = h.finalize();
                use std::fmt::Write;
                let mut s = String::with_capacity(64);
                for b in out {
                    let _ = write!(s, "{b:02x}");
                }
                s
            })
            .collect();
        return match ctx.store.update(
            &ctx.store.manifest().auth.user.entity,
            &user_id,
            &stamp_user_fields(ctx, serde_json::json!({"totpBackupCodes": hashes})),
        ) {
            Ok(_) => Some((200, serde_json::json!({"codes": codes}).to_string())),
            Err(e) => Some((400, json_error(&e.code, &e.message))),
        };
    }
    // ─── Anonymous → authenticated upgrade with cart merge ────────────
    //
    // POST /api/auth/anonymous → mint a guest session (existing
    // behavior is /api/auth/guest; this is the better-auth-compatible
    // alias).
    if url == "/api/auth/anonymous" && method == HttpMethod::Post {
        if let Some(denied) = guest_issue_rate_limited(ctx) {
            return Some(denied);
        }
        let session = ctx.session_store.create_guest();
        ctx.maybe_set_session_cookie(&session.token);
        return Some((
            200,
            serde_json::json!({
                "token": session.token, "user_id": session.user_id,
                "is_guest": true, "expires_at": session.expires_at,
            })
            .to_string(),
        ));
    }
    // ─── Account deletion ──────────────────────────────────────────────
    //
    // DELETE /api/auth/account — wipes the user row, revokes all
    // sessions, deletes all API keys, removes linked accounts. The
    // app-defined `User` entity is the source of truth so other tables
    // that reference it cascade through whatever FK story the schema
    // has set up.
    if url == "/api/auth/account" && method == HttpMethod::Delete {
        let user_id = match ctx.auth_ctx.user_id.as_deref() {
            Some(u) => u.to_string(),
            None => return Some((401, json_error("AUTH_REQUIRED", "Login required"))),
        };
        // P2 fix: API key auth cannot delete the account.
        if let Some(refused) =
            refuse_delegated(ctx, "Account deletion requires a session, not an API key")
        {
            return Some(refused);
        }
        // App data first. The manifest can name a function that purges
        // the user's rows in app-owned tables; it runs as the user while
        // the session is still valid. A failure aborts the whole
        // deletion — an account must not disappear while its data stays.
        if let Err((status, body)) = run_delete_account_hook(ctx, &user_id) {
            return Some((status, body));
        }
        // Every credential goes before the row. An account that keeps one is
        // not deleted, and the caller's session goes last, so they can retry.
        let revoked = match revoke_credentials(ctx, &user_id, auth_token) {
            Ok(revoked) => revoked,
            Err(e) => return Some((503, json_error(&e.code, &e.message))),
        };
        // Delete the user row.
        match ctx
            .store
            .delete(&ctx.store.manifest().auth.user.entity, &user_id)
        {
            Ok(_) => {}
            Err(e) => return Some((400, json_error(&e.code, &e.message))),
        }
        ctx.add_response_header("Set-Cookie", ctx.response_cookie_config().clear_value());
        ctx.audit.log(
            audit(ctx, pylon_auth::audit::AuditAction::AccountDelete)
                .user(user_id.clone())
                .actor(user_id.clone())
                .meta("revoked_sessions", revoked.sessions.to_string())
                .meta("revoked_api_keys", revoked.api_keys.to_string())
                .meta("unlinked_accounts", revoked.accounts.to_string())
                .meta(
                    "revoked_trusted_devices",
                    revoked.trusted_devices.to_string(),
                )
                .meta("revoked_oidc_grants", revoked.oidc_grants.to_string())
                .build(),
        );
        return Some((
            200,
            serde_json::json!({
                "deleted": true,
                "revoked_sessions": revoked.sessions,
                "revoked_api_keys": revoked.api_keys,
                "unlinked_accounts": revoked.accounts,
            })
            .to_string(),
        ));
    }

    None
}

/// Run the manifest's `auth.on_delete_account` function, if one is
/// declared, as `user_id`. Returns the HTTP error to send when the hook
/// cannot run or fails; `Ok(())` when there is no hook or it succeeded.
fn run_delete_account_hook(ctx: &RouterContext, user_id: &str) -> Result<(), (u16, String)> {
    let Some(fn_name) = ctx.store.manifest().auth.on_delete_account.as_deref() else {
        return Ok(());
    };
    let Some(fn_ops) = ctx.functions else {
        return Err((
            503,
            json_error(
                "FUNCTIONS_NOT_AVAILABLE",
                &format!(
                    "auth.onDeleteAccount names \"{fn_name}\" but the function runtime is not configured"
                ),
            ),
        ));
    };
    if fn_ops.get_fn(fn_name).is_none() {
        return Err((
            500,
            json_error(
                "ACCOUNT_DELETE_HOOK_MISSING",
                &format!(
                    "auth.onDeleteAccount names \"{fn_name}\" but no such function is registered"
                ),
            ),
        ));
    }
    let auth = pylon_functions::protocol::AuthInfo {
        user_id: Some(user_id.to_string()),
        is_admin: ctx.auth_ctx.is_admin,
        tenant_id: ctx.auth_ctx.tenant_id.clone(),
        roles: ctx.auth_ctx.roles.clone(),
        // Deleting an account is only reachable for a real one.
        is_guest: false,
    };
    let args = serde_json::json!({ "userId": user_id });
    match fn_ops.call(fn_name, args, auth, None, None, None) {
        Ok(_) => Ok(()),
        Err(e) => Err((
            500,
            json_error(
                "ACCOUNT_DELETE_HOOK_FAILED",
                &format!(
                    "auth.onDeleteAccount \"{fn_name}\" failed: [{}] {}",
                    e.code, e.message
                ),
            ),
        )),
    }
}

/// Refuse to send a sign-up code or link to a throwaway address. An account
/// that exists keeps signing in: its domain can join the list later.
fn refuse_disposable_sign_up(ctx: &RouterContext, email: &str) -> Option<(u16, String)> {
    if !pylon_auth::email_blocklist::is_disposable_email(email) {
        return None;
    }
    match ctx
        .store
        .lookup(&ctx.store.manifest().auth.user.entity, "email", email)
    {
        Ok(Some(_)) => None,
        Ok(None) => refuse_disposable_account(email),
        Err(e) => Some(store_failure(&e)),
    }
}

/// Refuse to create an account for a throwaway address.
fn refuse_disposable_account(email: &str) -> Option<(u16, String)> {
    pylon_auth::email_blocklist::is_disposable_email(email)
        .then(|| (400, json_error("DISPOSABLE_EMAIL", crate::DISPOSABLE_EMAIL)))
}

/// 429 for an email or phone over its daily wrong-code limit
/// ([`pylon_auth::code_policy`]). Same body on send and verify.
fn code_locked(retry_after_secs: u64) -> (u16, String) {
    (
        429,
        json_error_with_hint(
            "CODE_LOCKED",
            "Too many wrong codes. Try again later.",
            &format!("Try again in {}.", retry_hint(retry_after_secs)),
        ),
    )
}

/// "about 3 hours", "about 12 minutes", "45 seconds".
fn retry_hint(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} seconds"),
        60..=3599 => {
            let m = secs.div_ceil(60);
            format!("about {m} minute{}", if m == 1 { "" } else { "s" })
        }
        _ => {
            let h = secs.div_ceil(3600);
            format!("about {h} hour{}", if h == 1 { "" } else { "s" })
        }
    }
}

/// `POST /api/auth/orgs/refresh`. Session users only: guests have no IdP
/// account, and API keys may not manage org membership.
#[cfg(not(target_arch = "wasm32"))]
fn handle_org_refresh(ctx: &RouterContext) -> (u16, String) {
    let user_id = match ctx.auth_ctx.user_id.as_deref() {
        Some(u) if !ctx.auth_ctx.is_guest => u,
        _ => return (401, json_error("AUTH_REQUIRED", "Login required")),
    };
    if let Some(refused) = refuse_delegated(ctx, "Org management requires a session") {
        return refused;
    }
    if ctx.orgs.federation().is_none() {
        return (
            404,
            json_error(
                "ORG_FEDERATION_NOT_CONFIGURED",
                "This app does not mirror organizations from an identity provider.",
            ),
        );
    }
    let Some(resync) = ctx.org_resync else {
        return (
            501,
            json_error(
                "ORG_REFRESH_UNAVAILABLE",
                "Org refresh is not available on this server.",
            ),
        );
    };
    match resync.run_now(user_id) {
        Ok(report) => (
            200,
            serde_json::json!({
                "ok": true,
                "created": report.created,
                "joined": report.joined,
                "role_changed": report.role_changed,
                "removed": report.removed,
                "refreshed": report.refreshed,
                "failed": report.failed,
            })
            .to_string(),
        ),
        Err(e) => (e.status, json_error(e.code, &e.message)),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn code_locked_body_and_retry_hint() {
        let (status, body) = super::code_locked(3 * 3600 - 10);
        assert_eq!(status, 429);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["error"]["code"], "CODE_LOCKED");
        assert_eq!(
            v["error"]["message"],
            "Too many wrong codes. Try again later."
        );
        assert_eq!(super::retry_hint(45), "45 seconds");
        assert_eq!(super::retry_hint(60), "about 1 minute");
        assert_eq!(super::retry_hint(61), "about 2 minutes");
        assert_eq!(super::retry_hint(3 * 3600 - 10), "about 3 hours");
    }

    use super::{
        cleared_value, insert_oidc_email_claims, invite_accept_url, newest_avatar,
        oidc_email_is_verified,
    };

    #[test]
    fn a_cleared_field_holds_a_value_its_type_allows() {
        let field = |field_type: &str, optional: bool, unique: bool| pylon_kernel::ManifestField {
            name: "phone".into(),
            field_type: field_type.into(),
            optional,
            unique,
            crdt: None,
            server_only: false,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        };
        let cleared = |f: pylon_kernel::ManifestField| cleared_value(Some(&f), "u1");
        let null = Some(serde_json::Value::Null);
        assert_eq!(cleared_value(None, "u1"), null);
        assert_eq!(cleared(field("datetime", true, false)), null);
        assert_eq!(cleared(field("string", false, false)), Some("".into()));
        // Two emptied accounts cannot share one value of a unique field.
        assert_eq!(
            cleared(field("string", false, true)),
            Some("removed:u1".into())
        );
        assert_eq!(cleared(field("bool", false, false)), Some(false.into()));
        assert_eq!(cleared(field("datetime", false, false)), None);
    }

    #[test]
    fn siwe_accepts_only_the_apps_own_domains() {
        let config = crate::public_url::PublicOriginConfig {
            public_url: "https://api.acme.com".into(),
            canonical_host: String::new(),
            trusted_hosts: vec!["admin.acme.com".into()],
        };
        let origins = ["https://www.acme.com".to_string()];
        let tenant = |origin: &str| origin == "https://shop.customer.com";
        let trusted = |domain: &str, is_dev: bool| {
            super::siwe_domain_is_trusted(domain, &config, &origins, tenant, is_dev)
        };
        for own in [
            "api.acme.com",
            "API.acme.com",
            "admin.acme.com",
            "www.acme.com",
            "shop.customer.com",
        ] {
            assert!(trusted(own, false), "{own}");
        }
        for other in ["evil.example", "acme.com", "www.acme.com.evil.example", ""] {
            assert!(!trusted(other, false), "{other}");
            assert!(!trusted(other, true), "{other}");
        }
        assert!(trusted("localhost:4321", true));
        assert!(!trusted("localhost:4321", false));
    }

    #[test]
    fn invite_links_use_the_app_page_when_configured() {
        let base = "https://www.acme.com";
        assert_eq!(
            invite_accept_url(base, None, "tok_1"),
            "https://www.acme.com/api/auth/invites/tok_1/accept"
        );
        assert_eq!(
            invite_accept_url(base, Some("/accept-invite?token={token}"), "tok_1"),
            "https://www.acme.com/accept-invite?token=tok_1"
        );
        assert_eq!(
            invite_accept_url(base, Some("https://app.acme.com/join"), "tok_1"),
            "https://app.acme.com/join?token=tok_1"
        );
        assert_eq!(
            invite_accept_url(base, Some("/join?src=email"), "a b"),
            "https://www.acme.com/join?src=email&token=a%20b"
        );
        assert_eq!(
            invite_accept_url(base, Some("  "), "tok_1"),
            "https://www.acme.com/api/auth/invites/tok_1/accept"
        );
    }

    fn account(provider: &str, avatar: Option<&str>, updated_at: u64) -> pylon_auth::Account {
        pylon_auth::Account {
            id: format!("acct_{provider}"),
            user_id: "u1".into(),
            provider_id: provider.into(),
            account_id: format!("{provider}_sub"),
            access_token: None,
            refresh_token: None,
            id_token: None,
            access_token_expires_at: None,
            refresh_token_expires_at: None,
            scope: None,
            password: None,
            avatar_url: avatar.map(String::from),
            external_orgs: None,
            created_at: 0,
            updated_at,
        }
    }

    #[test]
    fn newest_avatar_prefers_most_recent_login_and_skips_blank() {
        // Google (older) has an avatar; GitHub (newer) also has one —
        // the LAST provider the user signed in with wins.
        let picked = newest_avatar(vec![
            account("google", Some("https://g/pic.png"), 10),
            account("github", Some("https://gh/pic.png"), 20),
        ]);
        assert_eq!(picked.as_deref(), Some("https://gh/pic.png"));

        // A newer account WITHOUT an avatar (password link, Apple) must
        // not shadow an older one that has one.
        let picked = newest_avatar(vec![
            account("google", Some("https://g/pic.png"), 10),
            account("credential", None, 99),
            account("apple", Some(""), 98), // blank string == absent
        ]);
        assert_eq!(picked.as_deref(), Some("https://g/pic.png"));

        // No provider carries one → None (initials fallback).
        assert_eq!(newest_avatar(vec![account("credential", None, 1)]), None);
        assert_eq!(newest_avatar(Vec::new()), None);
    }

    #[test]
    fn oidc_email_claims_mark_password_created_user_unverified() {
        let password_user = serde_json::json!({
            "id": "user-password",
            "email": "password@example.com",
            "passwordHash": "$argon2id$..."
        });

        let verified = oidc_email_is_verified(Some(&password_user));
        let mut claims = serde_json::Map::new();
        insert_oidc_email_claims(&mut claims, "password@example.com", verified);

        assert_eq!(
            claims.get("email"),
            Some(&serde_json::json!("password@example.com"))
        );
        assert_eq!(
            claims.get("email_verified"),
            Some(&serde_json::json!(false))
        );
    }

    #[test]
    fn oidc_email_claims_mark_timestamp_verified_user_verified() {
        let verified_user = serde_json::json!({
            "id": "user-verified",
            "email": "verified@example.com",
            "emailVerified": "2026-07-14T12:34:56Z"
        });

        let verified = oidc_email_is_verified(Some(&verified_user));
        let mut claims = serde_json::Map::new();
        insert_oidc_email_claims(&mut claims, "verified@example.com", verified);

        assert_eq!(
            claims.get("email"),
            Some(&serde_json::json!("verified@example.com"))
        );
        assert_eq!(claims.get("email_verified"), Some(&serde_json::json!(true)));
        assert!(oidc_email_is_verified(Some(
            &serde_json::json!({"emailVerified": true})
        )));
    }

    #[test]
    fn oidc_email_verification_rejects_false_and_malformed_values() {
        assert!(!oidc_email_is_verified(Some(
            &serde_json::json!({"emailVerified": false})
        )));
        assert!(!oidc_email_is_verified(Some(
            &serde_json::json!({"emailVerified": "not-a-timestamp"})
        )));
        assert!(!oidc_email_is_verified(Some(
            &serde_json::json!({"emailVerified": "éééééééééé"})
        )));
    }
}

/// The avatar to render for a user: the most recently refreshed OAuth
/// account link carrying a provider profile picture. `None` for
/// password/magic-link users (no linked provider with a picture) and
/// for anonymous/guest callers — apps fall back to initials.
///
/// Cost: one indexed accounts-by-user read; only called from the
/// explicitly-identity-shaped endpoints (/me, /session, org members),
/// never on the per-request auth path.
fn avatar_url_for_user(ctx: &RouterContext, user_id: Option<&str>) -> Option<String> {
    let uid = user_id?;
    newest_avatar(ctx.account_store.find_for_user(uid))
}

/// Pure selection: the avatar from the most recently refreshed account
/// that actually carries one. Multiple linked providers (Google +
/// GitHub) resolve to whichever the user signed in with last, so the
/// rendered avatar tracks their latest choice.
fn newest_avatar(accounts: Vec<pylon_auth::Account>) -> Option<String> {
    accounts
        .into_iter()
        .filter(|a| a.avatar_url.as_deref().is_some_and(|u| !u.is_empty()))
        .max_by_key(|a| a.updated_at)
        .and_then(|a| a.avatar_url)
}

/// What `/oidc/token` mints for one grant.
#[cfg(not(target_arch = "wasm32"))]
struct OidcMint<'a> {
    client_id: &'a str,
    user_id: &'a str,
    /// Scopes of the access token and id_token.
    scopes: &'a [String],
    /// The grant's full scopes. A refresh token is issued when these
    /// include `offline_access`. `None` issues no refresh token.
    refresh_scopes: Option<&'a [String]>,
    /// The grant a refresh continues. `None` starts a new grant.
    grant_id: Option<&'a str>,
    nonce: Option<&'a str>,
}

/// Mint the id_token, the opaque access token for `/oidc/userinfo`, and
/// the refresh token when the grant asked for `offline_access`, for every
/// `/oidc/token` grant.
#[cfg(not(target_arch = "wasm32"))]
fn mint_oidc_tokens(
    ctx: &RouterContext,
    provider: &pylon_auth::oidc_provider::OidcProvider,
    mint: OidcMint<'_>,
) -> (u16, String) {
    let OidcMint {
        client_id,
        user_id,
        scopes,
        refresh_scopes,
        grant_id,
        nonce,
    } = mint;
    let issuer = std::env::var("PYLON_OIDC_ISSUER").unwrap_or_default();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let id_token_ttl: u64 = 600; // 10 min

    // Pull email + name from the user row when scope requested.
    let user_entity = &ctx.store.manifest().auth.user.entity;
    let user_row = ctx.store.get_by_id(user_entity, user_id).ok().flatten();
    let email = user_row
        .as_ref()
        .and_then(|r| r.get("email"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let name = user_row
        .as_ref()
        .and_then(|r| r.get("displayName").or_else(|| r.get("name")))
        .and_then(|v| v.as_str())
        .map(String::from);
    let email_verified = oidc_email_is_verified(user_row.as_ref());

    let mut claims = serde_json::Map::new();
    claims.insert("iss".into(), serde_json::Value::String(issuer));
    claims.insert("sub".into(), serde_json::Value::String(user_id.to_string()));
    claims.insert(
        "aud".into(),
        serde_json::Value::String(client_id.to_string()),
    );
    claims.insert(
        "exp".into(),
        serde_json::Value::Number((now + id_token_ttl).into()),
    );
    claims.insert("iat".into(), serde_json::Value::Number(now.into()));
    if let Some(n) = nonce {
        claims.insert("nonce".into(), serde_json::Value::String(n.to_string()));
    }
    if scopes.iter().any(|s| s == "email") {
        insert_oidc_email_claims(&mut claims, &email, email_verified);
    }
    if scopes.iter().any(|s| s == "profile") {
        if let Some(n) = name.as_ref() {
            claims.insert("name".into(), serde_json::Value::String(n.clone()));
        }
    }
    if scopes.iter().any(|s| s == "orgs") {
        claims.insert("orgs".into(), oidc_orgs_claim(ctx, user_id));
    }
    let id_token = match provider
        .keystore
        .sign_jwt(&serde_json::Value::Object(claims))
    {
        Ok(t) => t,
        Err(e) => {
            tracing::error!("[oidc] id_token signing failed: {e}");
            return (500, json_error("server_error", "id_token signing failed"));
        }
    };
    // Tokens are only returned once the store has them: a token that was
    // never persisted would fail at /oidc/userinfo and at refresh.
    let issued = match provider.issue_tokens(grant_id, user_id, client_id, scopes, refresh_scopes) {
        Ok(t) => t,
        Err(e) => {
            tracing::error!("[oidc] token store write failed: {e}");
            return (
                500,
                json_error("server_error", "could not store the tokens"),
            );
        }
    };
    let mut body = serde_json::json!({
        "access_token": issued.access_token,
        "token_type": "Bearer",
        "expires_in": issued.access_expires_in,
        "id_token": id_token,
        "scope": scopes.join(" "),
    });
    if let (Some(rt), Some(ttl)) = (issued.refresh_token, issued.refresh_expires_in) {
        body["refresh_token"] = serde_json::Value::String(rt);
        body["refresh_token_expires_in"] = ttl.into();
    }
    (200, body.to_string())
}

/// Client credentials of a `/oidc/token` or `/oidc/revoke` request:
/// `client_secret_basic` (RFC 6749 §2.3.1, the `Authorization: Basic`
/// header) or `client_secret_post` (form fields). A request may use only
/// one method. Returns `(client_id, client_secret)`.
#[cfg(not(target_arch = "wasm32"))]
fn oidc_client_credentials(
    ctx: &RouterContext,
    form: &std::collections::HashMap<String, String>,
) -> Result<(String, Option<String>), (u16, String)> {
    let basic = ctx
        .request_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        .and_then(|(_, v)| {
            let (scheme, rest) = v.trim().split_once(' ')?;
            scheme.eq_ignore_ascii_case("basic").then(|| rest.trim())
        });
    let Some(encoded) = basic else {
        return Ok((
            form.get("client_id").cloned().unwrap_or_default(),
            form.get("client_secret").cloned(),
        ));
    };
    if form.contains_key("client_secret") {
        return Err((
            400,
            json_error(
                "invalid_request",
                "use one client authentication method, not Basic and client_secret together",
            ),
        ));
    }
    use base64::Engine;
    let malformed = || {
        (
            401,
            json_error("invalid_client", "malformed Basic credentials"),
        )
    };
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .ok_or_else(malformed)?;
    let (id, secret) = decoded.split_once(':').ok_or_else(malformed)?;
    // §2.3.1: both halves are form-urlencoded before the base64 step.
    let id = crate::percent_decode(id, true);
    if let Some(form_id) = form.get("client_id") {
        if *form_id != id {
            return Err((
                400,
                json_error(
                    "invalid_request",
                    "client_id does not match the Basic credentials",
                ),
            ));
        }
    }
    Ok((id, Some(crate::percent_decode(secret, true))))
}

/// Look up and authenticate the client of a `/oidc/token` or
/// `/oidc/revoke` request.
#[cfg(not(target_arch = "wasm32"))]
fn oidc_authenticate_client<'p>(
    ctx: &RouterContext,
    provider: &'p pylon_auth::oidc_provider::OidcProvider,
    form: &std::collections::HashMap<String, String>,
) -> Result<&'p pylon_auth::oidc_provider::OidcClient, (u16, String)> {
    let (client_id, client_secret) = oidc_client_credentials(ctx, form)?;
    let client = provider
        .find_client(&client_id)
        .ok_or_else(|| (401, json_error("invalid_client", "unknown client_id")))?;
    if !client.authenticate(client_secret.as_deref()) {
        return Err((
            401,
            json_error("invalid_client", "client authentication failed"),
        ));
    }
    Ok(client)
}

/// `POST /oidc/token` with `grant_type=refresh_token` (RFC 6749 §6).
///
/// The client authenticates exactly as for the code grant, and the refresh
/// token must have been issued to it. `scope` may narrow the grant, never
/// widen it. The presented token is rotated: a reuse within
/// `REFRESH_REUSE_GRACE_SECS` succeeds (two requests from one app racing),
/// a later reuse revokes the whole grant. The new tokens keep the grant id.
#[cfg(not(target_arch = "wasm32"))]
fn oidc_refresh_grant(
    ctx: &RouterContext,
    provider: &pylon_auth::oidc_provider::OidcProvider,
    form: &std::collections::HashMap<String, String>,
) -> (u16, String) {
    use pylon_auth::oidc_provider::RefreshDenied;
    let client = match oidc_authenticate_client(ctx, provider, form) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let refresh_token = form.get("refresh_token").map(String::as_str).unwrap_or("");
    if refresh_token.is_empty() {
        return (
            400,
            json_error("invalid_request", "refresh_token is required"),
        );
    }
    let accepted = match provider.accept_refresh_token(&client.client_id, refresh_token) {
        Ok(a) => a,
        Err(RefreshDenied::Storage(e)) => {
            tracing::error!("[oidc] token store failed during refresh: {e}");
            return (
                500,
                json_error("server_error", "could not read the token store"),
            );
        }
        Err(RefreshDenied::Reused { grant_id, revoked }) => {
            tracing::warn!(
                "[oidc] rotated refresh token reused after the grace window; revoked grant \"{}\" of client \"{}\" ({} tokens)",
                grant_id,
                client.client_id,
                revoked
            );
            return (
                400,
                json_error(
                    "invalid_grant",
                    "refresh token was already used; the grant is revoked",
                ),
            );
        }
        Err(RefreshDenied::Invalid | RefreshDenied::WrongClient) => {
            return (
                400,
                json_error(
                    "invalid_grant",
                    "refresh token unknown, expired, or revoked",
                ),
            )
        }
    };
    // `scope` is form-encoded (RFC 6749 §3.3), so `+` separates scopes as
    // at /authorize.
    let scopes: Vec<String> = match form.get("scope").map(String::as_str) {
        Some(requested) if !requested.trim().is_empty() => {
            let mut narrowed: Vec<String> = Vec::new();
            for scope in requested
                .split(|c: char| c.is_whitespace() || c == '+')
                .filter(|s| !s.is_empty())
            {
                if !accepted.scopes.iter().any(|g| g == scope) {
                    return (
                        400,
                        json_error("invalid_scope", "scope is wider than the original grant"),
                    );
                }
                if !narrowed.iter().any(|n| n == scope) {
                    narrowed.push(scope.to_string());
                }
            }
            narrowed
        }
        _ => accepted.scopes.clone(),
    };
    // The person must still exist. A deleted user's grants are revoked by
    // the delete cascade; this covers a row removed some other way.
    let user_entity = &ctx.store.manifest().auth.user.entity;
    if ctx
        .store
        .get_by_id(user_entity, &accepted.user_id)
        .ok()
        .flatten()
        .is_none()
    {
        if let Err(e) = provider.tokens.revoke_grant(&accepted.grant_id) {
            tracing::warn!("[oidc] revoking the grant of a missing user failed: {e}");
        }
        return (
            400,
            json_error("invalid_grant", "the user no longer exists"),
        );
    }
    mint_oidc_tokens(
        ctx,
        provider,
        OidcMint {
            client_id: &client.client_id,
            user_id: &accepted.user_id,
            scopes: &scopes,
            refresh_scopes: Some(&accepted.scopes),
            grant_id: Some(&accepted.grant_id),
            nonce: None,
        },
    )
}

/// Revoke every OIDC grant this app's IdP issued to `user_id`. Called
/// wherever all of a user's sessions are revoked (sign out everywhere,
/// password change or reset, email change, account delete), so the apps
/// that sign in against this IdP lose their tokens too. Returns the number
/// of grants; 0 when this app is not an IdP, or on a logged failure.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn revoke_oidc_grants_for_user(user_id: &str) -> usize {
    try_revoke_oidc_grants_for_user(user_id).unwrap_or_else(|e| {
        tracing::error!("[oidc] revoking the grants of user \"{user_id}\" failed: {e}");
        0
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn try_revoke_oidc_grants_for_user(user_id: &str) -> Result<usize, String> {
    match pylon_auth::oidc_provider::provider_or_init() {
        Some(provider) => provider.revoke_user(user_id),
        None => Ok(0),
    }
}

/// `POST /oidc/token` with `grant_type` = token exchange (RFC 8693): a
/// native app that signed in to this IdP (Apple, Google, email code) trades
/// that session for an id_token addressed to a first-party client, so it
/// can sign in to the client app without a browser
/// (`POST /api/auth/federated/<provider>` on the client).
///
/// Form fields: `client_id`, `subject_token` (a session token from this
/// IdP), `subject_token_type` = `urn:ietf:params:oauth:token-type:access_token`,
/// optional `scope`. The client must set `token_exchange: true` in
/// `PYLON_OIDC_CLIENTS`.
#[cfg(not(target_arch = "wasm32"))]
fn oidc_token_exchange(
    ctx: &RouterContext,
    provider: &pylon_auth::oidc_provider::OidcProvider,
    form: &std::collections::HashMap<String, String>,
) -> (u16, String) {
    use pylon_auth::oidc_provider as op;
    let rl = pylon_auth::rate_limit::AuthRateLimiter::shared();
    if let pylon_auth::rate_limit::RateLimitDecision::Deny { retry_after_secs } = rl.check(
        pylon_auth::rate_limit::AuthBucket::Verify,
        ctx.peer_ip,
        None,
    ) {
        return (
            429,
            json_error_with_hint(
                "slow_down",
                "Too many token requests",
                &format!("Try again in {retry_after_secs}s"),
            ),
        );
    }
    let client_id = form.get("client_id").map(String::as_str).unwrap_or("");
    let client = match provider.find_client(client_id) {
        Some(c) => c,
        None => return (401, json_error("invalid_client", "unknown client_id")),
    };
    if !client.token_exchange {
        return (
            400,
            json_error(
                "unauthorized_client",
                "token exchange is not enabled for this client",
            ),
        );
    }
    if form.get("subject_token_type").map(String::as_str) != Some(op::ACCESS_TOKEN_TYPE) {
        return (
            400,
            json_error(
                "invalid_request",
                "subject_token_type must be urn:ietf:params:oauth:token-type:access_token",
            ),
        );
    }
    let subject = form.get("subject_token").map(String::as_str).unwrap_or("");
    // A session on this IdP. API keys are not sessions, so they never
    // resolve here; guests are refused below.
    let session = match ctx.session_store.get(subject) {
        Some(s) => s,
        None => {
            return (
                400,
                json_error("invalid_grant", "subject_token is not a valid session"),
            )
        }
    };
    let auth = session.to_auth_context();
    if !auth.is_authenticated() {
        return (
            400,
            json_error("invalid_grant", "a guest session cannot be exchanged"),
        );
    }
    let scopes = match op::exchange_scopes(form.get("scope").map(String::as_str)) {
        Some(s) => s,
        None => {
            return (
                400,
                json_error("invalid_scope", "scope must include openid"),
            )
        }
    };
    // EXCHANGE_SCOPES has no offline_access: an exchange never yields a
    // refresh token.
    let (status, body) = mint_oidc_tokens(
        ctx,
        provider,
        OidcMint {
            client_id: &client.client_id,
            user_id: &session.user_id,
            scopes: &scopes,
            refresh_scopes: None,
            grant_id: None,
            nonce: None,
        },
    );
    if status != 200 {
        return (status, body);
    }
    // RFC 8693 §2.2.1: say what was issued. The id_token is the token the
    // client app signs in with; access_token reads /oidc/userinfo.
    let mut value: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    if let Some(obj) = value.as_object_mut() {
        obj.insert(
            "issued_token_type".into(),
            serde_json::Value::String(op::ACCESS_TOKEN_TYPE.into()),
        );
    }
    (200, value.to_string())
}

/// The response for a failed store write: 404 or 400 when the request
/// caused it, 503 when a retry can succeed, 500 otherwise.
fn store_failure(e: &pylon_http::DataError) -> (u16, String) {
    (
        crate::store_failure_status(&e.code),
        json_error(&e.code, &e.message),
    )
}

/// The response for a refused role change, removal or invite.
fn member_change_failure(e: &pylon_auth::org::MemberChangeError) -> (u16, String) {
    use pylon_auth::org::MemberChangeError;
    let status = match e {
        MemberChangeError::Forbidden | MemberChangeError::OwnerOnly => 403,
        MemberChangeError::LastOwner => 400,
        MemberChangeError::NotAMember => 404,
        MemberChangeError::Store(code) => crate::store_failure_status(code),
    };
    (status, json_error(e.code(), &e.to_string()))
}

/// A refused accept is 400; a store failure is classified by its code
/// ([`crate::store_failure_status`]).
fn accept_error_status(e: &pylon_auth::org::AcceptError) -> u16 {
    match e {
        pylon_auth::org::AcceptError::Store(code) => crate::store_failure_status(code),
        _ => 400,
    }
}
