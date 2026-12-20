//! The org-only access gate (`PYLON_CLOUD_ACCESS=org`): the first step of
//! every request. The rules are in [`crate::cloud_access`]; this file turns
//! a decision into a response.

use crate::cloud_access::{
    cookie_pairs, cookie_values, is_navigation, new_nonce, read_state_cookie, request_host,
    safe_next, state_cookie_name, state_cookie_value, state_cookies_to_clear, unix_now,
    CloudAccess, Denial, Gate, OpenRoutes, RedeemError, ACCESS_COOKIE, STATE_TTL_SECS,
};
use crate::http_transport::{Header, Request, Response};

use super::context::{RequestMeta, ServerContext};
use super::http_security::{json_error, with_security_headers};

/// Run the gate. `Some(request)` when the request may go on to the routes;
/// `None` when the gate answered it.
pub(super) fn apply(
    ctx: &ServerContext,
    meta: &RequestMeta,
    mut request: Request,
) -> Option<Request> {
    let Some(access) = ctx.cloud_access.as_deref() else {
        return Some(request);
    };
    // A response the gate lets through must not reach a client the gate
    // did not check, through a CDN or proxy cache.
    request.set_private_cache();
    let metrics_token = std::env::var("PYLON_METRICS_TOKEN")
        .ok()
        .filter(|t| !t.is_empty());
    let is_webhook = |name: &str| {
        ctx.fn_ops_dyn
            .as_ref()
            .and_then(|ops| ops.get_fn(name))
            .is_some_and(|def| {
                def.webhook
                    && !def.internal
                    && def.fn_type == pylon_functions::protocol::FnType::Action
            })
    };
    let open = OpenRoutes {
        admin_token: ctx.admin_token.as_deref().filter(|t| !t.is_empty()),
        metrics_token: metrics_token.as_deref(),
        is_webhook: &is_webhook,
    };
    let now = unix_now();
    let decision = access.classify(&request, &open, now);
    let method = meta.method.as_str().to_string();
    let status = match decision {
        Gate::Open => return Some(request),
        Gate::Member(identity) => {
            request.attach_lease(access.register_lease(&identity, now));
            return Some(request);
        }
        Gate::Preflight => {
            let mut resp = cors(Response::empty(204u16), meta);
            resp = resp
                .with_header(
                    Header::from_bytes(
                        "Access-Control-Allow-Methods",
                        "GET, POST, PATCH, DELETE, OPTIONS",
                    )
                    .unwrap(),
                )
                .with_header(
                    Header::from_bytes(
                        "Access-Control-Allow-Headers",
                        "Content-Type, Authorization",
                    )
                    .unwrap(),
                );
            let _ = request.respond(with_security_headers(resp));
            204
        }
        Gate::Callback => {
            // Each callback calls the control plane, so it counts against
            // the client's rate limit before that call.
            if let Err(retry_after) = ctx.rate_limiter.check(&meta.dispatch_peer_ip_str) {
                let resp = page(
                    429,
                    "Too many requests",
                    "Too many sign-in attempts. Wait a minute, then open the app again.",
                )
                .with_header(
                    Header::from_bytes("Retry-After", retry_after.to_string().as_bytes()).unwrap(),
                );
                let _ = request.respond(with_security_headers(no_store(resp)));
                429
            } else {
                callback(access, request, now)
            }
        }
        Gate::NotReady => {
            let body = r#"{"status":"starting","reason":"the org member list has not loaded"}"#;
            let _ = request.respond(no_store(json(
                Response::from_string(body).with_status_code(503u16),
            )));
            503
        }
        Gate::SignIn => {
            let nonce = new_nonce();
            let host = request_host(&request);
            let next = safe_next(request.url());
            let location = access.sign_in_url(&host, next, &nonce);
            let name = state_cookie_name(&nonce).expect("new_nonce is 64 hex");
            let mut resp = Response::empty(302u16)
                .with_header(Header::from_bytes("Location", location.as_bytes()).unwrap())
                .with_header(set_cookie(
                    &name,
                    &state_cookie_value(&nonce, next, now),
                    STATE_TTL_SECS,
                ));
            for old in state_cookies_to_clear(cookie_pairs(&request), now) {
                resp = resp.with_header(set_cookie(&old, "", 0));
            }
            let _ = request.respond(with_security_headers(no_store(resp)));
            302
        }
        Gate::ToPublicUrl(location) => {
            let resp = Response::empty(302u16)
                .with_header(Header::from_bytes("Location", location.as_bytes()).unwrap());
            let _ = request.respond(with_security_headers(no_store(resp)));
            302
        }
        Gate::Required => {
            let body = json_error(
                "CLOUD_ACCESS_REQUIRED",
                "Sign in to Stack0 Cloud with an account in the organization that owns this app.",
            );
            let resp = cors(
                json(Response::from_string(body).with_status_code(401u16)),
                meta,
            );
            let _ = request.respond(with_security_headers(no_store(resp)));
            401
        }
        Gate::Unavailable => {
            let resp = if is_navigation(&request) {
                page(
                    503,
                    "Access check not available",
                    "The app cannot check access at this time. Try again in a few minutes.",
                )
            } else {
                cors(
                    json(
                        Response::from_string(json_error(
                            "CLOUD_ACCESS_UNAVAILABLE",
                            "The app cannot check access at this time. Try again in a few minutes.",
                        ))
                        .with_status_code(503u16),
                    ),
                    meta,
                )
            };
            let resp = resp.with_header(Header::from_bytes("Retry-After", "30").unwrap());
            let _ = request.respond(with_security_headers(no_store(resp)));
            503
        }
    };
    ctx.metrics.record_request(&method, status);
    None
}

