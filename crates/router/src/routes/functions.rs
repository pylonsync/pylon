//! TypeScript function endpoints: list (admin), traces (admin),
//! webhook actions (`/api/webhooks/<name>`), function invoke
//! (`/api/fn/<name>`).
//!
//! Webhook + function rate limits bucket unauth callers by peer_ip,
//! not by the literal "anon" string — without this every unauth caller
//! worldwide shared one bucket per (action, "anon") and a single
//! attacker could starve all anon traffic.

use crate::{json_error, parse_json, query_param, require_global_admin, RouterContext};
use pylon_auth::AuthContext;
use pylon_functions::registry::FnAuthMode;
use pylon_http::HttpMethod;

#[cfg(test)]
mod rate_identity_tests {
    use super::rate_identity;

    #[test]
    fn an_address_never_matches_a_user_and_ipv6_counts_by_its_64() {
        assert_eq!(
            rate_identity(Some("203.0.113.7"), false, "1.2.3.4"),
            "203.0.113.7"
        );
        assert_eq!(rate_identity(None, false, "203.0.113.7"), "ip:203.0.113.7");
        assert_eq!(
            rate_identity(None, false, "2001:db8:1:2::1"),
            rate_identity(None, false, "2001:db8:1:2:ffff::9")
        );
        assert_eq!(rate_identity(None, false, ""), "anon");
    }

    #[test]
    fn a_new_guest_session_does_not_start_a_new_limit() {
        for guest in ["guest_a", "guest_b"] {
            assert_eq!(
                rate_identity(Some(guest), true, "8.8.8.8"),
                rate_identity(None, false, "8.8.8.8")
            );
            // A proxy's address stands for many guests.
            assert_eq!(rate_identity(Some(guest), true, "10.0.0.1"), guest);
            assert_eq!(rate_identity(Some(guest), true, "104.16.0.1"), guest);
            assert_eq!(rate_identity(Some(guest), true, ""), guest);
        }
    }
}

#[cfg(test)]
mod gate_tests {
    use super::*;

    #[test]
    fn only_an_admin_with_no_active_org_calls_an_internal_function() {
        let mut def = pylon_functions::registry::FnDef {
            name: "helper".into(),
            fn_type: pylon_functions::protocol::FnType::Action,
            args_schema: None,
            internal: true,
            auth: FnAuthMode::Public,
            timeout_secs: None,
        };
        let mut org_admin = AuthContext::admin();
        org_admin.tenant_id = Some("org_1".into());
        assert!(may_call_over_http(&def, &AuthContext::admin()));
        for auth in [
            AuthContext::anonymous(),
            AuthContext::authenticated("u1".into()),
            org_admin.clone(),
        ] {
            assert!(!may_call_over_http(&def, &auth));
        }
        def.internal = false;
        assert!(may_call_over_http(&def, &org_admin));
    }

    #[test]
    fn public_allows_anyone() {
        // Anonymous, guest, user, admin — all four pass `public`.
        assert_eq!(
            check_fn_auth(FnAuthMode::Public, &AuthContext::anonymous()),
            FnAuthGate::Allowed
        );
        assert_eq!(
            check_fn_auth(FnAuthMode::Public, &AuthContext::guest("g1".into())),
            FnAuthGate::Allowed
        );
        assert_eq!(
            check_fn_auth(FnAuthMode::Public, &AuthContext::authenticated("u1".into())),
            FnAuthGate::Allowed
        );
        assert_eq!(
            check_fn_auth(FnAuthMode::Public, &AuthContext::admin()),
            FnAuthGate::Allowed
        );
    }

    #[test]
    fn guest_rejects_anonymous_but_allows_session_holders() {
        // Anonymous has no user_id at all — bounce with NeedsGuest.
        assert_eq!(
            check_fn_auth(FnAuthMode::Guest, &AuthContext::anonymous()),
            FnAuthGate::NeedsGuest
        );
        // Guest session — user_id present, is_guest=true → allowed.
        assert_eq!(
            check_fn_auth(FnAuthMode::Guest, &AuthContext::guest("g1".into())),
            FnAuthGate::Allowed
        );
        // Real user — also allowed (superset).
        assert_eq!(
            check_fn_auth(FnAuthMode::Guest, &AuthContext::authenticated("u1".into())),
            FnAuthGate::Allowed
        );
    }

