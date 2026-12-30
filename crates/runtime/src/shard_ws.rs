//! Bidirectional WebSocket server for real-time shards.
//!
//! Runs on its own port (typically `pylon_port + 3`). Each connection:
//!
//! 1. Parses the request path for `?shard=<id>&sid=<subscriber>`.
//! 2. Looks up the shard in the [`DynShardRegistry`].
//! 3. Runs the subscribe authorization hook, and gets the subscriber's
//!    outbound queue from the shard.
//! 4. Runs two tasks: a writer that drains the queue into the socket, and a
//!    reader that turns client frames into shard inputs.
//! 5. Removes the subscriber when either side ends.
//!
//! The tick thread only pushes into the queue, so no client can stall the
//! shard: an idle client (the reader waits, the writer does not) or a slow
//! one (its queue drops old snapshots, then closes) affects only itself.
//!
//! Connections run as tasks on a small tokio runtime, so an idle connection
//! costs memory, not a thread. Accept stays on one blocking thread with
//! [`crate::accept_tcp`], which avoids the macOS dual-stack accept panic.

use std::collections::VecDeque;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::request_auth::{AuthResolver, Credentials, Surface};
use futures_util::{SinkExt, StreamExt};
use pylon_realtime::{
    wire, DynShardRegistry, FrameKind, OutboundQueue, ShardAuth, ShardError, SnapshotFormat,
    SubscriberId,
};
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::{
    handshake::server::{ErrorResponse, Request, Response},
    protocol::{frame::coding::CloseCode, CloseFrame, WebSocketConfig},
    Message,
};

use crate::ip_limit::{ConnSlot, ConnSlots, IpConnCounter, SlotRefused};

use crate::live_connections::{EndsWith, WatchGuard};

/// Bounds on a version 3 connection's datagram size (`?dmax=`). The low end
/// leaves room for a datagram's header and one update; the high end is the
/// largest UDP payload.
const MIN_DATAGRAM: usize = 128;
const MAX_DATAGRAM: usize = 65_507;

/// The server sends a ping this often. Its pong gives the connection's
/// round trip (lag compensation bounds view ticks with it).
const PING_INTERVAL: Duration = Duration::from_secs(2);
/// A pong later than this is not a round trip worth recording.
const MAX_RTT_SAMPLE: Duration = Duration::from_secs(10);
/// Pings a connection remembers for their pongs.
const OUTSTANDING_PINGS: usize = 8;

/// The round trip a pong gives: its payload must be the send time of a ping
/// still outstanding, which it then answers (with every older one). An
/// unsolicited, repeated, or replayed pong gives nothing.
fn pong_rtt(
    outstanding: &std::sync::Mutex<VecDeque<u64>>,
    payload: &[u8],
    now: Duration,
) -> Option<Duration> {
    let sent = u64::from_le_bytes(<[u8; 8]>::try_from(payload).ok()?);
    let mut pings = outstanding.lock().unwrap();
    let i = pings.iter().position(|p| *p == sent)?;
    pings.drain(..=i);
    drop(pings);
    now.checked_sub(Duration::from_micros(sent))
        .filter(|r| *r <= MAX_RTT_SAMPLE)
}
/// A connection that sends nothing (not even a pong) for this long is
/// closed. Covers clients that vanished without closing the socket.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Start
// ---------------------------------------------------------------------------

/// Run a WebSocket server that accepts shard connections.
///
/// Blocking. Spawn on a background thread.
pub fn start_shard_ws_server(
    registry: Arc<dyn DynShardRegistry>,
    auth: Arc<AuthResolver>,
    port: u16,
    scope: &crate::listen::ListenScope,
) {
    // Dual-stack v6+v4 bind for `ListenScope::All` — without this, macOS
    // clients that resolve `localhost` to `::1` (IPv6) hit ECONNREFUSED on
    // what looks like a working server. See crate::bind_dual_stack_tcp.
    // `Loopback` binds 127.0.0.1 and ::1.
    let listener = match crate::listen::Listeners::bind(port, scope) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("[shard-ws] failed to bind port {port}: {e}");
            return;
        }
    };
    tracing::warn!(
        "[shard-ws] listening on ws://{}:{port}",
        scope.display_host()
    );
    serve_with_slots(listener, registry, auth, Arc::clone(shared_slots()));
}

/// Shard connections one client address may hold: an office of 200 people
/// with two connections each.
const DEFAULT_MAX_PER_IP: u32 = 500;

/// Memory to count for one shard connection: its tasks, its queue and its
/// buffers.
const BYTES_PER_CONNECTION: u64 = 64 * 1024;

/// `PYLON_SHARD_WS_MAX_PER_IP`: concurrent shard connections one address may
/// hold (0 = no cap). A value applies to every address; the default does
/// not apply to a proxy's address.
fn ip_counter_from_env() -> IpConnCounter {
    match std::env::var("PYLON_SHARD_WS_MAX_PER_IP")
        .ok()
        .and_then(|v| v.trim().parse().ok())
    {
        Some(max_per_ip) => ip_counter(max_per_ip),
        None => IpConnCounter::for_clients(DEFAULT_MAX_PER_IP),
    }
}

/// `PYLON_SHARD_WS_MAX_CONNECTIONS`: concurrent shard connections of the
/// server. The default uses at most half of the memory.
fn max_connections_from_env() -> usize {
    std::env::var("PYLON_SHARD_WS_MAX_CONNECTIONS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or_else(|| {
            let fit = crate::memory::limit_bytes() / 2 / BYTES_PER_CONNECTION;
            (fit as usize).clamp(1_000, 50_000)
        })
}

pub(crate) use crate::io_runtime::runtime;

fn ip_counter(max_per_ip: u32) -> IpConnCounter {
    IpConnCounter::new(if max_per_ip == 0 {
        u32::MAX
    } else {
        max_per_ip
    })
}

/// The shard connections of this process, on every port and transport.
fn shared_slots() -> &'static Arc<ConnSlots> {
    static SLOTS: std::sync::OnceLock<Arc<ConnSlots>> = std::sync::OnceLock::new();
    SLOTS.get_or_init(|| ConnSlots::new(max_connections_from_env(), ip_counter_from_env()))
}

