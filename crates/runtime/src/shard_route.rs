//! Routing a shard connection that reached a machine that does not run the
//! shard (see `shard_cluster`).
//!
//! On Fly the machine answers with a `fly-replay: instance=<id>` header and
//! Fly's proxy sends the request to the right machine: the client connects
//! there directly, with no extra hop for its frames. Elsewhere the machine
//! proxies the request over the machines' private addresses: the WebSocket
//! and the SSE stream are spliced byte for byte after the request head, and
//! an input is forwarded with its response relayed.
//!
//! A forwarded request carries `X-Pylon-Shard-Forwarded: <client ip>;<sig>`,
//! signed for the receiving machine over the IP, method, and URL. The
//! receiver serves it locally (it never forwards again) and counts it
//! against the client's IP, not the proxying machine's. The `Host` header is
//! the client's: a session can work on one host only.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use pylon_realtime::{DynShardRegistry, ShardLocation};

use crate::http_transport::{Header, Request, Response};

use crate::rate_limit::RateLimiter;
use crate::shard_cluster::{self, FORWARDED_HEADER};

/// Largest input body forwarded.
const MAX_BODY: u64 = 1 << 20;

/// The shard a request is for, when it must be served where the shard
/// runs: the WebSocket (`/shard?shard=<id>`), the SSE stream
/// (`/api/shards/<id>/connect`), and inputs (`/api/shards/<id>/input`).
pub fn shard_of(url: &str) -> Option<String> {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    if path == "/shard" {
        return shard_param(query);
    }
    let rest = path.strip_prefix("/api/shards/")?;
    let id = rest
        .strip_suffix("/connect")
        .or_else(|| rest.strip_suffix("/input"))?;
    (!id.is_empty() && !id.contains('/')).then(|| decode(id))
}

/// How long a shard that was not found counts as not found.
const MISS_TTL: Duration = Duration::from_secs(1);
const MAX_MISSES: usize = 10_000;

/// Lookups of shards that do not exist, for one client address in a minute.
const MISSES_PER_MINUTE: u32 = 600;

/// Recent lookups that found no shard. Each lookup reads the shard
/// directory in the database, before the request is authenticated.
pub(crate) struct Misses {
    by_id: Mutex<HashMap<String, Instant>>,
    by_client: RateLimiter,
}

impl Misses {
    fn new() -> Self {
        Self {
            by_id: Mutex::new(HashMap::new()),
            by_client: RateLimiter::new(MISSES_PER_MINUTE, 60),
        }
    }

    fn shared() -> &'static Self {
        static MISSES: OnceLock<Misses> = OnceLock::new();
        MISSES.get_or_init(Self::new)
    }

    fn locate(
        &self,
        id: &str,
        client: IpAddr,
        lookup: impl FnOnce(&str) -> ShardLocation,
    ) -> ShardLocation {
        if crate::shard_wasm::validate_shard_id(id).is_err() {
            return ShardLocation::Unknown;
        }
        let missed =
            |ids: &HashMap<String, Instant>| ids.get(id).is_some_and(|at| at.elapsed() < MISS_TTL);
        if missed(&self.by_id.lock().unwrap_or_else(|p| p.into_inner())) {
            return ShardLocation::Unknown;
        }
        // Many users share a proxy's address: no limit for one client there.
        let client = (!crate::ip_limit::is_shared_address(client))
            .then(|| crate::ip_limit::client_key(client).to_string());
        if client
            .as_deref()
            .is_some_and(|c| self.by_client.is_limited(c))
        {
            return ShardLocation::Unknown;
        }
        let found = lookup(id);
        if found == ShardLocation::Unknown {
            if let Some(client) = &client {
                let _ = self.by_client.check(client);
            }
            let mut ids = self.by_id.lock().unwrap_or_else(|p| p.into_inner());
            if ids.len() >= MAX_MISSES {
                ids.retain(|_, at| at.elapsed() < MISS_TTL);
                if ids.len() >= MAX_MISSES {
                    ids.clear();
                }
            }
            ids.insert(id.to_string(), Instant::now());
        }
        found
    }
}