/// `GET /_pylon/cloud-access/callback?code=…&state=…`: check the state,
/// redeem the code, set the access cookie and go back to the saved path.
fn callback(access: &CloudAccess, request: Request, now: i64) -> u16 {
    let query = request.url().split_once('?').map(|(_, q)| q).unwrap_or("");
    let mut code = None;
    let mut state = None;
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        match &*k {
            "code" if code.is_none() => code = Some(v.into_owned()),
            "state" if state.is_none() => state = Some(v.into_owned()),
            _ => {}
        }
    }
    // Only the state cookie of this sign-in is cleared, so the sign-ins of
    // other tabs still complete.
    let invalid = |request: Request, clear: Option<&str>| {
        let mut resp = page(
            400,
            "Sign-in link not valid",
            "The sign-in link is not valid or it expired. Open the app again to sign in.",
        );
        if let Some(name) = clear {
            resp = resp.with_header(set_cookie(name, "", 0));
        }
        let _ = request.respond(with_security_headers(no_store(resp)));
        400
    };
    let (Some(code), Some(state)) = (code.filter(|c| !c.is_empty()), state) else {
        return invalid(request, None);
    };
    let Some(state_name) = state_cookie_name(&state) else {
        return invalid(request, None);
    };
    let found =
        cookie_values(&request, &state_name).find_map(|v| read_state_cookie(v, &state, now));
    let Some(next) = found else {
        return invalid(request, None);
    };
    let host = request_host(&request);
    let user_id = match access.redeem(&code, &host) {
        Ok(user) => user,
        Err(RedeemError::Rejected(reason)) => {
            tracing::info!("[cloud-access] sign-in code refused: {reason}");
            return invalid(request, Some(&state_name));
        }
        Err(RedeemError::Unavailable(reason)) => {
            tracing::warn!("[cloud-access] sign-in code could not be redeemed: {reason}");
            let resp = page(
                503,
                "Access check not available",
                "The app cannot check access at this time. Try again in a few minutes.",
            );
            let _ = request.respond(with_security_headers(no_store(resp)));
            return 503;
        }
    };
    let cookie = access.mint_cookie(&user_id, now);
    let identity = access
        .verify_cookie(&cookie, now)
        .expect("a freshly minted cookie verifies");
    let redeemed_at = std::time::Instant::now();
    let mut checked = access.check(&identity, now);
    if matches!(checked, Err(Denial::NotMember | Denial::Revoked)) {
        // The user may have joined the org after the last pull.
        access.refresh_for_sign_in(redeemed_at);
        checked = access.check(&identity, now);
    }
    match checked {
        Ok(()) => {}
        Err(Denial::Unavailable) => {
            let resp = page(
                503,
                "Access check not available",
                "The app cannot check access at this time. Try again in a few minutes.",
            );
            let _ = request.respond(with_security_headers(no_store(resp)));
            return 503;
        }
        Err(_) => {
            let resp = page(
                403,
                "No access",
                "Your Stack0 Cloud account is not a member of the organization that owns this app.",
            )
            .with_header(set_cookie(&state_name, "", 0));
            let _ = request.respond(with_security_headers(no_store(resp)));
            return 403;
        }
    }
    let ttl = (identity.expires_at - now).max(0) as u64;
    let resp = Response::empty(302u16)
        .with_header(Header::from_bytes("Location", safe_next(&next).as_bytes()).unwrap())
        .with_header(set_cookie(ACCESS_COOKIE, &cookie, ttl))
        .with_header(set_cookie(&state_name, "", 0));
    let _ = request.respond(with_security_headers(no_store(resp)));
    302
}

fn set_cookie(name: &str, value: &str, max_age: u64) -> Header {
    Header::from_bytes(
        "Set-Cookie",
        format!("{name}={value}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={max_age}"),
    )
    .unwrap()
}

fn no_store<R: std::io::Read>(resp: Response<R>) -> Response<R> {
    resp.with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
}

fn json<R: std::io::Read>(resp: Response<R>) -> Response<R> {
    resp.with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
}

fn cors<R: std::io::Read>(resp: Response<R>, meta: &RequestMeta) -> Response<R> {
    let mut resp = resp.with_header(
        Header::from_bytes("Access-Control-Allow-Origin", meta.cors_origin.as_bytes()).unwrap(),
    );
    if meta.allow_credentials {
        resp = resp
            .with_header(Header::from_bytes("Access-Control-Allow-Credentials", "true").unwrap())
            .with_header(Header::from_bytes("Vary", "Origin").unwrap());
    }
    resp
}

/// A plain page for a browser. `title` and `text` are fixed strings.
fn page(status: u16, title: &str, text: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark">
<title>{title}</title>
<style>
  body {{ margin: 0; min-height: 100vh; display: grid; place-items: center; padding: 24px 16px; box-sizing: border-box; font: 14px/1.5 ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif; background: light-dark(#fafafa, #111); color: light-dark(#222, #eee); }}
  main {{ max-width: 380px; }}
  h1 {{ margin: 0 0 6px; font-size: 16px; font-weight: 600; }}
  p {{ margin: 0; color: light-dark(#555, #aaa); }}
</style>
</head>
<body><main><h1>{title}</h1><p>{text}</p></main></body>
</html>"#
    );
    Response::from_string(html)
        .with_status_code(status)
        .with_header(Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap())
}
