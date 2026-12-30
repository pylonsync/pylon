//! Shard SSE streams (/api/shards/:id/connect), fn-stream resume (/api/fn-streams/:id), and streaming functions (/api/fn/:name).

use std::sync::Arc;

use crate::http_transport::{Header, Method, Response};

use crate::live_connections::EndsWith;
use crate::server::context::{AuthedRequest, RequestMeta, ServerContext};
use crate::server::fn_calls::{call_owner, PER_USER_ENV};
use crate::server::*;

pub(super) fn try_handle(
    ctx: &ServerContext,
    meta: &RequestMeta,
    authed: &AuthedRequest,
    body: &str,
    request: crate::http_transport::Request,
) -> Option<crate::http_transport::Request> {
    let mt = &ctx.metrics;
    let fn_ops_dyn = &ctx.fn_ops_dyn;
    let shards_ref = &ctx.shard_registry;
    let stream_limiter = &ctx.stream_limiter;
    let stream_hub = &ctx.stream_hub;
    let method = meta.method.clone();
    let url = &meta.url;
    let cors_origin = &meta.cors_origin;
    let dispatch_peer_ip = meta.dispatch_peer_ip;
    let peer_ip = &authed.peer_ip;
    let auth_ctx = &authed.auth_ctx;
    let ws_auth = &ctx.ws_auth;
    let watch_stream = |stream: &Arc<crate::stream_hub::StreamEntry>| {
        StreamWatch::new(
            ws_auth,
            authed.auth_token.as_deref(),
            authed.surface,
            auth_ctx,
            stream,
        )
    };

    // --- GET /api/shards/:id/connect — SSE snapshot stream ---
    if method == Method::Get {
        if let Some(rest) = url.strip_prefix("/api/shards/") {
            let rest = rest.split('?').next().unwrap_or(rest);
            if let Some(shard_id) = rest.strip_suffix("/connect") {
                // Require an authenticated user. Shard SSE streams state
                // snapshots tick-by-tick; an anonymous subscriber can
                // both read that state AND influence via push_input (see
                // the WS handler). Gate at the transport layer.
                if auth_ctx.user_id.is_none() {
                    let err = json_error(
                        "AUTH_REQUIRED",
                        "Shard connect requires an authenticated session",
                    );
                    let response = with_security_headers(
                        Response::from_string(&err)
                            .with_status_code(401u16)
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
                    mt.record_request("GET", 401);
                    return None;
                }
                let shards = match &shards_ref {
                    Some(s) => Arc::clone(s),
                    None => {
                        let err =
                            json_error("SHARDS_NOT_AVAILABLE", "Shard system is not configured");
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
                        mt.record_request("GET", 503);
                        return None;
                    }
                };
                let shard = match shards.get(shard_id) {
                    Some(s) => s,
                    None => {
                        let err = json_error(
                            "SHARD_NOT_FOUND",
                            &format!("Shard \"{shard_id}\" not found"),
                        );
                        let response = with_security_headers(
                            Response::from_string(&err)
                                .with_status_code(404u16)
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
                        mt.record_request("GET", 404);
                        return None;
                    }
                };

                // SSE carries text: a shard with a binary codec, or one
                // that replicates entities, is WebSocket-only.
                if !matches!(
                    shard.snapshot_format(),
                    pylon_realtime::SnapshotFormat::Json
                        | pylon_realtime::SnapshotFormat::JsonCompact
                ) || shard.replicates()
                {
                    let err = json_error(
                            "SHARD_CODEC_NOT_SSE",
                            "This shard sends binary frames (a binary codec or entity replication); connect over the shard WebSocket",
                        );
                    let response = with_security_headers(
                        Response::from_string(&err)
                            .with_status_code(406u16)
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
                    mt.record_request("GET", 406);
                    return None;
                }

                // Subscriber ID from ?sid= query param, else the authed user,
                // else a generated anonymous ID.
                let sub_id = url
                    .split("sid=")
                    .nth(1)
                    .and_then(|s| s.split('&').next())
                    .map(|s| s.to_string())
                    .or_else(|| auth_ctx.user_id.clone())
                    .unwrap_or_else(|| {
                        format!(
                            "anon_{}",
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_nanos()
                        )
                    });
                let subscriber_id = pylon_realtime::SubscriberId::new(sub_id);

                let (tx, streaming_body) = bounded_stream(SHARD_STREAM_BUFFER_CAPACITY);

                // A shard ticket from X-Pylon-Shard-Ticket or `?ticket=`
                // (EventSource cannot set headers; tickets are short-lived).
                let ticket = request
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("X-Pylon-Shard-Ticket"))
                    .map(|h| h.value.as_str().to_string())
                    .or_else(|| {
                        url.split_once('?').and_then(|(_, q)| {
                            q.split('&')
                                .find_map(|kv| kv.strip_prefix("ticket=").map(percent_decode_str))
                        })
                    });
                let shard_auth =
                    match crate::shard_tickets::shard_auth(&auth_ctx, ticket.as_deref()) {
                        Ok(a) => a,
                        Err(e) => {
                            let err = json_error("INVALID_TICKET", &e.to_string());
                            let response = with_security_headers(
                                Response::from_string(&err)
                                    .with_status_code(401u16)
                                    .with_header(
                                        Header::from_bytes("Content-Type", "application/json")
                                            .unwrap(),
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
                            mt.record_request("GET", 401);
                            return None;
                        }
                    };
                let queue = match shard.add_queued_subscriber(subscriber_id.clone(), &shard_auth) {
                    Ok(q) => q,
                    Err(e) => {
                        let (status, code) = match &e {
                            pylon_realtime::ShardError::Unauthorized(_) => (403u16, "UNAUTHORIZED"),
                            _ => (429u16, "SUBSCRIBE_FAILED"),
                        };
                        let err = json_error(code, &e.to_string());
                        let response = with_security_headers(
                            Response::from_string(&err)
                                .with_status_code(status)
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
                        mt.record_request("GET", status);
                        return None;
                    }
                };

                // Pump: move frames from the subscriber's outbound queue
                // into the HTTP stream. The tick thread only pushes into
                // the queue, so a slow HTTP client never stalls the shard;
                // its queue drops old snapshots and, if it stops reading
                // entirely, closes. A heartbeat keeps idle proxies from
                // cutting the stream.
                {
                    let shard_cleanup = Arc::clone(&shard);
                    // Closing the queue wakes the pump, which then stops.
                    let watch = {
                        let (shard, queue) = (Arc::clone(&shard), Arc::clone(&queue));
                        ws_auth.watch(
                            authed.auth_token.as_deref(),
                            authed.surface,
                            auth_ctx,
                            EndsWith::Identity,
                            move || {
                                shard.remove_queued_subscriber(&queue);
                            },
                        )
                    };
                    std::thread::spawn(move || {
                        let _watch = watch;
                        'pump: loop {
                            let chunk = match queue.pop_blocking(std::time::Duration::from_secs(30))
                            {
                                Some(frame) => {
                                    // Format as SSE with an id: line carrying the tick
                                    // number so clients can resume with Last-Event-ID.
                                    let mut chunk = format!("id: {}\n", frame.tick).into_bytes();
                                    crate::sse_frame::push_data(&mut chunk, &frame.bytes);
                                    chunk.push(b'\n');
                                    chunk
                                }
                                None if queue.is_closed() || !shard_cleanup.is_running() => break,
                                None => b": heartbeat\n\n".to_vec(),
                            };
                            // The HTTP writer drains `tx`; when the client is
                            // slow it fills. Wait, but stop once the queue
                            // closes (the client stopped reading).
                            let mut pending = chunk;
                            loop {
                                match tx.try_send(pending) {
                                    Ok(()) => break,
                                    Err(std::sync::mpsc::TrySendError::Full(back)) => {
                                        if queue.is_closed() {
                                            break 'pump;
                                        }
                                        pending = back;
                                        std::thread::sleep(std::time::Duration::from_millis(20));
                                    }
                                    Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                                        break 'pump;
                                    }
                                }
                            }
                        }
                        // This connection only: another with the same
                        // subscriber id keeps its subscription.
                        shard_cleanup.remove_queued_subscriber(&queue);
                    });
                }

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
                    None,
                    None,
                ));
                // Hand the request + stream over to a dedicated stream
                // thread holding a StreamLimiter slot — the worker
                // returns immediately so its dispatch slot frees for
                // the next short request. Streams have their own cap
                // (PYLON_STREAM_INFLIGHT_MAX + PYLON_STREAM_PER_IP_MAX)
                // so a flood of streams can't starve normal traffic.
                if let Err(request) = spawn_streaming_response(
                    request,
                    response,
                    &stream_limiter,
                    dispatch_peer_ip,
                    Arc::clone(mt),
                    "GET".to_string(),
                    200,
                ) {
                    let body = json_error(
                        "STREAM_OVERLOADED",
                        "Server is at its streaming concurrency cap. Retry shortly.",
                    );
                    let resp = with_security_headers(
                        Response::from_string(&body)
                            .with_status_code(503u16)
                            .with_header(
                                Header::from_bytes("Content-Type", "application/json").unwrap(),
                            )
                            .with_header(Header::from_bytes("Retry-After", "1").unwrap()),
                    );
                    let _ = request.respond(resp);
                    mt.record_request("GET", 503);
                }
                return None;
            }
        }
    }

    // --- GET /api/fn-streams/:id — resume a buffered fn stream ---
    // A client that lost its SSE connection mid-stream reconnects
    // here with its last seen `id:` (Last-Event-ID header or
    // ?since=) and replays from that cursor, then live-tails. The
    // terminal result/error frame is buffered too, so a resume
    // after completion still delivers the outcome.
    if method == Method::Get && url.starts_with("/api/fn-streams/") {
        let stream_id = url
            .strip_prefix("/api/fn-streams/")
            .unwrap_or("")
            .split('?')
            .next()
            .unwrap_or("")
            .trim_end_matches('/')
            .to_string();

        let respond_json = |request: crate::http_transport::Request, status: u16, body: String| {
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
        };

        let not_found = json_error("STREAM_NOT_FOUND", "Unknown or expired stream id");
        let Some(entry) = stream_hub.get(&stream_id) else {
            respond_json(request, 404, not_found);
            return None;
        };

        // Ownership: a stream started by a signed-in user is
        // readable only by that user (unscoped admin bypasses, as with
        // every framework gate). Tenant-scoped streams require the same
        // active tenant. Anonymous-caller streams (public fns) are
        // guarded by the unguessable 160-bit id alone. Denials are
        // 404, not 403 — a 403 confirms the id exists.
        let meta = stream_hub.meta(&entry);
        if !fn_stream_read_authorized(&auth_ctx, &meta) {
            respond_json(request, 404, not_found);
            return None;
        }

        // Cursor: Last-Event-ID (what EventSource sends on its own
        // reconnects) wins; explicit ?since= for fetch-based
        // clients; default 0 = full replay.
        let last_event_id = request
            .headers()
            .iter()
            .find(|h| h.field.as_str().eq_ignore_ascii_case("Last-Event-ID"))
            .and_then(|h| h.value.as_str().trim().parse::<u64>().ok());
        let since = last_event_id
            .or_else(|| {
                url.split('?').nth(1).and_then(|q| {
                    q.split('&')
                        .find_map(|kv| kv.strip_prefix("since="))
                        .and_then(|v| v.parse::<u64>().ok())
                })
            })
            .unwrap_or(0);

        // Cursor below the retention window → 410 with the oldest
        // seq still served, mirroring the sync pull contract.
        let oldest = stream_hub.oldest_seq(&entry);
        if since + 1 < oldest {
            respond_json(
                request,
                410,
                serde_json::json!({
                    "error": {
                        "code": "STREAM_GONE",
                        "message": "cursor fell below the stream's retention window",
                        "oldestSeq": oldest,
                    }
                })
                .to_string(),
            );
            return None;
        }

        let place = ctx
            .stream_readers
            .attach(stream_limiter, &entry, &stream_id, dispatch_peer_ip);
        let Some(place) = place else {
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
            mt.record_request("GET", 503);
            return None;
        };
        let watch = watch_stream(&entry);
        spawn_hub_sse(
            request,
            Arc::clone(stream_hub),
            entry,
            stream_id,
            since,
            false, // resume connections are cursor-aware by definition
            watch,
            "GET",
            place,
            Arc::clone(mt),
            cors_origin.clone(),
        );
        return None;
    }

    // --- POST /api/fn/:name with Accept: text/event-stream ---
    // The fast path for callers that can consume SSE. Whether the
    // response IS SSE is decided by the handler, not the header:
    // see the content-negotiation comment at the call site below.
    if method == Method::Post
        && url.starts_with("/api/fn/")
        && url != "/api/fn/traces"
        && request.headers().iter().any(|h| {
            (h.field.as_str() == "Accept" || h.field.as_str() == "accept")
                && h.value.as_str().contains("text/event-stream")
        })
    {
        let fn_name = url
            .strip_prefix("/api/fn/")
            .unwrap_or("")
            .split('?')
            .next()
            .unwrap_or("")
            .to_string();

        if let Some(fn_ops) = &fn_ops_dyn {
            // Mirror the router's gates so the streaming fast path doesn't
            // become a way to bypass function auth / rate limits.
            // 1. Function must exist (otherwise 404, not a hung SSE).
            let fn_def = pylon_router::FnOps::get_fn(fn_ops.as_ref(), &fn_name);
            if fn_def.is_none() {
                let err = json_error(
                    "FN_NOT_FOUND",
                    &format!("Function \"{fn_name}\" is not registered"),
                );
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(404u16)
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
                mt.record_request("POST", 404);
                return None;
            }
            // 1b. The same gate as the router path. The answer is the
            // one for an unknown function, so a caller cannot learn
            // which internal functions exist.
            if let Some(def) = fn_def.as_ref() {
                if !pylon_router::may_call_over_http(def, auth_ctx) {
                    let err = json_error(
                        "FN_NOT_FOUND",
                        &format!("Function \"{fn_name}\" is not registered"),
                    );
                    let response = with_security_headers(
                        Response::from_string(&err)
                            .with_status_code(404u16)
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
                    mt.record_request("POST", 404);
                    return None;
                }
            }
            // 1c. Declarative auth-mode gate (`auth: "user"` is the
            // default on every def). The router path enforces this in
            // routes/functions.rs before invoking; without the same
            // check here, adding `Accept: text/event-stream` let an
            // anonymous caller invoke any non-internal function.
            // Response shapes match the router exactly.
            if let Some(def) = fn_def.as_ref() {
                let denial = pylon_router::fn_auth_denial(
                    &fn_name,
                    pylon_router::check_fn_auth(def.auth, &auth_ctx),
                );
                if let Some((status, err)) = denial {
                    let response = with_security_headers(
                        Response::from_string(&err)
                            .with_status_code(status)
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
                    mt.record_request("POST", status);
                    return None;
                }
            }
            // 2. Per-function rate limit, under the same key as a call
            // without streaming.
            let identity = pylon_router::rate_identity(
                auth_ctx.user_id.as_deref(),
                auth_ctx.is_guest,
                peer_ip,
            );
            if let Err(retry_after) =
                pylon_router::FnOps::check_rate_limit(fn_ops.as_ref(), &fn_name, &identity)
            {
                let body = format!(
                    r#"{{"error":{{"code":"RATE_LIMITED","message":"Function \"{fn_name}\" rate limit exceeded","retry_after_secs":{retry_after}}}}}"#
                );
                let response = with_security_headers(
                    Response::from_string(&body)
                        .with_status_code(429u16)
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
                mt.record_request("POST", 429);
                return None;
            }

            let refuse = |request: crate::http_transport::Request,
                          status: u16,
                          code: &str,
                          message: &str| {
                let _ = request.respond(with_security_headers(
                    Response::from_string(json_error(code, message))
                        .with_status_code(status)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        )
                        .with_header(Header::from_bytes("Retry-After", "1").unwrap())
                        .with_header(
                            Header::from_bytes(
                                "Access-Control-Allow-Origin",
                                cors_origin.as_bytes().to_vec(),
                            )
                            .unwrap(),
                        ),
                ));
                mt.record_request("POST", status);
            };
            // The call keeps its slots until the function ends, also when the
            // client leaves. The reader's slot is apart: it frees when the
            // client leaves, so the client can resume the stream.
            let owner = call_owner(auth_ctx, dispatch_peer_ip);
            let call_slot = match ctx.running_calls.acquire(owner.as_ref()) {
                Ok(slot) => slot,
                Err(limit) => {
                    refuse(
                        request,
                        429,
                        "TOO_MANY_STREAMS",
                        &format!(
                            "{limit} streaming calls of this client run now, and that is the limit \
                             ({PER_USER_ENV}). Wait until one ends."
                        ),
                    );
                    return None;
                }
            };
            let stream_slots = ctx
                .call_limiter
                .acquire(dispatch_peer_ip)
                .zip(stream_limiter.acquire(dispatch_peer_ip).map(Arc::new));
            let Some((running_slot, reader_slot)) = stream_slots else {
                refuse(
                    request,
                    503,
                    "STREAM_OVERLOADED",
                    "Server is at its streaming concurrency cap. Retry shortly.",
                );
                return None;
            };

            let args: serde_json::Value =
                serde_json::from_str(&body).unwrap_or(serde_json::json!({}));

            let auth = pylon_functions::protocol::AuthInfo {
                user_id: auth_ctx.user_id.clone(),
                is_admin: auth_ctx.is_admin,
                tenant_id: auth_ctx.tenant_id.clone(),
                roles: auth_ctx.roles.clone(),
                is_guest: auth_ctx.is_guest,
                elevated: false,
            };

            // The Accept header alone does not pick the wire format.
            // MCP streamable-HTTP clients send `Accept:
            // application/json, text/event-stream` on every POST but
            // only parse SSE events of the default `message` type —
            // an unconditional SSE upgrade answers with
            // `event: result`, which those clients ignore, so they
            // hang until their timeout. The MCP spec explicitly
            // permits a plain-JSON answer to a POST that advertises
            // SSE support. So the response upgrades to SSE only when
            // the handler actually streams: the first `ctx.stream`
            // chunk switches the response to SSE; a handler that
            // completes without streaming gets the same plain-JSON
            // body as the non-SSE router path.
            enum FnEvent {
                Streamed,
                Done(Result<serde_json::Value, pylon_functions::runner::FnCallError>),
            }

            // Register the resumable buffer BEFORE the call starts.
            // Chunks flow into the hub (never blocking on this HTTP
            // connection); the channel below only signals "the
            // handler streamed" vs "it answered plain" for content
            // negotiation.
            let stream_id = {
                // CSPRNG, not crate::generate_id(): row ids are
                // deliberately time-ordered (cursor pagination), which
                // makes them guessable — fine for rows behind policies,
                // fatal for a capability id that alone guards
                // anonymous-caller streams. 160 random bits.
                use ring::rand::SecureRandom as _;
                let mut bytes = [0u8; 20];
                if ring::rand::SystemRandom::new().fill(&mut bytes).is_err() {
                    // No entropy, no capability id — refuse rather
                    // than mint a guessable one.
                    let body = json_error(
                        "STREAM_ID_UNAVAILABLE",
                        "Could not generate a secure stream id",
                    );
                    let resp = with_security_headers(
                        Response::from_string(&body)
                            .with_status_code(500u16)
                            .with_header(
                                Header::from_bytes("Content-Type", "application/json").unwrap(),
                            ),
                    );
                    let _ = request.respond(resp);
                    mt.record_request("POST", 500);
                    return None;
                }
                use std::fmt::Write as _;
                let mut hex = String::with_capacity(43);
                hex.push_str("st_");
                for b in bytes {
                    let _ = write!(hex, "{b:02x}");
                }
                hex
            };
            let stream_entry = match stream_hub.create(
                stream_id.clone(),
                owner.as_ref().map(|o| o.key.as_str()),
                &fn_name,
                auth.user_id.as_deref(),
                auth.tenant_id.as_deref(),
            ) {
                Ok(entry) => entry,
                Err(crate::stream_hub::CreateRefused::OwnerFull) => {
                    refuse(
                        request,
                        429,
                        "TOO_MANY_STREAMS",
                        "The running streams of this client use up its part of the stream buffer \
                         (PYLON_STREAM_TOTAL_MAX_BYTES). Wait until one ends.",
                    );
                    return None;
                }
                Err(crate::stream_hub::CreateRefused::HubFull) => {
                    refuse(
                        request,
                        503,
                        "STREAM_OVERLOADED",
                        "Server is at its streaming buffer cap. Retry shortly.",
                    );
                    return None;
                }
            };

            // Before the handler runs: it can take long to stream, and the
            // client can refresh its session meanwhile.
            let watch = watch_stream(&stream_entry);
            let (ev_tx, ev_rx) =
                std::sync::mpsc::sync_channel::<FnEvent>(FINITE_STREAM_BUFFER_CAPACITY);

            let fn_ops_cl = Arc::clone(fn_ops);
            let ev_tx_call = ev_tx.clone();
            let hub_call = Arc::clone(stream_hub);
            let entry_call = Arc::clone(&stream_entry);
            let sid_for_call = stream_id.clone();
            let slots = (call_slot, running_slot);
            std::thread::spawn(move || {
                let _slots = slots;
                // If FnOps::call panics after the first chunk, the
                // negotiation channel is already detached and nobody
                // would ever terminate the stream — auto-resuming
                // clients would heartbeat forever on a Live stream.
                // The guard fails the stream on unwind; disarmed on
                // the normal path once complete/fail ran.
                struct FailOnUnwind {
                    hub: Arc<crate::stream_hub::StreamHub>,
                    entry: Arc<crate::stream_hub::StreamEntry>,
                    armed: bool,
                }
                impl Drop for FailOnUnwind {
                    fn drop(&mut self) {
                        if self.armed {
                            self.hub.fail(
                                    &self.entry,
                                    "{\"code\":\"FN_CRASHED\",\"message\":\"Function runner exited before returning a result\"}",
                                );
                        }
                    }
                }
                let mut guard = FailOnUnwind {
                    hub: Arc::clone(&hub_call),
                    entry: Arc::clone(&entry_call),
                    armed: true,
                };
                let tx_cb = ev_tx_call.clone();
                let hub_cb = Arc::clone(&hub_call);
                let entry_cb = Arc::clone(&entry_call);
                let on_stream: pylon_functions::runner::StreamCallback =
                    Box::new(move |chunk: pylon_functions::runner::StreamChunk<'_>| {
                        hub_cb.append(&entry_cb, chunk.event, chunk.data);
                        // Fleet byte budget — enforced OUTSIDE the
                        // entry lock (map→entry lock order).
                        hub_cb.enforce_global_budget();
                        // Negotiation signal only. After the SSE
                        // upgrade the receiver is dropped and this
                        // send errors harmlessly — the hub already
                        // has the frame, so nothing can block or
                        // be lost.
                        let _ = tx_cb.send(FnEvent::Streamed);
                    });

                let result = pylon_router::FnOps::call(
                    fn_ops_cl.as_ref(),
                    &fn_name,
                    args,
                    auth,
                    Some(on_stream),
                    None, // streaming /api/fn/:name never carries HTTP request metadata
                    // Surface the resumable-stream id to the handler
                    // as ctx.stream.id so app code (the agent loop)
                    // can persist it for cross-device attach.
                    Some(sid_for_call),
                );
                // Buffer the terminal frame FIRST so a resume that
                // races the finish still finds the outcome in the
                // hub, then signal the (possibly dropped) channel.
                let result = result.map(|(value, _trace)| value);
                match &result {
                    Ok(value) => hub_call.complete(
                        &entry_call,
                        &serde_json::to_string(value).unwrap_or_else(|_| "null".into()),
                    ),
                    Err(e) => hub_call.fail(
                        &entry_call,
                        &serde_json::json!({"code": e.code, "message": e.message}).to_string(),
                    ),
                }
                guard.armed = false;
                let _ = ev_tx_call.send(FnEvent::Done(result));
            });
            drop(ev_tx);

            // Block until the handler streams or finishes. The
            // non-SSE router path holds this same worker thread for
            // the whole call, so waiting here costs nothing extra.
            // All sends come from the one call thread (the runner
            // invokes on_stream synchronously), so chunk order and
            // chunks-before-Done are guaranteed.
            match ev_rx.recv() {
                Err(_) => {
                    // Call thread died without reporting (panic).
                    // Fail the buffered stream so a resume sees the
                    // crash instead of hanging on a Live stream
                    // that will never finish.
                    stream_hub.fail(
                        &stream_entry,
                        &serde_json::json!({
                            "code": "FN_CRASHED",
                            "message": "Function runner exited before returning a result",
                        })
                        .to_string(),
                    );
                    let err = json_error(
                        "FN_CRASHED",
                        "Function runner exited before returning a result",
                    );
                    let response = with_security_headers(
                        Response::from_string(&err)
                            .with_status_code(500u16)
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
                    mt.record_request("POST", 500);
                }
                Ok(FnEvent::Done(result)) => {
                    // Never streamed — answer as plain JSON with the
                    // router path's exact shapes (raw value on 200,
                    // json_error on 400). Nothing to resume; drop
                    // the buffer.
                    stream_hub.remove(&stream_id);
                    let (status, resp_body) = match result {
                        Ok(value) => (
                            200u16,
                            serde_json::to_string(&value).unwrap_or_else(|_| "null".into()),
                        ),
                        Err(e) => (400u16, json_error(&e.code, &e.message)),
                    };
                    let response = with_security_headers(
                        Response::from_string(resp_body)
                            .with_status_code(status)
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
                    mt.record_request("POST", status);
                }
                Ok(FnEvent::Streamed) => {
                    // The handler streams — SSE from here on, served
                    // straight from the hub buffer (replay-from-0
                    // covers the frames that landed during
                    // negotiation, then live-tail). Dropping ev_rx
                    // detaches the negotiation channel; the call
                    // thread's sends error harmlessly.
                    drop(ev_rx);
                    let place = ctx
                        .stream_readers
                        .add(&stream_id, dispatch_peer_ip, reader_slot);
                    spawn_hub_sse(
                        request,
                        Arc::clone(stream_hub),
                        stream_entry,
                        stream_id,
                        0,
                        true, // legacy_quiet: old clients read this path
                        watch,
                        "POST",
                        place,
                        Arc::clone(mt),
                        cors_origin.clone(),
                    );
                }
            }
            return None;
        }
    }

    Some(request)
}