/// Where shard `id` runs, for a client at `client` that asks for it.
pub(crate) fn locate(registry: &dyn DynShardRegistry, id: &str, client: IpAddr) -> ShardLocation {
    if registry.get(id).is_some_and(|shard| shard.is_running()) {
        return ShardLocation::Local;
    }
    Misses::shared().locate(id, client, |id| registry.locate(id))
}

/// The shard of a WebSocket on the shard port, which also accepts
/// `/?shard=<id>`. On the main port `/` is the app's home page.
pub fn shard_of_shard_port(url: &str) -> Option<String> {
    match url.split_once('?') {
        Some(("/", query)) => shard_param(query),
        _ => shard_of(url),
    }
}

fn shard_param(query: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == "shard").then(|| decode(v)).filter(|v| !v.is_empty())
    })
}

/// True for the SSE stream, which stays open.
pub fn is_stream(url: &str) -> bool {
    url.split('?')
        .next()
        .is_some_and(|p| p.starts_with("/api/shards/") && p.ends_with("/connect"))
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(b) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn forward_payload(ip: &str, method: &str, url: &str) -> Vec<u8> {
    format!("{ip}\n{method}\n{url}").into_bytes()
}

/// The `X-Pylon-Shard-Forwarded` value for a request from `ip` passed to
/// machine `to`. None before this machine joined the directory.
pub fn forwarded_value(ip: &str, method: &str, url: &str, to: &str) -> Option<String> {
    let sig = shard_cluster::sign(to, &forward_payload(ip, method, url))?;
    Some(format!("{ip};{sig}"))
}

/// The client IP a machine that forwarded this request vouched for, when
/// its header is present, signed for machine `me`, and not seen before.
pub fn forwarded_client_ip(request: &Request, me: Option<&str>) -> Option<String> {
    let me = me?;
    let value = request
        .headers()
        .iter()
        .find(|h| h.field.equiv(FORWARDED_HEADER))?
        .value
        .as_str();
    let (ip, sig) = value.split_once(';')?;
    ip.parse::<std::net::IpAddr>().ok()?;
    let payload = forward_payload(ip, request.method().as_str(), request.url());
    shard_cluster::verify(me, sig, &payload).ok()?;
    Some(ip.to_string())
}

fn json_response(status: u16, code: &str, message: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    let body = serde_json::json!({ "error": { "code": code, "message": message } });
    Response::from_string(body.to_string())
        .with_status_code(status)
        .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
}

/// Where a request goes.
pub struct Target<'a> {
    pub machine_id: &'a str,
    pub address: Option<&'a str>,
    /// The Fly instance to replay on, when both machines run on Fly.
    pub fly_replay: Option<&'a str>,
}

/// A slot the connection holds for its life (a per-IP connection slot, a
/// stream slot).
pub type Slot = Box<dyn Send>;

/// Send `request` to the machine that runs its shard, and answer the
/// client. `client_ip` is the address the request came from; `slot` is
/// held for the life of a WebSocket or stream. Returns the status the
/// client got.
pub fn route(request: Request, target: Target<'_>, client_ip: &str, slot: Option<Slot>) -> u16 {
    if let Some(instance) = target.fly_replay {
        // Fly's proxy replays the request on that machine.
        let response = Response::from_string("").with_status_code(200).with_header(
            Header::from_bytes("fly-replay", format!("instance={instance}").as_bytes()).unwrap(),
        );
        let _ = request.respond(response);
        return 200;
    }
    let Some(address) = target.address else {
        let _ = request.respond(json_response(
            503,
            "SHARD_MACHINE_UNREACHABLE",
            &format!(
                "the shard runs on machine {}, which has no address (set PYLON_SHARD_ADVERTISE_URL)",
                target.machine_id
            ),
        ));
        return 503;
    };
    let is_upgrade = request
        .headers()
        .iter()
        .any(|h| h.field.equiv("Upgrade") && h.value.as_str().eq_ignore_ascii_case("websocket"));
    if is_upgrade {
        proxy_websocket(request, target.machine_id, address, client_ip, slot)
    } else if is_stream(request.url()) {
        proxy_stream(request, target.machine_id, address, client_ip, slot)
    } else {
        forward_http(request, target.machine_id, address, client_ip)
    }
}