/// Reserve a main-port shard connection slot for `ip` (WebSocket on `/shard`
/// and WebTransport count together). An error is the text for the client;
/// the caller answers 429 before upgrading.
pub(crate) fn admit_main_port(ip: std::net::IpAddr) -> Result<ConnSlot, &'static str> {
    shared_slots().acquire(ip).map_err(|refused| match refused {
        SlotRefused::PerAddress => {
            "Your network address has too many shard connections. \
             The server setting PYLON_SHARD_WS_MAX_PER_IP changes the limit."
        }
        SlotRefused::Total => {
            "The server has too many shard connections. \
             The setting PYLON_SHARD_WS_MAX_CONNECTIONS changes the limit."
        }
    })
}

/// Run a shard connection that arrived on the main HTTP port at `/shard`.
/// The server has already sent the 101 and handed over `upgrade`; `uri` and
/// `headers` are the upgrade request's.
pub(crate) fn serve_upgraded(
    upgrade: crate::http_transport::PendingUpgrade,
    guard: ConnSlot,
    uri: String,
    headers: Vec<(String, String)>,
    registry: Arc<dyn DynShardRegistry>,
    auth: Arc<AuthResolver>,
) {
    let Some(rt) = runtime() else { return };
    rt.spawn(async move {
        let _guard = guard;
        let stream = match upgrade.into_stream().await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("[shard-ws] upgraded stream failed: {e}");
                return;
            }
        };
        let (params, _) =
            read_handshake(uri, headers.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        let started = Instant::now();
        let ws = tokio_tungstenite::WebSocketStream::from_raw_socket(
            stream,
            tokio_tungstenite::tungstenite::protocol::Role::Server,
            Some(socket_config()),
        )
        .await;
        let end = run_connection(ws, params, registry, auth).await;
        log_connection_end(started, &end);
    });
}

/// Splice a client connection to the machine that runs its shard (see
/// `shard_route`): `early` is what the machine sent after its 101, which
/// goes to the client first; then bytes flow both ways until either side
/// closes.
pub fn splice(
    upgrade: crate::http_transport::PendingUpgrade,
    upstream: std::net::TcpStream,
    early: Vec<u8>,
    slot: Option<Box<dyn Send>>,
) {
    let Some(rt) = runtime() else { return };
    if let Err(e) = upstream.set_nonblocking(true) {
        tracing::warn!("[shard-ws] could not make the upstream socket non-blocking: {e}");
        return;
    }
    let _ = upstream.set_nodelay(true);
    rt.spawn(async move {
        use tokio::io::AsyncWriteExt;
        let _slot = slot;
        let (mut client, mut upstream) = match (
            upgrade.into_stream().await,
            tokio::net::TcpStream::from_std(upstream),
        ) {
            (Ok(c), Ok(u)) => (c, u),
            _ => {
                tracing::warn!("[shard-ws] could not register the proxied sockets");
                return;
            }
        };
        if !early.is_empty() && client.write_all(&early).await.is_err() {
            return;
        }
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    });
}

/// The subprotocol to echo in a shard upgrade response, when the request
/// offered a `bearer.` or `ticket.` one.
pub fn chosen_subprotocol<'a>(headers: impl Iterator<Item = (&'a str, &'a str)>) -> Option<String> {
    read_handshake(String::new(), headers).1
}

/// Accept shard connections on `listener` until the process exits.
/// `max_per_ip` caps concurrent connections from one IP (0 = no cap).
pub fn serve(
    listener: TcpListener,
    registry: Arc<dyn DynShardRegistry>,
    auth: Arc<AuthResolver>,
    max_per_ip: u32,
) {
    serve_listeners(listener.into(), registry, auth, max_per_ip)
}

/// [`serve`] over one or more listeners (see [`crate::listen::Listeners`]).
pub fn serve_listeners(
    listener: crate::listen::Listeners,
    registry: Arc<dyn DynShardRegistry>,
    auth: Arc<AuthResolver>,
    max_per_ip: u32,
) {
    let slots = ConnSlots::new(max_connections_from_env(), ip_counter(max_per_ip));
    serve_with_slots(listener, registry, auth, slots)
}

fn serve_with_slots(
    listener: crate::listen::Listeners,
    registry: Arc<dyn DynShardRegistry>,
    auth: Arc<AuthResolver>,
    slots: Arc<ConnSlots>,
) {
    let Some(runtime) = runtime() else { return };

    loop {
        // Panic-proof accept: libstd's accept/peer_addr assert (panic) on a
        // truncated macOS dual-stack sockaddr. See crate::accept_tcp.
        let (stream, peer_ip) = match listener.accept() {
            Ok(v) => v,
            Err(_) => {
                // Transient accept error — keep serving. A 1ms nap avoids a
                // hot spin if the error is sticky (e.g. fd pressure).
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
        };
        // An unparseable peer (the truncation case) buckets under the
        // unspecified address so the per-IP cap still bounds it.
        let ip = peer_ip.unwrap_or(std::net::IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED));
        let Ok(guard) = slots.acquire(ip) else {
            continue;
        };
        if let Err(e) = stream.set_nonblocking(true) {
            tracing::warn!("[shard-ws] could not make the socket non-blocking: {e}");
            continue;
        }
        let _ = stream.set_nodelay(true);
        let registry = Arc::clone(&registry);
        let auth = Arc::clone(&auth);
        runtime.spawn(async move {
            // The guard lives as long as the task, which lives for the full
            // connection: that ties the IP slot to the socket.
            let _guard = guard;
            let stream = match tokio::net::TcpStream::from_std(stream) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!("[shard-ws] could not register the socket: {e}");
                    return;
                }
            };
            // A shard another machine runs: pass the connection there. That
            // machine logs the connection's end.
            let stream = match route_to_owner(stream, &registry, ip).await {
                Some(stream) => stream,
                None => return,
            };
            let started = Instant::now();
            let end = handle_connection(stream, registry, auth).await;
            log_connection_end(started, &end);
        });
    }
}

/// How long a client may take for the WebSocket handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// What [`peek_head`] saw.
enum PeekedHead {
    Complete(Vec<u8>),
    /// The head is larger than the peek buffer.
    TooLong,
    /// The client closed, or did not send the head in time.
    Missing,
}