    #[test]
    fn user_rejects_anonymous_and_guest_but_allows_real_users() {
        assert_eq!(
            check_fn_auth(FnAuthMode::User, &AuthContext::anonymous()),
            FnAuthGate::NeedsAuth
        );
        // Crucial: a guest session is NOT a real user. This is the
        // exact bug `auth: "user"` is meant to prevent — handlers
        // that assumed user_id meant "real user" but accepted guest
        // ids. Default-deny + guest-rejects closes the gap.
        assert_eq!(
            check_fn_auth(FnAuthMode::User, &AuthContext::guest("g1".into())),
            FnAuthGate::NeedsAuth
        );
        assert_eq!(
            check_fn_auth(FnAuthMode::User, &AuthContext::authenticated("u1".into())),
            FnAuthGate::Allowed
        );
    }

    #[test]
    fn admin_rejects_everyone_but_admins() {
        assert_eq!(
            check_fn_auth(FnAuthMode::Admin, &AuthContext::anonymous()),
            FnAuthGate::NeedsAdmin
        );
        assert_eq!(
            check_fn_auth(FnAuthMode::Admin, &AuthContext::guest("g1".into())),
            FnAuthGate::NeedsAdmin
        );
        assert_eq!(
            check_fn_auth(FnAuthMode::Admin, &AuthContext::authenticated("u1".into())),
            FnAuthGate::NeedsAdmin
        );
        assert_eq!(
            check_fn_auth(FnAuthMode::Admin, &AuthContext::admin()),
            FnAuthGate::Allowed
        );
    }

    #[test]
    fn admin_bypasses_every_mode() {
        // Mirrors the policy-engine convention — operators must be
        // able to invoke any function from ops scripts without
        // wildcard checks on every def.
        for mode in [
            FnAuthMode::Public,
            FnAuthMode::Guest,
            FnAuthMode::User,
            FnAuthMode::Admin,
        ] {
            assert_eq!(
                check_fn_auth(mode, &AuthContext::admin()),
                FnAuthGate::Allowed,
                "admin should bypass mode {:?}",
                mode,
            );
        }
    }
}

/// Outcome of the function-level auth gate. Mirrors the four
/// possible bodies the route handler will emit if the gate fires.
///
/// Extracted into a pure function so the gate is testable without
/// the full RouterContext / TCP harness — the route handler
/// translates `GateOutcome` into `(status, body)` after.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FnAuthGate {
    /// Caller satisfies the declared auth mode; proceed to invoke.
    Allowed,
    /// Caller is anonymous; function requires a real signed-in user.
    /// Status 401, code `AUTH_REQUIRED`.
    NeedsAuth,
    /// Caller has no session at all; function allows guests but
    /// the request didn't even carry a guest cookie. Status 401,
    /// code `AUTH_REQUIRED`, hint mentions /api/auth/guest.
    NeedsGuest,
    /// Caller is authenticated but not admin; function is admin-gated.
    /// Status 403, code `FORBIDDEN`.
    NeedsAdmin,
}

/// The rate-limit key of a caller: the user, else the client address (an
/// IPv6 address by its /64). The prefix keeps an address apart from a user id.
///
/// Anyone can get a new guest session, so a guest counts by address too. A
/// guest behind an address that many clients share (a proxy) counts by its
/// session: one address there is not one client.
pub fn rate_identity(user_id: Option<&str>, is_guest: bool, peer_ip: &str) -> String {
    let by_address = is_guest
        && peer_ip
            .parse()
            .is_ok_and(|ip| !pylon_auth::rate_limit::is_shared_address(ip));
    match user_id {
        Some(user) if !by_address => user.to_string(),
        _ if peer_ip.is_empty() => "anon".to_string(),
        _ => format!("ip:{}", pylon_auth::rate_limit::ip_key(peer_ip)),
    }
}

/// Whether a client may name this function in a request, on any transport.
/// Only an admin with no active organization may call an `internal` one.
/// Answer a refusal as if the function did not exist.
pub fn may_call_over_http(def: &pylon_functions::registry::FnDef, auth_ctx: &AuthContext) -> bool {
    !def.internal || auth_ctx.is_unscoped_admin()
}