/// `host:port` from `http://host:port`.
pub fn authority(address: &str) -> Option<&str> {
    address
        .strip_prefix("http://")
        .map(|a| a.split('/').next().unwrap_or(a))
}

/// The `Host` the client sent.
fn client_host(request: &Request) -> Option<&str> {
    let host = request.headers().iter().find(|h| h.field.equiv("Host"))?;
    Some(host.value.as_str())
}

/// Headers passed on to the machine that runs the shard: the client's,
/// minus `Host` (see [`client_host`]), hop-by-hop ones, and any forwarding
/// header it sent.
fn passed_headers(request: &Request) -> Vec<(String, String)> {
    request
        .headers()
        .iter()
        .filter(|h| {
            let f = h.field.as_str();
            !(f.eq_ignore_ascii_case("host")
                || f.eq_ignore_ascii_case("content-length")
                || f.eq_ignore_ascii_case("transfer-encoding")
                || f.eq_ignore_ascii_case(FORWARDED_HEADER))
        })
        .map(|h| (h.field.as_str().to_string(), h.value.as_str().to_string()))
        .collect()
}

/// Connect to `address` and send the request head, with the client's
/// headers and the signed forwarding header.
fn open_upstream(
    request: &Request,
    machine_id: &str,
    address: &str,
    client_ip: &str,
    extra: &str,
) -> Result<TcpStream, String> {
    let url = request.url();
    let method = request.method().as_str();
    let host = authority(address).ok_or("the machine address is not http://")?;
    let addr = host
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .next()
        .ok_or("the machine address does not resolve")?;
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(3)).map_err(|e| e.to_string())?;
    let forwarded = forwarded_value(client_ip, method, url, machine_id)
        .ok_or("this machine is not in the shard directory")?;
    let host = client_host(request).unwrap_or(host);
    let mut head = format!("{method} {url} HTTP/1.1\r\nHost: {host}\r\n");
    for (k, v) in passed_headers(request) {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!("{FORWARDED_HEADER}: {forwarded}\r\n{extra}\r\n"));
    stream
        .write_all(head.as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(stream)
}

/// The machine's socket after its response head: the status, its headers,
/// and any bytes it sent after the head.
type Upstream = (TcpStream, u16, Vec<(String, String)>, Vec<u8>);

fn read_head(mut stream: TcpStream) -> Result<Upstream, String> {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > 16 * 1024 {
            return Err("the response head is too large".into());
        }
        let n = stream.read(&mut chunk).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("the machine closed the connection".into());
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or("bad status line")?;
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let _ = stream.set_read_timeout(None);
    Ok((stream, status, headers, buf[end..].to_vec()))
}

fn unreachable(request: Request, address: &str, e: &str) -> u16 {
    tracing::warn!("[shards] proxy to {address} failed: {e}");
    let _ = request.respond(json_response(
        502,
        "SHARD_MACHINE_UNREACHABLE",
        "the machine that runs the shard did not answer",
    ));
    502
}

