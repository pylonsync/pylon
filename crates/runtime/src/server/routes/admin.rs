//! Operator/admin HTTP endpoints (/admin/logs/tail, /admin/health, /admin/changes/stream, /admin/entities, /admin/fn/traces, /admin/jobs, /admin/workflows).

use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::http_transport::{Header, Method, Response};

use crate::server::context::{RequestMeta, ServerContext};
use crate::server::*;

/// Every response here is an operator's view of the app, so no browser or
/// proxy may store it.
fn with_security_headers<R: std::io::Read>(response: Response<R>) -> Response<R> {
    let stored = !response
        .headers()
        .iter()
        .any(|h| h.field.equiv("Cache-Control"));
    let response = crate::server::with_security_headers(response);
    if stored {
        response.with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
    } else {
        response
    }
}

pub(super) fn try_handle(
    ctx: &ServerContext,
    meta: &RequestMeta,
    mut request: crate::http_transport::Request,
) -> Option<crate::http_transport::Request> {
    let rt = &ctx.runtime;
    let runtime = &ctx.runtime;
    let session_store = &ctx.session_store;
    let cl = &ctx.change_log;
    let ws_hub = &ctx.ws_hub;
    let sse_hub = &ctx.sse_hub;
    let mt = &ctx.metrics;
    let account_store = &ctx.account_store;
    let job_queue = &ctx.job_queue;
    let scheduler = &ctx.scheduler;
    let workflow_engine = &ctx.workflow_engine;
    let fn_ops_ref = &ctx.fn_ops_maybe;
    let fn_ops_maybe = &ctx.fn_ops_maybe;
    let cors_allowlist = &ctx.cors_allowlist;
    let cookie_config = &ctx.cookie_config;
    let admin_token = &ctx.admin_token;
    let csrf = &ctx.csrf;
    let is_dev = ctx.is_dev;
    let start_time = ctx.start_time;
    let method = meta.method.clone();
    let url = &meta.url;
    let cors_origin = &meta.cors_origin;
    let dev_admin_open = meta.dev_admin_open;

    // --- /admin/logs/tail: live request-log tail backed by the
    // in-process ring buffer (see `log_ring.rs`). Same auth as
    // /metrics: admin/metrics bearer or cookie-admin. Returns
    // entries strictly newer than `?since=<iso-8601>` (or all
    // available when omitted), newest-first.
    //
    // Replaces the Pylon Cloud dashboard's pre-existing pattern of
    // hitting Tinybird on every 2s refresh — that pattern burns
    // ~64k Tinybird queries/day per actively-tailed project. The
    // ring serves the same shape directly from process memory.
    if url.starts_with("/admin/logs/tail") && method == Method::Get {
        if !dev_admin_open
            && !verify_admin_or_metrics_auth(
                &request,
                admin_token.as_deref(),
                &cookie_config,
                &session_store,
                &account_store,
                runtime.as_ref(),
            )
        {
            let body = json_error(
                    "UNAUTHORIZED",
                    "/admin/logs/tail requires PYLON_ADMIN_TOKEN or PYLON_METRICS_TOKEN bearer in non-dev mode",
                );
            let response = with_security_headers(
                Response::from_string(&body)
                    .with_status_code(401u16)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
            let _ = request.respond(response);
            mt.record_request("GET", 401);
            return None;
        }
        // `since=<iso-8601>` returns the entries after that time, and
        // `limit=<n>` the newest n of them. Other parameters are
        // ignored, so a hand-written curl does not fail on a typo.
        let query_param = |name: &str| -> Option<String> {
            url.split_once('?').map(|(_, q)| q).and_then(|q| {
                q.split('&').find_map(|kv| {
                    let (k, v) = kv.split_once('=')?;
                    (k == name).then(|| percent_decode_str(v))
                })
            })
        };
        let since = query_param("since");
        let limit = query_param("limit").and_then(|v| v.parse::<usize>().ok());
        let mut entries = crate::log_ring::log_ring()
            .map(|r| r.tail_since(since.as_deref()))
            .unwrap_or_default();
        if let Some(limit) = limit {
            entries.truncate(limit);
        }
        // Cursor = the newest timestamp we just shipped, or echo
        // the caller's `since` back when the tail was empty so a
        // subsequent poll doesn't rewind. Mirrors the Tinybird-
        // backed listProjectLogs response shape so the dashboard
        // cursor logic is backend-agnostic.
        let cursor: serde_json::Value = entries
            .first()
            .map(|e| serde_json::Value::String(e.timestamp.clone()))
            .or_else(|| since.clone().map(serde_json::Value::String))
            .unwrap_or(serde_json::Value::Null);
        let body = serde_json::json!({
            "rows": entries,
            "cursor": cursor,
            "configured": true,
        })
        .to_string();
        let response = with_security_headers(
            Response::from_string(body)
                .with_status_code(200u16)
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
        mt.record_request("GET", 200);
        return None;
    }

    // --- GET /admin/health: the health report for Studio ---
    if url.split('?').next() == Some("/admin/health") && method == Method::Get {
        let allowed = dev_admin_open
            || verify_admin_or_metrics_auth(
                &request,
                admin_token.as_deref(),
                &cookie_config,
                &session_store,
                &account_store,
                runtime.as_ref(),
            );
        let (status, body) = if !allowed {
            (
                    401u16,
                    json_error(
                        "UNAUTHORIZED",
                        "/admin/health requires PYLON_ADMIN_TOKEN, PYLON_METRICS_TOKEN or an admin session",
                    ),
                )
        } else {
            use crate::studio_health::Probe;
            // A primary-key read of a row that does not exist: it takes a
            // connection and runs a query, and returns no data.
            let database = match rt.manifest().entities.first() {
                Some(entity) => Probe::run(|| {
                    rt.get_by_id(&entity.name, "~studio-health-probe")
                        .map(|_| ())
                        .map_err(|e| format!("{}: {}", e.code, e.message))
                })
                .to_json(),
                None => serde_json::Value::Null,
            };
            let functions = match fn_ops_ref.as_deref() {
                Some(ops) => {
                    Probe::run(|| ops.pool.health_probe(std::time::Duration::from_secs(2)))
                        .to_json()
                }
                None => serde_json::Value::Null,
            };
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let (_, readiness) = readiness(
                DRAINING.load(Ordering::SeqCst),
                crate::frontend::ssr_ready(),
            );
            let db_path = rt.db_path();
            let database_size = match (&db_path, rt.pg_shared_pool()) {
                (_, Some(pool)) => crate::studio_stats::postgres_json(&pool),
                (Some(path), None) => crate::studio_stats::sqlite_json(path),
                (None, None) => serde_json::Value::Null,
            };
            // The disk that holds the database file, or the working
            // directory (uploads and the page cache live under it).
            let data_dir = db_path
                .as_deref()
                .and_then(|p| std::path::Path::new(p).parent().map(|d| d.to_path_buf()))
                .filter(|d| !d.as_os_str().is_empty())
                .unwrap_or_else(|| std::path::PathBuf::from("."));
            (
                    200,
                    serde_json::json!({
                        "status": readiness,
                        "pylon_version": env!("CARGO_PKG_VERSION"),
                        "app": { "name": rt.manifest().name, "version": rt.manifest().version },
                        "uptime_secs": start_time.elapsed().as_secs(),
                        "database": {
                            "backend": if rt.pg_shared_pool().is_some() { "postgres" } else { "sqlite" },
                            "probe": database,
                            "size": database_size,
                        },
                        "disk": crate::studio_stats::disk_json(&data_dir),
                        "file_storage": crate::studio_stats::file_storage_json(),
                        "ssr_cache": crate::ssr_cache::stats::json(),
                        "functions": functions,
                        "jobs": {
                            "stats": job_queue.stats(),
                            "lag_secs": job_queue.oldest_due_lag_secs(now),
                            "persistent": job_queue.is_persistent(),
                        },
                        "scheduler": {
                            "leader": scheduler.is_leader(),
                            "tasks": scheduler.list_tasks().len(),
                        },
                        "realtime": {
                            "ws_connections": ws_hub.client_count(),
                            "sse_connections": sse_hub.client_count(),
                            "change_seq": cl.current_seq(),
                            "changes_retained": cl.len(),
                        },
                        "memory": crate::memory::snapshot().map(|m| m.to_json()),
                    })
                    .to_string(),
                )
        };
        let response = with_security_headers(
            Response::from_string(body)
                .with_status_code(status)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap()),
        );
        let _ = request.respond(response);
        mt.record_request("GET", status);
        return None;
    }

    // --- GET /admin/changes/stream: the operator change stream ---
    //
    // Server-Sent Events for Studio's Live sync page. See
    // `crate::studio_changes`.
    if url.split('?').next() == Some("/admin/changes/stream") && method == Method::Get {
        let credential = verify_admin_auth(
            &request,
            admin_token.as_deref(),
            &cookie_config,
            &session_store,
            &account_store,
            runtime.as_ref(),
        );
        let header = |name: &str| {
            request
                .headers()
                .iter()
                .find(|h| h.field.as_str().eq_ignore_ascii_case(name))
                .map(|h| h.value.as_str().to_string())
        };
        let origin = header("Origin");
        // A cookie is ambient, so a page on another site could open this
        // stream with it. The browser sends `Origin` on every cross-site
        // request; a same-origin GET can omit it. The rule is the one the
        // sync SSE port and the sync WebSocket apply to a session cookie.
        let cookie_origin_ok = origin.is_none()
            || ws_cookie_origin_trusted(
                origin.as_deref(),
                &cors_allowlist,
                header("Host").as_deref(),
                is_dev,
            );
        let denial = if !dev_admin_open && credential.is_none() {
            Some((
                401u16,
                json_error(
                    "UNAUTHORIZED",
                    "requires PYLON_ADMIN_TOKEN or an admin session",
                ),
            ))
        } else if credential != Some(AdminCredential::Explicit) && !cookie_origin_ok {
            Some((
                403,
                json_error("ORIGIN_REJECTED", "request origin is not allowed"),
            ))
        } else {
            None
        };
        let slot = match denial {
            Some(_) => None,
            None => crate::studio_changes::StreamSlot::acquire(),
        };
        let Some(slot) = slot else {
            let (status, body) = denial.unwrap_or_else(|| {
                (
                    429,
                    json_error(
                        "TOO_MANY_STREAMS",
                        "Too many change streams are open. Close a Live sync tab and try again.",
                    ),
                )
            });
            let response = with_security_headers(
                Response::from_string(body)
                    .with_status_code(status)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
            let _ = request.respond(response);
            mt.record_request("GET", status);
            return None;
        };
        // EventSource sends the id of the last event it received when it
        // reconnects. The stream continues after it.
        let resume_after = request
            .headers()
            .iter()
            .find(|h| h.field.equiv("Last-Event-ID"))
            .and_then(|h| h.value.as_str().trim().parse::<u64>().ok());
        let stream_bearer = admin_bearer(&request).map(str::to_owned);
        let stream_cookies = header("Cookie");
        let stream_sessions = Arc::clone(session_store);
        let stream_accounts = Arc::clone(account_store);
        let stream_admin_token = admin_token.clone();
        let stream_cookie_config = cookie_config.clone();
        let log = Arc::clone(cl);
        let stream_runtime = Arc::clone(runtime);
        let stream_metrics = Arc::clone(mt);
        let headers = vec![
            Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
            Header::from_bytes("Cache-Control", "no-store").unwrap(),
            Header::from_bytes("X-Accel-Buffering", "no").unwrap(),
            Header::from_bytes("X-Content-Type-Options", "nosniff").unwrap(),
            Header::from_bytes("X-Frame-Options", "DENY").unwrap(),
            Header::from_bytes("Referrer-Policy", "strict-origin-when-cross-origin").unwrap(),
        ];
        // No Access-Control-Allow-Origin: another origin cannot read the stream.
        let Ok(mut body) = request.into_streaming_response(
            crate::http_transport::StatusCode(200),
            headers,
            None,
            false,
        ) else {
            stream_metrics.record_request("GET", 200);
            return None;
        };
        let spawned = std::thread::Builder::new()
            .name("pylon-studio-changes".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let _slot = slot;
                crate::studio_changes::run(
                    &log,
                    stream_runtime.manifest(),
                    resume_after,
                    || {
                        dev_admin_open
                            || verify_admin_credentials(
                                stream_bearer.as_deref(),
                                stream_cookies.as_deref(),
                                stream_admin_token.as_deref(),
                                &stream_cookie_config,
                                &stream_sessions,
                                &stream_accounts,
                                stream_runtime.as_ref(),
                            )
                            .is_some()
                    },
                    |bytes| body.send(bytes),
                );
                let _ = body.finish();
                stream_metrics.record_request("GET", 200);
            });
        if spawned.is_err() {
            tracing::warn!("[studio] could not start a change stream thread");
        }
        return None;
    }

    // Operator management and ticket issuance require administration access.
    // PYLON_STUDIO_TOKEN issues tickets and nothing else.
    let operator_route = url == "/admin/operators" || url.starts_with("/admin/operators/");
    let ticket_route = url == "/admin/studio-ticket" && method == Method::Post;
    if operator_route || ticket_route {
        let credential = if ticket_route && bears_studio_token(&request) {
            Some(AdminCredential::Explicit)
        } else {
            verify_admin_auth(
                &request,
                admin_token.as_deref(),
                &cookie_config,
                &session_store,
                &account_store,
                runtime.as_ref(),
            )
        };
        let denial = if !dev_admin_open && credential.is_none() {
            Some((
                401,
                json_error(
                    "UNAUTHORIZED",
                    "requires PYLON_ADMIN_TOKEN or an admin session",
                ),
            ))
        } else if credential == Some(AdminCredential::Cookie)
            && csrf_check(&request, &csrf, is_dev).is_err()
        {
            Some((
                403,
                json_error("CSRF_REJECTED", "request origin is not allowed"),
            ))
        } else {
            None
        };
        if let Some((status, body)) = denial {
            let response = with_security_headers(
                Response::from_string(body)
                    .with_status_code(status)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
            let _ = request.respond(response);
            mt.record_request(method.as_str(), status);
            return None;
        }
    }

    if ticket_route {
        let (status, body) = match ensure_studio_ticket_operator(&account_store) {
            Some(uid) => {
                let ticket = mint_studio_ticket(&uid);
                (
                    200u16,
                    serde_json::json!({
                        "ticket": ticket,
                        "path": "/studio/enter",
                        "expiresInSecs": STUDIO_TICKET_TTL_SECS,
                    })
                    .to_string(),
                )
            }
            None => (
                500u16,
                json_error(
                    "STUDIO_TICKET_FAILED",
                    "could not provision the studio operator",
                ),
            ),
        };
        let response = with_security_headers(
            Response::from_string(body)
                .with_status_code(status)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
        );
        let _ = request.respond(response);
        mt.record_request("POST", status);
        return None;
    }

    if operator_route {
        let payload = if method == Method::Post {
            match read_operator_json(&mut request) {
                Ok(value) => value,
                Err((status, body)) => {
                    let response = with_security_headers(
                        Response::from_string(body)
                            .with_status_code(status)
                            .with_header(
                                Header::from_bytes("Content-Type", "application/json").unwrap(),
                            ),
                    );
                    let _ = request.respond(response);
                    mt.record_request(method.as_str(), status);
                    return None;
                }
            }
        } else {
            serde_json::Value::Null
        };
        let op_json = |o: &pylon_auth::operator::Operator| {
            serde_json::json!({
                "username": o.username,
                "userId": o.user_id,
                "createdAt": o.created_at,
            })
        };

        let (status, body) = match (url.as_str(), &method) {
            ("/admin/operators", Method::Get) => (
                200u16,
                serde_json::json!({
                    "operators": pylon_auth::operator::list(&account_store)
                        .iter()
                        .map(op_json)
                        .collect::<Vec<_>>()
                })
                .to_string(),
            ),
            ("/admin/operators", Method::Post) => {
                let v = &payload;
                let username = v["username"].as_str().unwrap_or_default().to_string();
                let password = v["password"].as_str().unwrap_or_default().to_string();
                match pylon_auth::operator::create(&account_store, &username, &password) {
                    Ok(op) => {
                        tracing::info!(
                            target: "pylon::auth",
                            "[studio] operator {username} created"
                        );
                        (201, op_json(&op).to_string())
                    }
                    Err(e) => (
                        match e {
                            pylon_auth::operator::OperatorError::UsernameTaken => 409,
                            _ => 400,
                        },
                        json_error("OPERATOR_INVALID", &e.to_string()),
                    ),
                }
            }
            (u, Method::Post) if u.ends_with("/password") => {
                let username = u
                    .trim_start_matches("/admin/operators/")
                    .trim_end_matches("/password")
                    .to_string();
                let v = &payload;
                let password = v["password"].as_str().unwrap_or_default().to_string();
                match pylon_auth::operator::set_password(&account_store, &username, &password) {
                    Ok(()) => {
                        // Existing sessions keep working on purpose: this is
                        // "I changed my password", not "I was breached". A
                        // caller who wants them gone deletes the operator.
                        tracing::info!(
                            target: "pylon::auth",
                            "[studio] operator {username} password changed"
                        );
                        (200, serde_json::json!({"ok": true}).to_string())
                    }
                    Err(e) => (
                        match e {
                            pylon_auth::operator::OperatorError::NotFound => 404,
                            _ => 400,
                        },
                        json_error("OPERATOR_INVALID", &e.to_string()),
                    ),
                }
            }
            (u, Method::Delete) => {
                let username = u.trim_start_matches("/admin/operators/").to_string();
                // Keys and the sessions they made for users first, and none
                // may be left: both outlive the operator account and its
                // sessions.
                let access_removed = pylon_auth::operator::list(account_store)
                    .into_iter()
                    .filter(|op| op.username == username)
                    .try_for_each(|op| {
                        ctx.api_keys.delete_for_user(&op.user_id)?;
                        session_store.try_revoke_issued_by(&op.user_id).map(|_| ())
                    });
                let deleted =
                    access_removed.map(|()| pylon_auth::operator::delete(account_store, &username));
                match deleted {
                    Err(e) => {
                        tracing::error!(
                            "[studio] removing the API keys and issued sessions of operator {username} failed: {e}"
                        );
                        (
                            503,
                            json_error(
                                "CREDENTIAL_STORE_FAILED",
                                "The operator was not deleted. Try again.",
                            ),
                        )
                    }
                    Ok(Ok(op)) => {
                        // Revoke every live session for the deleted operator.
                        // Removing the credential alone would leave a working
                        // cookie until it expired, which is not what anyone
                        // means by "remove this person's access".
                        let revoked = session_store.revoke_all_for_user(&op.user_id);
                        // And the sessions they made for users since the first
                        // pass.
                        if let Err(e) = session_store.try_revoke_issued_by(&op.user_id) {
                            tracing::error!(
                                "[studio] ending the sessions that operator {username} made for users failed: {e}"
                            );
                        }
                        tracing::info!(
                            target: "pylon::auth",
                            "[studio] operator {username} deleted, {revoked} session(s) revoked"
                        );
                        (200, serde_json::json!({"deleted": true}).to_string())
                    }
                    Ok(Err(e)) => (404, json_error("OPERATOR_NOT_FOUND", &e.to_string())),
                }
            }
            _ => (
                405,
                json_error("METHOD_NOT_ALLOWED", "unsupported /admin/operators call"),
            ),
        };
        let response = with_security_headers(
            Response::from_string(body)
                .with_status_code(status)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
        );
        let _ = request.respond(response);
        mt.record_request(method.as_str(), status);
        return None;
    }

    // --- /admin/entities: list every entity declared in the
    // manifest, so the dashboard's data browser can render
    // a left-nav of tables without having to scrape the
    // manifest separately. Read-only, same auth as the
    // per-entity browse route below.
    if url == "/admin/entities" && method == Method::Get {
        if !dev_admin_open
            && !verify_admin_or_metrics_auth(
                &request,
                admin_token.as_deref(),
                &cookie_config,
                &session_store,
                &account_store,
                runtime.as_ref(),
            )
        {
            let body = json_error(
                "UNAUTHORIZED",
                "/admin/entities requires PYLON_ADMIN_TOKEN or PYLON_METRICS_TOKEN bearer",
            );
            let response = with_security_headers(
                Response::from_string(body)
                    .with_status_code(401u16)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
            let _ = request.respond(response);
            mt.record_request("GET", 401);
            return None;
        }
        let entities: Vec<serde_json::Value> = runtime
            .manifest()
            .entities
            .iter()
            .map(|e| {
                serde_json::json!({
                    "name": e.name,
                    "fields": e.fields.iter().map(|f| serde_json::json!({
                        "name": f.name,
                        "type": f.field_type,
                        "optional": f.optional,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        let body = serde_json::to_string(&entities).unwrap_or_else(|_| "[]".into());
        let response = with_security_headers(
            Response::from_string(body)
                .with_status_code(200u16)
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
        mt.record_request("GET", 200);
        return None;
    }

    // --- /admin/entities/<E>: paginated row browse for the
    // cloud dashboard's data browser. Accepts PYLON_ADMIN_TOKEN,
    // PYLON_METRICS_TOKEN (for Stack0 Cloud's Data browser / `pylon data`),
    // or an unscoped global admin session via
    // `verify_global_admin_or_metrics_auth` (tenant-scoped admin sessions
    // are rejected).
    //
    // Bypasses entity read-policy because the dashboard
    // operator IS the operator, while redacting serverOnly, User
    // secret, and encrypted columns before serialization.
    //
    // GET /admin/entities/<EntityName>[?limit=N][&after=<id>]
    if let Some(rest) = url.strip_prefix("/admin/entities/") {
        let path = rest.split('?').next().unwrap_or(rest);
        // Bare entity name (no nested path segments). The full
        // CRUD surface (PATCH/DELETE for inline edit) is a v2
        // follow-up; v1 is read-only browse.
        let is_list = !path.is_empty() && !path.contains('/');
        if is_list && method == Method::Get {
            if !dev_admin_open
                && !verify_global_admin_or_metrics_auth(
                    &request,
                    admin_token.as_deref(),
                    &cookie_config,
                    &session_store,
                    &account_store,
                    runtime.as_ref(),
                )
            {
                let body = json_error(
                    "UNAUTHORIZED",
                    "/admin/entities/<E> requires PYLON_ADMIN_TOKEN or PYLON_METRICS_TOKEN bearer",
                );
                let response = with_security_headers(
                    Response::from_string(body)
                        .with_status_code(401u16)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("GET", 401);
                return None;
            }
            if !is_browsable_admin_entity(runtime.manifest(), path) {
                let body = json_error("ENTITY_NOT_FOUND", &format!("Unknown entity: {path}"));
                let response = with_security_headers(
                    Response::from_string(body)
                        .with_status_code(404u16)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("GET", 404);
                return None;
            }
            let qs = url.split_once('?').map(|(_, q)| q).unwrap_or("");
            let limit: usize = qs
                .split('&')
                .find_map(|kv| {
                    let (k, v) = kv.split_once('=')?;
                    if k == "limit" {
                        v.parse().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(50)
                .clamp(1, 200);
            let after: Option<String> = qs.split('&').find_map(|kv| {
                let (k, v) = kv.split_once('=')?;
                if k == "after" {
                    Some(percent_decode_str(v))
                } else {
                    None
                }
            });
            let rows = runtime
                .list_after(path, after.as_deref(), limit + 1)
                .unwrap_or_default();
            let has_more = rows.len() > limit;
            let manifest = runtime.manifest();
            let page: Vec<serde_json::Value> = rows
                .into_iter()
                .take(limit)
                .map(|row| redact_admin_entity_row(manifest, path, row))
                .collect();
            let next_cursor: Option<String> = if has_more {
                page.last()
                    .and_then(|r| r.get("id"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            } else {
                None
            };
            let body = serde_json::json!({
                "data": page,
                "next_cursor": next_cursor,
                "has_more": has_more,
            })
            .to_string();
            let response = with_security_headers(
                Response::from_string(body)
                    .with_status_code(200u16)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                    .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
                    .with_header(
                        Header::from_bytes(
                            "Access-Control-Allow-Origin",
                            cors_origin.as_bytes().to_vec(),
                        )
                        .unwrap(),
                    ),
            );
            let _ = request.respond(response);
            mt.record_request("GET", 200);
            return None;
        }
    }

    // --- /admin/fn/traces: recent function execution traces.
    //
    // Companion to /api/fn/traces but accepts the METRICS token
    // too, so Pylon Cloud's dashboard can stream traces over the
    // same read-only credential it uses for /metrics and
    // /admin/logs/tail. Returns the same FnTrace JSON shape.
    //
    // Why this exists separate from /api/fn/traces: the existing
    // endpoint requires full PYLON_ADMIN_TOKEN (writes + drops
    // permitted). Pylon Cloud stamps a read-only metrics token at
    // provision time, never the full admin token — keeping the
    // dashboard from being able to drop tables would be moot if
    // we required full admin to read traces. New endpoint, same
    // auth shape as /admin/logs/tail, no behavior change on the
    // existing one.
    if url.starts_with("/admin/fn/traces") && method == Method::Get {
        if !dev_admin_open
            && !verify_admin_or_metrics_auth(
                &request,
                admin_token.as_deref(),
                &cookie_config,
                &session_store,
                &account_store,
                runtime.as_ref(),
            )
        {
            let body = json_error(
                    "UNAUTHORIZED",
                    "/admin/fn/traces requires PYLON_ADMIN_TOKEN or PYLON_METRICS_TOKEN bearer in non-dev mode",
                );
            let response = with_security_headers(
                Response::from_string(&body)
                    .with_status_code(401u16)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
            let _ = request.respond(response);
            mt.record_request("GET", 401);
            return None;
        }
        let full_access = dev_admin_open
            || verify_admin_auth(
                &request,
                admin_token.as_deref(),
                &cookie_config,
                &session_store,
                &account_store,
                runtime.as_ref(),
            )
            .is_some();
        let limit: usize = url
            .split_once('?')
            .map(|(_, q)| q)
            .and_then(|q| {
                q.split('&').find_map(|kv| {
                    let (k, v) = kv.split_once('=')?;
                    if k == "limit" {
                        v.parse().ok()
                    } else {
                        None
                    }
                })
            })
            .unwrap_or(100)
            .min(500);
        let traces = match fn_ops_maybe.as_ref() {
            Some(ops) => {
                use pylon_router::FnOps as _;
                let mut traces = ops.recent_traces(limit);
                if !full_access {
                    traces = traces.into_iter().map(metrics_view::trace).collect();
                }
                serde_json::to_string(&traces).unwrap_or_else(|_| "[]".into())
            }
            None => "[]".into(),
        };
        let response = with_security_headers(
            Response::from_string(traces)
                .with_status_code(200u16)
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
        mt.record_request("GET", 200);
        return None;
    }

    // --- /admin/jobs[/...]: read-only job-queue surface for the
    // cloud dashboard. Same auth shape as /admin/fn/traces (accepts
    // PYLON_METRICS_TOKEN via verify_admin_or_metrics_auth). The
    // existing /api/jobs/* surface requires full admin token and
    // also handles writes; this is the read-only sibling.
    //
    //   GET /admin/jobs                   → list jobs
    //   GET /admin/jobs/stats             → stats counters
    //   GET /admin/jobs/dead              → dead-letter queue
    //   GET /admin/jobs/<id>              → one job detail
    //
    // The metrics token gets the jobs without their data (`metrics_view`).
    if url.starts_with("/admin/jobs") && method == Method::Get {
        if !dev_admin_open
            && !verify_admin_or_metrics_auth(
                &request,
                admin_token.as_deref(),
                &cookie_config,
                &session_store,
                &account_store,
                runtime.as_ref(),
            )
        {
            let body = json_error(
                "UNAUTHORIZED",
                "/admin/jobs requires PYLON_ADMIN_TOKEN or PYLON_METRICS_TOKEN bearer",
            );
            let response = with_security_headers(
                Response::from_string(body)
                    .with_status_code(401u16)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
            let _ = request.respond(response);
            mt.record_request("GET", 401);
            return None;
        }
        let full_access = dev_admin_open
            || verify_admin_auth(
                &request,
                admin_token.as_deref(),
                &cookie_config,
                &session_store,
                &account_store,
                runtime.as_ref(),
            )
            .is_some();
        let list = |jobs: Vec<crate::jobs::Job>| {
            if full_access {
                serde_json::to_string(&jobs)
            } else {
                serde_json::to_string(&jobs.iter().map(metrics_view::job).collect::<Vec<_>>())
            }
            .unwrap_or_else(|_| "[]".into())
        };
        let path = url.split('?').next().unwrap_or(url.as_str());
        let body: String = if path == "/admin/jobs/stats" {
            serde_json::to_string(&job_queue.stats()).unwrap_or_else(|_| "{}".into())
        } else if path == "/admin/jobs/dead" {
            list(job_queue.dead_letters())
        } else if path == "/admin/jobs" {
            let status_filter = url
                .split("status=")
                .nth(1)
                .and_then(|s| s.split('&').next());
            let queue_filter = url.split("queue=").nth(1).and_then(|s| s.split('&').next());
            let limit: usize = url
                .split("limit=")
                .nth(1)
                .and_then(|s| s.split('&').next())
                .and_then(|s| s.parse().ok())
                .unwrap_or(100)
                .min(500);
            list(job_queue.list_jobs(status_filter, queue_filter, limit))
        } else if let Some(job_id) = path.strip_prefix("/admin/jobs/") {
            if job_id.is_empty() {
                "{}".into()
            } else {
                match job_queue.get_job(job_id) {
                    Some(job) if full_access => {
                        serde_json::to_string(&job).unwrap_or_else(|_| "{}".into())
                    }
                    Some(job) => metrics_view::job(&job).to_string(),
                    None => {
                        let nf = json_error("NOT_FOUND", "Job not found");
                        let response = with_security_headers(
                            Response::from_string(nf)
                                .with_status_code(404u16)
                                .with_header(
                                    Header::from_bytes("Content-Type", "application/json").unwrap(),
                                ),
                        );
                        let _ = request.respond(response);
                        mt.record_request("GET", 404);
                        return None;
                    }
                }
            }
        } else {
            "{}".into()
        };
        let response = with_security_headers(
            Response::from_string(body)
                .with_status_code(200u16)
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
        mt.record_request("GET", 200);
        return None;
    }

    // --- /admin/workflows[/...]: read-only workflow surface.
    //
    //   GET /admin/workflows/definitions  → registered workflow defs
    //   GET /admin/workflows              → instances (optional ?status=)
    //   GET /admin/workflows/<id>         → one instance detail
    if url.starts_with("/admin/workflows") && method == Method::Get {
        if !dev_admin_open
            && !verify_admin_or_metrics_auth(
                &request,
                admin_token.as_deref(),
                &cookie_config,
                &session_store,
                &account_store,
                runtime.as_ref(),
            )
        {
            let body = json_error(
                "UNAUTHORIZED",
                "/admin/workflows requires PYLON_ADMIN_TOKEN or PYLON_METRICS_TOKEN bearer",
            );
            let response = with_security_headers(
                Response::from_string(body)
                    .with_status_code(401u16)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
            let _ = request.respond(response);
            mt.record_request("GET", 401);
            return None;
        }
        let full_access = dev_admin_open
            || verify_admin_auth(
                &request,
                admin_token.as_deref(),
                &cookie_config,
                &session_store,
                &account_store,
                runtime.as_ref(),
            )
            .is_some();
        let path = url.split('?').next().unwrap_or(url.as_str());
        let body: String = if path == "/admin/workflows/definitions" {
            serde_json::to_string(&workflow_engine.definitions()).unwrap_or_else(|_| "[]".into())
        } else if path == "/admin/workflows" {
            let status_filter: Option<crate::workflows::WorkflowStatus> = url
                .split("status=")
                .nth(1)
                .and_then(|s| s.split('&').next())
                .and_then(|s| match s {
                    "running" => Some(crate::workflows::WorkflowStatus::Running),
                    "completed" => Some(crate::workflows::WorkflowStatus::Completed),
                    "failed" => Some(crate::workflows::WorkflowStatus::Failed),
                    "waiting" => Some(crate::workflows::WorkflowStatus::WaitingForEvent),
                    "sleeping" => Some(crate::workflows::WorkflowStatus::Sleeping),
                    "pending" => Some(crate::workflows::WorkflowStatus::Pending),
                    "cancelled" => Some(crate::workflows::WorkflowStatus::Cancelled),
                    _ => None,
                });
            let runs = workflow_engine.list(status_filter.as_ref());
            if full_access {
                serde_json::to_string(&runs)
            } else {
                serde_json::to_string(&runs.iter().map(metrics_view::workflow).collect::<Vec<_>>())
            }
            .unwrap_or_else(|_| "[]".into())
        } else if let Some(wf_id) = path.strip_prefix("/admin/workflows/") {
            if wf_id.is_empty() {
                "{}".into()
            } else {
                match workflow_engine.get(wf_id) {
                    Some(wf) if full_access => {
                        serde_json::to_string(&wf).unwrap_or_else(|_| "{}".into())
                    }
                    Some(wf) => metrics_view::workflow(&wf).to_string(),
                    None => {
                        let nf = json_error("NOT_FOUND", "Workflow instance not found");
                        let response = with_security_headers(
                            Response::from_string(nf)
                                .with_status_code(404u16)
                                .with_header(
                                    Header::from_bytes("Content-Type", "application/json").unwrap(),
                                ),
                        );
                        let _ = request.respond(response);
                        mt.record_request("GET", 404);
                        return None;
                    }
                }
            }
        } else {
            "{}".into()
        };
        let response = with_security_headers(
            Response::from_string(body)
                .with_status_code(200u16)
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
        mt.record_request("GET", 200);
        return None;
    }

    Some(request)
}
