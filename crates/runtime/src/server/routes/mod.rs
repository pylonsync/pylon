//! Top-level HTTP request dispatch pipeline and route handler modules.

mod admin;
mod files;
mod integrations;
mod realtime;
mod router_dispatch;
mod ws_and_health;

use std::net::IpAddr;
use std::sync::Arc;

use crate::http_transport::{Header, Method, Response};

use crate::server::context::{AuthedRequest, RequestMeta, ServerContext};
use crate::server::*;

/// Entry point executed on each per-request HTTP worker thread.
pub(in crate::server) fn handle_request(
    ctx: Arc<ServerContext>,
    request: crate::http_transport::Request,
    dispatch_peer_ip: IpAddr,
    dispatch_peer_ip_str: String,
    shard_forwarded_ip: Option<String>,
) {
    let meta = build_request_meta(
        &ctx,
        &request,
        dispatch_peer_ip,
        dispatch_peer_ip_str,
        shard_forwarded_ip,
    );

    let Some(request) = ws_and_health::try_handle(&ctx, &meta, request) else {
        return;
    };
    let Some(request) = admin::try_handle(&ctx, &meta, request) else {
        return;
    };
    let Some((request, authed)) = run_middleware_and_auth(&ctx, &meta, request) else {
        return;
    };
    let Some(request) = refuse_unverified_email(&ctx, &meta, &authed, request) else {
        return;
    };
    let Some(request) = router_dispatch::try_handle_test_reset(&ctx, &meta, &authed, request)
    else {
        return;
    };
    let Some(request) = files::try_handle(&ctx, &meta, &authed, request) else {
        return;
    };
    let Some((request, body)) = read_request_body(&ctx, &meta, request) else {
        return;
    };
    let Some(request) = realtime::try_handle(&ctx, &meta, &authed, &body, request) else {
        return;
    };
    let Some(request) = integrations::try_handle(&ctx, &meta, &authed, &body, request) else {
        return;
    };
    router_dispatch::handle_studio_and_router(&ctx, &meta, &authed, &body, request);
}

/// The email verification gate, before any API route. The routes that do not
/// go through the router (files, streamed functions, AI, connections) have no
/// check of their own.
fn refuse_unverified_email(
    ctx: &ServerContext,
    meta: &RequestMeta,
    authed: &AuthedRequest,
    request: crate::http_transport::Request,
) -> Option<crate::http_transport::Request> {
    if !meta.url.starts_with("/api/") {
        return Some(request);
    }
    let (status, body) = match pylon_router::email_verification_gate(
        &*ctx.runtime,
        &authed.auth_ctx,
        pylon_http::HttpMethod::from_str(meta.method.as_str()),
        &meta.url,
    ) {
        Some(denied) => denied,
        None => return Some(request),
    };
    let mut response = Response::from_string(&body).with_status_code(status);
    let mut headers = vec![
        ("Content-Type", "application/json"),
        ("Access-Control-Allow-Origin", meta.cors_origin.as_str()),
    ];
    if meta.allow_credentials {
        headers.push(("Access-Control-Allow-Credentials", "true"));
    }
    for (name, value) in headers {
        if let Ok(header) = Header::from_bytes(name, value) {
            response = response.with_header(header);
        }
    }
    let _ = request.respond(with_security_headers(response));
    ctx.metrics.record_request(meta.method.as_str(), status);
    None
}