/// Pure auth-mode gate. Admin context bypasses every mode
/// (matches the policy-engine convention — admin bypasses
/// policies too, so ops scripts work everywhere without
/// wildcard rules).
pub fn check_fn_auth(mode: FnAuthMode, auth_ctx: &AuthContext) -> FnAuthGate {
    if auth_ctx.is_admin {
        return FnAuthGate::Allowed;
    }
    match mode {
        FnAuthMode::Public => FnAuthGate::Allowed,
        FnAuthMode::Guest => {
            // Guest sessions OR real users both pass. The discriminator
            // is "did the request carry a session at all" — represented
            // by `user_id.is_some()` (a guest session has user_id =
            // guest_id, not None).
            if auth_ctx.user_id.is_some() {
                FnAuthGate::Allowed
            } else {
                FnAuthGate::NeedsGuest
            }
        }
        FnAuthMode::User => {
            if auth_ctx.is_authenticated() {
                FnAuthGate::Allowed
            } else {
                FnAuthGate::NeedsAuth
            }
        }
        FnAuthMode::Admin => FnAuthGate::NeedsAdmin,
    }
}

/// Status, error code, and message for a denied [`check_fn_auth`] outcome;
/// `None` when the call is allowed. Every entry point that invokes a
/// function by name (`/api/fn/<name>`, `/api/webhooks/<name>`, the
/// streaming `/api/fn` path, reactive subscriptions) uses it, so the gate
/// and its responses can't drift apart.
pub fn fn_auth_error(fn_name: &str, gate: FnAuthGate) -> Option<(u16, &'static str, String)> {
    match gate {
        FnAuthGate::Allowed => None,
        FnAuthGate::NeedsAuth => Some((
            401,
            "AUTH_REQUIRED",
            format!("Function \"{fn_name}\" requires a signed-in user"),
        )),
        FnAuthGate::NeedsGuest => Some((
            401,
            "AUTH_REQUIRED",
            format!(
                "Function \"{fn_name}\" requires a session — sign in or POST /api/auth/guest first"
            ),
        )),
        FnAuthGate::NeedsAdmin => Some((
            403,
            "FORBIDDEN",
            format!("Function \"{fn_name}\" requires admin authentication"),
        )),
    }
}

/// [`fn_auth_error`] as an HTTP status and JSON error body.
pub fn fn_auth_denial(fn_name: &str, gate: FnAuthGate) -> Option<(u16, String)> {
    fn_auth_error(fn_name, gate).map(|(status, code, message)| (status, json_error(code, &message)))
}

/// The HTTP request as the action sees it on `ctx.request`. Header names are
/// lowercased and repeated headers joined with `, ` (RFC 9110). `path` is
/// the request target (path and query); `url` adds the public scheme and
/// host (see [`RouterContext::request_public_url`]).
fn request_info(
    ctx: &RouterContext,
    method: String,
    url: &str,
    body: &str,
) -> pylon_functions::protocol::RequestInfo {
    let mut headers = std::collections::HashMap::new();
    for (name, value) in ctx.request_headers.iter().chain(ctx.request_text_headers) {
        headers
            .entry(name.to_ascii_lowercase())
            .and_modify(|existing: &mut String| {
                existing.push_str(", ");
                existing.push_str(value);
            })
            .or_insert_with(|| value.clone());
    }
    pylon_functions::protocol::RequestInfo {
        method,
        path: url.to_string(),
        url: ctx.request_public_url(url),
        headers,
        raw_body: body.to_string(),
        client_ip: (!ctx.peer_ip.is_empty()).then(|| ctx.peer_ip.to_string()),
    }
}