/// The upgrade request's head, read without consuming it.
async fn peek_head(stream: &tokio::net::TcpStream) -> PeekedHead {
    let mut buf = vec![0u8; 16 * 1024];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let n = match tokio::time::timeout_at(deadline, stream.peek(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => n,
            _ => return PeekedHead::Missing,
        };
        if let Some(i) = buf[..n].windows(4).position(|w| w == b"\r\n\r\n") {
            return PeekedHead::Complete(buf[..i + 4].to_vec());
        }
        if n == buf.len() {
            return PeekedHead::TooLong;
        }
        if tokio::time::Instant::now() >= deadline {
            return PeekedHead::Missing;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The request head sent to the machine that runs the shard: a WebSocket
/// upgrade for `target_url` with the client's headers and `forwarded`. `host`
/// is used when the client sent no `Host`. None unless `lines` (the client's
/// headers) are well formed, name one host at most, and ask for a WebSocket. Each name and value goes through the header parser, so nothing
/// in them can start another header or another request.
fn owner_upgrade_head<'a>(
    target_url: &str,
    host: &str,
    lines: impl Iterator<Item = &'a str>,
    forwarded: &str,
) -> Option<String> {
    use crate::http_transport::Header;
    target_url.parse::<http::uri::PathAndQuery>().ok()?;
    let mut client_host: Option<String> = None;
    let mut rest = String::new();
    let mut upgrade = false;
    let mut key = false;
    for line in lines.filter(|l| !l.is_empty()) {
        let (name, value) = line.split_once(':')?;
        let header = Header::from_bytes(name, value.trim()).ok()?;
        let (name, value) = (header.field.as_str(), header.value.as_str());
        upgrade |= name.eq_ignore_ascii_case("upgrade") && value.eq_ignore_ascii_case("websocket");
        key |= name.eq_ignore_ascii_case("sec-websocket-key");
        if name.eq_ignore_ascii_case("host") {
            if client_host.replace(value.to_string()).is_some() {
                return None;
            }
            continue;
        }
        // An upgrade request has no body, and no interim response.
        let dropped = [
            "content-length",
            "transfer-encoding",
            "expect",
            crate::shard_cluster::FORWARDED_HEADER,
        ];
        if !dropped.iter().any(|d| name.eq_ignore_ascii_case(d)) {
            rest.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    (upgrade && key).then(|| {
        format!(
            "GET {target_url} HTTP/1.1\r\nHost: {}\r\n{rest}{}: {forwarded}\r\n\r\n",
            client_host.as_deref().unwrap_or(host),
            crate::shard_cluster::FORWARDED_HEADER
        )
    })
}

/// Answer a proxied connection that does not become a WebSocket.
async fn refuse(client: &mut tokio::net::TcpStream, status: &str, body: &str) {
    use tokio::io::AsyncWriteExt;
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = client.write_all(response.as_bytes()).await;
    let _ = client.shutdown().await;
}

/// The owner's answer to the upgrade request: its status, its head, and the
/// bytes that came after the head.
async fn read_owner_head(
    upstream: &mut tokio::net::TcpStream,
) -> Result<(u16, Vec<u8>, Vec<u8>), String> {
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::with_capacity(1024);
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > MAX_OWNER_HEAD {
            return Err("the response head is too large".into());
        }
        let n = upstream
            .read_buf(&mut buf)
            .await
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("the machine closed the connection".into());
        }
    };
    let rest = buf.split_off(end);
    let status = String::from_utf8_lossy(&buf)
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or("bad status line")?;
    Ok((status, buf, rest))
}

const MAX_OWNER_HEAD: usize = 16 * 1024;

/// Send `request` (an upgrade request's head) to the owner and relay the
/// connection once the owner accepts it with a 101. Any other answer goes to
/// the client as this connection's one response, and both sockets close: the
/// client never writes to a socket the owner still reads HTTP requests from.
async fn proxy_upgrade(
    mut client: tokio::net::TcpStream,
    mut upstream: tokio::net::TcpStream,
    request: &str,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let answer = tokio::time::timeout(Duration::from_secs(5), async {
        upstream
            .write_all(request.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        read_owner_head(&mut upstream).await
    })
    .await
    .unwrap_or_else(|_| Err("the machine did not answer".into()));
    let (status, head, mut rest) = match answer {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("[shard-ws] proxied upgrade failed: {e}");
            refuse(&mut client, "502 Bad Gateway", "").await;
            return;
        }
    };
    if status == 101 {
        if client.write_all(&head).await.is_ok() && client.write_all(&rest).await.is_ok() {
            let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        }
        return;
    }
    // The owner's error bodies are short JSON with a length.
    let length = String::from_utf8_lossy(&head)
        .split("\r\n")
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        .unwrap_or(0)
        .min(MAX_OWNER_HEAD);
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while rest.len() < length {
            if !matches!(upstream.read_buf(&mut rest).await, Ok(n) if n > 0) {
                break;
            }
        }
    })
    .await;
    rest.truncate(length);
    drop(upstream);
    let status = http::StatusCode::from_u16(status)
        .map(|s| s.to_string())
        .unwrap_or_else(|_| "502 Bad Gateway".into());
    refuse(&mut client, &status, &String::from_utf8_lossy(&rest)).await;
}