fn proxy_websocket(
    request: Request,
    machine_id: &str,
    address: &str,
    client_ip: &str,
    slot: Option<Slot>,
) -> u16 {
    let upstream = open_upstream(&request, machine_id, address, client_ip, "").and_then(read_head);
    let (upstream, status, headers, early) = match upstream {
        Ok(v) => v,
        Err(e) => return unreachable(request, address, &e),
    };
    if status != 101 {
        // The machine refused (auth, unknown shard): pass its answer on.
        let mut response = Response::from_data(early).with_status_code(status);
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("content-type") {
                if let Ok(h) = Header::from_bytes(k.as_bytes(), v.as_bytes()) {
                    response = response.with_header(h);
                }
            }
        }
        let _ = request.respond(response);
        return status;
    }
    let mut response = Response::empty(101);
    for (k, v) in &headers {
        let keep = [
            "upgrade",
            "connection",
            "sec-websocket-accept",
            "sec-websocket-protocol",
        ]
        .iter()
        .any(|n| k.eq_ignore_ascii_case(n));
        if keep {
            if let Ok(h) = Header::from_bytes(k.as_bytes(), v.as_bytes()) {
                response = response.with_header(h);
            }
        }
    }
    match request.upgrade_async("websocket", response) {
        Ok(client) => {
            crate::shard_ws::splice(client, upstream, early, slot);
            101
        }
        Err(request) => {
            let _ = request.respond(json_response(
                501,
                "SHARD_UPGRADE_UNSUPPORTED",
                "this connection cannot be proxied (HTTP/1.1 upgrade unavailable)",
            ));
            501
        }
    }
}

/// The SSE stream: the machine's response is relayed to the client on a
/// thread that holds the stream slot, so a long stream never holds a
/// request worker.
fn proxy_stream(
    request: Request,
    machine_id: &str,
    address: &str,
    client_ip: &str,
    slot: Option<Slot>,
) -> u16 {
    let upstream = match open_upstream(
        &request,
        machine_id,
        address,
        client_ip,
        "Connection: close\r\n",
    ) {
        Ok(s) => s,
        Err(e) => return unreachable(request, address, &e),
    };
    let address = address.to_string();
    let _ = std::thread::Builder::new()
        .name("pylon-shard-stream-proxy".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let _slot = slot;
            match read_head(upstream) {
                Ok((stream, status, headers, rest)) => {
                    let upstream =
                        std::io::BufReader::new(std::io::Cursor::new(rest).chain(stream));
                    if relay_stream_to_request(status, &headers, upstream, request)
                        == RelayEnd::Truncated
                    {
                        tracing::warn!(
                            "[shards] stream from {address} broke off; cut off the client's"
                        );
                    }
                }
                Err(e) => {
                    tracing::warn!("[shards] proxy to {address} failed: {e}");
                    let _ = request.respond(json_response(
                        502,
                        "SHARD_MACHINE_UNREACHABLE",
                        "the machine that runs the shard did not answer",
                    ));
                }
            }
        });
    200
}

/// How a relayed body ended.
#[derive(Debug, PartialEq, Eq)]
enum RelayEnd {
    /// The machine's body ended (its terminal chunk, or its close for a
    /// close-delimited body).
    Complete,
    /// The machine's body broke off mid-stream (read error, EOF before
    /// the terminal chunk, malformed chunk).
    Truncated,
    /// The client went away.
    ClientGone,
}

/// Whether a header of the machine's response goes to the client. This server
/// frames the body itself, and only its page renderer sends the page mark.
fn is_relayed_header(name: &str) -> bool {
    ![
        "transfer-encoding",
        "content-length",
        "connection",
        "keep-alive",
        "x-pylon-nav",
    ]
    .iter()
    .any(|own| name.eq_ignore_ascii_case(own))
}