/// The HTTP response for a webhook action's return value. A value built by
/// `ctx.response(...)` is sent as that raw response; any other value is
/// JSON-encoded with status 200, also when it has the same fields. A malformed raw response is a server-side
/// bug in the action, so it answers 500 and logs the reason.
fn webhook_response(
    ctx: &RouterContext,
    action_name: &str,
    value: &serde_json::Value,
    origin: pylon_functions::trace::RawResponseOrigin,
) -> (u16, String) {
    let Some(raw) = crate::raw_response::from_result(value, origin) else {
        return (
            200,
            serde_json::to_string(value).unwrap_or_else(|_| "null".into()),
        );
    };
    match raw {
        Ok(raw) => {
            if origin == pylon_functions::trace::RawResponseOrigin::Unknown {
                tracing::warn!(
                    "webhook action \"{action_name}\" sent a raw response through an old \
                     @pylonsync/functions. Its extra headers were left out. Update the package."
                );
            }
            ctx.set_response_content_type(raw.content_type);
            for (name, value) in raw.headers {
                ctx.add_response_header(name, value);
            }
            (raw.status, raw.body)
        }
        Err(reason) => {
            tracing::error!(
                "webhook action \"{action_name}\" returned an invalid response: {reason}"
            );
            (
                500,
                json_error(
                    "INVALID_WEBHOOK_RESPONSE",
                    &format!("Action \"{action_name}\" returned an invalid response: {reason}"),
                ),
            )
        }
    }
}