/// For a connection to a shard another machine runs (see `shard_cluster`),
/// proxy it to that machine's `/shard` and return None; otherwise hand the
/// stream back, unread, for this machine to serve.
async fn route_to_owner(
    stream: tokio::net::TcpStream,
    registry: &Arc<dyn DynShardRegistry>,
    client_ip: std::net::IpAddr,
) -> Option<tokio::net::TcpStream> {
    use tokio::io::AsyncReadExt;
    let head = match peek_head(&stream).await {
        PeekedHead::Complete(head) => head,
        PeekedHead::TooLong => return Some(stream),
        PeekedHead::Missing => return None,
    };
    let text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = text.split("\r\n");
    let url = lines.next()?.split_whitespace().nth(1)?.to_string();
    let Some(shard) = crate::shard_route::shard_of_shard_port(&url) else {
        return Some(stream);
    };
    // The lookup reads the shard directory with a blocking Postgres client,
    // which must not run on a tokio worker.
    let lookup = Arc::clone(registry);
    let location = tokio::task::spawn_blocking(move || {
        crate::shard_route::locate(lookup.as_ref(), &shard, client_ip)
    })
    .await
    .ok()?;
    let pylon_realtime::ShardLocation::Remote {
        machine_id,
        address: Some(address),
        ..
    } = location
    else {
        return Some(stream);
    };
    // The owner serves shard WebSockets at /shard on its main port.
    let query = url.split_once('?').map(|(_, q)| q).unwrap_or("");
    let target_url = format!("/shard?{query}");
    let host = crate::shard_route::authority(&address)?.to_string();
    let forwarded = crate::shard_route::forwarded_value(
        &client_ip.to_string(),
        "GET",
        &target_url,
        &machine_id,
    )?;
    let request = owner_upgrade_head(&target_url, &host, lines, &forwarded);
    let mut client = stream;
    let mut consumed = vec![0u8; head.len()];
    if client.read_exact(&mut consumed).await.is_err() {
        return None;
    }
    let Some(request) = request else {
        refuse(
            &mut client,
            "400 Bad Request",
            r#"{"error":{"code":"BAD_UPGRADE","message":"This port accepts only WebSocket connections."}}"#,
        )
        .await;
        return None;
    };
    let upstream = match tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::TcpStream::connect(host.as_str()),
    )
    .await
    {
        Ok(Ok(s)) => s,
        _ => {
            tracing::warn!("[shard-ws] could not reach machine {machine_id} at {address}");
            refuse(&mut client, "502 Bad Gateway", "").await;
            return None;
        }
    };
    let _ = upstream.set_nodelay(true);
    proxy_upgrade(client, upstream, &request).await;
    None
}

// ---------------------------------------------------------------------------
// Per-connection handler
// ---------------------------------------------------------------------------

/// A client sends inputs only, and each is far below this.
const MAX_CLIENT_FRAME: usize = 1024 * 1024;

fn socket_config() -> WebSocketConfig {
    WebSocketConfig {
        max_message_size: Some(MAX_CLIENT_FRAME),
        max_frame_size: Some(MAX_CLIENT_FRAME),
        ..Default::default()
    }
}

async fn handle_connection(
    stream: tokio::net::TcpStream,
    registry: Arc<dyn DynShardRegistry>,
    auth: Arc<AuthResolver>,
) -> ConnectionEnd {
    // Capture the HTTP handshake so we can read the Request-URI and headers.
    let params = Arc::new(Mutex::new(HandshakeParams::default()));
    let params_clone = Arc::clone(&params);

    let accept = tokio_tungstenite::accept_hdr_async_with_config(
        stream,
        move |req: &Request, mut resp: Response| -> Result<Response, ErrorResponse> {
            let headers = req
                .headers()
                .iter()
                .filter_map(|(k, v)| v.to_str().ok().map(|v| (k.as_str(), v)));
            let (p, selected_protocol) = read_handshake(req.uri().to_string(), headers);
            *params_clone.lock().unwrap() = p;
            if let Some(chosen) = selected_protocol {
                if let Ok(hv) = tokio_tungstenite::tungstenite::http::HeaderValue::from_str(&chosen)
                {
                    resp.headers_mut().insert("Sec-WebSocket-Protocol", hv);
                }
            }
            Ok(resp)
        },
        Some(socket_config()),
    );
    let ws = match tokio::time::timeout(HANDSHAKE_TIMEOUT, accept).await {
        Ok(Ok(ws)) => ws,
        Ok(Err(e)) => return ConnectionEnd::Closed(format!("handshake: {e}")),
        Err(_) => return ConnectionEnd::Closed("the handshake took too long".into()),
    };

    let params = params.lock().unwrap().clone();
    run_connection(ws, params, registry, auth).await
}

/// How a shard connection ended. Written to the request log when the
/// connection closes.
pub(crate) enum ConnectionEnd {
    /// The client closed the connection.
    ClientClosed,
    /// The server closed the connection, or the connection failed. The text
    /// is the reason.
    Closed(String),
}

/// Write the end of a shard connection to the request log, with its
/// duration. The upgrade itself is logged as a `GET /shard 101`, which shows
/// nothing about a connection that the server rejects right after the
/// upgrade. This row shows the reason.
fn log_connection_end(started: Instant, end: &ConnectionEnd) {
    log_connection_end_as("WS", started, end);
}

/// [`log_connection_end`] for a transport named `method` in the request
/// log ("WS", "WT").
pub(crate) fn log_connection_end_as(method: &str, started: Instant, end: &ConnectionEnd) {
    let ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
    let reason = match end {
        ConnectionEnd::ClientClosed => None,
        ConnectionEnd::Closed(reason) => {
            let tag = if method == "WT" {
                "shard-wt"
            } else {
                "shard-ws"
            };
            tracing::info!("[{tag}] connection closed after {ms}ms: {reason}");
            Some(reason.as_str())
        }
    };
    crate::metrics::record_log_row(method, "/shard", 101, ms, 0, 0, reason);
}

/// Read the shard parameters from an upgrade request's URI and headers.
/// Returns them and the subprotocol to echo back, if any.
fn read_handshake<'a>(
    uri: String,
    headers: impl Iterator<Item = (&'a str, &'a str)>,
) -> (HandshakeParams, Option<String>) {
    let headers: Vec<(&str, &str)> = headers.collect();
    // The bearer token: `Authorization`, or a `bearer.<url-encoded-token>`
    // subprotocol (browsers can't set WebSocket headers). No session cookie.
    let credentials = Credentials::from_headers(headers.iter().copied(), &[]);
    let mut selected_protocol = credentials.subprotocol.clone();
    let mut p = HandshakeParams {
        uri,
        credentials,
        ..Default::default()
    };
    for (name, v) in headers {
        let lower = name.to_ascii_lowercase();
        if lower == "x-pylon-shard-ticket" {
            p.ticket = Some(v.to_string());
        } else if lower == "sec-websocket-protocol" {
            // A `ticket.<url-encoded-ticket>` subprotocol carries a shard
            // ticket the way `bearer.` carries a token. The exact chosen
            // subprotocol is echoed back in the handshake response, per RFC
            // 6455 §11.3.4 (otherwise some browsers refuse the connection).
            // Only one can be selected; the bearer one wins.
            for proto in v.split(',').map(str::trim) {
                if let Some(encoded) = proto.strip_prefix("ticket.") {
                    if let Ok(decoded) = urldecode_strict(encoded) {
                        p.ticket = Some(decoded);
                        selected_protocol.get_or_insert_with(|| proto.to_string());
                    }
                }
            }
        }
    }
    (p, selected_protocol)
}