fn build_request_meta(
    ctx: &ServerContext,
    request: &crate::http_transport::Request,
    dispatch_peer_ip: IpAddr,
    dispatch_peer_ip_str: String,
    shard_forwarded_ip: Option<String>,
) -> RequestMeta {
    let cors_allowlist = &ctx.cors_allowlist;
    let admin_token = &ctx.admin_token;
    let is_dev = ctx.is_dev;
    let trust_proxy_hops = ctx.trust_proxy_hops;

    // Compute the per-request CORS origin to echo back. Match the
    // request's Origin header against the allowlist; loopback is
    // always trusted via `is_localhost_origin` so dev tools on
    // unusual ports work without manifest config. On miss we
    // still emit a header (the first allowlist entry) so the
    // browser surfaces the mismatch in DevTools — and we log
    // `CORS_ORIGIN_NOT_ALLOWED` with the gate name + remediation
    // so the operator doesn't have to guess which of three
    // gates rejected the request.
    let req_origin_header = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Origin"))
        .map(|h| h.value.as_str().to_string());
    let cors_origin: String = {
        // Always reflect the request's Origin when it matches the
        // allowlist OR is a localhost origin — even in dev mode
        // where the allowlist contains "*". Browsers refuse to
        // combine `Access-Control-Allow-Origin: *` with
        // `Access-Control-Allow-Credentials: true`, so the literal
        // "*" path silently breaks every credentialed request
        // (db.useQuery with cookie-auth, /api/auth/me on prod-style
        // setups, every request the SyncEngine makes). Reflecting
        // the origin keeps credentials working and stays equally
        // permissive — `is_localhost_origin` already covers every
        // dev origin we care about.
        let wildcard = cors_allowlist.iter().any(|o| o == "*");
        match &req_origin_header {
            Some(o)
                if pylon_auth::is_localhost_origin(o)
                        || cors_allowlist.iter().any(|a| a == o)
                        // Platform (tenant) custom domains — reflected (with
                        // credentials) when the control plane lists the host as
                        // a ready tenant domain for this project. Exact-host
                        // match only; empty on self-host.
                        || crate::tenant_hosts::is_trusted_origin(o) =>
            {
                o.clone()
            }
            Some(_) if wildcard => "*".to_string(),
            Some(o) => {
                tracing::warn!(
                    "[cors] gate rejected origin {o:?} — add to \
                         manifest.auth.trustedOrigins or PYLON_CORS_ORIGIN"
                );
                cors_allowlist
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "null".to_string())
            }
            None if wildcard => "*".to_string(),
            None => cors_allowlist
                .first()
                .cloned()
                .unwrap_or_else(|| "null".to_string()),
        }
    };
    // Credentials can ride only when the response Origin is a
    // concrete value, never literal "*". The boot-time
    // `allow_credentials` flag captured "no `*` in the static
    // allowlist"; with the dev-mode origin reflection above we also
    // need to allow credentials whenever the per-request resolved
    // `cors_origin` isn't `*`.
    let allow_credentials = ctx.base_allow_credentials || cors_origin != "*";
    // Dev shortcuts (session mint, dev codes, the OAuth email shortcut,
    // open /admin) give full control of the app, so they go only to a
    // caller on this machine: loopback TCP peer AND a loopback Host
    // header. A request from the LAN, through a tunnel, or via DNS
    // rebinding is served as production. See `crate::dev_access`.
    let dev_shortcuts = is_dev && crate::dev_access::request_shortcuts_allowed(&request);
    // Dev mode keeps /admin/* + /metrics open for local convenience — but
    // ONLY when no operator token is configured (see
    // `dev_admin_endpoints_open`).
    let dev_metrics_token = std::env::var("PYLON_METRICS_TOKEN").ok();
    let dev_admin_open = dev_admin_endpoints_open(
        dev_shortcuts,
        admin_token.as_deref(),
        dev_metrics_token.as_deref(),
    );

    let method = request.method().clone();
    let url = request.url().to_string();

    // Per-request access log — visibility into what's hitting the
    // server, mirroring Next.js's `GET /login 200 in 27ms` style.
    // Suppress for noisy paths (/health, /metrics, the log-tail
    // endpoint) so dev-mode logs don't drown in proxy/scrape/
    // dashboard-poll traffic. The log-tail endpoint specifically
    // would echo itself into the very ring it serves, doubling
    // every entry. Status + duration get logged separately by
    // `metrics.record_request` so we don't need to thread them
    // through every response branch.
    //
    // Per-request peer IP keeps it useful for debugging
    // multi-origin setups (CSRF rejections, rate-limit hits) —
    // resolve_client_ip already honors PYLON_TRUST_PROXY_HOPS so
    // this matches what the rest of the server sees.
    let request_peer_ip = resolve_client_ip(&request, trust_proxy_hops);
    let request_started_at = std::time::Instant::now();
    let is_noisy = url == "/health"
        || url == "/health/deep"
        || url == "/health/ready"
        || url == "/metrics"
        || url.starts_with("/admin/logs/tail");
    if !is_noisy {
        tracing::info!(
            "→ {} {} from {}",
            method.as_str(),
            crate::metrics::request_log_path(&url),
            request_peer_ip
        );
        // Stash for the response log (`record_request` reads this
        // thread-local to emit method/url/status/duration in one
        // line, like Next.js's `GET /login 200 in 27ms`).
        crate::metrics::set_current_request(&url, request_started_at);
        // Mark Studio's own requests now. Some admin endpoints answer
        // before the caller is resolved below, and the request log and
        // Metrics leave Studio requests out of the app's numbers.
        crate::metrics::set_current_request_studio(is_studio_request(
            &url,
            request
                .headers()
                .iter()
                .any(|h| h.field.as_str().eq_ignore_ascii_case(STUDIO_HEADER)),
        ));
    }

    RequestMeta {
        method,
        url,
        req_origin_header,
        cors_origin,
        allow_credentials,
        dev_shortcuts,
        dev_admin_open,
        dispatch_peer_ip,
        dispatch_peer_ip_str,
        shard_forwarded_ip,
    }
}