/// Relay the machine's response (its head already read) through `hyper`'s
/// unbuffered streaming response.
///
/// A complete body finishes cleanly (HTTP/1.1 terminal chunk, HTTP/1.0 close,
/// or HTTP/2 `END_STREAM`). A body that broke off upstream aborts the stream
/// (`ResponseStream::abort`) so `hyper` terminates the connection without a
/// terminal chunk (or sends `RST_STREAM` on HTTP/2) and an SSE client
/// reconnects immediately.
fn relay_stream_to_request<R: std::io::BufRead>(
    status: u16,
    headers: &[(String, String)],
    mut upstream: R,
    request: Request,
) -> RelayEnd {
    let header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    let chunked =
        header("Transfer-Encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let length: Option<u64> = if chunked {
        None
    } else {
        header("Content-Length").and_then(|v| v.parse().ok())
    };
    let mut out_headers = Vec::new();
    for (k, v) in headers {
        if is_relayed_header(k) {
            if let Ok(h) = Header::from_bytes(k.as_bytes(), v.as_bytes()) {
                out_headers.push(h);
            }
        }
    }
    let Ok(mut stream) = request.into_streaming_response(
        crate::http_transport::StatusCode(status),
        out_headers,
        length,
        true,
    ) else {
        return RelayEnd::ClientGone;
    };
    if let Some(n) = length {
        let mut remaining = n;
        let mut buf = [0u8; 16 * 1024];
        while remaining > 0 {
            let to_read = (remaining as usize).min(buf.len());
            match upstream.read(&mut buf[..to_read]) {
                Ok(0) => {
                    stream.abort();
                    return RelayEnd::Truncated;
                }
                Ok(k) => {
                    if stream.send(&buf[..k]).is_err() {
                        stream.abort();
                        return RelayEnd::ClientGone;
                    }
                    remaining -= k as u64;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    stream.abort();
                    return RelayEnd::Truncated;
                }
            }
        }
        let _ = stream.finish();
        return RelayEnd::Complete;
    }
    let end = if chunked {
        relay_chunks(&mut upstream, |data| stream.send(data))
    } else {
        relay_until_eof(&mut upstream, |data| stream.send(data))
    };
    match end {
        RelayEnd::Complete => {
            let _ = stream.finish();
        }
        RelayEnd::Truncated | RelayEnd::ClientGone => stream.abort(),
    }
    end
}

/// Test-only helper driving `relay_chunks` / `relay_until_eof` over an
/// in-memory [`SseBody`](crate::server::SseBody) writer.
#[cfg(test)]
fn relay_stream<R: std::io::BufRead, W: Write>(
    status: u16,
    headers: &[(String, String)],
    mut upstream: R,
    mut body: crate::server::SseBody<W>,
) -> RelayEnd {
    let header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    let chunked =
        header("Transfer-Encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let length: Option<u64> = if chunked {
        None
    } else {
        header("Content-Length").and_then(|v| v.parse().ok())
    };
    let mut head = format!("HTTP/1.1 {status} {}\r\n", reason_phrase(status));
    for (k, v) in headers {
        if is_relayed_header(k) {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    if let Some(n) = length {
        if body.owns_connection() {
            head.push_str("Connection: close\r\n");
        }
        head.push_str(&format!("Content-Length: {n}\r\n\r\n"));
        if body.write_head(&head).is_err() {
            return RelayEnd::ClientGone;
        }
        let mut writer = body.into_inner();
        return match std::io::copy(&mut upstream.take(n), &mut writer) {
            Ok(copied) if copied == n => {
                let _ = writer.flush();
                RelayEnd::Complete
            }
            _ => RelayEnd::Truncated,
        };
    }
    head.push_str(body.head_headers());
    head.push_str("\r\n");
    if body.write_head(&head).is_err() {
        return RelayEnd::ClientGone;
    }
    let end = if chunked {
        relay_chunks(&mut upstream, |data| body.send(data))
    } else {
        relay_until_eof(&mut upstream, |data| body.send(data))
    };
    match end {
        RelayEnd::Complete => {
            let _ = body.finish();
        }
        RelayEnd::Truncated | RelayEnd::ClientGone => body.abort(),
    }
    end
}

/// Copy a chunked body's data to `send`, one flush per chunk (SSE events
/// must not wait in a buffer).
fn relay_chunks<R: std::io::BufRead, F: FnMut(&[u8]) -> std::io::Result<()>>(
    upstream: &mut R,
    mut send: F,
) -> RelayEnd {
    let mut line = String::new();
    let mut data = Vec::new();
    loop {
        line.clear();
        match upstream.read_line(&mut line) {
            Ok(0) | Err(_) => return RelayEnd::Truncated,
            Ok(_) => {}
        }
        let size_field = line.trim().split(';').next().unwrap_or("");
        let Ok(size) = u64::from_str_radix(size_field, 16) else {
            return RelayEnd::Truncated;
        };
        if size == 0 {
            return RelayEnd::Complete;
        }
        data.clear();
        match (&mut *upstream).take(size).read_to_end(&mut data) {
            Ok(n) if n as u64 == size => {}
            _ => return RelayEnd::Truncated,
        }
        // The CRLF after the chunk data.
        line.clear();
        if !matches!(upstream.read_line(&mut line), Ok(n) if n > 0) {
            return RelayEnd::Truncated;
        }
        if send(&data).is_err() {
            return RelayEnd::ClientGone;
        }
    }
}

/// Copy a close-delimited body to `send` until the machine closes.
fn relay_until_eof<R: Read, F: FnMut(&[u8]) -> std::io::Result<()>>(
    upstream: &mut R,
    mut send: F,
) -> RelayEnd {
    let mut buf = [0u8; 16 * 1024];
    loop {
        match upstream.read(&mut buf) {
            Ok(0) => return RelayEnd::Complete,
            Err(_) => return RelayEnd::Truncated,
            Ok(n) => {
                if send(&buf[..n]).is_err() {
                    return RelayEnd::ClientGone;
                }
            }
        }
    }
}

#[cfg(test)]
fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "",
    }
}