/// One shard connection after the WebSocket handshake.
async fn run_connection<S>(
    ws: tokio_tungstenite::WebSocketStream<S>,
    params: HandshakeParams,
    registry: Arc<dyn DynShardRegistry>,
    auth: Arc<AuthResolver>,
) -> ConnectionEnd
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let query = params
        .uri
        .split_once('?')
        .map(|(_, q)| q.to_string())
        .unwrap_or_default();

    let Some(shard_id) = query_param(&query, "shard") else {
        return ConnectionEnd::Closed("missing ?shard= parameter".into());
    };
    let sid = query_param(&query, "sid").unwrap_or_else(|| "anon".to_string());
    // Wire protocol version (see pylon_realtime::wire): `?v=3`, `?v=2`,
    // else 1. Version 3 carries replication updates as datagrams of up to
    // `dmax` bytes (default 1200).
    let version: u8 = match query_param(&query, "v").as_deref() {
        Some("3") => 3,
        Some("2") => 2,
        _ => 1,
    };
    let datagram_max: usize = query_param(&query, "dmax")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1200)
        .clamp(MIN_DATAGRAM, MAX_DATAGRAM);

    // The same rules as every transport (see `crate::request_auth`). There
    // is no `?token=`: it leaked the token into proxy logs, Referer headers
    // and browser history.
    let (mut sink, mut source) = ws.split();
    // Enrichment reads the database (a blocking Postgres client on a
    // cluster), so it runs off the async workers.
    let resolved = {
        let (auth, creds) = (Arc::clone(&auth), params.credentials.clone());
        tokio::task::spawn_blocking(move || auth.identify_explicit(&creds, Surface::App)).await
    };
    let auth_ctx = match resolved {
        Ok(Ok(ctx)) => ctx,
        Ok(Err(e @ pylon_auth::CREDENTIAL_CHECK_FAILED)) => {
            close_with(&mut sink, CloseCode::Again, e.to_string()).await;
            return ConnectionEnd::Closed(e.to_string());
        }
        Ok(Err(e)) => {
            let reason = format!("unauthorized: {e}");
            close_with(&mut sink, CloseCode::Policy, reason.clone()).await;
            return ConnectionEnd::Closed(reason);
        }
        Err(e) => {
            let reason = format!("auth task failed: {e}");
            close_with(&mut sink, CloseCode::Again, reason.clone()).await;
            return ConnectionEnd::Closed(reason);
        }
    };
    let shard_auth: ShardAuth =
        match crate::shard_tickets::shard_auth(&auth_ctx, params.ticket.as_deref()) {
            Ok(a) => a,
            Err(e) => {
                let reason = format!("unauthorized: {e}");
                close_with(&mut sink, CloseCode::Policy, reason.clone()).await;
                return ConnectionEnd::Closed(reason);
            }
        };

    let shard = match registry.get(&shard_id) {
        Some(s) => s,
        None => {
            let reason = format!("shard \"{shard_id}\" not found");
            close_with(&mut sink, CloseCode::Policy, reason.clone()).await;
            return ConnectionEnd::Closed(reason);
        }
    };

    let subscriber_id = SubscriberId::new(sid);
    // The authorize hook runs under the shard's state lock and may run
    // module code (a WebAssembly shard), so keep it off the async workers.
    let joined = {
        let (shard, sid, auth) = (
            Arc::clone(&shard),
            subscriber_id.clone(),
            shard_auth.clone(),
        );
        tokio::task::spawn_blocking(move || {
            if version == 3 {
                shard.add_queued_datagram_subscriber(sid, &auth, datagram_max)
            } else {
                shard.add_queued_subscriber(sid, &auth)
            }
        })
        .await
    };
    let joined = match joined {
        Ok(r) => r,
        Err(e) => Err(ShardError::Other(format!("subscribe task failed: {e}"))),
    };
    let queue = match joined {
        Ok(q) => q,
        Err(ShardError::Unauthorized(reason)) => {
            let reason = format!("unauthorized: {reason}");
            close_with(&mut sink, CloseCode::Policy, reason.clone()).await;
            return ConnectionEnd::Closed(reason);
        }
        Err(e) => {
            let reason = e.to_string();
            close_with(&mut sink, CloseCode::Again, reason.clone()).await;
            return ConnectionEnd::Closed(reason);
        }
    };

    // Writer: drain the queue into the socket. The tick thread wakes it
    // through the notifier; `Notify` keeps a wakeup that arrives while the
    // writer is busy, so none is lost. It returns the reason it stopped.
    let wake = Arc::new(Notify::new());
    {
        let wake = Arc::clone(&wake);
        queue.set_notifier(move || wake.notify_one());
    }
    let writer_queue = Arc::clone(&queue);
    let writer_shard = Arc::clone(&shard);
    let session_ended = SessionEnded::default();
    let _watch = session_ended
        .watch(&auth, params.credentials.explicit.clone(), &auth_ctx)
        .await;
    let writer_ended = session_ended.clone();
    // Pings carry the time they were sent, in microseconds since this. Only
    // a pong that answers one still outstanding is a round trip, once.
    let epoch = std::time::Instant::now();
    let outstanding: Arc<std::sync::Mutex<VecDeque<u64>>> = Arc::default();
    let writer_pings = Arc::clone(&outstanding);
    let codec = wire::codec_byte(shard.snapshot_format());
    let mut writer = tokio::spawn(async move {
        let mut ping = tokio::time::interval(PING_INTERVAL);
        ping.tick().await; // the first tick fires at once
                           // The shard a transfer frame named, for the close reason.
        let mut transferred: Option<String> = None;
        loop {
            while let Some(frame) = writer_queue.pop() {
                if frame.kind == FrameKind::Transfer {
                    transferred = serde_json::from_slice::<wire::TransferNotice>(&frame.bytes)
                        .map(|n| n.shard)
                        .ok()
                        .or(Some(String::new()));
                }
                let payload = match (version, frame.kind) {
                    // Only a version 3 subscription gets datagrams.
                    (2, FrameKind::Datagram) => continue,
                    (2 | 3, _) => frame_v2_of(&frame, codec),
                    // Version 1 has no transfer frame: the close below says
                    // why the connection ends.
                    (_, FrameKind::Transfer) => continue,
                    (_, FrameKind::Snapshot) => wire::frame_v1(frame.tick, &frame.bytes),
                    // Version 1 has no rejection frame.
                    (_, FrameKind::InputRejected) => continue,
                    (_, FrameKind::Datagram) => continue,
                    // Version 1 cannot mark a frame as replication.
                    (_, FrameKind::Replication) => {
                        let reason =
                            "this shard replicates entities; connect with protocol v=2".to_string();
                        close_with(&mut sink, CloseCode::Protocol, reason.clone()).await;
                        return reason;
                    }
                };
                if let Err(e) = sink.send(Message::Binary(payload)).await {
                    return format!("ws write: {e}");
                }
            }
            if writer_queue.is_closed() {
                let moved;
                let (code, reason) = if let Some(shard) = &transferred {
                    // A close reason is at most 123 bytes.
                    moved = format!("moved to shard {shard}");
                    let reason = if moved.len() <= 123 {
                        moved.as_str()
                    } else {
                        "moved to another shard"
                    };
                    (CloseCode::Normal, reason)
                } else if writer_shard.is_running() {
                    (CloseCode::Again, "client too slow")
                } else {
                    (CloseCode::Normal, "shard stopped")
                };
                close_with(&mut sink, code, reason.into()).await;
                return reason.to_string();
            }
            tokio::select! {
                _ = writer_ended.wait() => {
                    // The client connects again with the credentials it has
                    // now, and is refused if they are no longer valid.
                    close_with(&mut sink, CloseCode::Again, SESSION_ENDED.into()).await;
                    return SESSION_ENDED.to_string();
                }
                _ = wake.notified() => {}
                _ = ping.tick() => {
                    let sent = epoch.elapsed().as_micros() as u64;
                    {
                        let mut pings = writer_pings.lock().unwrap();
                        pings.push_back(sent);
                        while pings.len() > OUTSTANDING_PINGS {
                            pings.pop_front();
                        }
                    }
                    if let Err(e) = sink.send(Message::Ping(sent.to_le_bytes().to_vec())).await {
                        return format!("ws write: {e}");
                    }
                }
            }
        }
    });

    // Reader: inbound messages become shard inputs. Each message is JSON:
    // {"input": ..., "client_seq"?: N}. Any inbound frame, including the
    // pongs to the writer's pings, counts as activity for the idle timeout.
    let mut check = tokio::time::interval(Duration::from_millis(500));
    let mut last_activity = tokio::time::Instant::now();
    let end = loop {
        let next = tokio::select! {
            // The writer ended (socket error, or it saw the queue close).
            stopped = &mut writer => {
                break ConnectionEnd::Closed(
                    stopped.unwrap_or_else(|e| format!("writer task failed: {e}")),
                );
            }
            // No further input counts. The writer says why and stops, unless
            // it is stuck in a send.
            _ = session_ended.wait() => {
                let _ = tokio::time::timeout(Duration::from_secs(1), &mut writer).await;
                break ConnectionEnd::Closed(SESSION_ENDED.into());
            }
            // The queue closed while the writer is stuck in a send to a
            // client that stopped reading; or the client went silent.
            _ = check.tick() => {
                if queue.is_closed() {
                    // A queue closes for a stopped shard or a transfer too.
                    // The writer then drains it, closes the socket, and
                    // returns the reason at once; only a writer stuck in a
                    // send misses this wait.
                    let why = match tokio::time::timeout(Duration::from_secs(1), &mut writer).await {
                        Ok(stopped) => {
                            stopped.unwrap_or_else(|e| format!("writer task failed: {e}"))
                        }
                        Err(_) if shard.is_running() => {
                            "client too slow; outbound queue closed".to_string()
                        }
                        Err(_) => "shard stopped".to_string(),
                    };
                    break ConnectionEnd::Closed(why);
                }
                if last_activity.elapsed() >= IDLE_TIMEOUT {
                    break ConnectionEnd::Closed("idle timeout".into());
                }
                continue;
            }
            next = source.next() => next,
        };
        last_activity = tokio::time::Instant::now();
        let msg = match next {
            None => break ConnectionEnd::ClientClosed,
            Some(Err(e)) => break ConnectionEnd::Closed(format!("ws read: {e}")),
            Some(Ok(m)) => m,
        };
        match msg {
            // Text frames are JSON in every version.
            Message::Text(text) => {
                process_input(
                    &shard,
                    &queue,
                    &subscriber_id,
                    &shard_auth,
                    SnapshotFormat::Json,
                    text.as_bytes().to_vec(),
                    version,
                )
                .await;
            }
            // Binary frames are in the shard's codec in version 2, JSON in
            // version 1.
            // Version 3: a type byte, then acks or an input in the shard's
            // codec.
            Message::Binary(bytes) if version == 3 => match bytes.first() {
                Some(&wire::client::ACKS) => match wire::decode_datagram_acks(&bytes) {
                    Some(acks) => queue.push_datagram_acks(&acks),
                    None => break ConnectionEnd::Closed("malformed datagram acks".into()),
                },
                Some(&wire::client::INPUT) => {
                    process_input(
                        &shard,
                        &queue,
                        &subscriber_id,
                        &shard_auth,
                        shard.snapshot_format(),
                        bytes[1..].to_vec(),
                        version,
                    )
                    .await;
                }
                Some(&wire::client::JSON_INPUT) => {
                    process_input(
                        &shard,
                        &queue,
                        &subscriber_id,
                        &shard_auth,
                        SnapshotFormat::Json,
                        bytes[1..].to_vec(),
                        version,
                    )
                    .await;
                }
                _ => break ConnectionEnd::Closed("unknown client message type".into()),
            },
            Message::Binary(bytes) => {
                let format = if version == 2 {
                    shard.snapshot_format()
                } else {
                    SnapshotFormat::Json
                };
                process_input(
                    &shard,
                    &queue,
                    &subscriber_id,
                    &shard_auth,
                    format,
                    bytes.to_vec(),
                    version,
                )
                .await;
            }
            Message::Close(_) => break ConnectionEnd::ClientClosed,
            // A pong to one of the writer's pings: the round trip.
            Message::Pong(payload) => {
                if let Some(rtt) = pong_rtt(&outstanding, &payload, epoch.elapsed()) {
                    queue.record_rtt(rtt);
                }
            }
            // tungstenite answers pings itself.
            _ => {}
        }
    };

    // Removing this connection's subscription closes its queue. A writer that is still in a
    // send (to a client that stopped reading) is aborted; the socket closes
    // when both halves drop.
    shard.remove_queued_subscriber(&queue);
    writer.abort();
    end
}

