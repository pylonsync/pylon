//! Third-party connections (/_pylon/connections, /api/connections/*) and LLM/AI completion & streaming routes.

use std::sync::Arc;

use crate::http_transport::{Header, Method, Response};
use pylon_plugin::builtin::ai_proxy::{AiMessage, AiProxyPlugin};

use crate::server::context::{AuthedRequest, RequestMeta, ServerContext};
use crate::server::*;
use pylon_router::json_error_with_hint;

/// The cookie that ties a connect flow to the browser that started it. It
/// is on this host alone, and reaches the callback, which is a navigation
/// from the provider's site: `SameSite=Strict` would hold it back.
fn connect_cookie(
    ctx: &ServerContext,
    request: &crate::http_transport::Request,
) -> pylon_auth::CookieConfig {
    let host = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Host"))
        .map(|h| h.value.as_str().to_string());
    let mut cookie = ctx.cookie_config.for_request_host(host.as_deref());
    cookie.name = format!("{}_connect", ctx.cookie_config.name);
    cookie.domain = None;
    if cookie.same_site == pylon_auth::SameSite::Strict {
        cookie.same_site = pylon_auth::SameSite::Lax;
    }
    cookie
}

fn request_cookie(request: &crate::http_transport::Request, name: &str) -> Option<String> {
    request
        .headers()
        .iter()
        .filter(|h| h.field.equiv("Cookie"))
        .find_map(|h| pylon_auth::extract_session_cookie(h.value.as_str(), name))
        .filter(|value| !value.is_empty())
}