pub(crate) fn handle(
    ctx: &RouterContext,
    method: HttpMethod,
    url: &str,
    body: &str,
    _auth_token: Option<&str>,
) -> Option<(u16, String)> {
    // GET /api/fn — admin-only enumeration of registered functions.
    if url == "/api/fn" && method == HttpMethod::Get {
        if let Some(err) = require_global_admin(ctx) {
            return Some(err);
        }
        return Some(match ctx.functions {
            Some(f) => (
                200,
                serde_json::to_string(&f.list_fns()).unwrap_or_else(|_| "[]".into()),
            ),
            None => (200, "[]".into()),
        });
    }

    // GET /api/fn/traces — admin-only execution traces.
    if url.starts_with("/api/fn/traces") && method == HttpMethod::Get {
        if let Some(err) = require_global_admin(ctx) {
            return Some(err);
        }
        return Some(match ctx.functions {
            Some(f) => {
                let limit: usize = query_param(url, "limit")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(50)
                    .min(500);
                let traces = f.recent_traces(limit);
                (
                    200,
                    serde_json::to_string(&traces).unwrap_or_else(|_| "[]".into()),
                )
            }
            None => (200, "[]".into()),
        });
    }

    // /api/webhooks/:action_name — invoke an action with full request
    // context (raw method/path/url/headers/body). Use for signed-payload
    // webhooks (Stripe, GitHub, Slack, Twilio). The action's return value
    // is the JSON body, unless it returns `ctx.response(...)`, which is
    // sent as a raw HTTP response (see `raw_response`).
    if let Some(action_name) = url.strip_prefix("/api/webhooks/") {
        let action_name = action_name.split('?').next().unwrap_or(action_name);
        if !action_name.is_empty() {
            let fn_ops = match ctx.functions {
                Some(f) => f,
                None => {
                    return Some((
                        503,
                        json_error(
                            "FUNCTIONS_NOT_AVAILABLE",
                            "TypeScript function runtime is not configured",
                        ),
                    ));
                }
            };
            let def = match fn_ops.get_fn(action_name) {
                Some(d) if !d.internal => d,
                _ => {
                    // Internal-only actions get the same 404 shape as
                    // "not registered" so probing can't enumerate them.
                    return Some((
                        404,
                        json_error(
                            "FN_NOT_FOUND",
                            &format!("Action \"{action_name}\" is not registered"),
                        ),
                    ));
                }
            };
            // A browser sends a visitor's session cookie with a link from
            // another site, and the Origin check covers only methods that
            // write. So a GET (a provider's verification handshake, an
            // unsubscribe link) runs signed out, whoever sends it.
            let signed_out = pylon_auth::AuthContext::anonymous();
            let caller = if method == HttpMethod::Get {
                &signed_out
            } else {
                ctx.auth_ctx
            };
            // The function's declared `auth` mode applies here exactly as on
            // `/api/fn/<name>`. A webhook receiver (Stripe, Sendblue, ...)
            // declares `auth: "public"` and checks the provider's signature
            // itself; anything else (the default is "user") is refused to a
            // caller without the matching session.
            if let Some(denial) = fn_auth_denial(action_name, check_fn_auth(def.auth, caller)) {
                return Some(denial);
            }
            // Only actions can be webhook targets — mutations run under
            // a write tx, queries are read-only. Action = "external I/O,
            // non-transactional".
            if def.fn_type != pylon_functions::protocol::FnType::Action {
                return Some((
                    400,
                    json_error(
                        "NOT_AN_ACTION",
                        &format!(
                            "\"{action_name}\" is not an action — only actions can be webhook targets"
                        ),
                    ),
                ));
            }

            let auth = pylon_functions::protocol::AuthInfo {
                user_id: caller.user_id.clone(),
                is_admin: caller.is_admin,
                tenant_id: caller.tenant_id.clone(),
                roles: caller.roles.clone(),
                is_guest: caller.is_guest,
                elevated: false,
            };

            let identity = rate_identity(auth.user_id.as_deref(), auth.is_guest, ctx.peer_ip);
            if let Err(retry_after) = fn_ops.check_rate_limit(action_name, &identity) {
                let body = format!(
                    r#"{{"error":{{"code":"RATE_LIMITED","message":"Webhook \"{action_name}\" rate limit exceeded","retry_after_secs":{retry_after}}}}}"#
                );
                return Some((429, body));
            }

            let request = request_info(ctx, format!("{:?}", method).to_uppercase(), url, body);
            let args = match webhook_args(def.args_schema.as_ref(), body) {
                Ok(args) => args,
                Err(err_resp) => return Some(err_resp),
            };

            return Some(
                match fn_ops.call(action_name, args, auth, None, Some(request), None) {
                    Ok((value, trace)) => {
                        webhook_response(ctx, action_name, &value, trace.raw_response)
                    }
                    Err(e) => (400, json_error(&e.code, &e.message)),
                },
            );
        }
    }

    // POST /api/fn/:name
    if let Some(fn_name) = url.strip_prefix("/api/fn/") {
        let fn_name = fn_name.split('?').next().unwrap_or(fn_name);
        if method == HttpMethod::Post && !fn_name.is_empty() && fn_name != "traces" {
            let fn_ops = match ctx.functions {
                Some(f) => f,
                None => {
                    return Some((
                        503,
                        json_error(
                            "FUNCTIONS_NOT_AVAILABLE",
                            "TypeScript function runtime is not configured",
                        ),
                    ));
                }
            };

            // Refuse internal-only functions over HTTP for non-admin
            // callers. The TS define API exposes `internal: true` for
            // helper mutations that shouldn't be reachable directly
            // (e.g. ones that trust their args without re-checking
            // caller authority because they assume a wrapping action
            // verified everything). Same 404 shape as "not registered"
            // — probing can't confirm the name exists.
            //
            // Admin sessions (PYLON_ADMIN_TOKEN, or `auth.user.adminField`
            // sessions, or the Studio admin cookie) bypass the gate so
            // operators can manually kick crons + debug helper functions
            // from Studio without round-tripping through the scheduler.
            let fn_def = match fn_ops.get_fn(fn_name) {
                Some(def) if !may_call_over_http(&def, ctx.auth_ctx) => {
                    return Some((
                        404,
                        json_error(
                            "FN_NOT_FOUND",
                            &format!("Function \"{fn_name}\" is not registered"),
                        ),
                    ));
                }
                None => {
                    return Some((
                        404,
                        json_error(
                            "FN_NOT_FOUND",
                            &format!("Function \"{fn_name}\" is not registered"),
                        ),
                    ));
                }
                Some(def) => def,
            };

            // Declarative auth gate, enforced BEFORE the TS handler
            // runs. Forgetting an `if (!ctx.auth.userId) throw …`
            // check no longer leaks data — when the def declared
            // `auth: "user"` (the default), an anonymous request
            // never reaches the handler in the first place.
            //
            // Admin sessions bypass every mode (see `check_fn_auth`)
            // so ops scripts and Studio can invoke functions without
            // wildcard "admin can call this" checks on every def.
            if let Some(denial) = fn_auth_denial(fn_name, check_fn_auth(fn_def.auth, ctx.auth_ctx))
            {
                return Some(denial);
            }

            let args: serde_json::Value = if body.trim().is_empty() {
                serde_json::json!({})
            } else {
                match parse_json(body) {
                    Ok(v) => v,
                    Err((s, b)) => return Some((s, b)),
                }
            };

            let auth = pylon_functions::protocol::AuthInfo {
                user_id: ctx.auth_ctx.user_id.clone(),
                is_admin: ctx.auth_ctx.is_admin,
                tenant_id: ctx.auth_ctx.tenant_id.clone(),
                roles: ctx.auth_ctx.roles.clone(),
                is_guest: ctx.auth_ctx.is_guest,
                elevated: false,
            };

            let identity = rate_identity(auth.user_id.as_deref(), auth.is_guest, ctx.peer_ip);
            if let Err(retry_after) = fn_ops.check_rate_limit(fn_name, &identity) {
                let body = format!(
                    r#"{{"error":{{"code":"RATE_LIMITED","message":"Function \"{fn_name}\" rate limit exceeded","retry_after_secs":{retry_after}}}}}"#
                );
                return Some((429, body));
            }

            // Synthesize RequestInfo so action handlers invoked via
            // /api/fn/<name> can inspect raw body + headers. Without
            // this, webhook receivers (GitHub / Stripe / Slack) that
            // need HMAC verification of the EXACT signed bytes are
            // dead — `ctx.request` reads as undefined and the handler
            // can't reach the raw body. Queries + mutations don't have
            // ctx.request in their type signature, so passing this is
            // a no-op for them.
            let request_info = request_info(ctx, "POST".to_string(), url, body);

            // The return value is always JSON here, including a value
            // built by `ctx.response(...)`: raw responses are sent only by
            // `/api/webhooks/<name>`.
            //
            // Bracket the action with the change-log's seq counter so
            // we can tell the SDK "this action generated events up to
            // seq N." The SDK uses that to short-circuit the latency
            // window between this HTTP response landing and the WS
            // broadcast of the same events: if useQuery hasn't seen
            // seq N yet, the SDK pulls immediately instead of waiting
            // for the next periodic poll. Kills the need for app
            // code to call `refetch()` after every mutation.
            let pre_seq = ctx.change_log.current_seq();
            let result = fn_ops.call(fn_name, args, auth, None, Some(request_info), None);
            let post_seq = ctx.change_log.current_seq();
            if post_seq > pre_seq {
                ctx.add_response_header("X-Pylon-Change-Seq", post_seq.to_string());
            }
            return Some(match result {
                Ok((value, _trace)) => (
                    200,
                    serde_json::to_string(&value).unwrap_or_else(|_| "null".into()),
                ),
                Err(e) => (400, json_error(&e.code, &e.message)),
            });
        }
    }

    None
}

