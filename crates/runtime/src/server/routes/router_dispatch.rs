//! Dev test-reset endpoint, Studio UI/login/ticket routes, and fallback `pylon_router::route` dispatch.

use std::sync::Arc;

use crate::http_transport::{Header, Method, Response};
use pylon_http::HttpMethod;

use crate::datastore::{
    CacheAdapter, EmailAdapter, PluginHooksAdapter, PubSubAdapter, RuntimeOpenApiGenerator,
    ShardOpsAdapter,
};
use crate::server::context::{AuthedRequest, RequestMeta, ServerContext};
use crate::server::*;

pub(super) fn try_handle_test_reset(
    ctx: &ServerContext,
    meta: &RequestMeta,
    authed: &AuthedRequest,
    request: crate::http_transport::Request,
) -> Option<crate::http_transport::Request> {
    let rt = &ctx.runtime;
    let mt = &ctx.metrics;
    let aud = &ctx.audit;
    let retention = &ctx.retention;
    let method = meta.method.clone();
    let url = &meta.url;
    let cors_origin = &meta.cors_origin;
    let dev_shortcuts = meta.dev_shortcuts;
    let peer_ip = &authed.peer_ip;
    let auth_ctx = &authed.auth_ctx;

    // --- Test-reset endpoint — in-memory + dev mode + localhost only ---
    //
    // `pylon test` sets PYLON_IN_MEMORY=1 + PYLON_DEV_MODE=true.
    // The TS helper `resetDb()` posts here between `test(...)` blocks
    // to isolate cases. Gates:
    //   1. dev mode (production refuses outright)
    //   2. in-memory DB (belt-and-braces against accidental file wipes)
    //   3. peer IP is loopback (a dev laptop often has localhost:4321
    //      reachable; without this, a browser visiting a malicious
    //      site could cross-site-POST a reset via a bare form —
    //      blind CSRF that doesn't care about the response)
    //
    // Positioned AFTER the rate limiter and CSRF check on purpose so
    // those middlewares apply — the earlier placement skipped both.
    if url == "/api/__test__/reset" && method == Method::Post {
        let is_loopback = peer_ip == "127.0.0.1"
            || peer_ip == "::1"
            || peer_ip.starts_with("127.")
            || peer_ip == "localhost";
        // `dev_shortcuts` also requires a loopback Host and a localhost
        // (or absent) Origin, so a DNS-rebinding page can't reset it.
        if !dev_shortcuts || !rt.is_in_memory() || !is_loopback {
            let body = json_error(
                "RESET_REFUSED",
                "reset endpoint is only available in dev mode + in-memory DB + from loopback",
            );
            let response = with_security_headers(
                Response::from_string(&body)
                    .with_status_code(403u16)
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
            mt.record_request("POST", 403);
            return None;
        }
        let (status, body) = match rt.reset_for_tests() {
            Ok(()) => (200u16, "{\"reset\":true}".to_string()),
            Err(e) => (500u16, json_error(&e.code, &e.message)),
        };
        let response = with_security_headers(
            Response::from_string(&body)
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
        mt.record_request("POST", status);
        return None;
    }

    // Run a retention sweep now. Global admin only.
    if url == "/api/admin/retention/run" {
        let (status, body) = if let Some(err) = require_unscoped_admin(&auth_ctx) {
            err
        } else if method != Method::Post {
            (405, json_error("METHOD_NOT_ALLOWED", "POST only"))
        } else if let Some(ret) = &retention {
            let (writer, rules) = ret.as_ref();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            match crate::retention::sweep(writer, &aud, rules, now) {
                Ok(report) => (
                    200,
                    serde_json::to_string(&report).unwrap_or_else(|_| "{}".into()),
                ),
                Err(e) => (500, json_error(&e.code, &e.message)),
            }
        } else {
            (
                200,
                serde_json::to_string(&crate::retention::SweepReport::default())
                    .unwrap_or_else(|_| "{}".into()),
            )
        };
        let response = with_security_headers(
            Response::from_string(&body)
                .with_status_code(status)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap()),
        );
        let _ = request.respond(response);
        mt.record_request(method.as_str(), status);
        return None;
    }

    // Audit log for operators, across tenants. Global admin only.
    //   GET /api/admin/audit?tenant=&entity=&id=&actor=&action=&before=&limit=
    if url == "/api/admin/audit" || url.starts_with("/api/admin/audit?") {
        let (status, body) = if let Some(err) = require_unscoped_admin(&auth_ctx) {
            err
        } else if method != Method::Get {
            (405, json_error("METHOD_NOT_ALLOWED", "GET only"))
        } else {
            let params: std::collections::HashMap<String, String> = url
                .split_once('?')
                .map(|(_, q)| {
                    q.split('&')
                        .filter(|pair| !pair.is_empty())
                        .map(|pair| {
                            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                            (percent_decode_str(k), percent_decode_str(v))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let query = pylon_auth::audit::AuditQuery {
                tenant_id: params.get("tenant").cloned(),
                actor_id: params.get("actor").cloned(),
                user_id: params.get("subject").cloned(),
                entity: params.get("entity").cloned(),
                entity_id: params.get("id").cloned(),
                action: params
                    .get("action")
                    .map(|a| crate::app_audit::stored_action(a)),
                before: params.get("before").and_then(|v| v.parse().ok()),
                before_id: params.get("beforeId").cloned(),
                limit: params
                    .get("limit")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(100),
            };
            match aud.find(&query) {
                Ok(events) => (
                    200,
                    serde_json::Value::Array(
                        events.iter().map(crate::app_audit::event_json).collect(),
                    )
                    .to_string(),
                ),
                Err(e) => (500, json_error("AUDIT_READ_FAILED", &e)),
            }
        };
        let response = with_security_headers(
            Response::from_string(&body)
                .with_status_code(status)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap()),
        );
        let _ = request.respond(response);
        mt.record_request(method.as_str(), status);
        return None;
    }

    // Field-encryption key status and on-demand rotation. Admin only.
    //   GET  /api/admin/encryption         → current + previous key ids
    //   POST /api/admin/encryption/rotate  → one re-encryption pass
    if url == "/api/admin/encryption" || url == "/api/admin/encryption/rotate" {
        let (status, body) = if let Some(err) = require_unscoped_admin(&auth_ctx) {
            err
        } else if url == "/api/admin/encryption" && method == Method::Get {
            match rt.encryption_key_for_test() {
                Some(key) => (
                    200,
                    serde_json::json!({
                        "configured": true,
                        "currentKeyId": key.current_key_id(),
                        "previousKeyIds": key.previous_key_ids(),
                    })
                    .to_string(),
                ),
                None => (200, serde_json::json!({ "configured": false }).to_string()),
            }
        } else if url == "/api/admin/encryption/rotate" && method == Method::Post {
            match rt.rotate_encrypted_fields(500) {
                Ok(report) => (
                    200,
                    serde_json::to_string(&report).unwrap_or_else(|_| "{}".into()),
                ),
                Err(e) => (500, json_error(&e.code, &e.message)),
            }
        } else {
            (
                405,
                json_error(
                    "METHOD_NOT_ALLOWED",
                    "GET /api/admin/encryption or POST .../rotate",
                ),
            )
        };
        let response = with_security_headers(
            Response::from_string(&body)
                .with_status_code(status)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap()),
        );
        let _ = request.respond(response);
        mt.record_request(method.as_str(), status);
        return None;
    }

    Some(request)
}

pub(super) fn handle_studio_and_router(
    ctx: &ServerContext,
    meta: &RequestMeta,
    authed: &AuthedRequest,
    body: &str,
    request: crate::http_transport::Request,
) {
    let dispatch_peer_ip_str = &meta.dispatch_peer_ip_str;
    let rt = &ctx.runtime;
    let file_ops = &ctx.file_ops;
    let ss = &ctx.session_store;
    let session_store = &ctx.session_store;
    let pe = &ctx.policy_engine;
    let cl = &ctx.change_log;
    let sm = &ctx.shared_manifest;
    let mc = &ctx.magic_codes;
    let pr = &ctx.plugin_reg;
    let rm = &ctx.room_mgr;
    let mt = &ctx.metrics;
    let os = &ctx.oauth_state;
    let sho = &ctx.session_handoff;
    let acc = &ctx.account_store;
    let account_store = &ctx.account_store;
    let ak = &ctx.api_keys;
    let og = &ctx.orgs;
    let ors = &ctx.org_resync;
    let sw = &ctx.siwe;
    let pcd = &ctx.phone_codes;
    let pks = &ctx.passkeys;
    let vrf = &ctx.verification;
    let aud = &ctx.audit;
    let td = &ctx.trusted_devices;
    let osso = &ctx.org_sso;
    let sml = &ctx.saml;
    let trusted_origins_ref = &ctx.trusted_origins;
    let ca = &ctx.cache;
    let ps = &ctx.pubsub_broker;
    let jq = &ctx.job_queue;
    let sc = &ctx.scheduler;
    let we = &ctx.workflow_engine;
    let fn_ops_ref = &ctx.fn_ops_maybe;
    let shards_ref = &ctx.shard_registry;
    let cookie_config = &ctx.cookie_config;
    let port = ctx.port;
    let method = meta.method.clone();
    let url = &meta.url;
    let cors_origin = &meta.cors_origin;
    let allow_credentials = meta.allow_credentials;
    let dev_shortcuts = meta.dev_shortcuts;
    let peer_ip = &authed.peer_ip;
    let auth_token = &authed.auth_token;
    let bearer_rejected = authed.bearer_rejected;
    let auth_ctx = &authed.auth_ctx;
    let host: Option<String> = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Host"))
        .map(|h| h.value.as_str().to_string());

    // Studio route (returns HTML, not JSON).
    //
    // Privileged admin UI: it renders the full schema and runs mutations
    // against the data browser. Access is a signed-in admin *user* — see
    // [`studio_access`]. There is no Studio-specific credential and no
    // Studio-specific login form; whoever the app already signed in is
    // who Studio sees.
    //
    // `/studio/logout` ends that session the same way the app's own
    // sign-out does — revoke the token server-side, clear the cookie —
    // so "sign out and try a different account" from the access-denied
    // page can't leave a live session behind on a shared machine.
    // Operator sign-in. This is a username/password form against the
    // framework-internal operator credentials (`pylon admin create`), NOT
    // the token paste it replaced — the thing typed here is the operator's
    // own password, never a shared secret.
    //
    // Ungated by design: it is the page an anonymous caller is *supposed*
    // to reach. It renders no app data, so there is nothing to leak.
    //
    // Apps that point `studio.config.ts -> loginUrl` at their own sign-in
    // never send anyone here; this is for deployments whose operators
    // aren't app users, which includes every API-only backend.
    // Consume a studio ticket and sign in. `pylon studio` opens this URL
    // after the control plane mints the ticket. A valid ticket mints an
    // operator session and redirects to /studio; a bad or expired one
    // redirects to the login page without saying why.
    if method == Method::Get && url.split('?').next() == Some("/studio/enter") {
        let ticket = url
            .split_once('?')
            .map(|(_, q)| q)
            .and_then(|q| {
                q.split('&')
                    .filter_map(|p| p.split_once('='))
                    .find(|(k, _)| *k == "ticket")
                    .map(|(_, v)| percent_decode_str(&v.replace('+', " ")))
            })
            .unwrap_or_default();
        match consume_studio_ticket(&ticket) {
            Some(user_id) => {
                let session = session_store.create_on(host.as_deref(), user_id, None);
                tracing::info!(target: "pylon::auth", "[studio] ticket sign-in");
                let response = studio_response(
                    Response::from_string("")
                        .with_status_code(303u16)
                        .with_header(Header::from_bytes("Location", "/studio").unwrap())
                        .with_header(
                            Header::from_bytes(
                                "Set-Cookie",
                                cookie_config.set_value_for(
                                    &studio_cookie_name(&cookie_config),
                                    &session.token,
                                    None,
                                ),
                            )
                            .unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("GET", 303);
            }
            None => {
                let response = studio_response(
                    Response::from_string("")
                        .with_status_code(303u16)
                        .with_header(Header::from_bytes("Location", "/studio/login").unwrap()),
                );
                let _ = request.respond(response);
                mt.record_request("GET", 303);
            }
        }
        return;
    }

    if url == "/studio/login" && method == Method::Get {
        // Already an admin? Nothing to do here.
        if studio_access(&rt, &account_store, &auth_ctx) == StudioAccess::Granted {
            let response = studio_response(
                Response::from_string("")
                    .with_status_code(303u16)
                    .with_header(Header::from_bytes("Location", "/studio").unwrap()),
            );
            let _ = request.respond(response);
            mt.record_request("GET", 303);
            return;
        }
        // Empty store means the form would be a dead end; the page says
        // how to create the first operator instead.
        let any_operators = !pylon_auth::operator::list(&account_store).is_empty();
        let response = studio_response(
            Response::from_string(studio_login_html(None, any_operators))
                .with_status_code(200u16)
                .with_header(
                    Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap(),
                ),
        );
        let _ = request.respond(response);
        mt.record_request("GET", 200);
        return;
    }
    if url == "/studio/login" && method == Method::Post {
        // `body` was already read by the central dispatch loop above — it
        // drains the reader for every non-GET method, so re-reading here
        // yields an empty string and every sign-in fails as "wrong
        // password". (The admin-token form this replaced sat below the same
        // line and had the same bug.)
        let field = |key: &str| -> String {
            body.split('&')
                .filter_map(|p| p.split_once('='))
                .find(|(k, _)| *k == key)
                .map(|(_, v)| percent_decode_str(&v.replace('+', " ")))
                .unwrap_or_default()
        };
        let username = field("username");
        let password = field("password");

        // Rate limit before touching the store. Argon2 is ~50ms by design,
        // so an unthrottled form is both a credential-guessing oracle and a
        // cheap way to saturate the thread pool.
        // Every attempt counts for the client address, and a wrong password
        // also counts for the operator.
        use pylon_auth::rate_limit::{self as limit, AuthRateLimiter};
        let limits = AuthRateLimiter::shared();
        let place = match limits.check(limit::AuthBucket::StudioLogin, &dispatch_peer_ip_str, None)
        {
            limit::RateLimitDecision::Deny { retry_after_secs } => Err(retry_after_secs),
            limit::RateLimitDecision::Allow => {
                let known = request
                    .headers()
                    .iter()
                    .filter(|h| h.field.as_str().eq_ignore_ascii_case("cookie"))
                    .find_map(|h| {
                        pylon_auth::extract_session_cookie(
                            h.value.as_str(),
                            pylon_auth::operator::KNOWN_BROWSER_COOKIE,
                        )
                    })
                    .and_then(|cookie| {
                        pylon_auth::operator::known_browser(&account_store, &username, &cookie)
                    });
                limits
                    .reserve_password(limit::PasswordAttempt {
                        form: limit::PasswordForm::Studio,
                        ip: &dispatch_peer_ip_str,
                        account: &username,
                        known_browser: known.as_deref(),
                    })
                    .map_err(|full| {
                        tracing::warn!(
                            "[studio] too many wrong passwords for one operator; {} raises the limit",
                            full.setting
                        );
                        full.retry_after_secs
                    })
            }
        };
        if let Err(retry_after_secs) = place {
            let response = studio_response(
                Response::from_string(studio_login_html(
                    Some(&format!(
                        "Too many sign-in attempts. Try again in {}.",
                        match retry_after_secs.div_ceil(60) {
                            1 => "1 minute".to_string(),
                            minutes => format!("{minutes} minutes"),
                        }
                    )),
                    true,
                ))
                .with_status_code(429u16)
                .with_header(
                    Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap(),
                )
                .with_header(
                    Header::from_bytes("Retry-After", retry_after_secs.to_string()).unwrap(),
                ),
            );
            let _ = request.respond(response);
            mt.record_request("POST", 429);
            return;
        }

        match pylon_auth::operator::verify(&account_store, &username, &password) {
            Some(op) => {
                // The place of a correct password is given back.
                drop(place);
                let session = session_store.create_on(host.as_deref(), op.user_id.clone(), None);
                tracing::info!(
                    target: "pylon::auth",
                    "[studio] operator {} signed in", op.username
                );
                let mut response = studio_response(
                    Response::from_string("")
                        .with_status_code(303u16)
                        .with_header(Header::from_bytes("Location", "/studio").unwrap())
                        .with_header(
                            Header::from_bytes(
                                "Set-Cookie",
                                cookie_config.set_value_for(
                                    &studio_cookie_name(&cookie_config),
                                    &session.token,
                                    None,
                                ),
                            )
                            .unwrap(),
                        ),
                );
                if let Some(value) =
                    pylon_auth::operator::mark_browser(&account_store, &op.username)
                {
                    let cookie = cookie_config.set_value_for(
                        pylon_auth::operator::KNOWN_BROWSER_COOKIE,
                        &value,
                        Some(pylon_auth::known_browser::LIFETIME_SECS),
                    );
                    response.add_header(Header::from_bytes("Set-Cookie", cookie).unwrap());
                }
                let _ = request.respond(response);
                mt.record_request("POST", 303);
            }
            None => {
                if let Ok(place) = place {
                    place.keep();
                }
                // One message for both "no such operator" and "wrong
                // password" — `verify` already equalizes the timing, and a
                // distinct message would hand back what the timing doesn't.
                let response = studio_response(
                    Response::from_string(studio_login_html(
                        Some("Incorrect username or password."),
                        true,
                    ))
                    .with_status_code(401u16)
                    .with_header(
                        Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap(),
                    ),
                );
                let _ = request.respond(response);
                mt.record_request("POST", 401);
            }
        }
        return;
    }
    if url == "/studio/logout" && method == Method::Get {
        // A link on another site can open this page. Only the form on it
        // ends the session.
        let response = studio_response(
            Response::from_string(studio_logout_html())
                .with_status_code(200u16)
                .with_header(
                    Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap(),
                ),
        );
        let _ = request.respond(response);
        mt.record_request("GET", 200);
        return;
    }
    if url == "/studio/logout" && method == Method::Post {
        let cookies = request
            .headers()
            .iter()
            .find(|h| h.field.as_str() == "Cookie" || h.field.as_str() == "cookie")
            .map(|h| h.value.as_str().to_string())
            .unwrap_or_default();
        let studio_name = studio_cookie_name(&cookie_config);
        // An operator's Studio cookie ends by itself, leaving any app
        // session alone. An app admin who opened Studio with the app's
        // session signs out of that session, as before.
        let app_token = pylon_auth::extract_session_cookie(&cookies, &cookie_config.name);
        let mut cleared: Vec<String> = Vec::new();
        match pylon_auth::extract_session_cookie(&cookies, &studio_name) {
            Some(token) => {
                session_store.revoke(&token);
                cleared.push(cookie_config.clear_value_for(&studio_name));
                // An operator session an older version put in the app
                // cookie would sign the operator back in to Studio; end
                // it too. A real app user's session stays.
                if let Some(app) = app_token.as_deref() {
                    let is_operator = session_store.get(app).is_some_and(|s| {
                        pylon_auth::operator::is_operator_user_id(&s.user_id)
                            && pylon_auth::operator::find_by_user_id(&account_store, &s.user_id)
                                .is_some()
                    });
                    if is_operator {
                        session_store.revoke(app);
                        cleared.push(cookie_config.clear_value());
                    }
                }
            }
            None => {
                if let Some(token) = app_token.as_deref() {
                    session_store.revoke(token);
                }
                cleared.push(cookie_config.clear_value());
            }
        }
        let target = rt
            .studio_config()
            .login_url
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/studio".to_string());
        let response = Response::from_string("")
            .with_status_code(303u16)
            .with_header(Header::from_bytes("Location", target.as_bytes().to_vec()).unwrap());
        let response = cleared.into_iter().fold(response, |r, c| {
            r.with_header(Header::from_bytes("Set-Cookie", c).unwrap())
        });
        let response = studio_response(response);
        let _ = request.respond(response);
        mt.record_request("POST", 303);
        return;
    }

    // HEAD /studio: respond 200 with empty body. Health checks
    // (Fly probes, uptime monitors, Vercel rewrite warmups) commonly
    // probe with HEAD; without this they get 404 and the dashboard
    // metrics show a phantom error rate. Skipping the full studio
    // HTML generation keeps the probe path cheap, and per RFC 7231
    // a HEAD response MUST omit the body anyway.
    if (url == "/studio" || url == "/studio/") && method == Method::Head {
        let response = studio_response(
            Response::from_string("")
                .with_status_code(200u16)
                .with_header(
                    Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap(),
                ),
        );
        let _ = request.respond(response);
        mt.record_request("HEAD", 200);
        return;
    }

    let (status, response_body, content_type, is_studio, extra_headers): (
        u16,
        String,
        std::borrow::Cow<'static, str>,
        bool,
        Vec<(String, String)>,
    ) = if is_studio_shell_path(&url) && method == Method::Get {
        // Studio gate — see [`studio_access`] for what qualifies. The
        // bundle ships the full manifest (every entity, field, function
        // and policy name) at build time, so serving it to anyone but an
        // admin leaks the whole data-model shape before a single API call.
        //
        //   Granted   → serve the HTML.
        //   NotAdmin  → a static "access denied" page. They already have a
        //               working session; bouncing them to login is a loop.
        //   Anonymous → send them to the app's own login page when
        //               `studio.config.ts -> loginUrl` names one, so the
        //               session cookie they come back with lifts them via
        //               `auth.user.adminField`. Otherwise explain how to
        //               designate an admin — there is no built-in login
        //               page to fall back to.
        match studio_access(&rt, &account_store, &auth_ctx) {
            StudioAccess::Granted => {}
            StudioAccess::NotAdmin => {
                let html = studio_no_access_html();
                let response = studio_response(
                    Response::from_string(html)
                        .with_status_code(403u16)
                        .with_header(
                            Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("GET", 403);
                return;
            }
            StudioAccess::Anonymous => {
                let target = rt
                    .studio_config()
                    .login_url
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        // Append ?next=/studio so the host app can bounce
                        // back. Keep it dumb — no query parsing, because
                        // most app login URLs don't already carry a query.
                        let sep = if s.contains('?') { '&' } else { '?' };
                        format!("{s}{sep}next=/studio")
                    });
                // No app login page configured? Send them to the operator
                // form, which is the path that works on a deployment whose
                // operators aren't app users.
                let target = target.unwrap_or_else(|| "/studio/login".to_string());
                let response = studio_response(
                    Response::from_string("")
                        .with_status_code(303u16)
                        .with_header(
                            Header::from_bytes("Location", target.as_bytes().to_vec()).unwrap(),
                        ),
                );
                let status = response.status_code().0;
                let _ = request.respond(response);
                mt.record_request("GET", status);
                return;
            }
        }

        // Derive the public base URL from the request's headers.
        // Prefer X-Forwarded-Host over Host because reverse proxies
        // (Vercel external rewrites, Cloudflare Workers, ALBs) may
        // pass the upstream host in Host while preserving the
        // original public host in X-Forwarded-Host. Without this,
        // a Pylon backend behind cloud.example.com → api.example.com
        // serves the studio bundle wired to api.example.com — the
        // browser then makes cross-origin fetches that get killed
        // by CSP AND drop the user's same-origin session cookie.
        // Same fix logic for the scheme.
        let mut x_fwd_host: Option<String> = None;
        let mut req_host: Option<String> = None;
        let mut x_fwd_proto: Option<String> = None;
        for h in request.headers().iter() {
            if h.field.equiv("X-Forwarded-Host") {
                x_fwd_host = Some(h.value.as_str().to_string());
            } else if h.field.equiv("Host") {
                req_host = Some(h.value.as_str().to_string());
            } else if h.field.equiv("X-Forwarded-Proto") {
                x_fwd_proto = Some(h.value.as_str().to_string());
            }
        }
        let host = x_fwd_host
            .or(req_host)
            .unwrap_or_else(|| format!("localhost:{port}"));
        let scheme = x_fwd_proto.unwrap_or_else(|| {
            if pylon_router::public_url::is_loopback_host(&host.to_ascii_lowercase()) {
                "http".to_string()
            } else {
                "https".to_string()
            }
        });
        let base = format!("{scheme}://{host}");
        let studio_cfg = rt.studio_config();
        let html = pylon_studio_api::generate_studio_html(rt.manifest(), &studio_cfg, &base);
        (
            200u16,
            html,
            "text/html".into(),
            true,
            Vec::<(String, String)>::new(),
        )
    } else if let Some(source) = url
        .split('?')
        .next()
        .and_then(|path| path.strip_prefix(pylon_studio_api::STUDIO_MODULES_PATH))
        .filter(|_| method == Method::Get)
        .and_then(pylon_studio_api::studio_module)
    {
        // A shared-module shim for Studio extensions. It holds the export
        // names of React and no data, so it needs no session.
        (
            200u16,
            source.to_string(),
            "application/javascript".into(),
            true,
            Vec::<(String, String)>::new(),
        )
    } else if url == "/studio/extensions.js" && method == Method::Get {
        // Bundled `studio.entry.tsx` — produced by the CLI's
        // `bun build` pass. Same gate as /studio itself: the bundle
        // carries custom React components that introspect the live API
        // surface, so it is admin-only, and it is pointless to anyone the
        // shell was refused to anyway.
        if studio_access(&rt, &account_store, &auth_ctx) != StudioAccess::Granted {
            let body = json_error(
                "AUTH_REQUIRED",
                "/studio/extensions.js requires a signed-in admin user",
            );
            let response = studio_response(
                Response::from_string(&body)
                    .with_status_code(401u16)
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
            mt.record_request("GET", 401);
            return;
        }
        match rt.studio_entry_bytes() {
            Some(bytes) => {
                let body = String::from_utf8_lossy(&bytes).to_string();
                (
                    200u16,
                    body,
                    "application/javascript".into(),
                    true,
                    Vec::<(String, String)>::new(),
                )
            }
            None => (
                404u16,
                json_error(
                    "STUDIO_EXT_NOT_FOUND",
                    "No studio.entry.tsx bundle is configured for this project.",
                ),
                "application/json".into(),
                false,
                Vec::new(),
            ),
        }
    } else {
        // Run plugin middleware with per-request metadata so rate-limit
        // plugins can bucket by peer IP (not just user id) when the
        // caller is anonymous.
        let meta = pylon_plugin::RequestMeta {
            peer_ip: peer_ip.as_str(),
        };
        if let Err(e) = pr.run_on_request_with_meta(method.as_str(), &url, &auth_ctx, &meta) {
            (
                e.status,
                json_error(&e.code, &e.message),
                "application/json".into(),
                false,
                Vec::new(),
            )
        } else if let Some((s, b)) = pr.try_handle_route(method.as_str(), &url, &body, &auth_ctx) {
            // Plugin handled the route.
            (s, b, "application/json".into(), false, Vec::new())
        } else {
            let notifier = ctx.change_notifier.as_ref();
            let _ = &sm; // sm is plumbed through for future use; hubs own projection now
            let openapi_gen = RuntimeOpenApiGenerator {
                manifest: rt.manifest(),
            };
            let cache_adapter = CacheAdapter(Arc::clone(ca));
            let pubsub_adapter = PubSubAdapter(Arc::clone(ps));
            // Auth routes (magic codes / reset / invites) use the auth
            // email channel: PYLON_AUTH_EMAIL_* if set, else PYLON_EMAIL_*.
            // Kept distinct from the app's ctx.email (fn_email_adapter,
            // PYLON_EMAIL_* only) so a shared platform auth key can't be
            // reached by app code to send arbitrary mail.
            let email_adapter = EmailAdapter::for_auth();
            let fn_ops: Option<&dyn pylon_router::FnOps> =
                fn_ops_ref.as_deref().map(|f| f as &dyn pylon_router::FnOps);
            let shard_adapter = shards_ref.as_ref().map(|reg| ShardOpsAdapter {
                registry: Arc::clone(reg),
            });
            let shard_ops: Option<&dyn pylon_router::ShardOps> = shard_adapter
                .as_ref()
                .map(|a| a as &dyn pylon_router::ShardOps);
            let plugin_hooks = PluginHooksAdapter(Arc::clone(pr));
            // Snapshot request headers as (name, value) pairs for the
            // router to forward into webhook-invoked actions. Header
            // names are left as-sent; the router lowercases + merges
            // duplicates per RFC 7230 when constructing RequestInfo.
            let request_headers: Vec<(String, String)> = request
                .headers()
                .iter()
                .map(|h| (h.field.as_str().to_string(), h.value.as_str().to_string()))
                .collect();
            let utf8_headers = request.utf8_headers();
            let router_ctx = pylon_router::RouterContext {
                store: rt.as_ref(),
                session_store: &ss,
                magic_codes: &mc,
                oauth_state: &os,
                session_handoff: &sho,
                tenant_origin: crate::tenant_hosts::is_trusted_origin,
                account_store: &acc,
                api_keys: &ak,
                orgs: &og,
                org_resync: Some(&ors),
                siwe: &sw,
                phone_codes: &pcd,
                passkeys: &pks,
                verification: &vrf,
                audit: &aud,
                trusted_devices: td.as_ref(),
                org_sso: osso.as_ref(),
                saml: sml.as_ref(),
                policy_engine: &pe,
                change_log: &cl,
                notifier,
                rooms: rm.as_ref(),
                cache: &cache_adapter,
                pubsub: &pubsub_adapter,
                jobs: jq.as_ref(),
                scheduler: sc.as_ref(),
                workflows: we.as_ref(),
                files: file_ops.as_ref(),
                openapi: &openapi_gen,
                functions: fn_ops,
                email: &email_adapter,
                shards: shard_ops,
                plugin_hooks: &plugin_hooks,
                auth_ctx: &auth_ctx,
                trusted_origins: &trusted_origins_ref,
                is_dev: dev_shortcuts,
                request_headers: &request_headers,
                action_headers: utf8_headers.as_deref().unwrap_or(&request_headers),
                peer_ip: peer_ip.as_str(),
                cookie_config: cookie_config.as_ref(),
                response_headers: std::cell::RefCell::new(Vec::new()),
            };
            let http_method = HttpMethod::from_str(method.as_str());
            let (s, b, ct) =
                pylon_router::route(&router_ctx, http_method, &url, &body, auth_token.as_deref());
            let extra_headers = router_ctx.take_response_headers();
            (s, b, ct, false, extra_headers)
        }
    };

    // Stamp bytes_out for the shipper's per-request rollup. This is
    // the central path where every router response body becomes a
    // wire frame, so capturing the length here covers entity CRUD,
    // /api/fn/*, /api/sync/*, /api/auth/* — every JSON-shaped
    // response. The streaming/upload paths (/api/files/*, SSE) have
    // their own respond sites; they'll stay at 0 until separately
    // stamped, which is an acceptable known undercount for now.
    // Compress JSON and text bodies the client accepts (a sync pull
    // page is megabytes of JSON). Not /api/auth/*: those bodies carry
    // session tokens, and compressing a secret next to request-chosen
    // text is what BREACH-style attacks measure.
    let accept_encoding = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Accept-Encoding"))
        .map(|h| h.value.as_str().to_string());
    let compressed = if crate::compress::compressible_content_type(&content_type)
        && !url.starts_with("/api/auth/")
    {
        crate::compress::negotiate(accept_encoding.as_deref()).and_then(|encoding| {
            crate::compress::compress(response_body.as_bytes(), encoding)
                .map(|body| (encoding, body))
        })
    } else {
        None
    };
    let (wire_body, content_encoding) = match compressed {
        Some((encoding, body)) => (body, Some(encoding.header_value())),
        None => (response_body.into_bytes(), None),
    };
    crate::metrics::set_current_response_bytes(wire_body.len());
    let mut response = Response::from_data(wire_body)
        .with_status_code(status)
        .with_header(
            Header::from_bytes("Content-Type", content_type.as_bytes().to_vec()).unwrap_or_else(
                |_| Header::from_bytes("Content-Type", "application/json").unwrap(),
            ),
        )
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
                "Access-Control-Expose-Headers",
                // X-Pylon-Change-Seq carries the post-write change-log
                // seq number on every mutating response. The SDK reads
                // it (across-origin via this expose allow-list) and
                // triggers an immediate pull when its local cursor is
                // behind, killing the latency window between an action
                // HTTP response landing and the WS broadcast of the
                // same events arriving. Without expose-headers the
                // browser strips the header on cross-origin reads.
                // X-Pylon-Bearer-Rejected tells the SDK to clear a stored
                // token the server did not accept.
                "X-Pylon-Change-Seq, X-Pylon-Bearer-Rejected",
            )
            .unwrap(),
        );
    if bearer_rejected {
        response = response.with_header(Header::from_bytes(BEARER_REJECTED_HEADER, "1").unwrap());
    }
    if let Some(encoding) = content_encoding {
        response = response.with_header(Header::from_bytes("Content-Encoding", encoding).unwrap());
    }
    if crate::compress::compressible_content_type(&content_type) {
        // The body depends on Accept-Encoding whether or not this one
        // was compressed.
        response = response.with_header(Header::from_bytes("Vary", "Accept-Encoding").unwrap());
    }
    // Cookie-based auth requires `Access-Control-Allow-Credentials:
    // true` on the response, paired with a specific origin. Vary
    // ensures intermediaries don't cache one origin's response and
    // serve it back to a different origin's browser.
    if allow_credentials {
        response = response
            .with_header(Header::from_bytes("Access-Control-Allow-Credentials", "true").unwrap())
            .with_header(Header::from_bytes("Vary", "Origin").unwrap());
    }

    // Apply any extra headers handlers attached via the router context
    // (Set-Cookie on login/logout, Location on OAuth GET callback).
    // Bytes from these headers come from server-built strings — bad
    // bytes here would be a programming bug, not request-driven, so a
    // failed Header::from_bytes is silently dropped rather than
    // poisoning the response.
    //
    // CDN safety: a shared cache (e.g. Cloudflare in front) must NEVER
    // store a personalized or dynamic response — caching one user's
    // session/personalized body and replaying it to another is a
    // cross-user leak. A `Set-Cookie` response is inherently per-user, and
    // every `/api/*` response is dynamic, so default those to `no-store`
    // UNLESS the handler set its own Cache-Control. (Frontend static assets
    // + SSR HTML go through `try_handle`, which sets its own caching.)
    let sets_cookie = extra_headers
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("set-cookie"));
    let handler_set_cache = extra_headers
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("cache-control"));
    for (name, value) in extra_headers {
        if let Ok(h) = Header::from_bytes(name.as_bytes(), value.as_bytes().to_vec()) {
            response = response.with_header(h);
        }
    }
    if !handler_set_cache
        && (sets_cookie || url.starts_with("/api/") || is_private_studio_path(&url))
    {
        response = response
            .with_header(Header::from_bytes("Cache-Control", b"no-store".to_vec()).unwrap());
    }

    // Add Content-Security-Policy for Studio HTML responses.
    //
    // Studio talks to the same Rust process over HTTP (same origin)
    // AND a sibling WebSocket port (port+1, scheme ws:). CSP's
    // `default-src` covers `connect-src` by fallback, so any
    // directive we set there must include the WS scheme or the
    // browser silently blocks the live-sync connection.
    //
    // `ws:` + `wss:` cover localhost dev + TLS deploys without
    // hard-coding ports. Same-origin `'self'` keeps HTTP fetches
    // allowed. `'unsafe-inline'` is required because the bundle is a
    // single self-contained HTML with its script and style inlined
    // (vite-plugin-singlefile).
    //
    // No CDN hosts and no `'unsafe-eval'`: those were here for
    // Tailwind/Babel CDN scripts an older Studio HTML pulled at runtime.
    // The bundle references neither, so the allowance was widening the
    // policy on the admin surface for nothing.
    if is_studio {
        response = response.with_header(
            Header::from_bytes(
                "Content-Security-Policy",
                "default-src 'self' 'unsafe-inline' ws: wss:",
            )
            .unwrap(),
        );
    }

    let response = with_security_headers(response);

    let _ = request.respond(response);
    mt.record_request(method.as_str(), status);
}