fn forward_agent() -> ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT
        .get_or_init(|| {
            ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(3))
                .timeout(Duration::from_secs(10))
                .redirects(0)
                .build()
        })
        .clone()
}

/// The headers of the machine's response that go to the client, one for each
/// line (a response can have several `Set-Cookie` lines).
fn relayed_headers(upstream: &ureq::Response) -> Vec<Header> {
    let mut seen = std::collections::HashSet::new();
    upstream
        .headers_names()
        .into_iter()
        .map(|name| name.to_ascii_lowercase())
        .filter(|name| is_relayed_header(name) && seen.insert(name.clone()))
        .flat_map(|name| {
            upstream
                .all(&name)
                .into_iter()
                .filter_map(|value| Header::from_bytes(name.as_bytes(), value.as_bytes()).ok())
                .collect::<Vec<_>>()
        })
        .collect()
}

fn forward_http(mut request: Request, machine_id: &str, address: &str, client_ip: &str) -> u16 {
    let url = request.url().to_string();
    let method = request.method().as_str().to_string();
    let mut body = Vec::new();
    if request
        .as_reader()
        .take(MAX_BODY + 1)
        .read_to_end(&mut body)
        .is_err()
    {
        let _ = request.respond(json_response(400, "BAD_REQUEST", "could not read the body"));
        return 400;
    }
    if body.len() as u64 > MAX_BODY {
        let _ = request.respond(json_response(
            413,
            "PAYLOAD_TOO_LARGE",
            "a shard input is at most 1 MiB",
        ));
        return 413;
    }
    let Some(forwarded) = forwarded_value(client_ip, &method, &url, machine_id) else {
        return unreachable(
            request,
            address,
            "this machine is not in the shard directory",
        );
    };
    let agent = forward_agent();
    let mut call = agent
        .request(&method, &format!("{address}{url}"))
        .set(FORWARDED_HEADER, &forwarded);
    if let Some(host) = client_host(&request) {
        call = call.set("Host", host);
    }
    for (k, v) in passed_headers(&request) {
        if !k.eq_ignore_ascii_case("connection") {
            call = call.set(&k, &v);
        }
    }
    let upstream = match call.send_bytes(&body) {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(e) => return unreachable(request, address, &e.to_string()),
    };
    let status = upstream.status();
    let headers = relayed_headers(&upstream);
    let mut text = Vec::new();
    let _ = upstream.into_reader().take(MAX_BODY).read_to_end(&mut text);
    let mut response = Response::from_data(text).with_status_code(status);
    for header in headers {
        response = response.with_header(header);
    }
    let _ = request.respond(response);
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_cannot_make_the_server_look_up_shards_without_end() {
        let misses = Misses::new();
        let lookups = std::cell::Cell::new(0u32);
        let unknown = |_: &str| {
            lookups.set(lookups.get() + 1);
            ShardLocation::Unknown
        };
        let client = "203.0.113.5".parse().unwrap();
        // The same shard again, and an id that no shard can have.
        for id in ["room", "room", "no/such"] {
            assert_eq!(misses.locate(id, client, unknown), ShardLocation::Unknown);
        }
        assert_eq!(lookups.get(), 1);
        for i in 0..2 * MISSES_PER_MINUTE {
            misses.locate(&format!("guess-{i}"), client, unknown);
        }
        assert_eq!(lookups.get(), MISSES_PER_MINUTE);
        // Other clients, and the users behind a proxy, still find shards.
        for other in ["203.0.113.6", "127.0.0.1"] {
            let found = misses.locate("arena", other.parse().unwrap(), |_| ShardLocation::Local);
            assert_eq!(found, ShardLocation::Local);
        }
    }

    #[test]
    fn forwarding_reuses_connections_and_keeps_signatures_per_request() {
        crate::shard_cluster::tests::assert_shared_agent(forward_agent, FORWARDED_HEADER);
    }

    #[test]
    fn the_shard_of_a_request() {
        assert_eq!(
            shard_of("/shard?shard=zone-1&sid=u").as_deref(),
            Some("zone-1")
        );
        assert_eq!(
            shard_of("/shard?sid=u&shard=match%3A42&v=2").as_deref(),
            Some("match:42")
        );
        assert_eq!(
            shard_of_shard_port("/?shard=zone&sid=u").as_deref(),
            Some("zone")
        );
        assert_eq!(
            shard_of_shard_port("/shard?shard=zone").as_deref(),
            Some("zone")
        );
        assert_eq!(
            shard_of("/?shard=zone&sid=u"),
            None,
            "the home page on the main port"
        );
        assert_eq!(shard_of("/shard?sid=u"), None);
        assert_eq!(shard_of("/shard?shard="), None);
        assert_eq!(
            shard_of("/api/shards/zone/connect?sid=u").as_deref(),
            Some("zone")
        );
        assert_eq!(shard_of("/api/shards/zone/input").as_deref(), Some("zone"));
        assert_eq!(
            shard_of("/api/shards/zone"),
            None,
            "the admin detail runs anywhere"
        );
        assert_eq!(shard_of("/api/shards/zone/stop"), None);
        assert_eq!(shard_of("/api/shards/a/b/input"), None);
        assert_eq!(shard_of("/api/other"), None);
        assert!(is_stream("/api/shards/zone/connect?sid=u"));
        assert!(!is_stream("/api/shards/zone/input"));
    }

    #[test]
    fn a_forwarded_response_keeps_its_headers() {
        let upstream: ureq::Response = "HTTP/1.1 200 OK\r\nCache-Control: no-store\r\n\
             X-Frame-Options: DENY\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\n\
             Connection: close\r\nContent-Length: 0\r\n\r\n"
            .parse()
            .unwrap();
        let mut lines: Vec<String> = relayed_headers(&upstream)
            .iter()
            .map(|h| format!("{}: {}", h.field.as_str(), h.value.as_str()))
            .collect();
        lines.sort();
        assert_eq!(
            lines,
            [
                "cache-control: no-store",
                "set-cookie: a=1",
                "set-cookie: b=2",
                "x-frame-options: DENY"
            ]
        );
    }

    fn relayed(status: u16, headers: &[(&str, &str)], upstream: &[u8], http_1_1: bool) -> String {
        let headers: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let version = if http_1_1 {
            crate::http_transport::HTTPVersion(1, 1)
        } else {
            crate::http_transport::HTTPVersion(1, 0)
        };
        let mut out = Vec::new();
        relay_stream(
            status,
            &headers,
            std::io::BufReader::new(upstream),
            crate::server::SseBody::new(&mut out, &version),
        );
        String::from_utf8(out).unwrap()
    }

    const SSE: &[(&str, &str)] = &[
        ("Content-Type", "text/event-stream"),
        ("Transfer-Encoding", "chunked"),
    ];

    /// The machine's chunked SSE body reaches an HTTP/1.1 client chunked
    /// and ended with the terminal chunk.
    #[test]
    fn a_relayed_stream_is_chunked_and_ends() {
        let out = relayed(200, SSE, b"9\r\ndata: a\n\n\r\n0\r\n\r\n", true);
        assert!(out.starts_with("HTTP/1.1 200 OK\r\n"), "{out}");
        assert!(out.contains("Content-Type: text/event-stream\r\n"), "{out}");
        assert_eq!(out.matches("Transfer-Encoding").count(), 1, "{out}");
        assert!(
            out.ends_with("\r\n\r\n9\r\ndata: a\n\n\r\n0\r\n\r\n"),
            "{out}"
        );
    }

    #[test]
    fn a_relayed_response_never_has_the_page_mark() {
        let headers = [("X-Pylon-Nav", "1"), ("X-Other", "a")];
        let out = relayed(200, &[SSE, &headers].concat(), b"0\r\n\r\n", true);
        assert!(out.contains("X-Other: a\r\n"), "{out}");
        assert!(!out.to_ascii_lowercase().contains("x-pylon-nav"), "{out}");
    }

    /// A stream that broke off upstream (the machine died, a network cut)
    /// must not look complete to the client: no terminal chunk. The relay
    /// closes the client's connection instead, so an SSE client
    /// reconnects at once.
    #[test]
    fn a_stream_that_breaks_off_is_cut_off_for_the_client() {
        let headers: Vec<(String, String)> = SSE
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let mut out = Vec::new();
        let end = relay_stream(
            200,
            &headers,
            std::io::BufReader::new(&b"9\r\ndata: a\n\n\r\n1f\r\ndata: tru"[..]),
            crate::server::SseBody::new(&mut out, &crate::http_transport::HTTPVersion(1, 1)),
        );
        assert_eq!(end, RelayEnd::Truncated);
        let out = String::from_utf8(out).unwrap();
        assert!(out.ends_with("9\r\ndata: a\n\n\r\n"), "{out}");
        assert!(
            !out.contains("0\r\n\r\n"),
            "a cut-off stream ended cleanly: {out}"
        );
    }

    /// Before, an HTTP/1.0 client got the machine's chunked encoding,
    /// which HTTP/1.0 does not have.
    #[test]
    fn an_http_1_0_client_gets_a_plain_body() {
        let out = relayed(200, SSE, b"9\r\ndata: a\n\n\r\n0\r\n\r\n", false);
        assert!(!out.contains("Transfer-Encoding"), "{out}");
        assert!(out.contains("Connection: close\r\n"), "{out}");
        assert!(out.ends_with("\r\n\r\ndata: a\n\n"), "{out}");
    }

    /// An error answer with a length is copied as is.
    #[test]
    fn a_body_with_a_length_is_copied() {
        let out = relayed(
            403,
            &[
                ("Content-Type", "application/json"),
                ("Content-Length", "2"),
            ],
            b"{}",
            true,
        );
        assert!(out.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{out}");
        assert!(out.ends_with("Content-Length: 2\r\n\r\n{}"), "{out}");
    }

    #[test]
    fn authority_of_an_address() {
        assert_eq!(authority("http://10.0.0.2:4321"), Some("10.0.0.2:4321"));
        assert_eq!(authority("http://[fdaa::3]:8080"), Some("[fdaa::3]:8080"));
        assert_eq!(authority("https://x"), None);
    }
}