/// Build the `args` object for a `/api/webhooks/<action>` call.
///
/// When the action declares typed `args` (any field other than `rawBody`),
/// parse the JSON object body so declared validators and `args.*` work the
/// same as on `/api/fn/<action>` while `ctx.request.rawBody` still carries
/// the exact raw bytes for signature checks.
///
/// Actions with no `args`, `args: {}`, or only `rawBody` keep the raw-body
/// envelope `{ "rawBody": body }` so non-JSON webhook payloads (e.g. Twilio
/// form-encoded requests) and raw-body handlers continue to work unchanged.
fn webhook_args(
    args_schema: Option<&serde_json::Value>,
    body: &str,
) -> Result<serde_json::Value, (u16, String)> {
    let schema_obj = args_schema.and_then(|v| v.as_object());
    let has_required_raw_body = schema_obj
        .and_then(|o| o.get("rawBody"))
        .is_some_and(|v| !v.get("optional").and_then(|b| b.as_bool()).unwrap_or(false));
    let expects_typed_args =
        !has_required_raw_body && schema_obj.is_some_and(|obj| obj.keys().any(|k| k != "rawBody"));
    if !expects_typed_args {
        return Ok(serde_json::json!({ "rawBody": body }));
    }
    if body.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    match serde_json::from_str::<serde_json::Value>(body) {
        Ok(serde_json::Value::Object(mut map)) => {
            if schema_obj.is_some_and(|o| o.contains_key("rawBody")) && !map.contains_key("rawBody")
            {
                map.insert("rawBody".into(), serde_json::Value::String(body.into()));
            }
            Ok(serde_json::Value::Object(map))
        }
        Ok(_) => Err((
            400,
            json_error(
                "INVALID_JSON",
                "Webhook action with typed args requires a JSON object body",
            ),
        )),
        Err(e) => Err((
            400,
            json_error(
                "INVALID_JSON",
                &format!("Webhook body is not valid JSON: {e}"),
            ),
        )),
    }
}