pub(crate) const SESSION_ENDED: &str = "session ended";

/// Tells a connection's tasks that the credential it opened with has ended.
#[derive(Clone)]
pub(crate) struct SessionEnded(tokio::sync::watch::Sender<bool>);

impl Default for SessionEnded {
    fn default() -> Self {
        Self(tokio::sync::watch::Sender::new(false))
    }
}

impl SessionEnded {
    /// Start watching the credential (see [`AuthResolver::watch`]). It reads
    /// the session, so it runs off the async workers.
    pub(crate) async fn watch(
        &self,
        auth: &Arc<AuthResolver>,
        token: Option<String>,
        identity: &pylon_auth::AuthContext,
    ) -> Option<WatchGuard> {
        let (auth, identity, ended) = (Arc::clone(auth), identity.clone(), self.clone());
        tokio::task::spawn_blocking(move || {
            auth.watch(
                token.as_deref(),
                Surface::App,
                &identity,
                EndsWith::Identity,
                move || {
                    ended.0.send_replace(true);
                },
            )
        })
        .await
        .ok()
        .flatten()
    }

    /// Returns once the credential has ended. Safe to cancel.
    pub(crate) async fn wait(&self) {
        let _ = self.0.subscribe().wait_for(|ended| *ended).await;
    }
}

