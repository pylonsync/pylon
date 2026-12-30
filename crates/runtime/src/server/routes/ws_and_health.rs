//! Canonical host redirects, WebSocket upgrades (/shard, /ws), health probes, and /metrics.

use std::io::Read;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::http_transport::{Header, Method, Response};

use crate::server::context::{RequestMeta, ServerContext};
use crate::server::*;

pub(super) fn try_handle(
    ctx: &ServerContext,
    meta: &RequestMeta,
    mut request: crate::http_transport::Request,
) -> Option<crate::http_transport::Request> {
    let rt = &ctx.runtime;
    let runtime = &ctx.runtime;
    let session_store = &ctx.session_store;
    let ws_hub = &ctx.ws_hub;
    let sse_hub = &ctx.sse_hub;
    let reactive_registry = &ctx.reactive_registry;
    let rbr = &ctx.rooms_bridge;
    let mt = &ctx.metrics;
    let account_store = &ctx.account_store;
    let job_queue = &ctx.job_queue;
    let workflow_engine = &ctx.workflow_engine;
    let fn_ops_ref = &ctx.fn_ops_maybe;
    let shards_ref = &ctx.shard_registry;
    let wasm_host_ref = &ctx.wasm_shards;
    let cors_allowlist = &ctx.cors_allowlist;
    let cookie_config = &ctx.cookie_config;
    let ws_auth = &ctx.ws_auth;
    let snapshot_fetcher = &ctx.snapshot_fetcher;
    let admin_token = &ctx.admin_token;
    let stream_limiter = &ctx.stream_limiter;
    let is_dev = ctx.is_dev;
    let start_time = ctx.start_time;
    let method = meta.method.clone();
    let url = &meta.url;
    let req_origin_header = &meta.req_origin_header;
    let cors_origin = &meta.cors_origin;
    let dev_admin_open = meta.dev_admin_open;
    let dispatch_peer_ip = meta.dispatch_peer_ip;
    let dispatch_peer_ip_str = &meta.dispatch_peer_ip_str;
    let shard_forwarded_ip = &meta.shard_forwarded_ip;

    // --- Canonical apex↔www redirect (opt-in: PYLON_CANONICAL_HOST) ---
    // When a project picks a canonical custom domain (Vercel-style), the
    // OTHER sibling (apex↔www) 308-redirects to it. Scoped to EXACTLY that
    // sibling — `<app>.fly.dev`, `<slug>.pyln.dev`, the Fly health-check
    // host, localhost, and unrelated domains are never touched. WS upgrades
    // and the /health + /metrics probes are skipped so infra paths keep
    // answering on any host. 308 preserves method + body + path + query.
    if let Some(canonical) = canonical_host() {
        let is_probe = url == "/health"
            || url == "/health/deep"
            || url == "/health/ready"
            || url == "/metrics";
        let is_ws_upgrade = request.headers().iter().any(|h| {
            h.field.equiv("Upgrade") && h.value.as_str().eq_ignore_ascii_case("websocket")
        });
        if !is_probe && !is_ws_upgrade {
            // Public host: prefer X-Forwarded-Host (Fly's edge sets it).
            let mut fwd_host: Option<String> = None;
            let mut raw_host: Option<String> = None;
            for h in request.headers().iter() {
                if h.field.equiv("X-Forwarded-Host") {
                    fwd_host = Some(h.value.as_str().to_string());
                } else if h.field.equiv("Host") {
                    raw_host = Some(h.value.as_str().to_string());
                }
            }
            let host = fwd_host
                .or(raw_host)
                .map(|h| h.split(':').next().unwrap_or("").to_ascii_lowercase())
                .unwrap_or_default();
            if let Some(target) = canonical_redirect_target(canonical, &host, &url) {
                let response = with_security_headers(
                    Response::from_string("")
                        .with_status_code(308u16)
                        .with_header(
                            Header::from_bytes("Location", target.as_bytes().to_vec()).unwrap(),
                        )
                        .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
                        .with_header(Header::from_bytes("Vary", "Host, X-Forwarded-Host").unwrap()),
                );
                let _ = request.respond(response);
                mt.record_request(method.as_str(), 308);
                return None;
            }
        }
    }

    // --- Shard WebSocket on the main HTTP port: /shard ---
    //
    // Same protocol and auth as the dedicated shard port (port + 3),
    // reachable through any proxy that forwards WebSocket upgrades on
    // 443. The socket leaves tiny_http after the 101 (upgrade_detached)
    // and runs on the shard connection runtime, so thousands of game
    // connections do not each hold an HTTP worker thread.
    // Machine-to-machine shard operations (see shard_cluster), signed
    // with the cluster key.
    if url == "/_pylon/shards/op" && method == Method::Post {
        let reply_json = |request: crate::http_transport::Request, status: u16, body: String| {
            let _ = request.respond(
                Response::from_string(body)
                    .with_status_code(status)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
        };
        let Some(host) = wasm_host_ref.clone() else {
            reply_json(request, 404, json_error("NOT_FOUND", "no shard host"));
            return None;
        };
        let signature = request
            .headers()
            .iter()
            .find(|h| h.field.equiv(crate::shard_cluster::AUTH_HEADER))
            .map(|h| h.value.as_str().to_string());
        let mut body = Vec::new();
        if let Err(read_err) =
            std::io::Read::read_to_end(&mut request.as_reader().take(1 << 20), &mut body)
        {
            let (status, code, msg) = if read_err.kind() == std::io::ErrorKind::TimedOut {
                (408u16, "REQUEST_TIMEOUT", "Request body read timed out")
            } else {
                (400u16, "INVALID_BODY", "Incomplete request body")
            };
            reply_json(request, status, json_error(code, msg));
            mt.record_request("POST", status);
            return None;
        }
        if let Err(why) = signature
            .as_deref()
            .ok_or("missing signature")
            .and_then(|sig| {
                let me = host
                    .machine_id()
                    .ok_or("this machine is not in the shard directory")?;
                crate::shard_cluster::verify(me, sig, &body)
            })
        {
            reply_json(request, 401, json_error("UNAUTHORIZED", why));
            mt.record_request("POST", 401);
            return None;
        }
        let reply = match serde_json::from_slice::<crate::shard_cluster::RemoteOp>(&body) {
            Ok(op) => host.run_remote(op),
            Err(e) => crate::shard_cluster::RemoteReply::Err {
                code: "BAD_REQUEST".into(),
                message: e.to_string(),
            },
        };
        reply_json(
            request,
            200,
            serde_json::to_string(&reply).unwrap_or_default(),
        );
        mt.record_request("POST", 200);
        return None;
    }

    // A shard request (its WebSocket, SSE stream, or inputs) for a shard
    // another machine runs goes there (see shard_route). A request a
    // machine already forwarded is served here.
    if shard_forwarded_ip.is_none() {
        if let (Some(host), Some(shard_id)) =
            (wasm_host_ref.as_ref(), crate::shard_route::shard_of(&url))
        {
            if let pylon_realtime::ShardLocation::Remote {
                machine_id,
                address,
                fly_replay,
            } = crate::shard_route::locate(host.as_ref(), &shard_id, dispatch_peer_ip)
            {
                let upgrade = request.headers().iter().any(|h| {
                    h.field.equiv("Upgrade") && h.value.as_str().eq_ignore_ascii_case("websocket")
                });
                let method_str = request.method().as_str().to_string();
                // A proxied WebSocket holds a per-IP shard connection
                // slot and a proxied stream a stream slot, as they would
                // here.
                let slot: Option<crate::shard_route::Slot> = if fly_replay.is_some() {
                    None
                } else if upgrade {
                    match crate::shard_ws::admit_main_port(dispatch_peer_ip) {
                        Ok(g) => Some(Box::new(g)),
                        Err(message) => {
                            let _ = request.respond(
                                Response::from_string(json_error("TOO_MANY_CONNECTIONS", message))
                                    .with_status_code(429u16),
                            );
                            mt.record_request(&method_str, 429);
                            return None;
                        }
                    }
                } else if crate::shard_route::is_stream(&url) {
                    match stream_limiter.acquire(dispatch_peer_ip) {
                        Some(g) => Some(Box::new(g)),
                        None => {
                            let _ = request.respond(
                                Response::from_string(json_error(
                                    "TOO_MANY_STREAMS",
                                    "Too many open streams from this address",
                                ))
                                .with_status_code(503u16),
                            );
                            mt.record_request(&method_str, 503);
                            return None;
                        }
                    }
                } else {
                    None
                };
                let status = crate::shard_route::route(
                    request,
                    crate::shard_route::Target {
                        machine_id: &machine_id,
                        address: address.as_deref(),
                        fly_replay: fly_replay.as_deref(),
                    },
                    &dispatch_peer_ip_str,
                    slot,
                );
                mt.record_request(&method_str, status);
                return None;
            }
        }
    }

    // Where a shard client connects over WebTransport, and the hashes of
    // the certificates it may present. Public: they are no secret, and
    // a client asks before it has a session, often from the app's own
    // origin rather than the API's (so the CORS header).
    if url == "/_pylon/shard/webtransport" && method == Method::Get {
        let (status, body) = match crate::shard_wt::endpoint_info_json() {
            Some(body) => (200, body),
            None => (
                404,
                json_error("WEBTRANSPORT_OFF", "this app does not serve WebTransport"),
            ),
        };
        let response = with_security_headers(
            Response::from_string(body)
                .with_status_code(status)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
                .with_header(
                    Header::from_bytes(
                        "Access-Control-Allow-Origin",
                        cors_origin.as_bytes().to_vec(),
                    )
                    .unwrap(),
                )
                .with_header(Header::from_bytes("Vary", "Origin").unwrap()),
        );
        let _ = request.respond(response);
        mt.record_request("GET", status);
        return None;
    }

    if (url == "/shard" || url.starts_with("/shard?")) && method == Method::Get {
        let respond_json = |request: crate::http_transport::Request,
                            status: u16,
                            code: &str,
                            msg: &str| {
            let response = with_security_headers(
                Response::from_string(json_error(code, msg))
                    .with_status_code(status)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
            let _ = request.respond(response);
        };
        let Some(registry) = shards_ref.clone() else {
            respond_json(
                request,
                503,
                "SHARDS_NOT_AVAILABLE",
                "Shard system is not configured",
            );
            mt.record_request("GET", 503);
            return None;
        };
        let header = |name: &'static str| {
            request
                .headers()
                .iter()
                .find(|h| h.field.equiv(name))
                .map(|h| h.value.as_str().to_string())
        };
        let key = header("Sec-WebSocket-Key");
        let is_upgrade = header("Upgrade").is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
        let Some(key) = key.filter(|_| is_upgrade) else {
            respond_json(
                request,
                400,
                "BAD_UPGRADE",
                "Sec-WebSocket-Key + Upgrade headers required",
            );
            mt.record_request("GET", 400);
            return None;
        };
        let guard = match crate::shard_ws::admit_main_port(dispatch_peer_ip) {
            Ok(guard) => guard,
            Err(message) => {
                respond_json(request, 429, "TOO_MANY_CONNECTIONS", message);
                mt.record_request("GET", 429);
                return None;
            }
        };
        let headers: Vec<(String, String)> = request
            .headers()
            .iter()
            .map(|h| (h.field.as_str().to_string(), h.value.as_str().to_string()))
            .collect();
        let mut response = crate::http_transport::Response::empty(101)
            .with_header(Header::from_bytes(&b"Upgrade"[..], &b"websocket"[..]).unwrap())
            .with_header(Header::from_bytes(&b"Connection"[..], &b"Upgrade"[..]).unwrap())
            .with_header(
                Header::from_bytes(
                    &b"Sec-WebSocket-Accept"[..],
                    crate::ws::ws_accept_value(&key).as_bytes(),
                )
                .unwrap(),
            );
        if let Some(proto) = crate::shard_ws::chosen_subprotocol(
            headers.iter().map(|(k, v)| (k.as_str(), v.as_str())),
        ) {
            if let Ok(h) = Header::from_bytes(&b"Sec-WebSocket-Protocol"[..], proto.as_bytes()) {
                response = response.with_header(h);
            }
        }
        let uri = url.to_string();
        match request.upgrade_async("websocket", response) {
            Ok(upgrade) => {
                crate::shard_ws::serve_upgraded(
                    upgrade,
                    guard,
                    uri,
                    headers,
                    registry,
                    Arc::clone(ws_auth),
                );
                mt.record_request("GET", 101);
            }
            // HTTP/2 or non-upgrade connection: cannot perform HTTP/1.1 101
            // upgrade on this connection.
            Err(request) => {
                respond_json(
                        request,
                        501,
                        "SHARD_UPGRADE_UNSUPPORTED",
                        "Shard WebSockets on this port need plain HTTP behind a TLS proxy; connect to the shard port (HTTP port + 3) instead",
                    );
                mt.record_request("GET", 501);
            }
        }
        return None;
    }

    // --- WebSocket multiplex on the main HTTP port ---
    //
    // Reverse proxies that pass `Upgrade: websocket` through (Cloudflare,
    // Caddy, recent Vercel rewrites) can't reach `:4322` — they only
    // see the public 443. Accepting `wss://<host>/api/sync/ws` here
    // means clients don't need a separate WS host config: the same
    // origin serves HTTP + WS, the framework's deriveWsUrl in
    // @pylonsync/sync defaults to this path, and the dedicated `:4322`
    // listener stays as a fallback for raw-TCP deployments.
    //
    // Path is /api/sync/ws so it sits under existing `/api/*` rewrite
    // rules without forcing operators to add a new proxy entry.
    if url == "/api/sync/ws" && method == Method::Get {
        if let Some(mut upgrade_req) =
            crate::ws::inspect_ws_upgrade(request.headers(), &[cookie_config.name.as_str()])
        {
            upgrade_req.client_ip = Some(dispatch_peer_ip_str.clone());
            // CSWSH defense: an upgrade authenticated by the AMBIENT
            // session cookie must originate from a trusted Origin.
            // Browsers auto-attach the victim's cookie to a cross-origin
            // WS handshake, so without this gate an attacker page could
            // open an authenticated socket as the victim (the HTTP API is
            // already CORS/allowlist-gated; the WS upgrade was not).
            // Explicit bearer/subprotocol auth is non-ambient and exempt.
            // The cookie counts (alone, or in place of a stale explicit
            // token) only from a trusted Origin; see `request_auth`.
            let identity = ws_auth.identify(
                &upgrade_req.credentials,
                crate::request_auth::Surface::App,
                || {
                    ws_cookie_origin_trusted(
                        req_origin_header.as_deref(),
                        &cors_allowlist,
                        upgrade_req.credentials.host.as_deref(),
                        is_dev,
                    )
                },
            );
            if identity.as_ref().is_ok_and(|id| id.cookie_refused) {
                tracing::warn!(
                    "[ws] rejected cookie-authed upgrade from untrusted origin {:?} — \
                         add it to manifest.auth.trustedOrigins or PYLON_CORS_ORIGIN",
                    req_origin_header
                );
                let response = with_security_headers(
                    Response::from_string(json_error(
                        "WS_ORIGIN_FORBIDDEN",
                        "WebSocket upgrade with cookie auth requires a trusted Origin",
                    ))
                    .with_status_code(403u16)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
                );
                let _ = request.respond(response);
                mt.record_request("GET", 403);
                return None;
            }
            let slot = match ws_hub.admission().admit(&dispatch_peer_ip_str) {
                Ok(slot) => slot,
                Err(refused) => {
                    let response = with_security_headers(
                        Response::from_string(json_error(refused.code, &refused.message))
                            .with_status_code(refused.status)
                            .with_header(
                                Header::from_bytes("Content-Type", "application/json").unwrap(),
                            )
                            .with_header(
                                Header::from_bytes("Retry-After", refused.retry_after.to_string())
                                    .unwrap(),
                            ),
                    );
                    let _ = request.respond(response);
                    mt.record_request("GET", refused.status);
                    return None;
                }
            };
            let hub = Arc::clone(ws_hub);
            let auth = Arc::clone(ws_auth);
            let fetcher = snapshot_fetcher.clone();
            let reactive = Arc::clone(reactive_registry);
            let rooms_bridge = Arc::clone(rbr);
            std::thread::Builder::new()
                .name("ws-upgrade".into())
                .stack_size(crate::ws::CONNECTION_STACK_BYTES)
                .spawn(move || {
                    crate::ws::handle_http_upgrade(
                        request,
                        upgrade_req,
                        identity,
                        hub,
                        auth,
                        Some(fetcher),
                        Some(reactive),
                        Some(rooms_bridge),
                        slot,
                    );
                })
                .ok();
            mt.record_request("GET", 101);
            return None;
        }
        // Missing Upgrade headers — fall through to a plain 400.
        let response = with_security_headers(
            Response::from_string(json_error(
                "BAD_UPGRADE",
                "Sec-WebSocket-Key + Upgrade headers required",
            ))
            .with_status_code(400u16)
            .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
        );
        let _ = request.respond(response);
        mt.record_request("GET", 400);
        return None;
    }

    // --- Deep health: shallow /health + a 2s responsive-
    // ness probe on the bun function runtime and, on Postgres, a
    // 2s database probe (a free pool slot + SELECT 1). Distinct route so
    // operators can choose: /health for "is the listener up?"
    // (Fly's default — fast, never blocks on app state), or
    // /health/deep for "is the runtime responsive enough to
    // serve real requests?". Today's incident showed why both
    // matter: /health stayed green while every function call
    // got killed at the 30s timeout, taking 150 functions
    // offline during respawn — flipping Fly's probe to
    // /health/deep makes the proxy see the thrash and route
    // around the machine until it recovers.
    // --- Readiness: 503 until the SSR warm-up has rendered a page on
    // every runner (bounded by PYLON_SSR_WARM_TIMEOUT_SECS). A deploy
    // waits for it before sending traffic; /health stays the liveness
    // check and answers at once.
    if url == "/health/ready" && method == Method::Get {
        let (status, state) = readiness(
            DRAINING.load(Ordering::SeqCst),
            crate::frontend::ssr_ready(),
        );
        let body = serde_json::json!({
            "status": state,
            "uptime_secs": start_time.elapsed().as_secs(),
        })
        .to_string();
        let response = with_security_headers(
            Response::from_string(&body)
                .with_status_code(status)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap()),
        );
        let _ = request.respond(response);
        mt.record_request("GET", status);
        return None;
    }

    if url == "/health/deep" && method == Method::Get {
        let uptime = start_time.elapsed().as_secs();
        let probe = ctx.deep_health.check(|| {
            match fn_ops_ref.as_deref() {
                Some(ops) => ops.pool.health_probe(std::time::Duration::from_secs(2)),
                None => Ok(()), // no runtime configured = nothing to probe
            }
            // The database too: a pool that cannot hand out a connection
            // fails every request while the listener still answers /health.
            .and_then(|()| match rt.pg_shared_pool() {
                Some(pool) => pool
                    .health_probe(std::time::Duration::from_secs(2))
                    .map_err(|e| format!("database: {e}")),
                None => Ok(()),
            })
        });
        let (status, runtime_status, reason) = match probe {
            Ok(()) => (200u16, "ok", String::new()),
            Err(reason) => {
                let operator = dev_admin_open
                    || verify_admin_or_metrics_auth(
                        &request,
                        admin_token.as_deref(),
                        &cookie_config,
                        &session_store,
                        &account_store,
                        runtime.as_ref(),
                    );
                (
                    503u16,
                    "degraded",
                    deep_health::reason_for(operator, reason),
                )
            }
        };
        let body = serde_json::json!({
            "status": runtime_status,
            "version": "0.1.0",
            "uptime_secs": uptime,
            "runtime": {
                "alive": runtime_status == "ok",
                "reason": reason,
            },
        })
        .to_string();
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
        mt.record_request("GET", status);
        return None;
    }

    // --- Health check: fast path before auth or body parsing ---
    if url == "/health" && method == Method::Get {
        let uptime = start_time.elapsed().as_secs();
        let body = serde_json::json!({
            "status": "ok",
            "version": "0.1.0",
            "uptime_secs": uptime,
        })
        .to_string();

        let response = with_security_headers(
            Response::from_string(&body)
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
        return None;
    }

    // --- Metrics endpoint: fast path before rate-limit / body parsing.
    // Gate behind admin auth in non-dev to prevent leakage of function
    // names, request volumes, and error rates to the public internet.
    // Dev mode stays open so local Prometheus scrapers just work.
    if url == "/metrics" && method == Method::Get {
        // /metrics accepts THREE auth paths (see
        // `verify_admin_or_metrics_auth`):
        //   1. PYLON_ADMIN_TOKEN bearer  — operator / Prometheus
        //   2. PYLON_METRICS_TOKEN bearer — Pylon Cloud's
        //      per-project read-only path
        //   3. Session cookie → admin user — lets Studio admins
        //      poll /metrics from the dashboard without holding
        //      the bare admin token.
        // Dev-mode keeps the endpoint open so local Prometheus
        // scrapers just work.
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
                "/metrics requires PYLON_ADMIN_TOKEN or PYLON_METRICS_TOKEN bearer in non-dev mode",
            );
            let response = with_security_headers(
                Response::from_string(&body)
                    .with_status_code(401u16)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
            let _ = request.respond(response);
            return None;
        }
        let prefers_prometheus = request.headers().iter().any(|h| {
            (h.field.as_str() == "Accept" || h.field.as_str() == "accept")
                && (h.value.as_str().contains("text/plain")
                    || h.value.as_str().contains("application/openmetrics-text"))
        });
        let memory = crate::memory::snapshot();
        // Filesystem of the SQLite file. None on Postgres and in-memory.
        let disk = rt
            .db_path()
            .and_then(|p| crate::disk::usage(std::path::Path::new(&p)));
        let (body, content_type) = if prefers_prometheus {
            let mut text = mt.prometheus();
            if let Some(m) = &memory {
                text.push_str(&m.prometheus());
            }
            if let Some(d) = &disk {
                text.push_str(&d.prometheus());
            }
            text.push_str(&crate::shard_metrics::prometheus_opt(&shards_ref));
            (text, "text/plain; version=0.0.4")
        } else {
            // Augment the bare HTTP snapshot with live operational
            // stats so the Studio Overview can render jobs/workflows/
            // ws/sse without N more round-trips. Each accessor is a
            // cheap atomic load or single mutex snapshot — fine to
            // call on every /metrics fetch.
            let mut snap = mt.snapshot();
            if let Some(obj) = snap.as_object_mut() {
                let job_stats = job_queue.stats();
                obj.insert(
                    "jobs".to_string(),
                    serde_json::json!({
                        "pending": job_stats.pending,
                        "running": job_stats.running,
                        "completed": job_stats.completed,
                        "failed": job_stats.failed,
                        "dead": job_stats.dead,
                        "handlers": job_stats.handlers,
                    }),
                );
                obj.insert(
                    "workflows".to_string(),
                    serde_json::to_value(workflow_engine.status_counts())
                        .expect("workflow counts serialize as integers"),
                );
                obj.insert(
                    "realtime".to_string(),
                    serde_json::json!({
                        "ws_connections": ws_hub.client_count(),
                        "sse_connections": sse_hub.client_count(),
                    }),
                );
                if let Some(m) = &memory {
                    obj.insert("memory".to_string(), m.to_json());
                }
                if let Some(d) = &disk {
                    obj.insert("disk".to_string(), d.to_json());
                }
                if let Some(reg) = &shards_ref {
                    obj.insert(
                        "shards".to_string(),
                        crate::shard_metrics::json(reg.as_ref()),
                    );
                }
            }
            (snap.to_string(), "application/json")
        };
        let response = with_security_headers(
            Response::from_string(body)
                .with_status_code(200u16)
                .with_header(Header::from_bytes("Content-Type", content_type).unwrap())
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