fn respond_json(
    request: crate::http_transport::Request,
    cors_origin: &str,
    status: u16,
    body: &str,
) {
    let response = with_security_headers(
        Response::from_string(body)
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
}

/// Why this caller cannot use the LLM routes, or `None` to serve the call.
///
/// `/api/llm/complete` and `/api/ai/stream` take any prompt and spend the
/// app's provider budget, and a caller can make guest sessions and new
/// accounts without limit, so a per-user limit alone bounds nothing. The app
/// must declare `llm({ clientAccess: true })`, and the caller needs an
/// account with a proven email. Admins skip all of it.
fn client_llm_refusal(ctx: &ServerContext, authed: &AuthedRequest) -> Option<(u16, String)> {
    let auth = &authed.auth_ctx;
    if auth.is_admin {
        return None;
    }
    let Some(user_id) = auth.user_id.as_deref().filter(|_| !auth.is_guest) else {
        return Some((
            401,
            json_error("AUTH_REQUIRED", "The LLM routes require a signed-in user"),
        ));
    };
    let manifest = ctx.runtime.manifest();
    if !manifest.llm.client_access {
        return Some((
            403,
            json_error_with_hint(
                "LLM_CLIENT_ACCESS_DISABLED",
                "This app does not accept LLM calls from clients",
                "Call ctx.llm in a server function, or set llm({ clientAccess: true }) in app.ts.",
            ),
        ));
    }
    let proven = matches!(
        ctx.runtime.get_by_id(&manifest.auth.user.entity, user_id),
        Ok(Some(row)) if !pylon_router::is_email_unverified(&row)
    );
    if !proven {
        return Some((
            403,
            json_error_with_hint(
                "EMAIL_NOT_VERIFIED",
                "Verify your email address before continuing.",
                "POST /api/auth/email/send-verification → POST /api/auth/email/verify",
            ),
        ));
    }
    let retry_after = ctx.ai_rate_limiter.check(user_id).err()?;
    Some((
        429,
        format!(
            r#"{{"error":{{"code":"RATE_LIMITED","message":"AI requests rate limit exceeded","retry_after_secs":{retry_after}}}}}"#
        ),
    ))
}

/// The last event of an AI stream that failed. The provider's text can name
/// the account, the model and its quota, so it goes to the log.
fn ai_stream_error(detail: &str) -> serde_json::Value {
    let id = format!("{:016x}", rand::random::<u64>());
    tracing::warn!("[ai] /api/ai/stream provider error id={id} detail={detail}");
    serde_json::json!({"error": {
        "code": "AI_PROVIDER_ERROR",
        "message": "The AI provider returned an error.",
        "type": "stream_error",
        "request_id": id,
    }})
}

pub(super) fn try_handle(
    ctx: &ServerContext,
    meta: &RequestMeta,
    authed: &AuthedRequest,
    body: &str,
    request: crate::http_transport::Request,
) -> Option<crate::http_transport::Request> {
    let runtime = &ctx.runtime;
    let mt = &ctx.metrics;
    let llm_client_route = &ctx.llm_client_route;
    let stream_limiter = &ctx.stream_limiter;
    let method = meta.method.clone();
    let url = &meta.url;
    let cors_origin = &meta.cors_origin;
    let dispatch_peer_ip = meta.dispatch_peer_ip;
    let auth_ctx = &authed.auth_ctx;

    // --- /_pylon/connections — the hosting platform's management API ---
    //
    //   GET    /_pylon/connections         the app connections and their state
    //   PUT    /_pylon/connections/<name>  store tokens (OAuth) or keys (API key)
    //   DELETE /_pylon/connections/<name>  remove the stored connection
    //
    // Bearer PYLON_CONNECTIONS_TOKEN. Unset: the route does not exist.
    // Only app connections (owner "app"); a user's connections are
    // theirs alone. Responses never carry a token or a key.
    if url == "/_pylon/connections" || url.starts_with("/_pylon/connections/") {
        let reply = |request: crate::http_transport::Request, status: u16, body: String| {
            let _ = request.respond(with_security_headers(
                Response::from_string(body)
                    .with_status_code(status)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                    .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap()),
            ));
        };
        let expected = std::env::var("PYLON_CONNECTIONS_TOKEN")
            .ok()
            .filter(|t| t.len() >= 32);
        let Some(expected) = expected else {
            reply(request, 404, json_error("NOT_FOUND", "Not found"));
            mt.record_request(method.as_str(), 404);
            return None;
        };
        let presented = request
            .headers()
            .iter()
            .find(|h| h.field.equiv("Authorization"))
            .and_then(|h| h.value.as_str().strip_prefix("Bearer ").map(str::to_string))
            .unwrap_or_default();
        if !pylon_auth::constant_time_eq(presented.as_bytes(), expected.as_bytes()) {
            reply(
                request,
                401,
                json_error("UNAUTHORIZED", "PYLON_CONNECTIONS_TOKEN bearer required"),
            );
            mt.record_request(method.as_str(), 401);
            return None;
        }
        let Some(mgr) = crate::datastore::build_connection_manager(&runtime) else {
            reply(
                request,
                200,
                serde_json::json!({ "connections": [] }).to_string(),
            );
            mt.record_request(method.as_str(), 200);
            return None;
        };
        let name = url
            .strip_prefix("/_pylon/connections/")
            .map(|n| percent_decode_str(n.split('?').next().unwrap_or(n)));
        let fail = |e: crate::connections::ConnectionError| {
            let status = match e.code() {
                "CONNECTION_UNKNOWN" => 404,
                "CONNECTION_FORBIDDEN" => 403,
                "CONNECTION_WRONG_KIND" | "INVALID_CREDENTIALS" => 400,
                "CREDENTIAL_CHECK_FAILED" => 422,
                "ENCRYPTION_REQUIRED" => 503,
                _ => 500,
            };
            (status, json_error(e.code(), &e.to_string()))
        };
        let app_def = |name: &str| -> Result<(), crate::connections::ConnectionError> {
            match mgr.get_def(name) {
                None => Err(crate::connections::ConnectionError::UnknownConnection {
                    name: name.into(),
                }),
                Some(d) if d.owner != crate::connections::ConnectionOwner::App => {
                    Err(crate::connections::ConnectionError::Forbidden(format!(
                        "Connection \"{name}\" belongs to a user, not the app"
                    )))
                }
                Some(_) => Ok(()),
            }
        };
        let (status, out) = match (&method, name.as_deref()) {
            (Method::Get, None) => {
                let mut listed = crate::datastore::list_connections(&mgr, &runtime, None);
                if let Some(obj) = listed.as_object_mut() {
                    obj.insert("brokered".into(), mgr.brokered().into());
                    obj.insert("encryption".into(), mgr.encryption_configured().into());
                }
                (200, listed.to_string())
            }
            (Method::Put, Some(name)) => {
                let parsed: Result<serde_json::Value, _> = serde_json::from_str(&body);
                match (app_def(name), parsed) {
                    (Err(e), _) => fail(e),
                    (Ok(()), Err(_)) => (400, json_error("INVALID_REQUEST", "body must be JSON")),
                    (Ok(()), Ok(v)) => {
                        let row = if v.get("credentials").is_some() {
                            match crate::datastore::credentials_from_json(v.get("credentials")) {
                                Err((code, msg)) => Err((400, json_error(&code, &msg))),
                                Ok(creds) => mgr
                                    .row_from_credentials(
                                        name,
                                        crate::connections::APP_OWNER,
                                        &creds,
                                        true,
                                    )
                                    .map_err(fail),
                            }
                        } else if !mgr.encryption_configured() {
                            Err(fail(
                                crate::connections::ConnectionError::EncryptionRequired,
                            ))
                        } else {
                            match serde_json::from_value::<crate::connections::HandedTokens>(v) {
                                Err(_) => Err((
                                    400,
                                    json_error("INVALID_REQUEST", "unreadable token body"),
                                )),
                                Ok(handed) => mgr.row_from_broker(name, handed).map_err(fail),
                            }
                        };
                        match row {
                            Err(e) => e,
                            Ok(row) => match crate::datastore::save_connection_row(
                                &runtime,
                                crate::connections::APP_OWNER,
                                name,
                                &row,
                            ) {
                                Ok(()) => (
                                    200,
                                    serde_json::json!({
                                        "connected": true,
                                        "account_id": row.account_id,
                                    })
                                    .to_string(),
                                ),
                                Err(e) => (500, json_error("STORAGE_FAILED", &e)),
                            },
                        }
                    }
                }
            }
            (Method::Delete, Some(name)) => match app_def(name).and_then(|()| {
                crate::datastore::delete_connection_row(
                    &mgr,
                    &runtime,
                    crate::connections::APP_OWNER,
                    name,
                )
            }) {
                Ok(()) => (200, serde_json::json!({ "disconnected": true }).to_string()),
                Err(e) => fail(e),
            },
            _ => (405, json_error("METHOD_NOT_ALLOWED", "Method not allowed")),
        };
        reply(request, status, out);
        mt.record_request(method.as_str(), status);
        return None;
    }

    // --- POST /api/connections/<name>/auth-url ---
    //
    // A user connection needs a signed-in session; an app
    // connection needs an admin. Mints a CSRF state token,
    // persists payload, returns the URL the browser should
    // navigate to. The consent flow then redirects to /callback.
    if method == Method::Post && url.starts_with("/api/connections/") && url.ends_with("/auth-url")
    {
        let name = url
            .trim_start_matches("/api/connections/")
            .trim_end_matches("/auth-url");
        let post_redirect = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| {
                v.get("post_redirect")
                    .and_then(|p| p.as_str())
                    .map(String::from)
            });
        let mgr = match crate::datastore::build_connection_manager(&runtime) {
            Some(m) => m,
            None => {
                let err = json_error(
                    "CONNECTIONS_NOT_CONFIGURED",
                    "No defineConnection(...) entries in the manifest.",
                );
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(503u16)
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
                mt.record_request("POST", 503);
                return None;
            }
        };
        // Connecting an account replaces the one the user has, so it needs
        // their session. An API key does not stand for it.
        let caller = auth_ctx
            .user_id
            .as_deref()
            .filter(|_| !auth_ctx.is_guest && !auth_ctx.is_api_key_auth());
        // The callback finishes only in this browser, or in one signed in
        // as this user.
        let cookie = connect_cookie(ctx, &request);
        let (binding, binding_hash) = request_cookie(&request, &cookie.name)
            .and_then(|value| pylon_auth::session_handoff::reuse_binding(&value))
            .unwrap_or_else(pylon_auth::session_handoff::new_binding);
        let result = mgr
            .owner_for(name, caller, auth_ctx.is_admin, true)
            .and_then(|owner| {
                let account = caller
                    .map(|user| crate::datastore::account_state(&runtime, user))
                    .transpose()?;
                let started_by = crate::connections::Initiator {
                    user_id: caller.map(str::to_string),
                    session_id: authed
                        .auth_token
                        .as_deref()
                        .and_then(|token| ctx.ws_auth.sessions.get(token))
                        .map(|session| session.id),
                    binding: Some(binding_hash),
                    as_admin: owner == crate::connections::APP_OWNER,
                    account,
                };
                mgr.build_auth_url(name, &owner, started_by, post_redirect.as_deref())
            });
        let (status, body) = match result {
            Ok(u) => (200u16, serde_json::json!({"url": u}).to_string()),
            Err(e) => {
                let code = e.code();
                let status = match code {
                    "CONNECTION_UNKNOWN" => 404,
                    "CONNECTION_FORBIDDEN" if caller.is_none() => 401,
                    "CONNECTION_FORBIDDEN" => 403,
                    "PROVIDER_NOT_CONFIGURED" => 503,
                    "ENCRYPTION_REQUIRED" => 503,
                    "CONNECTION_MANAGED" => 409,
                    _ => 400,
                };
                (status, json_error(code, &e.to_string()))
            }
        };
        let mut response = with_security_headers(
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
        if status == 200 {
            response.add_header(
                Header::from_bytes(
                    "Set-Cookie",
                    cookie.set_value_for(
                        &cookie.name,
                        &binding,
                        Some(pylon_auth::session_handoff::BINDING_COOKIE_MAX_AGE_SECS),
                    ),
                )
                .unwrap(),
            );
        }
        let _ = request.respond(response);
        mt.record_request("POST", status);
        return None;
    }

    // --- GET /api/connections/<name>/callback?code=...&state=... ---
    //
    // The provider sends the browser here after consent. The state token
    // names the flow; `Flow::may_finish` checks that this browser is the
    // one that started it, or is signed in as the user who did. On success:
    // stores the row + redirects to the app-supplied post-callback URL or `/`.
    if method == Method::Get && url.starts_with("/api/connections/") && url.contains("/callback") {
        let path_no_query = url.split('?').next().unwrap_or(&url);
        let name = path_no_query
            .trim_start_matches("/api/connections/")
            .trim_end_matches("/callback");
        let qs = url.split_once('?').map(|(_, q)| q).unwrap_or("");
        let mut params: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for pair in qs.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                params.insert(percent_decode_str(k), percent_decode_str(v));
            }
        }
        let code = params.get("code").cloned();
        let state = params.get("state").cloned();
        let mgr = match crate::datastore::build_connection_manager(&runtime) {
            Some(m) => m,
            None => {
                let err = json_error(
                    "CONNECTIONS_NOT_CONFIGURED",
                    "No defineConnection(...) entries in the manifest.",
                );
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(503u16)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("GET", 503);
                return None;
            }
        };
        let (code, state) = match (code, state) {
            (Some(c), Some(s)) => (c, s),
            _ => {
                let err = json_error(
                    "MISSING_PARAMS",
                    "Callback requires both `code` and `state`",
                );
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(400u16)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("GET", 400);
                return None;
            }
        };
        let runtime_for_store = Arc::clone(runtime);
        let cookie = connect_cookie(ctx, &request);
        let binding = request_cookie(&request, &cookie.name);
        let browser = crate::connections::FinishingBrowser {
            user_id: auth_ctx.user_id.as_deref().filter(|_| !auth_ctx.is_guest),
            is_admin: auth_ctx.is_admin,
            binding: binding.as_deref(),
        };
        let outcome = mgr.take_flow(&state).and_then(|flow| {
            // The state names the connection; a callback path naming a
            // different one is a forged or crossed link.
            if flow.connection != name {
                return Err(crate::connections::ConnectionError::AuthFailed(
                    "callback path does not match the state".into(),
                ));
            }
            let started_session = |user_id: &str, session_id: &str| {
                let session = ctx.ws_auth.sessions.get_by_id(user_id, session_id)?;
                ctx.ws_auth
                    .current_identity(&session.token, authed.surface)
                    .ok()
                    .filter(|now| now.user_id.as_deref() == Some(user_id))
                    .map(|now| now.is_admin)
            };
            flow.may_finish(&browser, started_session)?;
            // The session that started the flow is still live, or the
            // account has not changed hands since.
            let started = &flow.started_by;
            let still_held = || -> Result<(), crate::connections::ConnectionError> {
                let (Some(user), Some(began)) = (started.user_id.as_deref(), started.account)
                else {
                    return Ok(());
                };
                let live = started
                    .session_id
                    .as_deref()
                    .is_some_and(|id| started_session(user, id).is_some());
                if live || began.allows(crate::datastore::account_state(&runtime, user)?) {
                    Ok(())
                } else {
                    Err(crate::connections::ConnectionError::OtherBrowser)
                }
            };
            still_held()?;
            mgr.complete_flow(&flow, &code, &params, move |row| {
                crate::datastore::save_connection_row(
                    &runtime_for_store,
                    &row.user_id,
                    &row.name,
                    row,
                )
            })?;
            if let Err(e) = still_held() {
                crate::datastore::delete_connection_row(
                    &mgr,
                    &runtime,
                    &flow.owner_id,
                    &flow.connection,
                )?;
                return Err(e);
            }
            Ok(flow.post_redirect)
        });
        let (status, location, body): (u16, Option<String>, String) = match outcome {
            Ok(post_redirect) => {
                // Defense-in-depth: even though build_auth_url
                // validated post_redirect before minting state,
                // re-validate here. If the state row was tampered,
                // refuse to honor a foreign-origin redirect.
                let redirect = if crate::connections::is_safe_relative_redirect(&post_redirect) {
                    post_redirect
                } else {
                    "/".to_string()
                };
                (302, Some(redirect), String::new())
            }
            Err(e) => {
                let status = match e.code() {
                    "AUTH_FAILED" => 400,
                    "CONNECTION_OTHER_BROWSER" | "CONNECTION_FORBIDDEN" => 403,
                    "CONNECTION_UNKNOWN" => 404,
                    "PROVIDER_NOT_CONFIGURED" => 503,
                    "ENCRYPTION_REQUIRED" => 503,
                    _ => 400,
                };
                (status, None, json_error(e.code(), &e.to_string()))
            }
        };
        let mut resp = Response::from_string(&body).with_status_code(status);
        if let Some(loc) = location.as_deref() {
            resp = resp.with_header(Header::from_bytes("Location", loc.as_bytes()).unwrap());
        }
        resp = resp.with_header(Header::from_bytes("Content-Type", "application/json").unwrap());
        let response = with_security_headers(resp);
        let _ = request.respond(response);
        mt.record_request("GET", status);
        return None;
    }

    // --- POST /api/llm/complete — non-streaming LLM completion ---
    //
    // Anthropic-shaped JSON in/out. Supports tool_use loops via
    // content blocks. `client_llm_refusal` decides who may call it.
    if url == "/api/llm/complete" && method == Method::Post {
        if let Some((status, body)) = client_llm_refusal(ctx, authed) {
            respond_json(request, cors_origin, status, &body);
            mt.record_request("POST", status);
            return None;
        }
        let client = match llm_client_route.clone() {
            Some(c) => c,
            None => {
                let err = json_error(
                    "LLM_NOT_CONFIGURED",
                    "Set PYLON_LLM_PROVIDER + ANTHROPIC_API_KEY (or OPENAI_API_KEY), or declare providers with llm({ providers })",
                );
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(503u16)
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
                mt.record_request("POST", 503);
                return None;
            }
        };
        let parsed: serde_json::Value = match serde_json::from_str(&body) {
            Ok(v) => v,
            Err(_) => {
                let err = json_error("INVALID_JSON", "Invalid request body");
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(400u16)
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
                mt.record_request("POST", 400);
                return None;
            }
        };
        // Model-allowlist gate — env + manifest merged (codex P1-1).
        if let Some(req_model) = parsed.get("model").and_then(|m| m.as_str()) {
            if !req_model.is_empty() && !auth_ctx.is_admin {
                let env_allowed = std::env::var("PYLON_AI_MODELS_ALLOWED").unwrap_or_default();
                let mut allowed_set: std::collections::HashSet<String> = env_allowed
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                for m in client.manifest_allowed_models() {
                    allowed_set.insert(m.clone());
                }
                if allowed_set.is_empty() {
                    let err = json_error(
                            "MODEL_OVERRIDE_FORBIDDEN",
                            "Client model override requires PYLON_AI_MODELS_ALLOWED env or llm({ allowedModels: [...] }) in the manifest",
                        );
                    let response = with_security_headers(
                        Response::from_string(&err)
                            .with_status_code(403u16)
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
                    mt.record_request("POST", 403);
                    return None;
                }
                if !allowed_set.contains(req_model) {
                    let err = json_error(
                        "MODEL_NOT_ALLOWED",
                        &format!("Model \"{req_model}\" is not in the allowlist"),
                    );
                    let response = with_security_headers(
                        Response::from_string(&err)
                            .with_status_code(403u16)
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
                    mt.record_request("POST", 403);
                    return None;
                }
            }
        }
        let mut req_obj: crate::llm::LlmCompleteRequest = match serde_json::from_value(parsed) {
            Ok(r) => r,
            Err(e) => {
                let err = json_error(
                    "INVALID_REQUEST",
                    &format!("Failed to parse LLM request: {e}"),
                );
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(400u16)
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
                mt.record_request("POST", 400);
                return None;
            }
        };
        if !auth_ctx.is_admin {
            client.limit_client_request(&mut req_obj);
        }
        let (status, body) = match client.complete(req_obj) {
            Ok(resp) => (200u16, serde_json::to_string(&resp).unwrap_or_default()),
            Err(e) => {
                // Codex P2-E: a provider 401 must NOT propagate as
                // 401 to the caller — they'd assume their auth is
                // wrong, not the server's API key. All upstream
                // errors map to 502 Bad Gateway (or 504 on
                // timeouts) with the typed code preserved in the
                // JSON body. Caller still gets actionable signal.
                // Codex P1-M: caller never sees the redacted
                // provider body — that stays in server logs.
                let status_code = if e.code == "PROVIDER_UNREACHABLE" {
                    504
                } else if e.code.starts_with("PROVIDER_HTTP_") {
                    502
                } else {
                    500
                };
                tracing::warn!(
                    "[llm] /api/llm/complete upstream error code={} detail={}",
                    e.code,
                    e.message
                );
                (
                    status_code,
                    json_error(&e.code, "Upstream LLM provider returned an error"),
                )
            }
        };
        let response = with_security_headers(
            Response::from_string(body)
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

    // --- POST /api/ai/stream — SSE streaming AI completion ---
    if url == "/api/ai/stream" && method == Method::Post {
        if let Some((status, body)) = client_llm_refusal(ctx, authed) {
            respond_json(request, cors_origin, status, &body);
            mt.record_request("POST", status);
            return None;
        }
        let ai_provider = std::env::var("PYLON_AI_PROVIDER").unwrap_or_default();
        let ai_key = std::env::var("PYLON_AI_API_KEY").unwrap_or_default();
        let ai_model = std::env::var("PYLON_AI_MODEL").unwrap_or_default();
        let ai_base = std::env::var("PYLON_AI_BASE_URL").unwrap_or_default();

        if ai_key.is_empty() && ai_provider != "custom" {
            let err = json_error(
                "AI_NOT_CONFIGURED",
                "Set PYLON_AI_PROVIDER and PYLON_AI_API_KEY",
            );
            let response = with_security_headers(
                Response::from_string(&err)
                    .with_status_code(503u16)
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
            mt.record_request("POST", 503);
            return None;
        }

        let parsed: serde_json::Value = match serde_json::from_str(&body) {
            Ok(v) => v,
            Err(_) => {
                let err = json_error("INVALID_JSON", "Invalid request body");
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(400u16)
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
                mt.record_request("POST", 400);
                return None;
            }
        };

        let messages: Vec<AiMessage> = match parsed.get("messages").and_then(|m| m.as_array()) {
            Some(arr) => arr
                .iter()
                .filter_map(|m| {
                    let role = m.get("role")?.as_str()?.to_string();
                    let content = m.get("content")?.as_str()?.to_string();
                    Some(AiMessage { role, content })
                })
                .collect(),
            None => {
                let err = json_error("MISSING_FIELD", "\"messages\" array is required");
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(400u16)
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
                mt.record_request("POST", 400);
                return None;
            }
        };

        // Model selection. Operators set PYLON_AI_MODEL as the
        // default; PYLON_AI_MODELS_ALLOWED (comma-separated) opts
        // into client-supplied overrides. Without the allowlist,
        // a logged-in user could request the most expensive model
        // available to the API key — caught in the 2026-05-10
        // codex pass-3 audit (P2 NEW). Admins skip the gate so
        // internal tooling can target any model.
        let requested_model = parsed
            .get("model")
            .and_then(|m| m.as_str())
            .map(|s| s.to_string());
        let model = match requested_model {
            Some(req) if !auth_ctx.is_admin => {
                let allowed = std::env::var("PYLON_AI_MODELS_ALLOWED").unwrap_or_default();
                if allowed.is_empty() {
                    // No allowlist — refuse the override.
                    let err = json_error(
                            "MODEL_OVERRIDE_FORBIDDEN",
                            "Client model override requires PYLON_AI_MODELS_ALLOWED to be set; using server default",
                        );
                    let response = with_security_headers(
                        Response::from_string(&err)
                            .with_status_code(403u16)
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
                    mt.record_request("POST", 403);
                    return None;
                }
                let allowed_set: std::collections::HashSet<&str> = allowed
                    .split(',')
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .collect();
                if !allowed_set.contains(req.as_str()) {
                    let err = json_error(
                        "MODEL_NOT_ALLOWED",
                        &format!("Model \"{req}\" is not in PYLON_AI_MODELS_ALLOWED"),
                    );
                    let response = with_security_headers(
                        Response::from_string(&err)
                            .with_status_code(403u16)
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
                    mt.record_request("POST", 403);
                    return None;
                }
                req
            }
            Some(req) => req, // admin override
            None => ai_model,
        };

        let proxy = match ai_provider.as_str() {
            "anthropic" => AiProxyPlugin::anthropic(&ai_key, &model),
            "openai" => AiProxyPlugin::openai(&ai_key, &model),
            "custom" => AiProxyPlugin::custom_with_model(&ai_base, &ai_key, &model),
            _ => AiProxyPlugin::openai(&ai_key, &model),
        };

        // Set up a channel-based streaming body so tiny_http streams
        // data to the client as chunks arrive from the AI provider.
        let (tx, streaming_body) = bounded_stream(FINITE_STREAM_BUFFER_CAPACITY);

        let Some(slot) = stream_limiter.acquire(dispatch_peer_ip).map(Arc::new) else {
            let body = json_error(
                "STREAM_OVERLOADED",
                "Server is at its streaming concurrency cap. Retry shortly.",
            );
            let resp = with_security_headers(
                Response::from_string(&body)
                    .with_status_code(503u16)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                    .with_header(Header::from_bytes("Retry-After", "1").unwrap()),
            );
            let _ = request.respond(resp);
            mt.record_request("POST", 503);
            return None;
        };

        // Spawn the provider request on a background thread. Each chunk
        // is formatted as an SSE event and pushed through the channel. The
        // thread holds the stream slot too: the provider request can outlast
        // the client by one read.
        let provider_slot = Arc::clone(&slot);
        std::thread::spawn(move || {
            let _slot = provider_slot;
            let event = |value: serde_json::Value| {
                let mut frame = Vec::new();
                crate::sse_frame::push_data(&mut frame, value.to_string().as_bytes());
                frame.push(b'\n');
                frame
            };
            let result = proxy.stream_completion(&messages, &mut |chunk| {
                tx.send(event(serde_json::json!({
                    "choices": [{"index": 0, "delta": {"content": chunk}}]
                })))
                .is_ok()
            });

            // Send a final event indicating completion or error.
            let _ = tx.send(match result {
                Ok(()) => b"data: [DONE]\n\n".to_vec(),
                Err(e) => event(ai_stream_error(&e)),
            });
            // tx is dropped here, which causes StreamingBody::read to return 0 (EOF).
        });

        let response = with_security_headers(Response::new(
            crate::http_transport::StatusCode(200),
            vec![
                Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
                Header::from_bytes("Cache-Control", "no-cache").unwrap(),
                Header::from_bytes("Connection", "keep-alive").unwrap(),
                Header::from_bytes(
                    "Access-Control-Allow-Origin",
                    cors_origin.as_bytes().to_vec(),
                )
                .unwrap(),
            ],
            streaming_body,
            None, // unknown content length = chunked transfer
            None,
        ));
        stream_response_with_slot(
            request,
            response,
            slot,
            Arc::clone(mt),
            "POST".to_string(),
            200,
        );
        return None;
    }

    Some(request)
}

#[cfg(test)]
mod tests {
    use super::ai_stream_error;

    #[test]
    fn a_failed_ai_stream_does_not_show_the_provider_text() {
        let event = ai_stream_error("org-acme exceeded its quota for model-x");
        assert_eq!(event["error"]["code"], "AI_PROVIDER_ERROR");
        assert_eq!(
            event["error"]["request_id"].as_str().map(str::len),
            Some(16)
        );
        let text = event.to_string();
        assert!(
            !text.contains("acme") && !text.contains("model-x"),
            "{text}"
        );
    }
}