type WsSink<S> = futures_util::stream::SplitSink<tokio_tungstenite::WebSocketStream<S>, Message>;

async fn close_with<S>(sink: &mut WsSink<S>, code: CloseCode, reason: String)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let _ = sink
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })))
        .await;
}

/// Queue one input envelope. In version 2 a refused input gets an
/// input-rejected frame on this connection.
///
/// The push runs the authorize hook under the shard's state lock, which a
/// tick holds, and it may run module code: it runs on a blocking thread, so
/// a slow shard does not stall the async workers every connection shares.
/// A queued frame as a wire version 2 (or 3) frame: the 18-byte header and
/// the payload. `codec` is the shard's snapshot codec byte.
pub(crate) fn frame_v2_of(frame: &pylon_realtime::Frame, codec: u8) -> Vec<u8> {
    let (kind, codec) = match frame.kind {
        FrameKind::Snapshot => (wire::kind::SNAPSHOT, codec),
        FrameKind::InputRejected => (wire::kind::INPUT_REJECTED, codec),
        FrameKind::Replication => (wire::kind::REPLICATION, wire::codec::REPLICATION),
        FrameKind::Transfer => (wire::kind::TRANSFER, wire::codec::JSON),
        FrameKind::Datagram => (wire::kind::DATAGRAM, wire::codec::REPLICATION),
    };
    wire::frame_v2(kind, codec, frame.tick, frame.ack, &frame.bytes)
}

/// The reader awaits it, so one connection's inputs stay in order.
pub(crate) async fn process_input(
    shard: &Arc<dyn pylon_realtime::DynShard>,
    queue: &Arc<OutboundQueue>,
    subscriber_id: &SubscriberId,
    shard_auth: &ShardAuth,
    format: SnapshotFormat,
    bytes: Vec<u8>,
    version: u8,
) {
    let pushed = {
        let (shard, sid, auth) = (Arc::clone(shard), subscriber_id.clone(), shard_auth.clone());
        tokio::task::spawn_blocking(move || shard.push_input_envelope(sid, format, &bytes, &auth))
            .await
    };
    let rejection = match pushed {
        Ok(Ok(_)) => return,
        Ok(Err(rejection)) => rejection,
        Err(e) => {
            tracing::warn!("[shard-ws] input task failed: {e}");
            return;
        }
    };
    if version < 2 {
        return;
    }
    match pylon_realtime::encode_snapshot(&rejection, shard.snapshot_format()) {
        Ok(encoded) => {
            queue.push_rejection(
                shard.tick_number(),
                shard.ack(subscriber_id),
                Arc::from(encoded),
            );
        }
        Err(e) => tracing::warn!("[shard-ws] rejection encode failed: {e}"),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

#[derive(Default, Clone)]
struct HandshakeParams {
    uri: String,
    credentials: Credentials,
    /// A shard ticket from `X-Pylon-Shard-Ticket` or a `ticket.` subprotocol.
    ticket: Option<String>,
}

/// Strict percent-decode: fails on malformed input. Used for the WS
/// subprotocol bearer token so we don't silently accept garbage.
fn urldecode_strict(s: &str) -> Result<String, String> {
    let mut out = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("truncated percent-encoding".into());
            }
            let hi = (bytes[i + 1] as char)
                .to_digit(16)
                .ok_or("bad hex in percent-encoding")?;
            let lo = (bytes[i + 2] as char)
                .to_digit(16)
                .ok_or("bad hex in percent-encoding")?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "percent-encoded token is not valid UTF-8".into())
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        let mut it = pair.splitn(2, '=');
        let k = it.next()?;
        let v = it.next().unwrap_or("");
        if k == key {
            return Some(url_decode(v));
        }
    }
    None
}