fn run_middleware_and_auth(
    ctx: &ServerContext,
    meta: &RequestMeta,
    mut request: crate::http_transport::Request,
) -> Option<(crate::http_transport::Request, AuthedRequest)> {
    let runtime = &ctx.runtime;
    let mt = &ctx.metrics;
    let metrics = &ctx.metrics;
    let account_store = &ctx.account_store;
    let og = &ctx.orgs;
    let td = &ctx.trusted_devices;
    let cookie_config = &ctx.cookie_config;
    let ws_auth = &ctx.ws_auth;
    let rate_limiter = &ctx.rate_limiter;
    let csrf = &ctx.csrf;
    let frontend_config = &ctx.frontend_config;
    let is_dev = ctx.is_dev;
    let trust_proxy_hops = ctx.trust_proxy_hops;
    let method = meta.method.clone();
    let url = &meta.url;
    let cors_origin = &meta.cors_origin;

    // --- Rate limiting: check per-IP request count ---
    // peer_ip honors PYLON_TRUST_PROXY_HOPS so a deploy behind a
    // load balancer (Fly, nginx, CloudFront) gets per-client
    // limiting instead of putting every request through one
    // bucket keyed by the proxy's IP.
    let peer_ip = resolve_client_ip(&request, trust_proxy_hops);

    // OPTIONS preflights are browser infrastructure, not user intent.
    // Rate-limiting them makes a normal page effectively halve its
    // budget (preflight + real request per call) and returns a 429
    // that the browser can't interpret as a valid CORS response —
    // the user-visible symptom is "Failed to fetch" on login. Skip.
    let is_preflight = matches!(method, Method::Options);
    // Static files (client build chunks, `public/`, the offline app's
    // worker and manifest) are not API requests. One page load fetches
    // dozens of chunks, so counting them 429'd the page's own scripts
    // after a burst of about 50. Serving a file costs no more than
    // counting it.
    let is_static_asset = matches!(method, Method::Get | Method::Head)
        && frontend_config.is_active()
        && crate::frontend::is_static_asset_request(&frontend_config, &url);
    if !is_preflight && !is_static_asset {
        if let Err(retry_after) = rate_limiter.check(&peer_ip) {
            // Browser navigation (Accept: text/html) → friendly HTML page,
            // not the raw API JSON envelope. API/fetch callers still get
            // JSON. The HTML is the framework default; an app can ship
            // app/rate-limit.tsx to override the styling.
            if crate::frontend::request_prefers_html(&request) {
                let response = with_security_headers(crate::frontend::rate_limited_html_response(
                    retry_after,
                    &cors_origin,
                ));
                let _ = request.respond(response);
                mt.record_request(method.as_str(), 429);
                return None;
            }
            let err_body = json_error(
                "RATE_LIMITED",
                &format!("Too many requests. Retry after {retry_after} seconds."),
            );
            let response = with_security_headers(
                Response::from_string(&err_body)
                    .with_status_code(429u16)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                    .with_header(
                        Header::from_bytes(
                            "Access-Control-Allow-Origin",
                            cors_origin.as_bytes().to_vec(),
                        )
                        .unwrap(),
                    )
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
                    )
                    .with_header(
                        Header::from_bytes(
                            "Retry-After",
                            retry_after.to_string().as_bytes().to_vec(),
                        )
                        .unwrap(),
                    ),
            );
            let _ = request.respond(response);
            mt.record_request(method.as_str(), 429);
            return None;
        }
    } // end: if !is_preflight

    // --- CSRF check on state-changing requests ---
    //
    // Runs after rate-limiting and ABOVE `try_handle`: `route.ts`
    // form/method handlers (#276) are dispatched inside `try_handle` for
    // non-GET methods and WRITE to the DB, so the Origin/Referer gate MUST
    // clear before they run — otherwise a cross-site POST to a form route
    // bypasses CSRF entirely. GET/HEAD SPA assets are unaffected (safe
    // methods skip the check below). Auth is still resolved further down.
    //
    // Browsers forbid cross-origin POST/PATCH/PUT/DELETE unless CORS
    // allows it, but an attacker controlling another origin can still
    // ship credentials-bearing requests if the server is permissive.
    // The CSRF plugin validates Origin (then Referer) against an explicit
    // allowlist — this is the check that was missing because the Plugin
    // trait's `on_request` hook has no access to headers.
    //
    // The Authorization header carries bearer tokens, so CSRF mostly
    // matters for cookie-based sessions — but we enforce globally: a
    // request that misses Origin/Referer on a state-changing method is
    // rejected, which is the safer default.
    {
        let method_str = method.as_str();
        let is_bearer = request.headers().iter().any(|h| {
            (h.field.as_str() == "Authorization" || h.field.as_str() == "authorization")
                && h.value.as_str().starts_with("Bearer ")
        });
        // Bearer-authenticated requests are not CSRF-vulnerable in the
        // classic sense — browsers don't auto-attach bearer tokens. Skip
        // the check for them so server-to-server API callers keep working
        // without needing Origin headers.
        // Form routes resolve identity from cookies. They do not validate
        // the bearer header before dispatch, so it cannot exempt them.
        let is_form_route = is_bearer
            && frontend_config.is_active()
            && crate::frontend::match_form_route(&url, &frontend_config.ssr_routes).is_some();
        if (!is_bearer || is_form_route)
            && !matches!(method, Method::Get | Method::Head | Method::Options)
        {
            if let Err(err) = csrf_check(&request, &csrf, is_dev) {
                let body = json_error(&err.code, &err.message);
                let response = with_security_headers(
                    Response::from_string(&body)
                        .with_status_code(err.status)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        )
                        .with_header(
                            Header::from_bytes(
                                "Access-Control-Allow-Origin",
                                cors_origin.as_bytes().to_vec(),
                            )
                            .unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request(method_str, err.status);
                return None;
            }
        }
    }

    // --- SPA / form-route serving (unified full-stack) ---
    //
    // The handler is self-contained — it consumes `request` on success or
    // hands it back (`Err(request)`) when the URL is API-bound so existing
    // routing continues unchanged. SPA assets are public-by-design (anyone
    // hitting the URL can fetch them — the SPA's own code proves identity
    // once the bundle runs); state-changing form routes already cleared the
    // CSRF gate above.
    if frontend_config.is_active() {
        let method_str_for_metric = method.as_str().to_string();
        // Clear a status that an earlier request on this thread left.
        let _ = crate::metrics::take_response_status();
        match crate::frontend::try_handle(&frontend_config, request, &cors_origin) {
            Ok(()) => {
                // The frontend module stores the status of the response
                // it sent. A response written straight to the socket (the
                // dev reload stream) stores none and counts as 200.
                let status = crate::metrics::take_response_status().unwrap_or(200);
                metrics.record_request(&method_str_for_metric, status);
                return None;
            }
            Err(returned) => {
                request = returned;
            }
        }
    }

    // Extract auth token + auth context EARLY so every fast path (upload,
    // shard SSE, fn streaming, AI streaming) can enforce auth the same
    // way the router does.
    //
    // Two transports for the same opaque session token:
    //   1. `Authorization: Bearer <token>` — CLI, mobile, server-to-server
    //   2. `Cookie: <name>=<token>` — browsers (HttpOnly, XSS can't read)
    // Resolved by the same rules as every other transport (see
    // `crate::request_auth`); the cookie is trusted when the request
    // passes the CSRF check.
    //
    // Studio's own requests (its pages, the admin API, and API calls the
    // Studio page marks) read the operator cookie first; every other
    // request reads only the app's session cookie. On the app's surface an
    // operator session is no one: it must not reach app functions or auth
    // routes as a user (or, lifted, as an admin).
    let studio_request = is_studio_request(
        &url,
        request
            .headers()
            .iter()
            .any(|h| h.field.as_str().eq_ignore_ascii_case(STUDIO_HEADER)),
    );
    let studio_cookie = studio_cookie_name(&cookie_config);
    let cookie_names: Vec<&str> = if studio_request {
        vec![studio_cookie.as_str(), cookie_config.name.as_str()]
    } else {
        vec![cookie_config.name.as_str()]
    };
    let credentials = crate::request_auth::Credentials::from_headers(
        request
            .headers()
            .iter()
            .map(|h| (h.field.as_str(), h.value.as_str())),
        &cookie_names,
    );
    let surface = if studio_request {
        crate::request_auth::Surface::Studio
    } else {
        crate::request_auth::Surface::App
    };
    let identity = ws_auth.identify(&credentials, surface, || {
        csrf_check(&request, &csrf, is_dev).is_ok()
    });
    let identity = match identity {
        Ok(identity) => identity,
        Err("JWT_MISCONFIGURED") => {
            // Without PYLON_JWT_ISSUER, a token minted with the same
            // HS256 secret for ANY issuer would verify. Reject just this
            // request; the operator sees the misconfig in the warn log
            // and in the failed requests.
            tracing::warn!(
                "[auth] PYLON_JWT_SECRET set but PYLON_JWT_ISSUER missing — \
                     refusing JWT verify (set both to enable JWT sessions)"
            );
            let body = json_error(
                "JWT_MISCONFIGURED",
                "JWT auth requires both PYLON_JWT_SECRET and PYLON_JWT_ISSUER",
            );
            let response = with_security_headers(
                Response::from_string(&body)
                    .with_status_code(503u16)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
            let _ = request.respond(response);
            mt.record_request(method.as_str(), 503);
            return None;
        }
        Err(reason) => {
            let body = format!(
                r#"{{"error":{{"code":"{reason}","message":"Bearer token is malformed, expired, or revoked"}}}}"#
            );
            let resp = crate::http_transport::Response::from_string(body)
                .with_status_code(401)
                .with_header(
                    "Content-Type: application/json"
                        .parse::<crate::http_transport::Header>()
                        .unwrap(),
                );
            let _ = request.respond(resp);
            return None;
        }
    };
    // The token the identity came from. The router uses it for the
    // routes that act on the session itself (logout, refresh, select-org).
    let auth_token: Option<String> = identity.token;
    let bearer_rejected = identity.explicit_rejected;
    let mut auth_ctx = identity.ctx;

    // Wave-7 E: trusted-device cookie. Read `pylon_trusted_device=<token>`,
    // resolve it, and if the record's user_id matches the current
    // session's user_id stamp `auth_ctx.is_trusted_device = true`. App
    // code uses this to skip the TOTP step for repeat sign-ins from
    // the same browser. Bound to the user — a stale cookie left from
    // a previous account on the same browser quietly degrades to
    // untrusted (we don't actively reject, just don't trust).
    if let Some(uid) = auth_ctx.user_id.as_deref() {
        let trust_token: Option<String> = request
            .headers()
            .iter()
            .find(|h| h.field.as_str() == "Cookie" || h.field.as_str() == "cookie")
            .and_then(|h| {
                pylon_auth::extract_session_cookie(
                    h.value.as_str(),
                    pylon_auth::trusted_device::TRUST_COOKIE_NAME,
                )
            });
        if let Some(token) = trust_token {
            if let Some(record) = td.find(&token) {
                if record.user_id == uid {
                    auth_ctx.is_trusted_device = true;
                }
            }
        }
    }
    // Per-user admin resolution. Shared with the SSR/frontend auth resolver
    // (`crate::frontend::resolve_request_auth`) via `lift_admin` so both
    // paths resolve `is_admin` identically — see the helper's doc for the
    // two designation paths + the API-key exclusion.
    lift_admin(&runtime, &mut auth_ctx);
    // Operators own no row in the app's User entity, so lift_admin can't
    // see them. Same ordering rationale: before org-role enrichment.
    lift_operator(&account_store, &mut auth_ctx);

    // Multi-tenant role resolution. Surface the caller's role in their
    // active org as `auth_ctx.roles` (see the helper's doc comment for why
    // the session store can't do this itself). Without it, `auth.roles`
    // stays empty for org members and every role gate is dead — including
    // hiding the invite UI from the org's own owner.
    pylon_auth::org::enrich_active_org_role(&og, &mut auth_ctx);
    let auth_ctx = auth_ctx;
    crate::metrics::set_current_request_caller(auth_ctx.user_id.as_deref(), studio_request);

    Some((
        request,
        AuthedRequest {
            peer_ip,
            surface,
            auth_token,
            bearer_rejected,
            auth_ctx,
        },
    ))
}

fn read_request_body(
    ctx: &ServerContext,
    meta: &RequestMeta,
    mut request: crate::http_transport::Request,
) -> Option<(crate::http_transport::Request, String)> {
    let mt = &ctx.metrics;
    let method = meta.method.clone();
    let cors_origin = &meta.cors_origin;

    // Read body before routing (request is consumed by respond).
    // Skip for methods that cannot have a body.
    //
    // Size enforcement runs in TWO layers so a malicious client can't
    // stream 10 GiB into memory before we reject it:
    //   1. Content-Length header is compared to MAX_BODY_SIZE up front.
    //   2. The actual read uses `.take(MAX_BODY_SIZE + 1)` so a lying
    //      or chunked stream is capped at MAX + 1 bytes; if we read that
    //      many, we reject.
    //
    // Default 10 MB; PYLON_HTTP_BODY_MAX_BYTES raises it for
    // deployments that legitimately take large request bodies (the
    // canonical case: a control plane accepting CLI source uploads,
    // where the tarball rides base64-inside-JSON at ~1.37x its size).
    // It stays a hard bound either way — just a configurable one.
    static BODY_MAX: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let max_body_size: usize = *BODY_MAX.get_or_init(|| {
        std::env::var("PYLON_HTTP_BODY_MAX_BYTES")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|v| *v >= 1024)
            .unwrap_or(10 * 1024 * 1024)
    });

    if let Some(declared) = request.body_length() {
        if declared > max_body_size {
            let err_body = json_error(
                "PAYLOAD_TOO_LARGE",
                &format!("Content-Length {declared} exceeds max of {max_body_size}"),
            );
            let response = with_security_headers(
                Response::from_string(&err_body)
                    .with_status_code(413u16)
                    .with_header(
                        Header::from_bytes(
                            "Access-Control-Allow-Origin",
                            cors_origin.as_bytes().to_vec(),
                        )
                        .unwrap(),
                    ),
            );
            let _ = request.respond(response);
            mt.record_request(method.as_str(), 413);
            return None;
        }
    }

    let mut raw_body = Vec::new();
    if !matches!(
        method,
        Method::Get | Method::Head | Method::Options | Method::Delete
    ) {
        use std::io::Read;
        let mut limited = request.as_reader().take((max_body_size as u64) + 1);
        if let Err(err) = limited.read_to_end(&mut raw_body) {
            let (status, code, msg) = if err.kind() == std::io::ErrorKind::TimedOut {
                (408u16, "REQUEST_TIMEOUT", "Request body read timed out")
            } else {
                (400u16, "INVALID_BODY", "Incomplete request body")
            };
            let err_body = json_error(code, msg);
            let response = with_security_headers(
                Response::from_string(&err_body)
                    .with_status_code(status)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                    .with_header(
                        Header::from_bytes(
                            "Access-Control-Allow-Origin",
                            cors_origin.as_bytes().to_vec(),
                        )
                        .unwrap(),
                    ),
            );
            let _ = request.respond(response);
            mt.record_request(method.as_str(), status);
            return None;
        }
    }
    // Stamp bytes_in for the shipper's per-request rollup. The
    // central dispatch loop is the only path that reads the body,
    // so this is the single right place to capture its size.
    crate::metrics::set_current_request_bytes(raw_body.len());

    // Check the byte cap BEFORE decoding UTF-8 so a valid UTF-8 payload whose
    // `max_body_size + 1` slice cuts mid-codepoint returns 413, not 400.
    if raw_body.len() > max_body_size {
        let err_body = json_error(
            "PAYLOAD_TOO_LARGE",
            &format!(
                "Request body exceeds maximum size of {} bytes",
                max_body_size,
            ),
        );
        let response = with_security_headers(
            Response::from_string(&err_body)
                .with_status_code(413u16)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                .with_header(
                    Header::from_bytes(
                        "Access-Control-Allow-Origin",
                        cors_origin.as_bytes().to_vec(),
                    )
                    .unwrap(),
                ),
        );
        let _ = request.respond(response);
        mt.record_request(method.as_str(), 413);
        return None;
    }

    let body = match String::from_utf8(raw_body) {
        Ok(s) => s,
        Err(_) => {
            let err_body = json_error("INVALID_BODY", "Request body is not valid UTF-8");
            let response = with_security_headers(
                Response::from_string(&err_body)
                    .with_status_code(400u16)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                    .with_header(
                        Header::from_bytes(
                            "Access-Control-Allow-Origin",
                            cors_origin.as_bytes().to_vec(),
                        )
                        .unwrap(),
                    ),
            );
            let _ = request.respond(response);
            mt.record_request(method.as_str(), 400);
            return None;
        }
    };

    // (auth_token + auth_ctx were resolved above, before the fast paths.)

    Some((request, body))
}