fn url_decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let Ok(h) =
                    u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
                {
                    out.push(h as char);
                    i += 3;
                } else {
                    out.push(bytes[i] as char);
                    i += 1;
                }
            }
            b => {
                out.push(b as char);
                i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {

    #[test]
    fn only_a_pong_to_an_outstanding_ping_is_a_round_trip() {
        let pings = std::sync::Mutex::new(VecDeque::from([1_000u64, 2_000, 3_000]));
        let at = |us: u64| Duration::from_micros(us);
        // Unsolicited: no ping was sent at 1500 us.
        assert_eq!(pong_rtt(&pings, &1_500u64.to_le_bytes(), at(9_000)), None);
        // The ping at 2000 us, answered at 9000 us: it and the older one go.
        assert_eq!(
            pong_rtt(&pings, &2_000u64.to_le_bytes(), at(9_000)),
            Some(at(7_000))
        );
        assert_eq!(
            pings.lock().unwrap().iter().copied().collect::<Vec<_>>(),
            vec![3_000]
        );
        // Replayed: it was answered already.
        assert_eq!(pong_rtt(&pings, &2_000u64.to_le_bytes(), at(20_000)), None);
        // Not eight bytes.
        assert_eq!(pong_rtt(&pings, b"pong", at(9_000)), None);
    }
    use super::*;

    const UPGRADE: [&str; 4] = [
        "Host: shards.example",
        "Connection: Upgrade",
        "Upgrade: websocket",
        "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==",
    ];

    #[test]
    fn only_a_well_formed_upgrade_goes_to_the_owner() {
        let head = |lines: &[&str]| {
            owner_upgrade_head(
                "/shard?shard=a",
                "10.0.0.2:4321",
                lines.iter().copied(),
                "sig",
            )
        };
        let ok = head(&UPGRADE).unwrap();
        // The owner sees the host the client connected to.
        assert!(ok.starts_with("GET /shard?shard=a HTTP/1.1\r\nHost: shards.example\r\n"));
        assert_eq!(ok.matches("\r\n\r\n").count(), 1);
        assert!(!ok.contains("10.0.0.2"));
        let no_host = head(&UPGRADE[1..]).unwrap();
        assert!(no_host.starts_with("GET /shard?shard=a HTTP/1.1\r\nHost: 10.0.0.2:4321\r\n"));
        assert_eq!(head(&[&UPGRADE[..], &["Host: b.example"]].concat()), None);
        // A plain request, and an upgrade without its key.
        assert_eq!(head(&UPGRADE[..2]), None);
        assert_eq!(head(&UPGRADE[..3]), None);
        // A bare line feed would end the head for a lenient parser.
        let smuggled = [
            &UPGRADE[..],
            &["X-A: 1\n\nGET /api/auth/me HTTP/1.1\nHost: x"],
        ]
        .concat();
        assert_eq!(head(&smuggled), None);
        assert_eq!(head(&[&UPGRADE[..], &["no colon"]].concat()), None);
        let with_body = head(&[&UPGRADE[..], &["Content-Length: 9"]].concat()).unwrap();
        assert!(!with_body.contains("Content-Length"));
        assert_eq!(
            owner_upgrade_head("/shard?a\nb", "h", UPGRADE.iter().copied(), "sig"),
            None
        );
    }

    /// Run [`proxy_upgrade`] against an owner that answers `answer` to the
    /// first request. The client sends `later` after it. Returns what the
    /// client read and what the owner read after the first request.
    async fn proxied(answer: &'static str, later: &'static str) -> (String, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let owner = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let front = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (owner_at, front_at) = (owner.local_addr().unwrap(), front.local_addr().unwrap());
        let owner = tokio::spawn(async move {
            let (mut s, _) = owner.accept().await.unwrap();
            let mut first = [0u8; 7];
            s.read_exact(&mut first).await.unwrap();
            s.write_all(answer.as_bytes()).await.unwrap();
            let mut seen = Vec::new();
            let mut chunk = [0u8; 256];
            // Keep-alive: the owner reads on until the proxy closes, or it
            // has read what the client sent.
            while seen.len() < later.len() {
                match s.read(&mut chunk).await {
                    Ok(n) if n > 0 => seen.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            String::from_utf8(seen).unwrap()
        });
        tokio::spawn(async move {
            let (client, _) = front.accept().await.unwrap();
            let upstream = tokio::net::TcpStream::connect(owner_at).await.unwrap();
            proxy_upgrade(client, upstream, "REQUEST").await;
        });
        let mut client = tokio::net::TcpStream::connect(front_at).await.unwrap();
        client.write_all(later.as_bytes()).await.unwrap();
        let seen = tokio::time::timeout(Duration::from_secs(10), owner)
            .await
            .unwrap()
            .unwrap();
        let mut got = Vec::new();
        let _ = client.read_to_end(&mut got).await;
        (String::from_utf8(got).unwrap(), seen)
    }

    #[tokio::test]
    async fn a_refused_upgrade_is_one_response_and_no_tunnel() {
        let (got, seen) = proxied(
            "HTTP/1.1 400 Bad Request\r\nContent-Length: 4\r\nX-Internal: 1\r\n\r\nnope",
            "GET /api/auth/me HTTP/1.1\r\nHost: x\r\n\r\n",
        )
        .await;
        assert_eq!(seen, "");
        // The client may see a reset after its unread bytes; what it did
        // read is the one response.
        if !got.is_empty() {
            assert!(got.starts_with("HTTP/1.1 400 "), "{got}");
            assert!(got.ends_with("\r\n\r\nnope"), "{got}");
            assert!(got.contains("Connection: close"), "{got}");
        }
    }

    #[tokio::test]
    async fn an_accepted_upgrade_relays_both_ways() {
        let accepted = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\nearly";
        let (got, seen) = proxied(accepted, "frame").await;
        assert_eq!(seen, "frame");
        assert_eq!(got, accepted);
    }

    #[test]
    fn the_handshake_reads_the_token_and_ticket_and_picks_one_subprotocol() {
        let (p, proto) = read_handshake(
            "/shard?shard=a".into(),
            [
                ("authorization", "bearer tok-header"),
                ("Sec-WebSocket-Protocol", "ticket.t%2D1, bearer.tok-proto"),
                ("Cookie", "app_session=ignored"),
            ]
            .into_iter(),
        );
        // The Authorization header wins; the bearer subprotocol is echoed;
        // shard connections take no cookie.
        assert_eq!(p.credentials.explicit.as_deref(), Some("tok-header"));
        assert_eq!(p.credentials.cookie, None);
        assert_eq!(p.ticket.as_deref(), Some("t-1"));
        assert_eq!(proto.as_deref(), Some("bearer.tok-proto"));

        let (p, proto) = read_handshake(
            String::new(),
            [("Sec-WebSocket-Protocol", "ticket.t1")].into_iter(),
        );
        assert_eq!(p.credentials.explicit, None);
        assert_eq!(proto.as_deref(), Some("ticket.t1"));
    }

    #[test]
    fn query_param_parses_basic() {
        assert_eq!(
            query_param("shard=match1&sid=p1", "shard"),
            Some("match1".to_string())
        );
        assert_eq!(
            query_param("shard=match1&sid=p1", "sid"),
            Some("p1".to_string())
        );
        assert_eq!(query_param("shard=match1", "missing"), None);
    }

    #[test]
    fn query_param_url_decodes() {
        assert_eq!(
            query_param("name=hello%20world", "name"),
            Some("hello world".to_string())
        );
    }
}
