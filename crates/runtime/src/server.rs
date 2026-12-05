#[allow(unused_imports)]
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use pylon_auth::SessionStore;
use pylon_http::HttpMethod;
use pylon_plugin::PluginRegistry;
use pylon_policy::PolicyEngine;
use pylon_sync::{ChangeKind, ChangeLog};
use tiny_http::{Header, Method, Response, Server};

use crate::datastore::{
    CacheAdapter, EmailAdapter, LocalFileOps, PluginHooksAdapter, PubSubAdapter,
    RuntimeOpenApiGenerator, ShardOpsAdapter, WsSseNotifier,
};
use crate::jobs::{JobQueue, JobResult, Worker};
use crate::metrics::Metrics;
use crate::pubsub::PubSubBroker;
use crate::rate_limit::RateLimiter;
use crate::rooms::RoomManager;
use crate::scheduler::Scheduler;
use crate::sse::SseHub;
use crate::workflows::WorkflowEngine;
use crate::ws::WsHub;
use crate::Runtime;
use pylon_plugin::builtin::ai_proxy::{AiMessage, AiProxyPlugin};
use pylon_plugin::builtin::cache::CachePlugin;

// ---------------------------------------------------------------------------
// DispatchLimiter — bounds concurrent HTTP request handlers.
//
// Pre-commit, every request ran inline in the single dispatch thread. A slow
// fn call (30s DEFAULT_CALL_TIMEOUT) would back the kernel accept queue up
// and starve `/health`, /metrics, every other request. Now each request
// runs on its own worker thread — but unbounded `thread::spawn` is a DoS
// surface (a flood of slow requests = thousands of threads = OOM). This
// limiter caps total in-flight workers + per-IP fairness. Over the cap →
// respond 503 with `Retry-After: 1` and DON'T spawn.
//
// Defaults: global cap = max(32, min(256, available_parallelism * 16))
//           per-IP cap = 64 (matches IpConnCounter's streaming default)
// Both env-overridable for ops.
// ---------------------------------------------------------------------------

struct DispatchLimiter {
    /// Total in-flight worker threads across all clients.
    in_flight: std::sync::atomic::AtomicUsize,
    /// Hard cap on `in_flight`.
    global_cap: usize,
    /// Per-IP cap reuses the streaming limiter's pattern.
    per_ip: Arc<crate::ip_limit::IpConnCounter>,
}

impl DispatchLimiter {
    fn new() -> Arc<Self> {
        let global_cap = std::env::var("PYLON_HTTP_INFLIGHT_MAX")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| {
                let par = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4);
                (par * 16).clamp(32, 256)
            });
        let per_ip_cap = std::env::var("PYLON_HTTP_PER_IP_MAX")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(64u32);
        Arc::new(Self {
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            global_cap,
            per_ip: Arc::new(crate::ip_limit::IpConnCounter::new(per_ip_cap)),
        })
    }

    /// Try to acquire one global slot + one per-IP slot. Returns a guard
    /// pair on success (both drop on worker thread completion → both slots
    /// release). Returns None if either cap is hit — caller responds 503.
    fn acquire(
        self: &Arc<Self>,
        ip: std::net::IpAddr,
    ) -> Option<(GlobalSlot, crate::ip_limit::IpConnGuard)> {
        // Optimistic increment then check — race vs check-then-increment
        // would let `cap+1` requests in before any of them sees the cap.
        let prev = self
            .in_flight
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if prev >= self.global_cap {
            // Roll back; the slot belongs to nobody.
            self.in_flight
                .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
            return None;
        }
        let global = GlobalSlot {
            counter: Arc::clone(self),
        };
        let ip_guard = match self.per_ip.acquire(ip) {
            Some(g) => g,
            None => {
                // global drops naturally
                return None;
            }
        };
        Some((global, ip_guard))
    }

    /// Current in-flight count — used in /health/deep + tests.
    #[allow(dead_code)]
    fn in_flight(&self) -> usize {
        self.in_flight.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// RAII guard for the global in-flight slot. Decrements on drop.
struct GlobalSlot {
    counter: Arc<DispatchLimiter>,
}

impl Drop for GlobalSlot {
    fn drop(&mut self) {
        self.counter
            .in_flight
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

// ---------------------------------------------------------------------------
// StreamLimiter — separate cap for long-lived streaming responses.
//
// Streaming endpoints (SSE for pubsub shards, /api/llm streaming, /admin/logs/
// tail) block their worker for the stream lifetime because tiny_http drains
// the response body inline. Sharing the DispatchLimiter pool with normal
// requests would let a flood of streams starve short-lived traffic — 256
// concurrent streams = full dispatch pool, /health gets 503.
//
// This limiter has its own counters: global = 4× DispatchLimiter, per-IP =
// 16 (a single client typically opens 1–3 streams per tab). The helper
// `spawn_streaming_response` below moves request + response onto a fresh
// thread holding the stream slot, then the worker returns and frees its
// dispatch slot for the next short request.
// ---------------------------------------------------------------------------

struct StreamLimiter {
    in_flight: std::sync::atomic::AtomicUsize,
    global_cap: usize,
    per_ip: Arc<crate::ip_limit::IpConnCounter>,
}

impl StreamLimiter {
    fn new(dispatch_global_cap: usize) -> Arc<Self> {
        let global_cap = std::env::var("PYLON_STREAM_INFLIGHT_MAX")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(dispatch_global_cap * 4);
        let per_ip_cap = std::env::var("PYLON_STREAM_PER_IP_MAX")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(16u32);
        Arc::new(Self {
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            global_cap,
            per_ip: Arc::new(crate::ip_limit::IpConnCounter::new(per_ip_cap)),
        })
    }

    fn acquire(
        self: &Arc<Self>,
        ip: std::net::IpAddr,
    ) -> Option<(StreamGlobalSlot, crate::ip_limit::IpConnGuard)> {
        let prev = self
            .in_flight
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if prev >= self.global_cap {
            self.in_flight
                .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
            return None;
        }
        let global = StreamGlobalSlot {
            counter: Arc::clone(self),
        };
        let ip_guard = self.per_ip.acquire(ip)?;
        Some((global, ip_guard))
    }
}

struct StreamGlobalSlot {
    counter: Arc<StreamLimiter>,
}

impl Drop for StreamGlobalSlot {
    fn drop(&mut self) {
        self.counter
            .in_flight
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Move a streaming response onto a dedicated thread holding a StreamLimiter
/// slot. Returns `true` on successful spawn (caller should EXIT the worker
/// closure immediately so the dispatch slot frees), `false` on cap hit
/// (caller should respond 503 inline using the existing dispatch slot).
///
/// Caller responsibility:
///   - The Response body MUST be a streaming one (StreamingBody) — passing a
///     fixed-size body works too but defeats the point.
///   - Caller MUST NOT touch `request` or call `respond` after this returns
///     true; both have been moved into the stream thread.
fn spawn_streaming_response<R: std::io::Read + Send + 'static>(
    request: tiny_http::Request,
    response: tiny_http::Response<R>,
    stream_limiter: &Arc<StreamLimiter>,
    peer_ip: std::net::IpAddr,
    metrics: Arc<Metrics>,
    method: String,
    status: u16,
) -> Result<(), tiny_http::Request> {
    let slot = match stream_limiter.acquire(peer_ip) {
        Some(g) => g,
        None => return Err(request),
    };
    let _ = std::thread::Builder::new()
        .name("pylon-stream".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let _slot = slot;
            let _ = request.respond(response);
            metrics.record_request(&method, status);
        });
    Ok(())
}

/// How often every WebSocket's credential is re-checked (and expired
/// sessions swept). Session events end connections at once; this bounds
/// how long an expired credential or changed role or admin status keeps
/// one open.
const WS_REVALIDATE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// Body framing for an SSE response written raw through
/// `Request::into_writer()`.
///
/// tiny_http keeps an HTTP/1.1 connection open after the handler drops
/// the writer, waiting for the client's next request. A body delimited by
/// connection close therefore never ends: the browser holds the
/// connection until the server's idle timeout (~50 s), and six such
/// replies use up its HTTP/1.1 connection pool. So HTTP/1.1 bodies are
/// chunked, and the terminal zero-length chunk ends the response the
/// moment the stream ends; the connection then serves the client's next
/// request. HTTP/1.0 has no chunked encoding, so its body ends at close:
/// [`SseBody::for_request`] takes the connection out of tiny_http
/// ([`tiny_http::Request::into_detached_stream`]) and closes it when the
/// body ends. Without that, an HTTP/1.0 request with `Connection:
/// keep-alive` left the connection open with no end to the body.
pub(crate) struct SseBody<W: std::io::Write> {
    inner: W,
    chunked: bool,
    /// The connection, when this body owns it (taken out of tiny_http).
    /// Shut down when the body ends; the response head says
    /// `Connection: close`.
    owned: Option<std::net::TcpStream>,
}

impl SseBody<Box<dyn std::io::Write + Send>> {
    /// The body writer for `request`'s response. HTTP/1.1 keeps the
    /// connection in tiny_http (chunked; it serves the next request) unless
    /// `own_connection` is set; HTTP/1.0 always takes the connection so
    /// the body can end by closing it. A TLS or Unix-socket connection
    /// cannot be taken and stays with tiny_http.
    pub(crate) fn for_request(request: tiny_http::Request, own_connection: bool) -> Self {
        let chunked = *request.http_version() >= tiny_http::HTTPVersion(1, 1);
        if chunked && !own_connection {
            return Self {
                inner: request.into_writer(),
                chunked,
                owned: None,
            };
        }
        match request.into_detached_stream() {
            Ok(stream) => match stream.try_clone() {
                Ok(writer) => Self {
                    inner: Box::new(writer),
                    chunked,
                    owned: Some(stream),
                },
                // Dropping the only handle closes the connection at the end.
                Err(_) => Self {
                    inner: Box::new(stream),
                    chunked,
                    owned: None,
                },
            },
            Err(request) => Self {
                inner: request.into_writer(),
                chunked,
                owned: None,
            },
        }
    }
}

impl<W: std::io::Write> SseBody<W> {
    /// A body over any writer, framed for `http_version` (tests).
    #[cfg(test)]
    pub(crate) fn new(inner: W, http_version: &tiny_http::HTTPVersion) -> Self {
        Self {
            inner,
            chunked: *http_version >= tiny_http::HTTPVersion(1, 1),
            owned: None,
        }
    }

    /// The framing header line(s) for the response head.
    pub(crate) fn head_headers(&self) -> &'static str {
        match (self.chunked, self.owned.is_some()) {
            (true, false) => "Transfer-Encoding: chunked\r\n",
            (true, true) => "Transfer-Encoding: chunked\r\nConnection: close\r\n",
            (false, _) => "Connection: close\r\n",
        }
    }

    /// Whether this body owns the connection (it closes when the body
    /// ends or drops).
    pub(crate) fn owns_connection(&self) -> bool {
        self.owned.is_some()
    }

    /// End the response without ending the body: the connection closes
    /// with no terminal chunk, so the client sees a cut-off response, not
    /// a complete one. For an upstream that broke off mid-stream.
    pub(crate) fn abort(self) {
        if let Some(stream) = &self.owned {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }

    /// The underlying writer, for a body that needs no framing (a known
    /// length).
    pub(crate) fn into_inner(self) -> W {
        self.inner
    }

    /// Write the response head as is (it is not part of the body).
    pub(crate) fn write_head(&mut self, head: &str) -> std::io::Result<()> {
        self.inner.write_all(head.as_bytes())?;
        self.inner.flush()
    }

    /// Write `bytes` as body data and flush, so the client sees each SSE
    /// frame as soon as it is written.
    pub(crate) fn send(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        if self.chunked {
            write!(self.inner, "{:x}\r\n", bytes.len())?;
            self.inner.write_all(bytes)?;
            self.inner.write_all(b"\r\n")?;
        } else {
            self.inner.write_all(bytes)?;
        }
        self.inner.flush()
    }

    /// End the body. Chunked: the terminal chunk, after which the client
    /// has the whole response. Close-delimited: nothing to write. An
    /// owned connection is then closed.
    pub(crate) fn finish(&mut self) -> std::io::Result<()> {
        if self.chunked {
            self.inner.write_all(b"0\r\n\r\n")?;
            self.inner.flush()?;
        }
        if let Some(stream) = &self.owned {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        Ok(())
    }
}

/// Serve a hub-backed resumable stream as SSE over the raw socket.
///
/// Replays frames after `since`, then live-tails with heartbeats until
/// the stream reaches its terminal frame or the client disconnects.
/// Written via `Request::into_writer()` with an explicit flush per
/// event — `request.respond()` sits behind an 8KB chunked-transfer
/// buffer that would hold early tokens hostage (same fix as the dev
/// live-reload SSE; see `frontend.rs::serve_dev_live_reload`). The body
/// is framed by [`SseBody`], so the response ends right after the
/// terminal frame.
///
/// The producer never blocks on this connection: frames come from the
/// hub's ring, and a disconnect just drops the subscriber while the
/// handler keeps filling the buffer for a later resume.
///
/// Holds a StreamLimiter slot for the connection's lifetime. Returns
/// `Err(request)` when the limiter is at cap (caller answers 503).
#[allow(clippy::too_many_arguments)]
fn spawn_hub_sse(
    request: tiny_http::Request,
    hub: Arc<crate::stream_hub::StreamHub>,
    entry: Arc<crate::stream_hub::StreamEntry>,
    stream_id: String,
    since: u64,
    // Initial POST connections stay wire-compatible with pre-resume
    // clients: no `retry:` prelude and no heartbeat comments (old
    // parsers yield both as empty chunks). Resume connections are only
    // ever opened by cursor-aware clients and get the full framing.
    legacy_quiet: bool,
    method: &'static str,
    stream_limiter: &Arc<StreamLimiter>,
    peer_ip: std::net::IpAddr,
    metrics: Arc<Metrics>,
    cors_origin: String,
) -> Result<(), tiny_http::Request> {
    let slot = match stream_limiter.acquire(peer_ip) {
        Some(g) => g,
        None => return Err(request),
    };
    let mut body = SseBody::for_request(request, false);
    let _ = std::thread::Builder::new()
        .name("pylon-fn-stream".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let _slot = slot;
            // Head + retry hint in one write. The stream id travels in
            // the X-Pylon-Stream-Id header ONLY — an in-band frame
            // would surface as a bogus data chunk in pre-resume
            // clients, whereas an extra header and `id:` lines are
            // ignored by every existing parser. The CORS expose header
            // makes it readable from browser fetch.
            let prelude = if legacy_quiet { "" } else { "retry: 1000\n\n" };
            let framing = body.head_headers();
            let head = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: text/event-stream\r\n\
                 Cache-Control: no-cache\r\n\
                 {framing}\
                 X-Accel-Buffering: no\r\n\
                 X-Content-Type-Options: nosniff\r\n\
                 X-Frame-Options: DENY\r\n\
                 Referrer-Policy: strict-origin-when-cross-origin\r\n\
                 X-Pylon-Stream-Id: {stream_id}\r\n\
                 Access-Control-Expose-Headers: X-Pylon-Stream-Id\r\n\
                 Access-Control-Allow-Origin: {cors_origin}\r\n\
                 \r\n"
            );
            if body.write_head(&head).is_err() || body.send(prelude.as_bytes()).is_err() {
                metrics.record_request(method, 200);
                return;
            }
            let mut after = since;
            loop {
                match hub.wait_frames(&entry, after, std::time::Duration::from_secs(15)) {
                    crate::stream_hub::WaitOutcome::Frames(frames, ended) => {
                        let mut out = String::new();
                        for f in &frames {
                            out.push_str(&format!("id: {}\n", f.seq));
                            if let Some(ev) = &f.event {
                                out.push_str(&format!("event: {ev}\n"));
                            }
                            // SSE framing: each newline in the payload
                            // becomes its own `data:` line; the client
                            // rejoins with '\n'. (The old path emitted
                            // one raw `data: <chunk>` line, so a chunk
                            // containing a newline broke the frame.)
                            for line in f.data.split('\n') {
                                out.push_str("data: ");
                                out.push_str(line);
                                out.push('\n');
                            }
                            out.push('\n');
                            after = f.seq;
                        }
                        if body.send(out.as_bytes()).is_err() {
                            break; // client gone — buffer lives on
                        }
                        if ended {
                            let _ = body.finish();
                            break;
                        }
                    }
                    crate::stream_hub::WaitOutcome::Heartbeat => {
                        if legacy_quiet {
                            continue; // old parsers would yield "" per comment
                        }
                        if body.send(b": hb\n\n").is_err() {
                            break;
                        }
                    }
                    crate::stream_hub::WaitOutcome::Ended => {
                        let _ = body.finish();
                        break;
                    }
                    crate::stream_hub::WaitOutcome::Gone(oldest) => {
                        // The reader fell more than a full buffer behind
                        // a fast producer. Tell it where the window
                        // starts so it can decide to re-read from there.
                        let frame = format!(
                            "event: error\ndata: {}\n\n",
                            serde_json::json!({
                                "code": "STREAM_GONE",
                                "message": "cursor fell below the stream's retention window",
                                "oldestSeq": oldest,
                            })
                        );
                        if body.send(frame.as_bytes()).is_ok() {
                            let _ = body.finish();
                        }
                        break;
                    }
                }
            }
            metrics.record_request(method, 200);
        });
    Ok(())
}

// ---------------------------------------------------------------------------
// Streaming body — bridges mpsc::Receiver to std::io::Read for SSE responses
// ---------------------------------------------------------------------------

/// Realtime snapshots are disposable once a client falls behind: disconnecting
/// lets the client resume from its last event ID without retaining an unbounded
/// backlog of stale state.
const SHARD_STREAM_BUFFER_CAPACITY: usize = 8;

/// Function and AI streams are finite and ordered, so their producers apply
/// backpressure when this many chunks are waiting for the HTTP writer.
const FINITE_STREAM_BUFFER_CAPACITY: usize = 64;

/// A streaming response body backed by an MPSC channel.
///
/// When used as the body of a `tiny_http::Response`, it causes the server to
/// write data as it arrives through the channel. Dropping the sender closes
/// the stream (EOF).
pub(crate) struct StreamingBody {
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}

impl StreamingBody {
    pub(crate) fn new(rx: std::sync::mpsc::Receiver<Vec<u8>>) -> Self {
        Self {
            rx,
            buf: Vec::new(),
            pos: 0,
        }
    }
}

fn bounded_stream(capacity: usize) -> (std::sync::mpsc::SyncSender<Vec<u8>>, StreamingBody) {
    let (tx, rx) = std::sync::mpsc::sync_channel(capacity);
    (tx, StreamingBody::new(rx))
}

impl std::io::Read for StreamingBody {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        // Drain any leftover data from a previous recv that was larger than
        // the caller's buffer.
        if self.pos < self.buf.len() {
            let remaining = &self.buf[self.pos..];
            let n = remaining.len().min(buf.len());
            buf[..n].copy_from_slice(&remaining[..n]);
            self.pos += n;
            if self.pos >= self.buf.len() {
                self.buf.clear();
                self.pos = 0;
            }
            return Ok(n);
        }

        // Block until the next chunk arrives or the sender is dropped.
        match self.rx.recv() {
            Ok(data) if data.is_empty() => Ok(0),
            Ok(data) => {
                let n = data.len().min(buf.len());
                buf[..n].copy_from_slice(&data[..n]);
                if n < data.len() {
                    self.buf = data;
                    self.pos = n;
                }
                Ok(n)
            }
            Err(_) => Ok(0), // Channel closed = EOF
        }
    }
}

#[cfg(test)]
mod sse_body_tests {
    use super::SseBody;

    #[test]
    fn http_1_1_body_is_chunked_and_ends_with_the_terminal_chunk() {
        let mut out = Vec::new();
        let mut body = SseBody::new(&mut out, &tiny_http::HTTPVersion(1, 1));
        assert_eq!(body.head_headers(), "Transfer-Encoding: chunked\r\n");
        body.write_head("HEAD\r\n\r\n").unwrap();
        body.send(b"data: a\n\n").unwrap();
        body.send(b"").unwrap(); // an empty write is not a terminal chunk
        body.finish().unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "HEAD\r\n\r\n9\r\ndata: a\n\n\r\n0\r\n\r\n"
        );
    }

    #[test]
    fn http_1_0_body_is_raw_and_ends_at_close() {
        let mut out = Vec::new();
        let mut body = SseBody::new(&mut out, &tiny_http::HTTPVersion(1, 0));
        assert_eq!(body.head_headers(), "Connection: close\r\n");
        body.send(b"data: a\n\n").unwrap();
        body.finish().unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "data: a\n\n");
    }
}

#[cfg(test)]
mod bounded_stream_tests {
    use super::bounded_stream;
    use std::io::Read;

    #[test]
    fn bounded_stream_applies_backpressure_and_preserves_order() {
        let (tx, mut body) = bounded_stream(1);
        tx.try_send(b"first".to_vec()).unwrap();
        assert!(matches!(
            tx.try_send(b"second".to_vec()),
            Err(std::sync::mpsc::TrySendError::Full(_))
        ));

        let mut first = [0; 5];
        body.read_exact(&mut first).unwrap();
        assert_eq!(&first, b"first");

        tx.try_send(b"second".to_vec()).unwrap();
        drop(tx);
        let mut rest = Vec::new();
        body.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"second");
    }
}

/// Global shutdown flag. Set via `request_shutdown()` to trigger graceful exit.
static SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Request a graceful shutdown of the running server.
///
/// This sets the shutdown flag and, if a server handle has been stashed, calls
/// `unblock()` to wake the request loop. Safe to call from any thread or signal
/// handler.
pub fn request_shutdown() {
    SHUTDOWN.store(true, Ordering::SeqCst);
    // If a server handle is available, unblock the request loop so it can
    // observe the flag immediately rather than waiting for the next request.
    if let Some(srv) = current_server_handle() {
        srv.unblock();
    }
}

/// Set when a shutdown signal arrives: `/health/ready` answers 503
/// `draining` from then on, so a load balancer stops sending new requests
/// while the server still serves them for [`shutdown_delay`].
static DRAINING: AtomicBool = AtomicBool::new(false);

/// The `/health/ready` answer: draining wins over warming, which wins over
/// ready.
fn readiness(draining: bool, ssr_ready: bool) -> (u16, &'static str) {
    if draining {
        (503, "draining")
    } else if !ssr_ready {
        (503, "warming")
    } else {
        (200, "ready")
    }
}

/// How long the server keeps taking requests after a shutdown signal,
/// with `/health/ready` at 503, before it stops accepting and drains:
/// `PYLON_SHUTDOWN_DELAY_SECS`, default 0. Set it to at least the load
/// balancer's health check interval plus its timeout.
fn shutdown_delay(env: Option<&str>) -> std::time::Duration {
    std::time::Duration::from_secs(env.and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// How long a shutdown waits for in-flight work: `PYLON_DRAIN_SECS`,
/// default 10, counted from when the listener closes. One deadline covers
/// serving the requests already accepted and the wait for in-flight requests
/// and jobs.
fn drain_timeout() -> std::time::Duration {
    std::time::Duration::from_secs(
        std::env::var("PYLON_DRAIN_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(10),
    )
}

/// The graceful shutdown a signal starts: report draining, keep serving for
/// `delay`, then [`request_shutdown`].
fn begin_shutdown(delay: std::time::Duration) {
    DRAINING.store(true, Ordering::SeqCst);
    if !delay.is_zero() {
        tracing::warn!(
            "[shutdown] /health/ready answers 503; serving requests for {}s more (PYLON_SHUTDOWN_DELAY_SECS)",
            delay.as_secs()
        );
        std::thread::sleep(delay);
    }
    request_shutdown();
}

/// Turn SIGTERM and SIGINT into a graceful shutdown ([`begin_shutdown`]):
/// `/health/ready` answers 503, requests are still served for
/// [`shutdown_delay`], then the request loop stops, in-flight requests
/// drain, and shards stop (on several machines, after saving their state
/// and leaving the shard directory, so they move at once). A second signal
/// ends the process at once. The handler only writes a byte to a pipe; a
/// thread reads it and starts the shutdown.
#[cfg(unix)]
fn install_shutdown_signals() {
    use std::sync::atomic::AtomicI32;
    static WRITE_FD: AtomicI32 = AtomicI32::new(-1);
    static INSTALLED: std::sync::Once = std::sync::Once::new();

    extern "C" fn on_signal(_: libc::c_int) {
        let fd = WRITE_FD.load(Ordering::Relaxed);
        if fd >= 0 {
            let byte = 1u8;
            // SAFETY: write(2) is async-signal-safe; the fd is a pipe we own.
            unsafe {
                libc::write(fd, (&byte as *const u8).cast(), 1);
            }
        }
    }

    INSTALLED.call_once(|| {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: pipe(2) fills the two-element array.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            tracing::warn!(
                "[shutdown] could not create the signal pipe; SIGTERM ends the process at once"
            );
            return;
        }
        WRITE_FD.store(fds[1], Ordering::Relaxed);
        let read_fd = fds[0];
        // SAFETY: installing a handler that only calls write(2).
        unsafe {
            let handler =
                on_signal as extern "C" fn(libc::c_int) as *const () as libc::sighandler_t;
            libc::signal(libc::SIGTERM, handler);
            libc::signal(libc::SIGINT, handler);
        }
        let _ = std::thread::Builder::new()
            .name("pylon-signals".into())
            .spawn(move || {
                let mut byte = [0u8; 1];
                // SAFETY: reading one byte from our own pipe.
                let n = unsafe { libc::read(read_fd, byte.as_mut_ptr().cast(), 1) };
                if n == 1 {
                    tracing::warn!(
                        "[shutdown] signal received; shutting down (send it again to stop at once)"
                    );
                    // SAFETY: restoring the default handlers.
                    unsafe {
                        libc::signal(libc::SIGTERM, libc::SIG_DFL);
                        libc::signal(libc::SIGINT, libc::SIG_DFL);
                    }
                    begin_shutdown(shutdown_delay(
                        std::env::var("PYLON_SHUTDOWN_DELAY_SECS").ok().as_deref(),
                    ));
                }
            });
    });
}

#[cfg(not(unix))]
fn install_shutdown_signals() {}

#[cfg(test)]
mod shutdown_tests {
    use super::*;

    #[test]
    fn readiness_reports_draining_then_warming_then_ready() {
        assert_eq!(readiness(true, true), (503, "draining"));
        assert_eq!(readiness(true, false), (503, "draining"));
        assert_eq!(readiness(false, false), (503, "warming"));
        assert_eq!(readiness(false, true), (200, "ready"));
    }

    #[test]
    fn the_shutdown_delay_is_off_unless_set() {
        let secs = |d: std::time::Duration| d.as_secs();
        assert_eq!(secs(shutdown_delay(None)), 0);
        assert_eq!(secs(shutdown_delay(Some(" 10 "))), 10);
        assert_eq!(secs(shutdown_delay(Some("soon"))), 0);
    }
}

/// Global handle to the *current* `tiny_http::Server` so `request_shutdown()`
/// can call `unblock()` without holding a reference — and so the request loop
/// can swap in a freshly-built server after a recv() give-up (see
/// `build_http_server` / the recv loop below) without losing the shutdown wire.
///
/// A `Mutex<Option<_>>` rather than a `OnceLock`: the handle is *replaced* when
/// the listener is rebuilt, which OnceLock's set-once contract forbids.
static SERVER_HANDLE: Mutex<Option<Arc<Server>>> = Mutex::new(None);

/// Snapshot the live server handle (clones the Arc under the lock so callers
/// don't hold the mutex across `unblock()`).
fn current_server_handle() -> Option<Arc<Server>> {
    SERVER_HANDLE.lock().ok().and_then(|g| g.clone())
}

/// Install `srv` as the live server handle, replacing any previous one.
fn set_server_handle(srv: &Arc<Server>) {
    if let Ok(mut g) = SERVER_HANDLE.lock() {
        *g = Some(Arc::clone(srv));
    }
}

/// Build a `tiny_http::Server` bound dual-stack (`[::]:port`), falling back to
/// v4-only (`0.0.0.0:port`) when IPv6 sockets aren't available. Shared by the
/// initial boot and the recv-loop rebuild path so both bind identically.
fn build_http_server(port: u16, scope: &crate::listen::ListenScope) -> Result<Arc<Server>, String> {
    // Dual-stack bind. `[::]:port` accepts IPv6 AND IPv4-mapped connections on
    // the same socket. Without this, a v4-only `0.0.0.0:port` bind silently
    // breaks Fly.io — their fly-proxy reaches machines via the private IPv6
    // net, sees no listener, and reports "no known healthy instances".
    //
    // Bind it ourselves through `bind_dual_stack_tcp` rather than handing the
    // address to tiny_http. `Server::http("[::]:port")` binds through libstd,
    // which inherits the platform's IPV6_V6ONLY default — 1 on Windows — and
    // that yields a listener no IPv4 client can reach, 127.0.0.1 included.
    // `bind_dual_stack_tcp` clears the option explicitly and keeps the
    // v4-only fallback for environments without IPv6.
    //
    // `scope` narrows that: `pylon dev` passes `Loopback`, which binds
    // 127.0.0.1 and ::1 as two listeners feeding one server.
    let listeners = crate::listen::bind_listeners(port, scope)
        .map_err(|e| format!("Failed to start server: {e}"))?;
    let server = Server::from_listeners(
        listeners
            .into_iter()
            .map(tiny_http::Listener::from)
            .collect(),
        None,
    )
    .map_err(|e| format!("Failed to start server: {e}"))?;
    Ok(Arc::new(server))
}

/// Rebuild the HTTP listener after `recv()` returned an error that wasn't a
/// shutdown — tiny_http gives up its accept loop and drops its listener after
/// ~64 consecutive `EINVAL`s (e.g. a sustained connection-reset storm on
/// macOS's `[::]` dual-stack socket), which would otherwise silently kill the
/// dev server. We re-bind the same port with bounded exponential backoff and
/// return the new handle. Returns `None` only if a shutdown is requested while
/// we're retrying.
fn rebuild_with_retry(port: u16, scope: &crate::listen::ListenScope) -> Option<Arc<Server>> {
    let mut delay_ms = 50u64;
    loop {
        if SHUTDOWN.load(Ordering::Relaxed) {
            return None;
        }
        match build_http_server(port, scope) {
            Ok(server) => {
                tracing::warn!(
                    "HTTP listener rebuilt on port {port} after recv() give-up \
                     (connection-reset storm or transient accept error)"
                );
                return Some(server);
            }
            Err(e) => {
                // Bind may transiently fail while the old socket lingers in
                // TIME_WAIT. Back off (capped at 2s) and keep trying — the dev
                // server staying up is worth the wait.
                tracing::warn!(
                    "HTTP listener rebuild on port {port} failed ({e}); \
                     retrying in {delay_ms}ms"
                );
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                delay_ms = (delay_ms * 2).min(2000);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Security headers
// ---------------------------------------------------------------------------

/// Resolve the real client IP behind `trust_proxy_hops` reverse
/// proxies. Returns an owned String; empty when no IP can be
/// determined (callers fall back to "anon" identity downstream).
///
/// `trust_proxy_hops == 0` is the safe default: we ignore XFF
/// entirely and use the socket address. Set to N when N trusted
/// proxies sit in front of Pylon — we take the Nth-from-the-right
/// XFF entry, which is the address the closest trusted proxy
/// observed. Honoring the leftmost (or just trusting the whole
/// header) lets any caller spoof their source IP by sending an
/// `X-Forwarded-For: 1.2.3.4` header themselves.
/// Priority list of client-IP headers (`PYLON_CLIENT_IP_HEADER`, comma-
/// separated, e.g. `cf-connecting-ip,fly-client-ip`). `resolve_client_ip`
/// returns the first one present + valid on the request, so an app reachable
/// BOTH through CloudFlare (real client in `CF-Connecting-IP`) AND directly
/// via Fly (real client in `Fly-Client-IP`) keys per-real-client on either
/// path — a single header can't.
///
/// Default when unset:
///  - On Fly (`FLY_APP_NAME` / `FLY_MACHINE_ID` present): `["fly-client-ip"]`.
///    Fly's proxy is always the last hop and stamps the connecting client
///    there; a client can't forge it, so it's safe with no origin lockdown.
///    This alone turns the rate-limiter from ONE global bucket (the Fly proxy
///    IP every request shares) into per-client. CloudFlare-fronted deploys
///    should prepend `cf-connecting-ip` (Pylon Cloud sets the full chain).
///  - Otherwise: empty → fall through to the X-Forwarded-For + trust-hops
///    logic below (self-hosted behavior unchanged).
///
/// SECURITY: Cloudflare's headers (`cf-connecting-ip`, `cf-connecting-ipv6`)
/// count only when the connecting address is a Cloudflare edge address (see
/// `resolve_client_ip_with`), so a request that reached the origin directly
/// cannot set them. Any other configured header (for example
/// `true-client-ip` from Akamai or a Cloudflare Enterprise zone) is used as
/// sent: it is safe only when the origin is reachable through that edge
/// alone (an IP allowlist or authenticated origin pulls).
pub(crate) fn client_ip_headers() -> &'static [String] {
    static H: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    H.get_or_init(|| {
        let on_fly = std::env::var_os("FLY_APP_NAME").is_some()
            || std::env::var_os("FLY_MACHINE_ID").is_some();
        parse_client_ip_headers(
            std::env::var("PYLON_CLIENT_IP_HEADER").ok().as_deref(),
            on_fly,
        )
    })
}

/// Pure parse of the client-IP-header chain (split out so it's testable
/// without touching process env). Explicit config always wins; otherwise a
/// Fly deploy defaults to the unspoofable `fly-client-ip`.
fn parse_client_ip_headers(raw: Option<&str>, on_fly: bool) -> Vec<String> {
    let explicit: Vec<String> = raw
        .unwrap_or("")
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if !explicit.is_empty() {
        return explicit;
    }
    if on_fly {
        return vec!["fly-client-ip".to_string()];
    }
    Vec::new()
}

#[cfg(test)]
mod client_ip_header_tests {
    use super::parse_client_ip_headers;

    #[test]
    fn explicit_single_header_lowercased() {
        assert_eq!(
            parse_client_ip_headers(Some("CF-Connecting-IP"), false),
            vec!["cf-connecting-ip"]
        );
    }

    #[test]
    fn explicit_chain_preserves_priority_order_trims_blanks() {
        assert_eq!(
            parse_client_ip_headers(Some(" CF-Connecting-IP , , Fly-Client-IP "), true),
            vec!["cf-connecting-ip", "fly-client-ip"]
        );
    }

    #[test]
    fn explicit_overrides_the_fly_default() {
        // Operator pinned a single header — Fly default must NOT be appended.
        assert_eq!(
            parse_client_ip_headers(Some("true-client-ip"), true),
            vec!["true-client-ip"]
        );
    }

    #[test]
    fn unset_on_fly_defaults_to_fly_client_ip() {
        assert_eq!(parse_client_ip_headers(None, true), vec!["fly-client-ip"]);
        assert_eq!(
            parse_client_ip_headers(Some(""), true),
            vec!["fly-client-ip"]
        );
        assert_eq!(
            parse_client_ip_headers(Some("  , "), true),
            vec!["fly-client-ip"]
        );
    }

    #[test]
    fn unset_off_fly_is_empty_preserving_xff_behavior() {
        assert!(parse_client_ip_headers(None, false).is_empty());
        assert!(parse_client_ip_headers(Some(""), false).is_empty());
    }
}

/// The boot warning for a production server that keys per-client limits
/// on the socket address: nothing says where the real client IP is, so
/// behind a reverse proxy every client shares one bucket (guest sessions,
/// sign-in attempts, function calls). `None` when a source is set or in
/// dev mode.
fn client_ip_source_warning(
    is_dev: bool,
    trust_proxy_hops: usize,
    client_ip_headers: &[String],
) -> Option<&'static str> {
    if is_dev || trust_proxy_hops > 0 || !client_ip_headers.is_empty() {
        return None;
    }
    Some(
        "[net] no client-IP source configured (PYLON_TRUST_PROXY_HOPS, \
         PYLON_CLIENT_IP_HEADER): per-client limits (guest sessions, sign-in \
         attempts, function calls) key on the socket address. Behind a reverse \
         proxy every client then shares one bucket; set one of the two.",
    )
}

#[cfg(test)]
mod client_ip_source_warning_tests {
    use super::client_ip_source_warning;

    #[test]
    fn warns_only_in_production_with_no_source() {
        assert!(client_ip_source_warning(false, 0, &[]).is_some());
        assert!(client_ip_source_warning(true, 0, &[]).is_none());
        assert!(client_ip_source_warning(false, 1, &[]).is_none());
        assert!(client_ip_source_warning(false, 0, &["cf-connecting-ip".to_string()]).is_none());
    }
}

fn resolve_client_ip(request: &tiny_http::Request, trust_proxy_hops: usize) -> String {
    let socket_ip = request
        .remote_addr()
        .map(|a| a.ip().to_string())
        .unwrap_or_default();
    // tiny_http stores field names as AsciiStr; cast back to &str so
    // we can do the case-insensitive compare RFC 7230 calls for.
    client_ip_from(
        socket_ip,
        |name| {
            request
                .headers()
                .iter()
                .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
                .map(|h| h.value.as_str().to_string())
        },
        client_ip_headers(),
        trust_proxy_hops,
    )
}

/// `PYLON_TRUST_PROXY_HOPS`: how many trusted reverse proxies sit in front
/// of the server (see [`resolve_client_ip`]). 0 when unset.
pub(crate) fn trust_proxy_hops_from_env() -> usize {
    std::env::var("PYLON_TRUST_PROXY_HOPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// The client IP of a request whose socket peer is `socket_ip`, from its
/// headers (`header(name)`, any case): the configured client-IP headers,
/// then X-Forwarded-For with `trust_proxy_hops` trusted proxies, then the
/// socket address. Shared by the HTTP server and the dedicated WebSocket
/// listener so both key per-client limits the same way.
pub(crate) fn client_ip_from(
    socket_ip: String,
    header: impl Fn(&str) -> Option<String>,
    client_ip_headers: &[String],
    trust_proxy_hops: usize,
) -> String {
    static ON_FLY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on_fly = *ON_FLY.get_or_init(|| {
        std::env::var_os("FLY_APP_NAME").is_some() || std::env::var_os("FLY_MACHINE_ID").is_some()
    });
    resolve_client_ip_with(
        socket_ip,
        header,
        client_ip_headers,
        trust_proxy_hops,
        on_fly,
    )
}

/// `ip` with an IPv4-mapped IPv6 address (`::ffff:1.2.3.4`, what a
/// dual-stack listener reports for an IPv4 client) written as IPv4, so one
/// client has one form whether it came from the socket or a header.
fn canonical_ip(ip: String) -> String {
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => v6.to_ipv4_mapped().map(|v4| v4.to_string()).unwrap_or(ip),
        _ => ip,
    }
}

/// [`client_ip_from`] with the Fly check passed in, so tests do not read the
/// process env.
///
/// `CF-Connecting-IP` (and `CF-Connecting-IPv6`) is used only when the
/// address that connected to this server is a Cloudflare address: on Fly, `Fly-Client-IP` (set by Fly's
/// proxy); elsewhere, the X-Forwarded-For entry the closest trusted proxy
/// saw, or the socket address. A request that reached the origin directly
/// can set `CF-Connecting-IP` itself; without this check it would choose
/// its own client IP.
fn resolve_client_ip_with(
    socket_ip: String,
    header: impl Fn(&str) -> Option<String>,
    client_ip_headers: &[String],
    trust_proxy_hops: usize,
    on_fly: bool,
) -> String {
    let socket_ip = canonical_ip(socket_ip);
    let forwarded = forwarded_client_ip(&header, trust_proxy_hops);
    let edge_peer = || -> Option<std::net::IpAddr> {
        if on_fly {
            header("fly-client-ip").and_then(|v| v.trim().parse().ok())
        } else {
            forwarded
                .as_deref()
                .unwrap_or(socket_ip.as_str())
                .parse()
                .ok()
        }
    };
    // Edge client-IP header(s) take precedence, tried in priority order (e.g.
    // Cloudflare's CF-Connecting-IP, then Fly-Client-IP). Use the first one
    // present + parseable on this request; a configured header that's absent
    // (a direct hit that bypassed that edge) falls through to the next, then
    // to the X-Forwarded-For logic — never trust a missing value.
    for hdr in client_ip_headers {
        let Some(v) = header(hdr).map(|v| v.trim().to_string()) else {
            continue;
        };
        if v.parse::<std::net::IpAddr>().is_err() {
            continue;
        }
        if is_cloudflare_header(hdr) && !edge_peer().is_some_and(is_cloudflare_ip) {
            continue;
        }
        return canonical_ip(v);
    }
    forwarded.map(canonical_ip).unwrap_or(socket_ip)
}

/// Headers only Cloudflare's edge sets. Other edge headers carry no
/// address range Pylon can check.
fn is_cloudflare_header(name: &str) -> bool {
    matches!(name, "cf-connecting-ip" | "cf-connecting-ipv6")
}

/// The X-Forwarded-For entry the closest of `trust_proxy_hops` trusted
/// proxies observed, when it is a valid IP.
fn forwarded_client_ip(
    header: &impl Fn(&str) -> Option<String>,
    trust_proxy_hops: usize,
) -> Option<String> {
    if trust_proxy_hops == 0 {
        return None;
    }
    let xff = header("X-Forwarded-For")?;
    // XFF is "client, proxy1, proxy2" — the leftmost is whatever the
    // first hop SAID was the client (untrusted), and each subsequent
    // entry is what the next hop saw. With N trusted proxies, the
    // Nth-from-right is the IP our closest trusted proxy verified. Too
    // few entries means a request that bypassed the expected chain.
    let entries: Vec<&str> = xff.split(',').map(str::trim).collect();
    if entries.len() < trust_proxy_hops {
        return None;
    }
    let candidate = entries[entries.len() - trust_proxy_hops];
    // Validate it parses as an IP before using as a bucket key —
    // garbage-in would let attackers poison the rate-limit map.
    candidate
        .parse::<std::net::IpAddr>()
        .is_ok()
        .then(|| candidate.to_string())
}

/// Cloudflare's published edge ranges (https://www.cloudflare.com/ips/,
/// read 2026-09-28).
const CLOUDFLARE_V4: &[([u8; 4], u8)] = &[
    ([173, 245, 48, 0], 20),
    ([103, 21, 244, 0], 22),
    ([103, 22, 200, 0], 22),
    ([103, 31, 4, 0], 22),
    ([141, 101, 64, 0], 18),
    ([108, 162, 192, 0], 18),
    ([190, 93, 240, 0], 20),
    ([188, 114, 96, 0], 20),
    ([197, 234, 240, 0], 22),
    ([198, 41, 128, 0], 17),
    ([162, 158, 0, 0], 15),
    ([104, 16, 0, 0], 13),
    ([104, 24, 0, 0], 14),
    ([172, 64, 0, 0], 13),
    ([131, 0, 72, 0], 22),
];
const CLOUDFLARE_V6: &[([u16; 8], u8)] = &[
    ([0x2400, 0xcb00, 0, 0, 0, 0, 0, 0], 32),
    ([0x2606, 0x4700, 0, 0, 0, 0, 0, 0], 32),
    ([0x2803, 0xf800, 0, 0, 0, 0, 0, 0], 32),
    ([0x2405, 0xb500, 0, 0, 0, 0, 0, 0], 32),
    ([0x2405, 0x8100, 0, 0, 0, 0, 0, 0], 32),
    ([0x2a06, 0x98c0, 0, 0, 0, 0, 0, 0], 29),
    ([0x2c0f, 0xf248, 0, 0, 0, 0, 0, 0], 32),
];

/// Whether `ip` is in one of Cloudflare's edge ranges. An IPv4-mapped IPv6
/// address is checked as IPv4.
fn is_cloudflare_ip(ip: std::net::IpAddr) -> bool {
    let ip = match ip {
        std::net::IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(std::net::IpAddr::V4)
            .unwrap_or(std::net::IpAddr::V6(v6)),
        v4 => v4,
    };
    match ip {
        std::net::IpAddr::V4(v4) => {
            let addr = u32::from(v4);
            CLOUDFLARE_V4.iter().any(|(net, bits)| {
                let mask = u32::MAX.checked_shl(32 - u32::from(*bits)).unwrap_or(0);
                addr & mask == u32::from(std::net::Ipv4Addr::from(*net)) & mask
            })
        }
        std::net::IpAddr::V6(v6) => {
            let addr = u128::from(v6);
            CLOUDFLARE_V6.iter().any(|(net, bits)| {
                let mask = u128::MAX.checked_shl(128 - u32::from(*bits)).unwrap_or(0);
                addr & mask == u128::from(std::net::Ipv6Addr::from(*net)) & mask
            })
        }
    }
}

#[cfg(test)]
mod client_ip_resolution_tests {
    use super::{is_cloudflare_ip, resolve_client_ip_with};

    fn headers<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.to_string())
        }
    }

    fn cloud_chain() -> Vec<String> {
        vec!["cf-connecting-ip".into(), "fly-client-ip".into()]
    }

    #[test]
    fn cloudflare_ranges_match_and_neighbours_do_not() {
        for ip in [
            "104.16.0.1",
            "172.71.255.254",
            "2606:4700::1",
            "::ffff:162.158.1.1",
        ] {
            assert!(is_cloudflare_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["104.15.255.255", "8.8.8.8", "2606:4701::1", "10.0.0.1"] {
            assert!(!is_cloudflare_ip(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn on_fly_through_cloudflare_uses_cf_connecting_ip() {
        let h = [
            ("CF-Connecting-IP", "203.0.113.7"),
            ("Fly-Client-IP", "162.158.4.4"),
        ];
        let ip = resolve_client_ip_with("172.16.0.1".into(), headers(&h), &cloud_chain(), 0, true);
        assert_eq!(ip, "203.0.113.7");
    }

    #[test]
    fn on_fly_direct_hit_cannot_forge_cf_connecting_ip() {
        // The caller connected to Fly directly and set CF-Connecting-IP.
        let h = [
            ("CF-Connecting-IP", "1.2.3.4"),
            ("Fly-Client-IP", "198.51.100.9"),
        ];
        let ip = resolve_client_ip_with("172.16.0.1".into(), headers(&h), &cloud_chain(), 0, true);
        assert_eq!(ip, "198.51.100.9");
    }

    #[test]
    fn self_hosted_cf_header_needs_a_cloudflare_peer() {
        let chain = vec!["cf-connecting-ip".to_string()];
        let h = [("CF-Connecting-IP", "203.0.113.7")];
        // Socket peer is a Cloudflare edge: honored.
        assert_eq!(
            resolve_client_ip_with("162.158.0.9".into(), headers(&h), &chain, 0, false),
            "203.0.113.7"
        );
        // Socket peer is the caller: ignored.
        assert_eq!(
            resolve_client_ip_with("198.51.100.9".into(), headers(&h), &chain, 0, false),
            "198.51.100.9"
        );
        // Behind one trusted proxy that saw a Cloudflare edge: honored.
        let h = [
            ("CF-Connecting-IP", "203.0.113.7"),
            ("X-Forwarded-For", "203.0.113.7, 162.158.0.9"),
        ];
        assert_eq!(
            resolve_client_ip_with("10.0.0.2".into(), headers(&h), &chain, 1, false),
            "203.0.113.7"
        );
    }

    #[test]
    fn cf_connecting_ipv6_is_gated_like_cf_connecting_ip() {
        let chain = vec!["cf-connecting-ipv6".to_string()];
        let h = [("CF-Connecting-IPv6", "2001:db8::7")];
        assert_eq!(
            resolve_client_ip_with("198.51.100.9".into(), headers(&h), &chain, 0, false),
            "198.51.100.9"
        );
        assert_eq!(
            resolve_client_ip_with("2606:4700::1".into(), headers(&h), &chain, 0, false),
            "2001:db8::7"
        );
    }

    #[test]
    fn ipv4_mapped_addresses_are_written_as_ipv4() {
        assert_eq!(
            resolve_client_ip_with("::ffff:127.0.0.1".into(), headers(&[]), &[], 0, false),
            "127.0.0.1"
        );
        let chain = vec!["true-client-ip".to_string()];
        let h = [("True-Client-IP", "::ffff:203.0.113.8")];
        assert_eq!(
            resolve_client_ip_with("10.0.0.2".into(), headers(&h), &chain, 0, false),
            "203.0.113.8"
        );
        assert_eq!(
            resolve_client_ip_with("2001:db8::1".into(), headers(&[]), &[], 0, false),
            "2001:db8::1"
        );
    }

    #[test]
    fn other_headers_and_xff_behave_as_before() {
        let chain = vec!["true-client-ip".to_string()];
        let h = [("True-Client-IP", "203.0.113.8")];
        assert_eq!(
            resolve_client_ip_with("10.0.0.2".into(), headers(&h), &chain, 0, false),
            "203.0.113.8"
        );
        let h = [("X-Forwarded-For", "1.2.3.4, 203.0.113.9")];
        assert_eq!(
            resolve_client_ip_with("10.0.0.2".into(), headers(&h), &[], 1, false),
            "203.0.113.9"
        );
        assert_eq!(
            resolve_client_ip_with("10.0.0.2".into(), headers(&h), &[], 0, false),
            "10.0.0.2"
        );
    }
}

/// Common security headers applied to every response.
///
/// `Referrer-Policy` and `Permissions-Policy` are defense-in-depth.
/// `Strict-Transport-Security` is intentionally NOT set here — Pylon
/// is typically reached through a TLS-terminating proxy (Fly LB,
/// CloudFront) that owns the HSTS decision; setting it from the
/// origin would force every plaintext-loopback test deploy to fight
/// the browser cache.
fn security_headers() -> Vec<Header> {
    vec![
        Header::from_bytes("X-Content-Type-Options", "nosniff").unwrap(),
        Header::from_bytes("X-Frame-Options", "DENY").unwrap(),
        Header::from_bytes("X-XSS-Protection", "1; mode=block").unwrap(),
        // Don't leak the full URL to cross-origin destinations on
        // navigation; same-origin still gets the path so internal
        // analytics keep working.
        Header::from_bytes("Referrer-Policy", "strict-origin-when-cross-origin").unwrap(),
        // Deny every powerful browser API by default. Apps that need
        // camera/mic/geolocation override per-route via their own
        // Permissions-Policy header.
        Header::from_bytes(
            "Permissions-Policy",
            "accelerometer=(), camera=(), geolocation=(), gyroscope=(), microphone=(), payment=(), usb=()",
        )
        .unwrap(),
    ]
}

/// Add security headers to a response.
fn with_security_headers<R: std::io::Read>(response: Response<R>) -> Response<R> {
    let mut resp = response;
    for header in security_headers() {
        resp = resp.with_header(header);
    }
    resp
}

/// The opt-in canonical host (`PYLON_CANONICAL_HOST`), read + normalized once.
/// When set, a request arriving on the apex↔www counterpart of this host is
/// 308-redirected to it (Vercel-style "redirect non-primary domain to the
/// primary"). Pylon Cloud sets this from the project's canonical custom domain;
/// self-hosted apps that don't set it get no redirect. Lowercased, port
/// stripped; empty/unset → `None`.
fn canonical_host() -> Option<&'static str> {
    static CANONICAL: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    CANONICAL
        .get_or_init(|| {
            std::env::var("PYLON_CANONICAL_HOST")
                .ok()
                .map(|s| {
                    s.trim()
                        .trim_start_matches("https://")
                        .trim_start_matches("http://")
                        .split('/')
                        .next()
                        .unwrap_or("")
                        .split(':')
                        .next()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                })
                .filter(|s| !s.is_empty() && s.contains('.'))
        })
        .as_deref()
}

/// True when `host` is the apex↔www counterpart of `canonical` (they differ
/// only by a leading `www.`), so it should redirect to `canonical`. Both must
/// already be lowercased + port-stripped. Returns false when `host` already IS
/// the canonical host, or is any unrelated host (so `<app>.fly.dev`,
/// `<slug>.pyln.dev`, the Fly health-check host, localhost, and other custom
/// domains are never redirected — only the exact www/apex sibling is).
fn is_apex_www_counterpart(canonical: &str, host: &str) -> bool {
    if host.is_empty() || host == canonical {
        return false;
    }
    match canonical.strip_prefix("www.") {
        // canonical is the www host → redirect its bare apex.
        Some(apex) => host == apex,
        // canonical is the apex → redirect its www sibling.
        None => host.strip_prefix("www.") == Some(canonical),
    }
}

/// Compute the absolute `Location` for an apex↔www redirect, or `None` when no
/// redirect applies (`host` is already canonical or not the sibling). Pure +
/// testable. CRITICAL: `request.url()` is taken verbatim by tiny_http with no
/// leading-`/` guarantee, so a crafted path like `@evil.com/` would make
/// `https://{canonical}{url}` resolve to a FOREIGN host (CWE-601 open
/// redirect). We reuse the in-tree same-origin guard and fall back to the
/// canonical root for any path that isn't a safe relative path.
fn canonical_redirect_target(canonical: &str, host: &str, url: &str) -> Option<String> {
    if !is_apex_www_counterpart(canonical, host) {
        return None;
    }
    let path = if crate::connections::is_safe_relative_redirect(url) {
        url
    } else {
        "/"
    };
    Some(format!("https://{canonical}{path}"))
}

/// Whether a WebSocket upgrade that authenticated via the AMBIENT session
/// cookie may proceed, given its `Origin` header. CSWSH defense: a browser
/// auto-attaches the victim's cookie to a cross-origin WS handshake, so a
/// cookie-authed upgrade must come from a trusted Origin or it could let any
/// website drive an authenticated socket as the victim. Mirrors the CORS
/// reflect allowlist (localhost OR explicit allowlist OR wildcard `*`).
///
/// Absent Origin → NOT trusted (fail closed): real browsers always send
/// Origin on a WS handshake, and this gates ONLY the ambient-cookie path —
/// non-browser/native clients authenticate with an explicit bearer token
/// (Authorization / `bearer.<token>` subprotocol), which is non-ambient and
/// never reaches this check. So a missing Origin on a cookie-authed upgrade
/// is a crafted client trying to dodge the gate, not a legitimate caller.
///
/// A `*` allowlist entry does not trust anything here: the cookie is a
/// credential, and `*` never carries credentials (see the CORS gate).
///
/// `same_host` (dev only) is the handshake's `Host` header. An Origin on the
/// same host, any port, is the app's own page: the WS server listens on
/// `port + 1`, so a page opened by LAN address is cross-port but not
/// cross-site.
fn ws_cookie_origin_trusted(
    origin: Option<&str>,
    allowlist: &[String],
    same_host: Option<&str>,
) -> bool {
    match origin {
        Some(o) => {
            pylon_auth::is_localhost_origin(o)
                || allowlist.iter().any(|a| a == o)
                || same_host.is_some_and(|h| origin_host_matches(o, h))
                // Platform (tenant) custom domains — trusted dynamically from
                // the control plane so a tenant's browser can open a
                // cookie-authed sync WS without the host being in the boot
                // allowlist. Exact-host match only; empty set on self-host.
                || crate::tenant_hosts::is_trusted_origin(o)
        }
        None => false,
    }
}

/// The SSE port's [`crate::request_auth::CookieTrust`]. An EventSource
/// request is a GET the browser subjects to CORS, and a cross-site one
/// always carries `Origin`; a same-origin one (the port proxied under the
/// app's origin) may omit it. So a missing Origin trusts the cookie, and a
/// present one must pass [`ws_cookie_origin_trusted`]. The `Host` header
/// counts only in dev mode, as on the sync WebSocket.
fn sse_cookie_trust(allowlist: Arc<Vec<String>>) -> crate::request_auth::CookieTrust {
    Arc::new(move |origin: Option<&str>, host: Option<&str>| {
        let host = host.filter(|_| crate::dev_access::dev_mode_enabled());
        origin.is_none() || ws_cookie_origin_trusted(origin, &allowlist, host)
    })
}

/// True when `origin`'s host equals the host part of the `Host` header value
/// `host`, ignoring ports.
fn origin_host_matches(origin: &str, host: &str) -> bool {
    let Some(authority) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = authority.split('/').next().unwrap_or("");
    let origin_host = strip_port(authority);
    let host_name = strip_port(host.trim());
    !host_name.is_empty() && origin_host.eq_ignore_ascii_case(host_name)
}

/// `host[:port]` or `[v6][:port]` → the host, without brackets.
fn strip_port(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[') {
        return rest.split_once(']').map(|(h, _)| h).unwrap_or(rest);
    }
    match authority.rsplit_once(':') {
        Some((h, port)) if port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => authority,
    }
}

/// Content type to serve a stored file with.
///
/// Three sources, in order of how much they can be trusted:
///
///   1. What the uploader declared, kept beside the bytes by the backend.
///   2. The extension embedded in the minted id. `local_mint_id` builds ids as
///      `file_<nanos>_<filename with dots replaced by underscores>`, so
///      `…_scene-3_mp3` still carries "mp3". This is what lets files uploaded
///      before the type was recorded serve correctly without re-uploading.
///   3. `application/octet-stream`, which is correct for a download and wrong
///      for anything a browser is meant to play.
fn stored_content_type(storage: &dyn pylon_storage::files::FileStorage, id: &str) -> String {
    if let Some(declared) = storage.content_type(id) {
        return declared;
    }
    if let Some((_, tail)) = id.rsplit_once('_') {
        if !tail.is_empty() && tail.len() <= 5 && tail.chars().all(|c| c.is_ascii_alphanumeric()) {
            let guessed = crate::frontend::content_type_for(std::path::Path::new(&format!(
                "f.{}",
                tail.to_ascii_lowercase()
            )));
            if guessed != "application/octet-stream" {
                return guessed.to_string();
            }
        }
    }
    "application/octet-stream".to_string()
}

/// Global-admin gate for cross-tenant operator routes in `server.rs`
/// (`POST /api/admin/retention/run`, `GET /api/admin/audit`). Requires
/// `is_unscoped_admin()` so a tenant-scoped admin cannot sweep or inspect
/// across other tenants.
fn require_unscoped_admin(auth_ctx: &pylon_auth::AuthContext) -> Option<(u16, String)> {
    if auth_ctx.is_unscoped_admin() {
        None
    } else {
        Some((
            403u16,
            json_error("FORBIDDEN", "this endpoint requires admin auth"),
        ))
    }
}

/// Ownership / scope gate for `GET /api/fn-streams/:id`.
///
/// Only an unscoped admin (`is_unscoped_admin()`) bypasses stream ownership
/// and tenant matching; a tenant-scoped admin is held to the same owner +
/// tenant checks as any other caller.
fn fn_stream_read_authorized(
    auth_ctx: &pylon_auth::AuthContext,
    meta: &crate::stream_hub::StreamMeta,
) -> bool {
    if auth_ctx.is_unscoped_admin() {
        return true;
    }
    if let Some(owner) = &meta.user_id {
        if auth_ctx.user_id.as_deref() != Some(owner.as_str()) {
            return false;
        }
    }
    if let Some(tenant) = &meta.tenant_id {
        if auth_ctx.tenant_id.as_deref() != Some(tenant.as_str()) {
            return false;
        }
    }
    true
}

/// Authorization decision for `GET /api/files/<id>` on an ownership-tracking
/// backend. FAIL CLOSED: serve only when the asset has a recorded owner that
/// matches the caller's user + active tenant. A missing owner (`Ok(None)` — written-but-unconfirmed,
/// or a `store()`'d file with no sidecar) or an unreadable sidecar (`Err`)
/// must NOT serve the bytes (the IDOR this closes). Admin + non-ownership
/// backends are gated by the caller before this is consulted.
fn file_read_authorized(
    owner: &Result<Option<pylon_storage::files::FileOwner>, pylon_storage::files::FileStorageError>,
    caller_user_id: Option<&str>,
    caller_tenant_id: Option<&str>,
) -> bool {
    matches!(owner, Ok(Some(o)) if file_owner_matches(o, caller_user_id, caller_tenant_id))
}

fn file_owner_matches(
    owner: &pylon_storage::files::FileOwner,
    caller_user_id: Option<&str>,
    caller_tenant_id: Option<&str>,
) -> bool {
    Some(owner.user_id.as_str()) == caller_user_id && owner.tenant_id.as_deref() == caller_tenant_id
}

/// Authorization decision for `POST /api/files/confirm` on an ownership-
/// tracking backend. Confirmation is stricter than ordinary file access: the
/// caller must be the exact user + tenant that initialized the upload. There
/// is deliberately no admin bypass because confirmation must never double as
/// an implicit ownership-transfer operation.
fn file_confirm_authorized(
    owner: &Result<Option<pylon_storage::files::FileOwner>, pylon_storage::files::FileStorageError>,
    caller_user_id: Option<&str>,
    caller_tenant_id: Option<&str>,
) -> bool {
    matches!(
        owner,
        Ok(Some(o)) if file_owner_matches(o, caller_user_id, caller_tenant_id)
    )
}

/// `visibility` on `POST /api/files/init`: absent or `"private"` keeps the
/// owner-only read rule; `"public"` lets anyone read the file. Anything else
/// is refused rather than guessed.
fn parse_file_visibility(raw: &serde_json::Value) -> Result<bool, &'static str> {
    match raw {
        serde_json::Value::Null => Ok(false),
        serde_json::Value::String(v) if v == "private" => Ok(false),
        serde_json::Value::String(v) if v == "public" => Ok(true),
        _ => Err("visibility must be \"public\" or \"private\""),
    }
}

/// Whether `GET /api/files/<id>` may serve without a session or owner match:
/// only when the recorded owner marked the file public. A missing or
/// unreadable sidecar is private (fail closed).
fn file_is_public(
    owner: &Result<Option<pylon_storage::files::FileOwner>, pylon_storage::files::FileStorageError>,
) -> bool {
    matches!(owner, Ok(Some(o)) if o.public)
}

/// A seekable body for a file response.
trait ReadSeek: std::io::Read + std::io::Seek + Send {}
impl<T: std::io::Read + std::io::Seek + Send> ReadSeek for T {}

const DEFAULT_UPLOAD_MAX_BYTES: usize = 200 * 1024 * 1024;

/// Seconds a browser or shared cache may keep a public file before it asks
/// again. A deleted or replaced public file can be served from a cache for
/// up to this long.
const DEFAULT_PUBLIC_FILE_MAX_AGE_SECS: u64 = 3600;

fn public_file_cache_control_from(value: Option<&str>) -> String {
    let seconds = value
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_PUBLIC_FILE_MAX_AGE_SECS);
    format!("public, max-age={seconds}")
}

/// `Cache-Control` for a public file from `GET /api/files/<id>`.
/// `PYLON_PUBLIC_FILE_MAX_AGE_SECS` sets the lifetime.
fn public_file_cache_control() -> String {
    let configured = std::env::var("PYLON_PUBLIC_FILE_MAX_AGE_SECS").ok();
    public_file_cache_control_from(configured.as_deref())
}

/// A room member with no join, presence update, or heartbeat for this
/// long is removed by the idle sweep.
const ROOMS_IDLE_TIMEOUT_SECS: u64 = 120;

/// How often the idle room sweep runs.
const ROOMS_SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

fn upload_max_bytes_from(value: Option<&str>) -> usize {
    value
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(DEFAULT_UPLOAD_MAX_BYTES)
}

pub(crate) fn upload_max_bytes() -> usize {
    let configured = std::env::var("PYLON_MAX_UPLOAD_BYTES").ok();
    upload_max_bytes_from(configured.as_deref())
}

fn upload_size_allowed(actual: usize, maximum: usize) -> bool {
    actual <= maximum
}

#[cfg(test)]
mod file_auth_tests {
    use super::{
        ephemeral_sessions_boot_check, file_confirm_authorized, file_is_public,
        file_read_authorized, local_put_owned_by_other, parse_file_visibility,
        upload_max_bytes_from, upload_size_allowed, DEFAULT_UPLOAD_MAX_BYTES,
    };
    use pylon_storage::files::{FileOwner, FileStorageError};

    fn owner(uid: &str) -> Result<Option<FileOwner>, FileStorageError> {
        Ok(Some(FileOwner {
            user_id: uid.into(),
            tenant_id: None,
            public: false,
        }))
    }

    fn tenant_owner(
        uid: &str,
        tenant: Option<&str>,
    ) -> Result<Option<FileOwner>, FileStorageError> {
        Ok(Some(FileOwner {
            user_id: uid.into(),
            tenant_id: tenant.map(str::to_owned),
            public: false,
        }))
    }

    #[test]
    fn file_visibility_parses_strictly() {
        assert_eq!(parse_file_visibility(&serde_json::Value::Null), Ok(false));
        assert_eq!(
            parse_file_visibility(&serde_json::json!("private")),
            Ok(false)
        );
        assert_eq!(
            parse_file_visibility(&serde_json::json!("public")),
            Ok(true)
        );
        assert!(parse_file_visibility(&serde_json::json!("PUBLIC")).is_err());
        assert!(parse_file_visibility(&serde_json::json!(true)).is_err());
        assert!(parse_file_visibility(&serde_json::json!("")).is_err());
    }

    #[test]
    fn only_a_recorded_public_owner_opens_a_file() {
        let public = Ok(Some(FileOwner {
            user_id: "u1".into(),
            tenant_id: None,
            public: true,
        }));
        assert!(file_is_public(&public));
        assert!(!file_is_public(&owner("u1")));
        // No sidecar, or an unreadable one: private.
        assert!(!file_is_public(&Ok(None)));
        assert!(!file_is_public(&Err(FileStorageError {
            code: "OWNERSHIP_READ_FAILED".into(),
            message: "io".into(),
        })));
        // Public never grants a write: the put gate ignores the flag.
        assert!(local_put_owned_by_other(&public, "u2", None, false));
    }

    #[test]
    fn legacy_owner_sidecars_read_as_private() {
        let owner: FileOwner = serde_json::from_str(r#"{"user_id":"u1"}"#).unwrap();
        assert!(!owner.public);
        let written = serde_json::to_string(&FileOwner {
            user_id: "u1".into(),
            tenant_id: None,
            public: false,
        })
        .unwrap();
        assert_eq!(written, r#"{"user_id":"u1"}"#);
    }

    #[test]
    fn file_confirm_authorized_requires_exact_initiator() {
        assert!(file_confirm_authorized(
            &tenant_owner("u1", Some("t1")),
            Some("u1"),
            Some("t1")
        ));
        assert!(file_confirm_authorized(
            &tenant_owner("u1", None),
            Some("u1"),
            None
        ));
        assert!(!file_confirm_authorized(
            &tenant_owner("u2", Some("t1")),
            Some("u1"),
            Some("t1")
        ));
        assert!(!file_confirm_authorized(
            &tenant_owner("u1", Some("t2")),
            Some("u1"),
            Some("t1")
        ));
        assert!(!file_confirm_authorized(
            &tenant_owner("u1", None),
            None,
            None
        ));
        assert!(!file_confirm_authorized(&Ok(None), Some("u1"), None));
        assert!(!file_confirm_authorized(
            &Err(FileStorageError {
                code: "IO".into(),
                message: "boom".into(),
            }),
            Some("u1"),
            None,
        ));
    }

    #[test]
    fn public_file_cache_lifetime_is_configurable() {
        use super::public_file_cache_control_from as cache;
        assert_eq!(cache(None), "public, max-age=3600");
        assert_eq!(cache(Some("86400")), "public, max-age=86400");
        assert_eq!(cache(Some(" 0 ")), "public, max-age=0");
        assert_eq!(cache(Some("-1")), "public, max-age=3600");
        assert_eq!(cache(Some("a day")), "public, max-age=3600");
    }

    #[test]
    fn upload_max_parser_preserves_default_and_valid_overrides() {
        assert_eq!(upload_max_bytes_from(None), DEFAULT_UPLOAD_MAX_BYTES);
        assert_eq!(upload_max_bytes_from(Some("123")), 123);
        assert_eq!(upload_max_bytes_from(Some("0")), 0);
        assert_eq!(
            upload_max_bytes_from(Some("invalid")),
            DEFAULT_UPLOAD_MAX_BYTES
        );
        assert_eq!(
            upload_max_bytes_from(Some("999999999999999999999999999999999999999")),
            DEFAULT_UPLOAD_MAX_BYTES
        );
    }

    #[test]
    fn upload_max_accepts_boundary_and_rejects_larger_actual_size() {
        assert!(upload_size_allowed(0, 0));
        assert!(upload_size_allowed(100, 100));
        assert!(!upload_size_allowed(101, 100));
    }

    #[test]
    fn file_get_fails_closed_on_missing_or_unreadable_owner() {
        // Owner present + matches → allowed.
        assert!(file_read_authorized(&owner("u1"), Some("u1"), None));
        // Owner present + mismatch → denied.
        assert!(!file_read_authorized(&owner("u2"), Some("u1"), None));
        // NO owner recorded (Ok(None)) → MUST deny (the IDOR — pre-fix served).
        assert!(!file_read_authorized(&Ok(None), Some("u1"), None));
        // Unreadable sidecar (Err) → MUST deny.
        assert!(!file_read_authorized(
            &Err(FileStorageError {
                code: "IO".into(),
                message: "boom".into(),
            }),
            Some("u1"),
            None,
        ));
        // Anonymous caller against an owned asset → denied.
        assert!(!file_read_authorized(&owner("u1"), None, None));
        // Anonymous caller against an unowned asset → still denied (no
        // `None == None` foot-gun serving ownerless files to anon).
        assert!(!file_read_authorized(&Ok(None), None, None));

        assert!(!file_read_authorized(
            &tenant_owner("u1", Some("tenant-a")),
            Some("u1"),
            Some("tenant-b"),
        ));
    }

    #[test]
    fn local_put_refuses_overwrite_of_another_users_asset() {
        // Owned by a DIFFERENT user → MUST refuse (the overwrite hole —
        // pre-fix local-put wrote bytes with no owner check at all).
        assert!(local_put_owned_by_other(
            &owner("victim"),
            "attacker",
            None,
            false
        ));
        // Owned by the caller → allowed (the legitimate upload completing).
        assert!(!local_put_owned_by_other(&owner("me"), "me", None, false));
        // Admin may overwrite anyone's asset (matches DELETE's admin bypass).
        assert!(!local_put_owned_by_other(
            &owner("victim"),
            "admin",
            None,
            true
        ));
        // Unowned (Ok(None), a `store()`d file) → refused; it used to be
        // claimed by whoever wrote first.
        assert!(local_put_owned_by_other(&Ok(None), "me", None, false));
        assert!(!local_put_owned_by_other(&Ok(None), "admin", None, true));
        // Unreadable sidecar (Err) → fail CLOSED, refuse the write.
        assert!(local_put_owned_by_other(
            &Err(FileStorageError {
                code: "IO".into(),
                message: "boom".into(),
            }),
            "me",
            None,
            false,
        ));

        assert!(local_put_owned_by_other(
            &tenant_owner("me", Some("tenant-a")),
            "me",
            Some("tenant-b"),
            false,
        ));
    }

    #[test]
    fn file_fences_scope_admin_acting_within_a_tenant() {
        // Regression for the #354/#355 class on the FILE paths: every file
        // owner-check fence (local-put WRITE, DELETE, GET — server.rs — and the
        // router get_file path) now consumes `is_unscoped_admin()`, NOT bare
        // `is_admin`. An admin with an active tenant must be held to the owner
        // check; only an admin with NO active tenant keeps the cross-owner
        // bypass. Pre-fix these fences used bare `is_admin`, letting an
        // admin-with-tenant read/overwrite/delete any user's file on the local
        // backend — bypassing the tenant-impersonation scoping #354 established.
        use pylon_auth::AuthContext;

        // Unscoped admin (no active tenant) — full bypass preserved.
        let admin = AuthContext::admin();
        assert!(admin.is_unscoped_admin());
        // WRITE: may overwrite anyone's asset.
        assert!(!local_put_owned_by_other(
            &owner("victim"),
            "anyone",
            None,
            admin.is_unscoped_admin()
        ));

        // Admin acting WITHIN a tenant — must be SCOPED like a normal user.
        let admin_scoped = AuthContext {
            tenant_id: Some("t-acme".into()),
            ..AuthContext::admin()
        };
        assert!(!admin_scoped.is_unscoped_admin());
        // WRITE: cannot overwrite a victim's asset.
        assert!(local_put_owned_by_other(
            &owner("victim"),
            admin_scoped.user_id.as_deref().unwrap_or_default(),
            admin_scoped.tenant_id.as_deref(),
            admin_scoped.is_unscoped_admin(),
        ));
        // READ: the GET gate is `requires_owner_check() && !is_unscoped_admin()`,
        // so with the tenant active the owner check runs and a non-owned asset
        // is denied.
        assert!(!file_read_authorized(
            &owner("victim"),
            admin_scoped.user_id.as_deref(),
            admin_scoped.tenant_id.as_deref(),
        ));
    }

    #[test]
    fn in_memory_sessions_refused_in_prod_allowed_in_dev_or_optin() {
        // Production boot (not dev) with NO persistent backend + no explicit
        // opt-in → MUST refuse (the silent footgun: sessions evaporate on
        // restart / aren't shared across replicas). Pre-fix this returned an
        // in-memory store with no warning.
        assert!(ephemeral_sessions_boot_check(false, false).is_err());
        // Dev boot → ephemeral is fine (matches the in-memory datastore).
        assert!(ephemeral_sessions_boot_check(false, true).is_ok());
        // Explicit opt-in (PYLON_SESSION_IN_MEMORY=1) → allowed even in prod.
        assert!(ephemeral_sessions_boot_check(true, false).is_ok());
        assert!(ephemeral_sessions_boot_check(true, true).is_ok());
    }
}

#[cfg(test)]
mod global_admin_gate_tests {
    use super::*;
    use crate::stream_hub::{StreamMeta, StreamStatus};
    use pylon_auth::AuthContext;

    #[test]
    fn retention_and_audit_gates_reject_tenant_scoped_admin() {
        let scoped_admin = AuthContext {
            is_admin: true,
            tenant_id: Some("org-a".into()),
            ..AuthContext::authenticated("u-org-admin".into())
        };
        let (status, body) = require_unscoped_admin(&scoped_admin)
            .expect("tenant-scoped admin must be denied on retention/audit routes");
        assert_eq!(status, 403);
        assert!(body.contains("FORBIDDEN"), "{body}");

        let member = AuthContext::authenticated("u-member".into());
        assert_eq!(require_unscoped_admin(&member).map(|(s, _)| s), Some(403));

        let anon = AuthContext::anonymous();
        assert_eq!(require_unscoped_admin(&anon).map(|(s, _)| s), Some(403));

        let global_admin = AuthContext::admin();
        assert!(require_unscoped_admin(&global_admin).is_none());
    }

    #[test]
    fn fn_stream_resume_denies_tenant_scoped_admin_across_tenants_or_users() {
        let scoped_admin = AuthContext {
            is_admin: true,
            tenant_id: Some("org-a".into()),
            ..AuthContext::authenticated("u-org-admin".into())
        };
        let global_admin = AuthContext::admin();

        let other_tenant_stream = StreamMeta {
            fn_name: "generate".into(),
            user_id: Some("u-victim".into()),
            tenant_id: Some("org-b".into()),
            status: StreamStatus::Live,
        };
        assert!(!fn_stream_read_authorized(
            &scoped_admin,
            &other_tenant_stream
        ));
        assert!(fn_stream_read_authorized(
            &global_admin,
            &other_tenant_stream
        ));

        let same_user_other_tenant = StreamMeta {
            fn_name: "generate".into(),
            user_id: Some("u-org-admin".into()),
            tenant_id: Some("org-b".into()),
            status: StreamStatus::Live,
        };
        assert!(!fn_stream_read_authorized(
            &scoped_admin,
            &same_user_other_tenant
        ));

        let same_tenant_other_user = StreamMeta {
            fn_name: "generate".into(),
            user_id: Some("u-victim".into()),
            tenant_id: Some("org-a".into()),
            status: StreamStatus::Live,
        };
        assert!(!fn_stream_read_authorized(
            &scoped_admin,
            &same_tenant_other_user
        ));

        let own_stream = StreamMeta {
            fn_name: "generate".into(),
            user_id: Some("u-org-admin".into()),
            tenant_id: Some("org-a".into()),
            status: StreamStatus::Live,
        };
        assert!(fn_stream_read_authorized(&scoped_admin, &own_stream));
    }
}

#[cfg(test)]
mod ws_origin_tests {
    use super::ws_cookie_origin_trusted;

    #[test]
    fn cookie_authed_ws_requires_a_trusted_origin() {
        let allow = vec!["https://app.example.com".to_string()];

        // Same-origin (in the allowlist) → trusted.
        assert!(ws_cookie_origin_trusted(
            Some("https://app.example.com"),
            &allow,
            None
        ));
        // Localhost dev origins → trusted (mirrors CORS reflection).
        assert!(ws_cookie_origin_trusted(
            Some("http://localhost:3000"),
            &allow,
            None
        ));
        assert!(ws_cookie_origin_trusted(
            Some("http://127.0.0.1:5173"),
            &allow,
            None
        ));

        // The CSWSH case: an attacker page's Origin is NOT in the allowlist
        // → rejected, so its (browser-attached) cookie can't drive the socket.
        assert!(!ws_cookie_origin_trusted(
            Some("https://evil.example"),
            &allow,
            None
        ));
        // A near-miss sibling subdomain is still untrusted unless allowlisted.
        assert!(!ws_cookie_origin_trusted(
            Some("https://evil.app.example.com"),
            &allow,
            None
        ));
        // Absent Origin on a cookie-authed upgrade → fail closed.
        assert!(!ws_cookie_origin_trusted(None, &allow, None));
    }

    #[test]
    fn wildcard_does_not_trust_cookie_authed_sockets() {
        // `*` never carries credentials, and the session cookie is one.
        let star = vec!["*".to_string()];
        assert!(!ws_cookie_origin_trusted(
            Some("https://anything.test"),
            &star,
            None
        ));
        assert!(!ws_cookie_origin_trusted(None, &star, None));
        // Loopback pages are still trusted.
        assert!(ws_cookie_origin_trusted(
            Some("http://localhost:4321"),
            &star,
            None
        ));
    }

    #[test]
    fn dev_same_host_origin_is_trusted() {
        // A page opened by LAN address connecting to its own server.
        assert!(ws_cookie_origin_trusted(
            Some("http://192.168.1.20:4321"),
            &[],
            Some("192.168.1.20:4321")
        ));
        assert!(ws_cookie_origin_trusted(
            Some("http://192.168.1.20:4321"),
            &[],
            Some("192.168.1.20:4322")
        ));
        assert!(ws_cookie_origin_trusted(
            Some("http://[fe80::1]:4321"),
            &[],
            Some("[fe80::1]:4321")
        ));
        // Another host is still cross-site.
        assert!(!ws_cookie_origin_trusted(
            Some("https://evil.example"),
            &[],
            Some("192.168.1.20:4321")
        ));
        assert!(!ws_cookie_origin_trusted(
            Some("http://192.168.1.200:4321"),
            &[],
            Some("192.168.1.20:4321")
        ));
    }
}

#[cfg(test)]
mod canonical_redirect_tests {
    use super::{canonical_redirect_target, is_apex_www_counterpart};

    #[test]
    fn apex_canonical_redirects_www_only() {
        let c = "notbehind.com";
        assert!(is_apex_www_counterpart(c, "www.notbehind.com"));
        assert!(!is_apex_www_counterpart(c, "notbehind.com")); // already canonical
        assert!(!is_apex_www_counterpart(c, "app.notbehind.com")); // other subdomain
        assert!(!is_apex_www_counterpart(c, "pylon-notbehind.fly.dev"));
        assert!(!is_apex_www_counterpart(c, "notbehind.pyln.dev"));
        assert!(!is_apex_www_counterpart(c, "evil.com"));
        assert!(!is_apex_www_counterpart(c, ""));
    }

    #[test]
    fn www_canonical_redirects_apex_only() {
        let c = "www.notbehind.com";
        assert!(is_apex_www_counterpart(c, "notbehind.com"));
        assert!(!is_apex_www_counterpart(c, "www.notbehind.com")); // already canonical
        assert!(!is_apex_www_counterpart(c, "app.notbehind.com"));
        assert!(!is_apex_www_counterpart(c, "www.evil.com"));
    }

    #[test]
    fn target_preserves_safe_path_and_query() {
        assert_eq!(
            canonical_redirect_target("notbehind.com", "www.notbehind.com", "/m/1?x=2"),
            Some("https://notbehind.com/m/1?x=2".to_string()),
        );
        assert_eq!(
            canonical_redirect_target("www.notbehind.com", "notbehind.com", "/"),
            Some("https://www.notbehind.com/".to_string()),
        );
    }

    #[test]
    fn target_none_when_not_sibling_or_already_canonical() {
        assert_eq!(
            canonical_redirect_target("notbehind.com", "notbehind.com", "/a"),
            None,
        );
        assert_eq!(
            canonical_redirect_target("notbehind.com", "app.notbehind.com", "/a"),
            None,
        );
    }

    #[test]
    fn target_blocks_open_redirect_paths_falling_back_to_root() {
        // CWE-601: a crafted path must NOT escape the canonical host.
        for evil in ["@evil.com/", "//evil.com", "/\\evil.com", "", "evil.com/"] {
            assert_eq!(
                canonical_redirect_target("notbehind.com", "www.notbehind.com", evil),
                Some("https://notbehind.com/".to_string()),
                "path {evil:?} must fall back to canonical root, not escape origin",
            );
        }
    }
}

/// Start the dev server on the given port. Blocks until shutdown.
pub fn start(runtime: Arc<Runtime>, port: u16) -> Result<(), String> {
    start_with_plugins(runtime, port, None)
}

/// Start the dev server with optional plugins. Blocks until shutdown.
pub fn start_with_plugins(
    runtime: Arc<Runtime>,
    port: u16,
    plugins: Option<Arc<PluginRegistry>>,
) -> Result<(), String> {
    start_server(runtime, port, plugins, None, None)
}

/// Start the dev server with plugins and a shard registry for real-time
/// simulations (games, MMO zones, etc.). Blocks until shutdown.
pub fn start_with_shards(
    runtime: Arc<Runtime>,
    port: u16,
    plugins: Option<Arc<PluginRegistry>>,
    shard_registry: Arc<dyn pylon_realtime::DynShardRegistry>,
) -> Result<(), String> {
    start_server(runtime, port, plugins, Some(shard_registry), None)
}

/// Test-only entrypoint: start the server with a caller-supplied `FnOps`
/// wired into the frontend dispatcher (SSR pages + `route.ts` form handlers),
/// skipping the Bun runner spawn. Lets integration tests drive the real HTTP
/// request loop — routing, the CSRF gate, and form dispatch — against a stub
/// runtime instead of a live Bun process. Blocks until shutdown.
#[doc(hidden)]
pub fn start_server_for_test_with_fn_ops(
    runtime: Arc<Runtime>,
    port: u16,
    fn_ops: Arc<dyn pylon_router::FnOps>,
) -> Result<(), String> {
    start_server(runtime, port, None, None, Some(fn_ops))
}

/// Lift `is_admin` on a resolved auth context via the two admin-designation
/// paths, persisting an env-allowlisted promotion to the User row when an
/// `adminField` is configured. Shared by the main HTTP request handler AND
/// `crate::frontend::resolve_request_auth` (the SSR/frontend path) so both
/// resolve `is_admin` identically for a given cookie + admin config.
///
/// Two independent paths feed `is_admin`; either one is enough to lift it:
///
/// 1. `auth.user.admin_field` (manifest config) — load the User row, check the
///    configured boolean/string/role-array field, lift `is_admin` when truthy.
///    Apps with a `User.isAdmin` column (or `"admin"` role) configure this so
///    platform admins sign in with their regular account and Studio respects
///    the role.
///
/// 2. `PYLON_ADMIN_EMAILS` env var — comma-separated allowlist of verified
///    emails. A matched user gets `is_admin` lifted AND (when `admin_field` is
///    configured) the User row's flag flipped to true so the promotion
///    survives env-var removal. Operator-friendly: every Pylon app gets
///    "designate admins by email" without writing app code.
///
/// SECURITY: API-key contexts are excluded from admin promotion. A leaked /
/// scoped `pk.*` token for an admin-allowlisted user must NOT escalate to
/// `is_admin` — the API-key issuer minted that token with a specific scope,
/// not "act as this user across every privileged route" (2026-05-09 codex
/// audit). No-op for anonymous, API-key, or already-admin contexts.
pub(crate) fn lift_admin(runtime: &Runtime, auth_ctx: &mut pylon_auth::AuthContext) {
    if auth_ctx.is_admin || auth_ctx.is_api_key_auth() {
        return;
    }
    let Some(uid) = auth_ctx.user_id.clone() else {
        return;
    };
    let user_entity = runtime.manifest().auth.user.entity.clone();
    let admin_field = runtime
        .manifest()
        .auth
        .user
        .admin_field
        .clone()
        .filter(|f| !f.is_empty());
    let row = runtime.get_by_id(&user_entity, &uid).ok().flatten();

    // Path 1: admin_field on the User row.
    if let (Some(field), Some(row)) = (&admin_field, &row) {
        let truthy = match row.get(field.as_str()) {
            Some(v) if v.is_boolean() => v.as_bool().unwrap_or(false),
            Some(v) if v.is_string() => {
                let s = v.as_str().unwrap_or("").to_ascii_lowercase();
                s == "true" || s == "1" || s == "admin"
            }
            Some(v) if v.is_number() => v.as_i64().map(|n| n != 0).unwrap_or(false),
            Some(v) if v.is_array() => v
                .as_array()
                .map(|items| items.iter().any(|x| x.as_str() == Some("admin")))
                .unwrap_or(false),
            _ => false,
        };
        if truthy {
            auth_ctx.is_admin = true;
        }
    }

    // Path 2: PYLON_ADMIN_EMAILS allowlist. Only fires when the User row
    // carries a verified email — we never promote on an unverified claim.
    // Match is case-insensitive and tolerates whitespace around entries.
    if auth_ctx.is_admin {
        return;
    }
    let allow: Vec<String> = std::env::var("PYLON_ADMIN_EMAILS")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if allow.is_empty() {
        return;
    }
    let Some(row) = &row else {
        return;
    };
    let email = row
        .get("email")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let verified = row
        .get("emailVerified")
        .or_else(|| row.get("email_verified"))
        .map(|v| match v {
            serde_json::Value::Bool(b) => *b,
            // Treat any non-empty timestamp / "true" / "1" string as verified
            // (consistent with how the rest of the framework reads "verified"
            // timestamps).
            serde_json::Value::String(s) => !s.is_empty() && !s.eq_ignore_ascii_case("false"),
            serde_json::Value::Number(n) => n.as_i64().map(|n| n != 0).unwrap_or(false),
            serde_json::Value::Null => false,
            _ => false,
        })
        .unwrap_or(false);
    if !verified {
        return;
    }
    let Some(email) = email else {
        return;
    };
    if !allow.iter().any(|a| a == &email) {
        return;
    }
    auth_ctx.is_admin = true;
    // Persist when an admin_field is configured. Best-effort — a write failure
    // shouldn't fail the request, we already lifted in-memory. The spec says
    // "removing an email from the env doesn't demote", and the persisted flag
    // is what makes that true.
    if let Some(field) = &admin_field {
        let already_truthy = row
            .get(field.as_str())
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !already_truthy {
            let payload = serde_json::json!({ field: true });
            let _ = runtime.update(&user_entity, &uid, &payload);
            tracing::info!(
                target: "pylon::auth",
                "[admin-emails] promoted {email} via PYLON_ADMIN_EMAILS"
            );
        }
    }
}

/// Build the boot-time change log: seq provider + persistent on-disk
/// store + per-entity seed. This is the exact wiring `start_server`
/// uses; it's a standalone function so the lifecycle test harness
/// (`crate::lifecycle_scenario`) drives the real code path rather than
/// a reimplementation. Every restart/reload correctness P0 (the
/// reentrant-write_conn deadlock, the per-database seed gate that hid
/// new entities, the hydrate-from-disk path) lives somewhere in here,
/// so a test that reimplemented the wiring would test the wrong thing.
///
/// Returns an `Arc<ChangeLog>` ready to hand to the WS hub + routes.
pub(crate) fn build_persistent_change_log(runtime: &Arc<Runtime>) -> Arc<ChangeLog> {
    // Postgres backends: wire a global SEQUENCE-backed seq provider so
    // every instance writing to the same database shares one
    // monotonically-increasing seq space. Without this, instance A and
    // instance B can independently mint seq=N for different events;
    // a client connected to one and pulling from the other drops
    // events as "duplicate seq" (codex P1).
    //
    // SQLite backends: wire a _pylon_change_seq-row-backed provider so
    // seqs persist across process restarts. Without this, every deploy
    // resets the in-memory seq counter to 0 + seeds to ~entity_count;
    // any cached client cursor ahead of the new seed range fires a
    // permanent 410 RESYNC_REQUIRED → reset → re-pull (visible churn
    // on every deploy). Persisted seqs are strictly monotonic across
    // boots so the 410 path only ever fires under genuine retention
    // eviction.
    // PYLON_CHANGE_LOG_MEMORY_MB: the byte budget for change events held
    // in memory (pylon_sync::DEFAULT_MAX_BYTES when unset). Set before the
    // store attaches, so the events loaded at start fit it too.
    let mut change_log_builder = match std::env::var("PYLON_CHANGE_LOG_MEMORY_MB")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|mb| *mb > 0)
    {
        Some(mb) => ChangeLog::new().with_max_bytes(mb * 1024 * 1024),
        None => ChangeLog::new(),
    };
    // An update keeps its pre-update row only when a reader needs it. The
    // sync paths need it when the change can hide the row from someone
    // (they send that reader a Delete). The hubs' dependency hints need it
    // on every update of an entity another entity's read rules check
    // through exists(): an update without it counts as one that may
    // change access, as for a peer's event. See
    // ChangeLog::with_prev_data_filter.
    let visibility = PolicyEngine::from_manifest(runtime.manifest());
    let dependency_sources: std::collections::HashSet<String> =
        pylon_policy::sync_dependencies(runtime.manifest())
            .into_keys()
            .collect();
    change_log_builder =
        change_log_builder.with_prev_data_filter(Arc::new(move |entity, pre, post| {
            dependency_sources.contains(entity)
                || visibility.update_can_change_visibility(entity, pre, post)
        }));
    if runtime.is_postgres() {
        if let Err(e) = runtime.bootstrap_global_change_seq() {
            tracing::warn!(
                "[change_log] failed to bootstrap PG SEQUENCE; falling back to per-instance seq: {}",
                e.message
            );
        } else {
            let rt_for_provider = Arc::clone(runtime);
            let initial = runtime.current_global_change_seq().unwrap_or(0);
            let local_fallback = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(initial));
            let local_for_provider = std::sync::Arc::clone(&local_fallback);
            let provider: pylon_sync::SeqProvider = std::sync::Arc::new(move |n| {
                // Try Postgres first; on transient failure fall back
                // to a local atomic incremented from the last known PG
                // value. Single-instance behavior under outage; the
                // next successful PG call resyncs via the max() guard
                // inside ChangeLog::append.
                rt_for_provider
                    .next_global_change_seqs(n)
                    .unwrap_or_else(|| {
                        let first = local_for_provider
                            .fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed)
                            + 1;
                        (first..first + n as u64).collect()
                    })
            });
            change_log_builder = change_log_builder
                .with_seq(provider)
                .with_initial_seq(initial);
            tracing::info!(
                "[change_log] using PG SEQUENCE pylon_change_seq (initial seq = {initial})"
            );
        }
    } else if !runtime.is_in_memory() {
        // File-backed SQLite: persist a high-water mark on disk via a
        // background thread so seqs stay monotonic across process
        // restarts (no 410 RESYNC_REQUIRED storm on redeploy).
        //
        // Persistence MUST stay off the hot path: persisting INLINE inside
        // the SeqProvider closure — which the mutation pipeline calls while
        // holding write_conn — recursively acquires write_conn and deadlocks
        // every mutation. So an in-memory atomic issues seqs from a reserved
        // chunk, and a bg thread writes the next chunk's high-water
        // mark to disk before that chunk gets used. The bg thread has
        // its own write_conn lock acquisition, queued behind any
        // active mutation tx — no recursive lock, no deadlock.
        // See crates/runtime/src/seq_allocator.rs for the full design.
        if let Err(e) = runtime.bootstrap_sqlite_change_seq() {
            tracing::warn!(
                "[change_log] failed to bootstrap SQLite _pylon_change_seq; falling back to per-instance seq: {}",
                e.message
            );
        } else {
            match crate::seq_allocator::SqliteSeqAllocator::new(Arc::clone(runtime)) {
                Some(allocator) => {
                    let allocator = std::sync::Arc::new(allocator);
                    // Seed the change-log snapshot cursor to the allocator's
                    // FLOOR (the value its first `next()` issues one above),
                    // NOT the persisted `_pylon_change_seq` value — that was
                    // already bumped by `+chunk_size` when the allocator
                    // reserved its first chunk inside `new()`. Using the
                    // post-reservation value seeds the cursor a full chunk
                    // (1000) above the seqs we actually issue (1, 2, 3, …), so
                    // every delta in the first chunk lands below the client's
                    // cursor and gets dropped as "already seen" — live queries
                    // silently never update on SQLite (`pylon dev`) until 1000+
                    // writes. (Postgres reads `initial` before wiring, so it's
                    // unaffected.)
                    let initial = allocator.floor_seq();
                    let alloc_for_provider = std::sync::Arc::clone(&allocator);
                    let provider: pylon_sync::SeqProvider = std::sync::Arc::new(move |n| {
                        (0..n).map(|_| alloc_for_provider.next()).collect()
                    });
                    change_log_builder = change_log_builder
                        .with_seq(provider)
                        .with_initial_seq(initial);
                    // Hold the allocator past this scope so the bg
                    // thread isn't dropped immediately. The closure
                    // holds its own Arc to the allocator; this binding
                    // keeps the bg thread alive for the runtime's
                    // lifetime by escaping into the ChangeLog's seq
                    // provider field.
                    std::mem::forget(allocator);
                    tracing::info!(
                        "[change_log] using SQLite _pylon_change_seq (initial reservation past = {initial})"
                    );
                }
                None => {
                    tracing::warn!(
                        "[change_log] failed to initialize SqliteSeqAllocator; falling back to per-instance seq"
                    );
                }
            }
        }
    }

    // Attach the SQLite-backed persistent change log so deltas
    // survive restarts. Without this, the in-memory ring buffer
    // resets on every process boot; clients with a persisted
    // cursor get a `ResyncRequired` and lose any events that
    // landed post-restart but pre-reconnect.
    //
    // Bootstrap is idempotent (CREATE TABLE IF NOT EXISTS). The
    // hydrate-from-disk inside `with_store` seeds the in-memory
    // ring with the most recent `capacity` events ordered ASC, so
    // post-boot pulls cover the same window the previous process
    // was serving.
    let mut change_log_persistent = false;
    enum PersistedBackend {
        None,
        Sqlite,
        Postgres,
    }
    let mut persisted_backend = PersistedBackend::None;
    if runtime.is_postgres() {
        // Pg deployment: persistence lives in `pylon_change_log`.
        // Without this, every rolling deploy silently desyncs every
        // connected client (the cluster-path equivalent of the SQLite
        // high-water-mark persistence above).
        if let Err(e) = runtime.bootstrap_pg_change_log() {
            tracing::warn!(
                "[change_log] failed to bootstrap pylon_change_log; PG persistent log disabled: {}",
                e.message
            );
        } else {
            use pylon_sync::ChangeLogStore as _;
            let store = std::sync::Arc::new(crate::change_log_store::PgChangeLogStore::new(
                Arc::clone(runtime),
            ));
            let hydrated_any = !store.load_recent(1, usize::MAX).is_empty();
            change_log_builder = change_log_builder.with_store(store);
            change_log_persistent = true;
            persisted_backend = PersistedBackend::Postgres;
            if hydrated_any {
                tracing::info!("[change_log] hydrated in-memory ring from pylon_change_log (PG)");
            } else {
                tracing::info!("[change_log] using PG pylon_change_log (empty on first boot)");
            }
        }
    } else if !runtime.is_in_memory() {
        if let Err(e) = runtime.bootstrap_sqlite_change_log() {
            tracing::warn!(
                "[change_log] failed to bootstrap _pylon_change_log; persistent log disabled: {}",
                e.message
            );
        } else {
            use pylon_sync::ChangeLogStore as _;
            let store = std::sync::Arc::new(crate::change_log_store::SqliteChangeLogStore::new(
                Arc::clone(runtime),
            ));
            let hydrated_any = !store.load_recent(1, usize::MAX).is_empty();
            change_log_builder = change_log_builder.with_store(store);
            change_log_persistent = true;
            persisted_backend = PersistedBackend::Sqlite;
            if hydrated_any {
                tracing::info!("[change_log] hydrated in-memory ring from _pylon_change_log");
            } else {
                tracing::info!("[change_log] using SQLite _pylon_change_log (empty on first boot)");
            }
        }
    }

    // Durable Object sync relay (docs.pylonsync.com/operations/sync-relay):
    // when PYLON_SYNC_RELAY_URL + _SECRET are set, every
    // locally-committed event also ships to the relay. Dual-write —
    // the machine's own WS/SSE fan-out is untouched.
    {
        let manifest = runtime.manifest();
        if let Some(cfg) = crate::sync_relay::RelayConfig::from_env(&manifest.name) {
            // `app` inside the signed manifest binds this policy payload
            // to its target app so a captured manifest push can't be
            // replayed to another app's DO to swap its policies.
            let manifest_json = serde_json::json!({
                "app": &cfg.app,
                "manifest": &*manifest,
                "auth_user": &manifest.auth.user,
            })
            .to_string();
            let sink = crate::sync_relay::SyncRelaySink::start(cfg, manifest_json);
            change_log_builder = change_log_builder.with_sink(sink);
        }
    }

    let change_log = Arc::new(change_log_builder);

    // Seed the change log with one synthetic insert per extant row so that
    // a pull from seq=0 after a restart reconstructs current state. The
    // change log is in-memory — restarting the process without this would
    // leave SQLite rows unreachable via /api/sync/pull (clients would
    // pull nothing and see an empty replica). Seqs here are fresh; clients
    // whose cursors are ahead of `self.seq` get a 410 and full resync,
    // which then hits this seeded log and gets every current row back.
    //
    // PER-ENTITY gating when persistence is on: skip seeding for
    // entities whose rows are already covered by events in
    // `_pylon_change_log`, but DO seed entities that are absent from
    // the persisted log (e.g. a new entity added to the manifest
    // after the previous boot, a table restored from a snapshot,
    // an entity migrated in via out-of-band SQL). A binary
    // had-any-persisted-event gate would silently make new
    // entities invisible to /api/sync/pull until the next write.
    for entity in runtime.manifest().entities.iter() {
        let already_seeded = match persisted_backend {
            PersistedBackend::Sqlite => runtime.sqlite_change_log_has_entity(&entity.name),
            PersistedBackend::Postgres => runtime.pg_change_log_has_entity(&entity.name),
            PersistedBackend::None => false,
        };
        let _ = change_log_persistent;
        if already_seeded {
            continue;
        }
        match runtime.list(&entity.name) {
            Ok(rows) => {
                for row in rows {
                    if let Some(id) = row.get("id").and_then(|v| v.as_str()) {
                        change_log.append(&entity.name, id, ChangeKind::Insert, Some(row.clone()));
                    }
                }
            }
            Err(_) => {
                // Entity table may not exist yet on first boot — skip.
            }
        }
    }

    change_log
}

#[cfg(test)]
mod change_log_wiring_tests {
    use super::build_persistent_change_log;
    use crate::Runtime;
    use pylon_sync::ChangeKind;
    use std::sync::Arc;

    fn minimal_manifest() -> pylon_kernel::AppManifest {
        use pylon_kernel::*;
        AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: 1,
            name: "t".into(),
            version: "0.1.0".into(),
            entities: vec![ManifestEntity {
                name: "T".into(),
                fields: vec![ManifestField {
                    name: "x".into(),
                    field_type: "string".into(),
                    optional: false,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                }],
                indexes: vec![],
                relations: vec![],
                search: None,
                crdt: true,
                sync: true,
                ..Default::default()
            }],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        }
    }

    /// The end-to-end regression the SQLite seq-floor bug needed and didn't
    /// have. It exercises the REAL `serve()` wiring — `build_persistent_change_log`
    /// — not a hand-rolled copy, so reverting `server.rs` back to seeding the
    /// snapshot cursor from the post-reservation `_pylon_change_seq` value trips
    /// it. Invariant: a freshly-connecting client adopts `current_seq()` as its
    /// cursor on the first pull; the next write MUST land ABOVE that cursor, or
    /// every live-query delta in the first reservation chunk (1000 writes) is
    /// silently dropped as "already seen" — the bug that made realtime never
    /// update on `pylon dev` and on SQLite-backed Pylon Cloud apps.
    #[test]
    fn sqlite_change_log_first_delta_lands_above_the_client_snapshot_cursor() {
        let tmp = std::env::temp_dir().join("pylon-changelog-wiring.sqlite");
        let _ = std::fs::remove_file(&tmp);
        let rt = Arc::new(Runtime::open(tmp.to_str().unwrap(), minimal_manifest()).unwrap());

        // Wire the change log exactly as the server does at boot.
        let change_log = build_persistent_change_log(&rt);

        // The cursor a client adopts from its initial snapshot pull.
        let snapshot_cursor = change_log.current_seq();
        let first_seq = change_log.append(
            "T",
            "row-1",
            ChangeKind::Insert,
            Some(serde_json::json!({ "x": 1 })),
        );

        assert!(
            first_seq > snapshot_cursor,
            "first SQLite change-log delta seq ({first_seq}) must be ABOVE the client \
             snapshot cursor ({snapshot_cursor}); below it, live-query deltas in the \
             first reservation chunk are dropped and realtime silently never updates"
        );
        let _ = std::fs::remove_file(&tmp);
    }
}

fn validate_cluster_background_storage(
    has_postgres: bool,
    jobs_in_memory: bool,
    cluster_required: bool,
) -> Result<(), String> {
    if cluster_required && !has_postgres {
        return Err(
            "PYLON_CLUSTER_REQUIRED needs a Postgres DATABASE_URL. Horizontal scaling cannot use local SQLite job and workflow stores."
                .into(),
        );
    }
    if cluster_required && jobs_in_memory {
        return Err(
            "PYLON_JOBS_IN_MEMORY cannot be enabled when PYLON_CLUSTER_REQUIRED is set. Horizontal scaling requires the shared Postgres job and workflow stores."
                .into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod cluster_background_storage_tests {
    use super::validate_cluster_background_storage;

    #[test]
    fn cluster_mode_requires_postgres() {
        assert!(validate_cluster_background_storage(false, false, true).is_err());
    }

    #[test]
    fn cluster_mode_rejects_in_memory_stores() {
        assert!(validate_cluster_background_storage(true, true, true).is_err());
    }

    #[test]
    fn cluster_mode_accepts_shared_postgres_stores() {
        assert!(validate_cluster_background_storage(true, false, true).is_ok());
    }

    #[test]
    fn single_machine_mode_keeps_existing_storage_choices() {
        assert!(validate_cluster_background_storage(false, true, false).is_ok());
    }
}

fn start_server(
    runtime: Arc<Runtime>,
    port: u16,
    plugins: Option<Arc<PluginRegistry>>,
    shard_registry: Option<Arc<dyn pylon_realtime::DynShardRegistry>>,
    // Test-only: when set, this `FnOps` backs the frontend dispatcher (SSR +
    // form handlers) and the Bun runner pool spawn is skipped. `None` in prod.
    fn_ops_override: Option<Arc<dyn pylon_router::FnOps>>,
) -> Result<(), String> {
    // Run the tracing-exporter hook BEFORE anything else emits spans. The
    // operator registers it via `pylon_observability::set_tracing_hook`
    // at process init; here we invoke it exactly once on startup. No-op
    // if nothing was registered.
    pylon_observability::run_tracing_hook();

    // Tell the auth layer which port we're serving on. Without an explicit
    // redirect URI or PYLON_PUBLIC_URL, the OAuth registry has to synthesize a
    // localhost callback, and it can only name the right port if somebody
    // tells it — `pylon dev --port 4399` reaches it no other way, and a
    // callback on the wrong port fails at the IdP with `redirect_uri_mismatch`,
    // which says nothing about ports.
    //
    // An atomic and NOT `std::env::set_var`: a test binary starts several
    // servers on several threads, and mutating the process environment while
    // another thread reads it is a data race (which is why set_var is unsafe
    // now). It showed up as a server that never came up.
    pylon_auth::set_serving_port(port);

    // Optional Tinybird request-log shipper. No-op unless the env is
    // set (PYLON_TINYBIRD_TOKEN + PYLON_PROJECT_ID); on Pylon Cloud
    // these are set per-machine at provision time so every customer
    // app ships request rows to the central workspace.
    crate::metrics::init_tinybird_logger();

    // Dynamic trusted-host set for platform (tenant) domains. Refreshes the
    // app's per-customer custom hostnames from the control plane so the CORS /
    // WS-CSWSH / redirect / SSR-origin gates trust them without a restart per
    // domain. No-op on self-host (PYLON_CLOUD_URL / PYLON_DOMAINS_TOKEN unset).
    crate::tenant_hosts::init();

    // In-process request-log ring buffer. Backs the
    // /admin/logs/tail endpoint, which the Pylon Cloud dashboard
    // polls for live log tail instead of hitting Tinybird on every
    // refresh. Always-on (memory cost is ~200 KB), gated only by
    // the route's admin-auth check.
    crate::log_ring::init_log_ring();
    // The log file sits next to the SQLite database, or where
    // PYLON_REQUEST_LOG_FILE says. A Postgres app with neither keeps the log
    // in memory only.
    let request_log_file = std::env::var("PYLON_REQUEST_LOG_FILE")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| runtime.db_path().map(|p| format!("{p}.requests.jsonl")));
    if let Some(path) = request_log_file {
        crate::log_ring::persist_to(std::path::PathBuf::from(path));
    }

    // Shard kinds the app declares in app.ts, compiled before the listener
    // binds so a missing or invalid module fails the boot.
    let app_root =
        std::env::current_dir().map_err(|e| format!("cannot read the app directory: {e}"))?;
    let wasm_shards =
        crate::shard_wasm::load_manifest_shards(&runtime.manifest().shards, &app_root)?;
    let shard_registry = match (shard_registry, &wasm_shards) {
        (Some(_), Some(_)) => {
            return Err(
                "app.ts declares shards, and the embedding program passed its own shard registry; use one or the other"
                    .into(),
            )
        }
        (Some(reg), None) => Some(reg),
        (None, Some(host)) => Some(Arc::clone(host) as Arc<dyn pylon_realtime::DynShardRegistry>),
        (None, None) => None,
    };

    // Bind the HTTP listener (dual-stack `[::]`, v4-only fallback). `mut`
    // because the recv loop below rebuilds it in place if tiny_http gives up
    // its accept loop under a connection-reset storm (see `rebuild_with_retry`).
    //
    // `PYLON_HOST` narrows the interfaces for every port (HTTP, WS, SSE,
    // shard WS). `pylon dev` sets it to loopback; unset means all.
    let listen_scope = crate::listen::ListenScope::from_env()?;
    let mut server = build_http_server(port, &listen_scope)?;

    // Stash a handle so `request_shutdown()` can unblock the loop.
    set_server_handle(&server);
    install_shutdown_signals();

    let session_lifetime = runtime.manifest().auth.session.expires_in;
    // Boot-time warning: at-rest encryption (per-org SSO + SAML
    // secrets, etc.) falls back to a `plain:` envelope when
    // PYLON_SECRET is unset. Loud here so production deployments
    // running with SSO enabled but without the key set don't silently
    // persist OAuth client secrets in plaintext.
    //
    // PYLON_SSO_ENCRYPTION_KEY is the legacy name — still honoured by
    // sso_encryption_key() in org_sso.rs but no longer the
    // recommended env to set.
    let in_prod = !crate::dev_access::dev_mode_enabled();
    // Validate PYLON_SECRET (or its legacy PYLON_SSO_ENCRYPTION_KEY alias)
    // up front. Three outcomes:
    //   * Unset → at-rest encryption is disabled. Loud warning in prod so
    //     deployments running with SSO enabled don't silently persist
    //     OAuth client secrets in plaintext.
    //   * Set but unparseable → fail loud. Previously the resolver returned
    //     `None` for malformed values, silently downgrading to `plain:`
    //     while the operator believed encryption was on. Refuse to start.
    //   * Set and valid → no-op.
    match pylon_auth::org_sso::resolve_sso_encryption_key() {
        Ok(None) => {
            if in_prod {
                tracing::warn!(
                    "[pylon] PYLON_SECRET is unset — at-rest encryption (per-org \
                     SSO + SAML secrets, etc.) is disabled and values are persisted \
                     in plaintext (`plain:` envelope). Set PYLON_SECRET to a \
                     32-byte hex/base64 value (e.g. `openssl rand -hex 32`)."
                );
            }
        }
        Ok(Some(_)) => {}
        Err(msg) => {
            tracing::error!(
                "[pylon] PYLON_SECRET parse failed at startup: {msg}. Refusing to \
                 boot — a misconfigured secret would cause `seal_secret` to silently \
                 emit `plain:` envelopes."
            );
            panic!("PYLON_SECRET is set but invalid: {msg}");
        }
    }
    let auth_stores = build_auth_stores(
        runtime.db_path().as_deref(),
        session_lifetime,
        runtime.pg_shared_pool(),
    )?;
    let session_store = auth_stores.session_store;
    let magic_codes = auth_stores.magic_codes;
    let oauth_state = auth_stores.oauth_state;
    let session_handoff = auth_stores.session_handoff;
    let account_store = auth_stores.account_store;
    let api_keys = auth_stores.api_keys;
    // OrgStore reads + writes through the manifest's entity layer
    // (Org / OrgMember / OrgInvite by default). The runtime itself is
    // the DataStore — wire it now that we have it.
    let orgs = Arc::new(pylon_auth::org::OrgStore::new(
        runtime.clone() as Arc<dyn pylon_http::DataStore>,
        runtime.manifest().auth.org.clone(),
    ));
    // A session's active org is checked against the membership table on
    // every lookup, so removing a member ends their access to the org at
    // once (on every machine), not when their session expires.
    if orgs.enabled() {
        let orgs_for_check = Arc::clone(&orgs);
        session_store.set_tenant_membership_check(Arc::new(move |tenant: &str, user: &str| {
            orgs_for_check.role_of(tenant, user).is_some()
        }));
    }
    // Re-runs the federated org mirror while users stay signed in.
    let org_resync = pylon_router::OrgResync::new(Arc::clone(&orgs), Arc::clone(&account_store));
    let siwe = auth_stores.siwe;
    let phone_codes = auth_stores.phone_codes;
    let passkeys = auth_stores.passkeys;
    let verification = auth_stores.verification;
    let audit = auth_stores.audit;
    let trusted_devices = auth_stores.trusted_devices;
    // Before the first request: the OIDC provider singleton picks its token
    // store up on first use.
    if !pylon_auth::oidc_provider::install_token_store(auth_stores.oidc_tokens) {
        tracing::warn!("[oidc] a token store was already installed in this process; keeping it");
    }
    let org_sso = auth_stores.org_sso;
    let saml = auth_stores.saml;
    let policy_engine = Arc::new(PolicyEngine::from_manifest(runtime.manifest()));
    // Wire the row-store-backed `PolicyDataResolver` so `exists(...)`
    // predicates in app policies can hit the database. Without this
    // call, any `exists(Entity where ...)` policy expression
    // unconditionally denies — useful as a fail-closed default but
    // useless for the actual use case (membership checks). The
    // resolver wraps the same `Runtime` we're already using as the
    // app-facing `DataStore`.
    policy_engine.set_resolver(Arc::new(crate::datastore::DataStoreResolver::new(
        Arc::clone(&runtime) as Arc<dyn pylon_http::DataStore>,
    )));
    // Build the persistent change log: seq provider (PG SEQUENCE /
    // SQLite high-water allocator) + on-disk store (hydrate the
    // in-memory ring) + per-entity seed. Extracted so the lifecycle
    // test harness exercises the exact wiring a real boot does — the
    // four restart/reload P0s all lived in this seam, so the harness
    // must drive it directly, not a reimplementation. See
    // `build_persistent_change_log`.
    let change_log = build_persistent_change_log(&runtime);

    // Snapshot the manifest once for every component that needs to
    // read it on the broadcast hot path. The hubs use it at the
    // wire-serialization step to project `serverOnly` fields — after
    // the per-client policy check has evaluated the raw row.
    let shared_manifest: Arc<pylon_kernel::AppManifest> = Arc::new(runtime.manifest().clone());
    let ws_hub = WsHub::new(
        Arc::clone(&policy_engine),
        Arc::clone(&shared_manifest),
        runtime.manifest().auth.user.clone(),
    );
    let privacy_runtime = Arc::downgrade(&runtime);
    {
        let rt = Arc::clone(&runtime);
        let pe = Arc::clone(&policy_engine);
        ws_hub.set_room_access(Arc::new(move |auth, room| {
            pylon_router::check_room_access(rt.as_ref(), &pe, auth, room).is_ok()
        }));
    }
    ws_hub.set_crdt_private_history(Arc::new(move |entity| {
        privacy_runtime.upgrade().is_none_or(|runtime| {
            pylon_http::DataStore::has_private_crdt_history(runtime.as_ref(), entity)
        })
    }));
    let sse_hub = SseHub::new(
        Arc::clone(&policy_engine),
        Arc::clone(&shared_manifest),
        runtime.manifest().auth.user.clone(),
    );
    // Default-register the rate-limit plugin when no custom registry was
    // supplied. Without this, self-hosted deployments would launch with
    // auth endpoints (/api/auth/magic/send, /api/auth/magic/verify,
    // /api/auth/session) wide open to brute force and enumeration.
    //
    // Tiered limits:
    //   - Authenticated (per-user bucket): 1000/min default. Polling
    //     dashboards + tab fanout + ctx.* lookups easily exceed 100/min
    //     for a single legit user; the old single-cap default locked
    //     real apps out the moment a user opened more than one page of
    //     a richer dashboard. Override via PYLON_RATE_LIMIT_MAX_AUTHED.
    //   - Anonymous (per-IP bucket): 100/min default. Kept tight on
    //     purpose — anon traffic against /api/auth/* is the brute-force
    //     surface and the population that historically warranted a
    //     conservative cap. Override via PYLON_RATE_LIMIT_MAX.
    //   - Dev (PYLON_DEV_MODE truthy): both effectively off (100k/min).
    //
    // Probe dev mode NOW — defined for real at line ~300 but plugin
    // registration below needs it. Same env-var, same logic.
    let is_dev_early = crate::dev_access::dev_mode_enabled();
    let plugin_rl_max_authed: u32 = if is_dev_early {
        100_000
    } else {
        std::env::var("PYLON_RATE_LIMIT_MAX_AUTHED")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1_000)
    };
    let plugin_rl_max_anon: u32 = if is_dev_early {
        100_000
    } else {
        std::env::var("PYLON_RATE_LIMIT_MAX")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(100)
    };
    let plugin_reg: Arc<PluginRegistry> = plugins.unwrap_or_else(|| {
        let mut reg = PluginRegistry::new(runtime.manifest().clone());
        reg.register(Arc::new(
            pylon_plugin::builtin::rate_limit::RateLimitPlugin::tiered(
                plugin_rl_max_authed,
                plugin_rl_max_anon,
                std::time::Duration::from_secs(60),
            ),
        ));
        // Auto-scope any entity that declares a `tenantId` field. This is
        // how multi-tenant isolation becomes a default posture rather than
        // an opt-in: drop the field on the entity and the plugin takes it
        // from there (stamps inserts, rejects cross-tenant writes).
        reg.register(Arc::new(
            pylon_plugin::builtin::tenant_scope::TenantScopePlugin::from_manifest(
                runtime.manifest(),
            ),
        ));
        // Auto-stamp any field declared `field.X().owner()`. This is what
        // makes optimistic, local-first writes the DEFAULT for owned data:
        // the client `db.insert`s with its own id (instant local paint)
        // and the server overwrites/validates the owner from the session,
        // so a forged owner id is rejected. Same posture as tenant_scope —
        // drop the annotation on the field and isolation is automatic.
        reg.register(Arc::new(
            pylon_plugin::builtin::owner_stamp::OwnerStampPlugin::from_manifest(runtime.manifest()),
        ));
        // Record writes to entities declared `audit: true`. Registered
        // last so it sees each write as the plugins above left it.
        if let Some(entity_audit) = crate::app_audit::EntityAuditPlugin::from_manifest(
            runtime.manifest(),
            Arc::clone(&audit),
        ) {
            reg.register(Arc::new(entity_audit));
        }
        Arc::new(reg)
    });
    let room_mgr = Arc::new(RoomManager::new(ROOMS_IDLE_TIMEOUT_SECS));
    let ws_port = port + 1;
    let sse_port = port + 2;

    // Record server start time for the health endpoint.
    let start_time = Instant::now();

    let metrics = Arc::new(Metrics::new());

    // Cache and pub/sub shared instances.
    let cache = Arc::new(CachePlugin::new(100_000));
    let pubsub_broker = Arc::new(PubSubBroker::new(100));

    // Job queue, scheduler, and background workers.
    let job_queue = Arc::new(JobQueue::new(1000));

    // Persistent job store. Colocate with the app DB so `./app.db` gets
    // `./app.db.jobs.db` automatically — otherwise jobs land in CWD, which
    // is wherever the server was launched from (confusing and fragile).
    // In-memory runtimes and the `PYLON_JOBS_IN_MEMORY=1` opt-out both
    // skip persistence.
    let jobs_in_memory = std::env::var("PYLON_JOBS_IN_MEMORY")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);
    let cluster_required = std::env::var("PYLON_CLUSTER_REQUIRED")
        .map(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    validate_cluster_background_storage(
        runtime.pg_data_store_pub().is_some(),
        jobs_in_memory,
        cluster_required,
    )?;
    // The WebAssembly shard host joins the shard directory (see
    // shard_cluster): on Postgres, shared by every machine; on a SQLite
    // file, this process's own, so shard state survives a restart. An
    // in-memory database keeps nothing across a restart, shards included,
    // and has no directory. PYLON_SHARD_DIRECTORY=off runs shards with no
    // directory.
    if let Some(host) = &wasm_shards {
        let off = std::env::var("PYLON_SHARD_DIRECTORY").is_ok_and(|v| v.trim() == "off");
        let dir = if off {
            None
        } else if let Some(pg) = runtime.pg_data_store_pub() {
            Some(crate::shard_cluster::ShardDirectory::open_pg(
                pg.shared_pool(),
            ))
        } else {
            runtime
                .db_path()
                .map(|path| crate::shard_cluster::ShardDirectory::open_sqlite(&path))
        };
        if let Some(dir) = dir {
            let dir = dir.map_err(|e| format!("Failed to open the shard directory: {e}"))?;
            host.attach_cluster(dir, crate::shard_cluster::MachineConfig::from_env(port));
        }
    }
    // CRDT docs brought in line with their rows once per SQLite database,
    // in the background: on a large database it reads every CRDT row, and
    // the server serves meanwhile (a push to a row seeds its doc itself).
    if !runtime.is_postgres() && !runtime.is_in_memory() {
        let rt = Arc::clone(&runtime);
        let _ = std::thread::Builder::new()
            .name("pylon-crdt-reconcile".into())
            .spawn(move || {
                if let Err(e) = rt.reconcile_crdt_docs() {
                    tracing::warn!(
                        "[crdt] could not bring CRDT docs in line with their rows: {e}; \
                         the next start tries again"
                    );
                }
            });
    }
    if !jobs_in_memory {
        if let Some(pg) = runtime.pg_data_store_pub() {
            let owner = pylon_cluster::new_instance_id();
            let store = crate::pg_job_store::PgJobStore::open(pg.shared_pool(), owner)
                .map_err(|e| format!("Failed to initialize shared Postgres job store: {e}"))?;
            job_queue.attach_pg_store(Arc::new(store));
            tracing::info!("[jobs] Shared Postgres queue enabled");
        } else {
            let jobs_db_path = std::env::var("PYLON_JOBS_DB").ok().unwrap_or_else(|| {
                runtime
                    .db_path()
                    .map(|p| format!("{p}.jobs.db"))
                    .unwrap_or_else(|| "pylon.jobs.db".into())
            });
            match crate::job_store::JobStore::open(&jobs_db_path) {
                Ok(store) => {
                    let store = Arc::new(store);
                    let restored = job_queue.restore_from(&store);
                    if restored > 0 {
                        tracing::info!(
                            "[jobs] Restored {restored} pending job(s) from {jobs_db_path}"
                        );
                    }
                    job_queue.attach_store(store);
                }
                Err(e) => {
                    tracing::warn!(
                        "[jobs] Could not open job store at {jobs_db_path}: {e} — running without persistence"
                    );
                }
            }
        }
    }
    // `afterEdit`: due outbox rows become jobs on this queue. Started only
    // now that the queue's store is attached, so a row is never deleted for
    // a job that is held only in memory.
    if job_queue.is_persistent() || jobs_in_memory {
        crate::after_edit::start_dispatcher(&runtime, &job_queue);
    } else if runtime
        .manifest()
        .entities
        .iter()
        .any(|e| e.after_edit.is_some())
    {
        // The job store did not open: keep the outbox rows until a start
        // where it does, rather than turn them into jobs a restart loses.
        tracing::error!("[afterEdit] the job store is not open; afterEdit runs wait in the outbox");
    }

    // Cron leadership: multi-machine Postgres deploys elect ONE cron
    // firer via an advisory lock; SQLite is single-machine by
    // definition and skips the machinery entirely.
    let scheduler_leadership: Arc<dyn crate::leader::Leadership> =
        match std::env::var("DATABASE_URL")
            .ok()
            .filter(|u| u.starts_with("postgres://") || u.starts_with("postgresql://"))
        {
            Some(url) => {
                tracing::info!(
                    "[scheduler] postgres mode — contending for cluster cron leadership"
                );
                Arc::new(crate::leader::PgAdvisoryLeader::spawn(&url))
            }
            None => Arc::new(crate::leader::AlwaysLeader),
        };
    let scheduler = Arc::new(Scheduler::with_leadership(
        Arc::clone(&job_queue),
        scheduler_leadership,
    ));
    // Resumable fn-stream buffers. Every SSE function stream is
    // buffered + sequence-numbered here so a disconnected client can
    // catch up via GET /api/fn-streams/<id>.
    let stream_hub = Arc::new(crate::stream_hub::StreamHub::from_env());

    // Schedule built-in cleanup tasks. Pass the REAL handler to `schedule()`,
    // which registers it with the job queue itself — a separate
    // `job_queue.register(name, real)` BEFORE the schedule call is silently
    // OVERWRITTEN by schedule()'s own registration (last-write-wins HashMap),
    // so the prior pattern (register real handler, then schedule a no-op) made
    // the cache cleanup never actually run → unbounded growth.
    {
        let cache_ref = Arc::clone(&cache);
        let _ = scheduler.schedule(
            "pylon.cache.cleanup",
            "*/10 * * * *",
            Arc::new(move |_job| {
                cache_ref.cleanup_expired();
                JobResult::Success
            }),
        );
        // Reap resumable-stream buffers: completed streams past their
        // retention window (default 1h) and abandoned live ones.
        let hub_ref = Arc::clone(&stream_hub);
        let _ = scheduler.schedule(
            "pylon.streams.cleanup",
            "*/10 * * * *",
            Arc::new(move |_job| {
                hub_ref.cleanup_expired();
                JobResult::Success
            }),
        );
        // Re-encrypt values sealed with a previous field-encryption key.
        // Runs only while PYLON_ENCRYPTION_PREVIOUS_KEYS is set; once a pass
        // reports nothing rotated and nothing failed, the previous keys can
        // be removed.
        if runtime
            .encryption_key_for_test()
            .is_some_and(|k| !k.previous_key_ids().is_empty())
        {
            let rt_rotate = Arc::clone(&runtime);
            let _ = scheduler.schedule(
                "pylon.encryption.rotate",
                "*/10 * * * *",
                Arc::new(move |_job| match rt_rotate.rotate_encrypted_fields(500) {
                    Ok(report) => {
                        tracing::info!(
                            "[encryption] rotation pass: {} rows scanned, {} rotated, {} changed concurrently, {} failed",
                            report.rows_scanned,
                            report.rotated,
                            report.skipped_changed,
                            report.failed
                        );
                        JobResult::Success
                    }
                    Err(e) => JobResult::Failure(format!("{}: {}", e.code, e.message)),
                }),
            );
        }
        // Prune the jobs table itself. The cleanups above each leave a
        // `completed` row every run; unpruned they accumulate into thousands of
        // rows + a multi-MB WAL that slows boot. Keep ~1h of history.
        let jq_ref = Arc::clone(&job_queue);
        let _ = scheduler.schedule(
            "pylon.jobs.cleanup",
            "*/15 * * * *",
            Arc::new(move |_job| {
                jq_ref.cleanup_completed_jobs(3600);
                JobResult::Success
            }),
        );
    }

    // NOTE: background workers + the scheduler are intentionally NOT started
    // here. They start AFTER every job handler is registered (built-in cleanup
    // crons above, function handlers in `try_spawn_functions`, and app crons in
    // `register_app_crons` below). Starting them now would let a worker dequeue
    // a RESTORED function job before its handler exists; `fail()` re-enqueues
    // with no delay, so the job can burn all its retries in a few hundred ms
    // and dead-letter before the Bun runner finishes spawning (~1-2s). See the
    // start site after `register_app_crons`.

    // Workflow engine. Workflows normally execute IN-PROCESS through the
    // Bun function pool (the runner hook installed after
    // try_spawn_functions); PYLON_WORKFLOW_RUNNER_URL remains as an
    // explicit external-runner escape hatch. No more phantom default —
    // the old 127.0.0.1:9876 fallback pointed at a port nothing has
    // ever served, so TS workflows silently never executed.
    let wf_runner_url = std::env::var("PYLON_WORKFLOW_RUNNER_URL").unwrap_or_default();
    let workflow_engine = Arc::new(WorkflowEngine::new(&wf_runner_url, 10_000));

    // Workflow persistence: colocated with the app DB like the job store.
    if !jobs_in_memory {
        if let Some(pg) = runtime.pg_data_store_pub() {
            let owner = pylon_cluster::new_instance_id();
            let store = crate::pg_workflow_store::PgWorkflowStore::open(pg.shared_pool(), owner)
                .map_err(|e| format!("Failed to initialize shared Postgres workflow store: {e}"))?;
            workflow_engine.attach_pg_store(Arc::new(store));
            tracing::info!("[workflows] Shared Postgres persistence enabled");
        } else {
            let wf_db_path = std::env::var("PYLON_WORKFLOWS_DB").ok().unwrap_or_else(|| {
                runtime
                    .db_path()
                    .map(|p| format!("{p}.workflows.db"))
                    .unwrap_or_else(|| "pylon.workflows.db".into())
            });
            match crate::workflow_store::WorkflowStore::open(&wf_db_path) {
                Ok(store) => {
                    let store = Arc::new(store);
                    let restored = workflow_engine.restore_from(&store);
                    if restored > 0 {
                        tracing::info!(
                            "[workflows] Restored {restored} active workflow(s) from {wf_db_path}"
                        );
                    }
                    workflow_engine.attach_store(store);
                }
                Err(e) => {
                    tracing::warn!(
                        "[workflows] Could not open workflow store at {wf_db_path}: {e} — running without persistence"
                    );
                }
            }
        }
    }

    // Driver plumbing, part 1: kicks enqueue an advance job; the handler
    // (registered below, before workers start) drives the instance to its
    // next pause. Restored instances get kicked once workers are up via
    // the wake tick.
    {
        let jq = Arc::clone(&job_queue);
        workflow_engine.set_kick_hook(Box::new(move |workflow_id: &str, delay_secs: u64| {
            let id = jq.enqueue_with_options(
                "pylon.workflow.advance",
                serde_json::json!({ "workflow_id": workflow_id }),
                crate::jobs::Priority::Normal,
                delay_secs,
                // Step-level retries are the ENGINE's job (max_retries per
                // instance); the advance job itself retries only transport
                // hiccups.
                2,
                "default",
            );
            if id.is_empty() {
                tracing::warn!(
                    "[workflows] failed to enqueue advance for {workflow_id} — it will wait for the next wake tick"
                );
            }
        }));
        let we = Arc::clone(&workflow_engine);
        job_queue.register(
            "pylon.workflow.advance",
            Arc::new(move |job: &crate::jobs::Job| {
                let Some(id) = job.payload.get("workflow_id").and_then(|v| v.as_str()) else {
                    return JobResult::Failure("advance job missing workflow_id".into());
                };
                // 50 steps per job keeps one long workflow from
                // monopolizing a worker; run_to_pause re-kicks when it
                // stops on budget rather than at a pause. Transport
                // failures are absorbed into the ENGINE's per-step retry
                // accounting inside advance(), so an Err here means the
                // instance doesn't exist — retrying can't fix that.
                match we.run_to_pause(id, 50) {
                    Ok(_) => JobResult::Success,
                    Err(e) => JobResult::Failure(e),
                }
            }),
        );
        // Driver plumbing, part 2: wake expired sleepers (wake_sleeping
        // kicks each woken instance) and sweep up instances that missed a
        // kick (enqueue failure, crash between persist and kick) —
        // Running/Pending instances with no queued advance job would
        // otherwise strand. Cheap: in-memory scan.
        let we_tick = Arc::clone(&workflow_engine);
        let _ = scheduler.schedule(
            "pylon.workflows.tick",
            "* * * * *",
            Arc::new(move |_job| {
                let _ = we_tick.wake_sleeping();
                // Keep 24h of terminal history for the dashboard, then GC —
                // the instance map + workflows DB grow without bound
                // otherwise.
                let _ = we_tick.prune_terminal(crate::workflows::TERMINAL_HISTORY_SECS);
                for workflow_id in we_tick.runnable_ids() {
                    we_tick.kick(&workflow_id);
                }
                JobResult::Success
            }),
        );
    }

    // Rate limiter: per-IP outer cap on total requests.
    //
    // Defaults:
    //   - Dev mode: effectively off (100k/min) so a React app's initial
    //     bundle load + sync pulls + user clicks don't immediately 429.
    //     100/min blew through during a single login + first sync pull.
    //   - Prod: 600/min (10 req/sec average). Still tight, but a real app
    //     should override with PYLON_RATE_LIMIT_MAX anyway.
    //
    // Override with PYLON_RATE_LIMIT_MAX + PYLON_RATE_LIMIT_WINDOW.
    let default_rl_max = if is_dev_early { 100_000 } else { 600 };
    let rl_max: u32 = std::env::var("PYLON_RATE_LIMIT_MAX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_rl_max);
    let rl_window: u64 = std::env::var("PYLON_RATE_LIMIT_WINDOW")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let rate_limiter = Arc::new(RateLimiter::new(rl_max, rl_window));

    // Per-function rate limiter: separate bucket per (caller, function) pair.
    // Defaults to a stricter cap because functions are heavier than reads.
    // Override via PYLON_FN_RATE_LIMIT_MAX / PYLON_FN_RATE_LIMIT_WINDOW.
    let fn_rl_max: u32 = std::env::var("PYLON_FN_RATE_LIMIT_MAX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    let fn_rl_window: u64 = std::env::var("PYLON_FN_RATE_LIMIT_WINDOW")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let fn_rate_limiter = Arc::new(RateLimiter::new(fn_rl_max, fn_rl_window));

    // /api/ai/stream rate limiter: per-user (or per-IP for unauth — but
    // we now require auth, so effectively per-user). AI endpoints spend
    // real money per call; default 30/hour caps cost at ~$5/user/day on
    // typical pricing. Operators tune via PYLON_AI_RATE_LIMIT_MAX +
    // PYLON_AI_RATE_LIMIT_WINDOW. Caught in the 2026-05-10 codex pass-3
    // audit (P2 NEW: any logged-in user could burn shared spend).
    let ai_rl_max: u32 = std::env::var("PYLON_AI_RATE_LIMIT_MAX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    let ai_rl_window: u64 = std::env::var("PYLON_AI_RATE_LIMIT_WINDOW")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3600);
    let ai_rate_limiter = Arc::new(RateLimiter::new(ai_rl_max, ai_rl_window));

    // Periodically drop idle per-IP buckets from the rate limiters. `check()`
    // prunes timestamps within each bucket, but only `cleanup()` removes the
    // now-empty IP keys — without this the bucket map grows one entry per
    // distinct client IP forever. The scheduler reads its task list each tick,
    // so registering after `start()` (the limiters are built post-start) works.
    {
        let rl = Arc::clone(&rate_limiter);
        let frl = Arc::clone(&fn_rate_limiter);
        let arl = Arc::clone(&ai_rate_limiter);
        let _ = scheduler.schedule(
            "pylon.ratelimit.cleanup",
            "*/10 * * * *",
            Arc::new(move |_job| {
                rl.cleanup();
                frl.cleanup();
                arl.cleanup();
                JobResult::Success
            }),
        );
    }

    // LlmClient built once at boot — env reads + ureq agent
    // construction (with connection pooling) happen here. The route
    // below reuses the same Arc per request. Codex P1-2.
    let llm_client_route: Option<crate::llm::LlmClient> =
        crate::llm::LlmClient::from_env_with_manifest(Some(&runtime.manifest().llm));

    // Cluster bus: enables horizontal scaling. When PYLON_CLUSTER_BUS
    // points at a Redis URL, every change event / presence relay /
    // CRDT frame from this machine gets published; peer pylon
    // machines' subscriber threads receive + re-broadcast to their
    // own WS/SSE clients. Default = Noop (zero-overhead single-
    // machine).
    //
    // Operators on Fly autoscale, K8s replicas, blue/green rollouts —
    // any deploy where >1 pylon process serves the same app — MUST
    // configure this. Without it, a mutation on machine A is
    // invisible to clients connected to machine B, and the client's
    // reconcile() backstop is the only mechanism that eventually
    // closes the gap (on next reconnect / tab-refocus). Live UX
    // requires the bus.
    let (cluster_bus, pg_cluster_bus): (
        Arc<dyn pylon_cluster::ClusterBus>,
        Option<Arc<crate::pg_bus::PgBus>>,
    ) = build_cluster_bus(&runtime.manifest().name);
    // Messages between shards on different machines travel on the bus too.
    if let Some(host) = &wasm_shards {
        host.attach_bus(Arc::clone(&cluster_bus));
    }
    // Reactive query registry — backs useReactiveQuery hooks. Created
    // before the notifier so the notifier can hold a strong ref and
    // forward every change event into the registry's `on_change`.
    let reactive_registry = crate::reactive::ReactiveRegistry::new(Arc::clone(&ws_hub));
    let fn_notifier: Arc<dyn pylon_router::ChangeNotifier> = Arc::new(
        crate::datastore::WsSseNotifier::with_cluster_bus(
            Arc::clone(&ws_hub),
            Arc::clone(&sse_hub),
            runtime.manifest().auth.user.clone(),
            Arc::clone(&cluster_bus),
        )
        .with_reactive(Arc::clone(&reactive_registry))
        // Per-CRDT-broadcast re-auth needs the policy engine on the
        // notifier so a subscriber whose entity-read permission is
        // revoked mid-session stops receiving frames immediately.
        .with_policy(Arc::clone(&policy_engine)),
    );
    // Room events that start outside an HTTP request (a WS close, the
    // idle sweep) go through this notifier, so they reach the same room
    // subscribers, on every machine, as the /api/rooms routes.
    let rooms_notifier: Arc<dyn pylon_router::ChangeNotifier> =
        Arc::new(crate::datastore::WsSseNotifier::with_cluster_bus(
            Arc::clone(&ws_hub),
            Arc::clone(&sse_hub),
            runtime.manifest().auth.user.clone(),
            Arc::clone(&cluster_bus),
        ));
    let rooms_bridge: Arc<dyn crate::ws::RoomBridge> = Arc::new(
        crate::datastore::WsRoomBridge::new(Arc::clone(&room_mgr), Arc::clone(&rooms_notifier)),
    );
    // Idle room sweep, once a minute on every machine. Room membership
    // lives in this process's RoomManager, so the sweep is a thread here
    // and not a scheduler job: cron runs only on the cluster leader and
    // its jobs run on whichever machine takes them from the shared
    // queue. Each removed member's leave goes to the room's subscribers.
    // Weak references, so the thread ends with the server.
    {
        let rooms = Arc::downgrade(&room_mgr);
        let notifier = Arc::downgrade(&rooms_notifier);
        let _ = std::thread::Builder::new()
            .name("pylon-rooms-sweep".into())
            .spawn(move || loop {
                std::thread::sleep(ROOMS_SWEEP_INTERVAL);
                let (Some(rooms), Some(notifier)) = (rooms.upgrade(), notifier.upgrade()) else {
                    break;
                };
                crate::datastore::sweep_idle_room_members(&rooms, &*notifier);
            });
    }
    // Revoked-access sweep for rooms tied to a row, every few seconds on
    // every machine (room membership and WebSocket subscriptions are per
    // machine). See `sweep_revoked_room_members`.
    // Weak references, so the thread ends with the server.
    {
        let rooms = Arc::downgrade(&room_mgr);
        let notifier = Arc::downgrade(&rooms_notifier);
        let hub = Arc::downgrade(&ws_hub);
        let _ = std::thread::Builder::new()
            .name("pylon-rooms-revoke-sweep".into())
            .spawn(move || loop {
                std::thread::sleep(crate::datastore::ROOM_REVOKE_SWEEP_INTERVAL);
                let (Some(rooms), Some(notifier), Some(hub)) =
                    (rooms.upgrade(), notifier.upgrade(), hub.upgrade())
                else {
                    break;
                };
                crate::datastore::sweep_revoked_room_members(&rooms, &hub, &*notifier);
            });
    }
    // Subscriber: inbound peer events → local hubs. Idempotent —
    // calling subscribe registers a handler; Noop never delivers, so
    // single-machine builds pay nothing for the call.
    crate::datastore::install_cluster_bus_subscriber(
        &cluster_bus,
        Arc::clone(&ws_hub),
        Arc::clone(&sse_hub),
        Arc::clone(&change_log),
        runtime.manifest().auth.user.clone(),
        Arc::clone(&shared_manifest),
        Some(Arc::clone(&reactive_registry)),
        Some(Arc::clone(&policy_engine)),
    );
    // All startup subscribers (shard host + datastore fanout) are now wired;
    // release any startup peer notifications buffered by PgBus in FIFO order.
    if let Some(pg) = &pg_cluster_bus {
        pg.start_draining();
    }
    // App-facing email: backs the function runner's ctx.email.send hook,
    // reading PYLON_EMAIL_* only (arbitrary recipient + body → must be the
    // customer's own provider). One identity across the FFI boundary into
    // the runner for cleaner logs + future request batching. Auth-flow
    // email (codes/reset/invites) is a SEPARATE channel built per-request
    // via EmailAdapter::for_auth() so a shared platform auth key never
    // backs app code's ctx.email.
    let fn_email_adapter = Arc::new(crate::datastore::EmailAdapter::from_env());
    // A test override (see `start_server_for_test_with_fn_ops`) supplies the
    // frontend dispatcher's FnOps directly, so skip spawning the Bun runner
    // pool — the integration test drives the real request loop (routing, CSRF
    // gate, form dispatch) without a live Bun process.
    let t_runner = std::time::Instant::now();
    let fn_ops_maybe = if fn_ops_override.is_some() {
        None
    } else {
        crate::datastore::try_spawn_functions(
            Arc::clone(&runtime),
            Arc::clone(&job_queue),
            Arc::clone(&fn_rate_limiter),
            Arc::clone(&change_log),
            fn_notifier,
            Arc::clone(&fn_email_adapter),
            Arc::clone(&plugin_reg),
            // Wire the caller-aware policy gate. Off-by-default
            // (gated by PYLON_STRICT_FN_POLICIES=1 inside the runner);
            // passing the engine here so the gate is reachable when
            // operators flip the env.
            Arc::clone(&policy_engine),
            // Backs ctx.rooms.broadcast — the same RoomManager the
            // /api/rooms routes and the WS push path use, so a
            // server-originated event reaches the identical subscribers.
            Arc::clone(&room_mgr),
            // Backs ctx.shards.create/stop/get/list.
            wasm_shards.clone(),
        )
    };
    if std::env::var("PYLON_DEV_TIMING").is_ok() {
        eprintln!(
            "[dev-timing] server runner_pool_ready {:.1}ms",
            t_runner.elapsed().as_secs_f64() * 1000.0
        );
    }

    // Trait-typed view of FnOps for request-loop paths that only need the
    // trait (the `/api/fn/:name` SSE fast path). Merges the test override —
    // which skips the Bun pool entirely — so integration tests can drive
    // those paths through the real request loop without a live Bun process.
    // Paths needing concrete `FnOpsImpl` members (pool health probes, cron
    // registration) keep using `fn_ops_maybe` directly.
    let fn_ops_dyn: Option<Arc<dyn pylon_router::FnOps>> = fn_ops_override.clone().or_else(|| {
        fn_ops_maybe
            .as_ref()
            .map(|f| Arc::clone(f) as Arc<dyn pylon_router::FnOps>)
    });

    // Data retention: an hourly sweep deletes rows past their entity's
    // `retention` period through the entity pipeline and records each
    // deletion in the audit log. Rules were validated at boot.
    let retention: Option<
        Arc<(
            crate::entity_writer::EntityWriter,
            Vec<crate::retention::RetentionRule>,
        )>,
    > = match crate::retention::rules_from_manifest(runtime.manifest()) {
        Ok(rules) if !rules.is_empty() => {
            let notifier: Arc<dyn pylon_router::ChangeNotifier> = Arc::new(
                WsSseNotifier::with_cluster_bus(
                    Arc::clone(&ws_hub),
                    Arc::clone(&sse_hub),
                    runtime.manifest().auth.user.clone(),
                    Arc::clone(&cluster_bus),
                )
                .with_reactive(Arc::clone(&reactive_registry))
                .with_policy(Arc::clone(&policy_engine)),
            );
            let writer = crate::entity_writer::EntityWriter::new(
                Arc::clone(&runtime),
                Arc::clone(&change_log),
                notifier,
                Arc::clone(&policy_engine),
                Arc::clone(&plugin_reg),
            );
            Some(Arc::new((writer, rules)))
        }
        Ok(_) => None,
        Err(e) => {
            tracing::error!("[retention] {}: {}", e.code, e.message);
            None
        }
    };
    if let Some(ret) = &retention {
        let ret = Arc::clone(ret);
        let audit_for_retention = Arc::clone(&audit);
        let _ = scheduler.schedule(
            "pylon.retention.sweep",
            "7 * * * *",
            Arc::new(move |_job| {
                let (writer, rules) = ret.as_ref();
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                match crate::retention::sweep(writer, &audit_for_retention, rules, now) {
                    Ok(report) => {
                        if report.deleted + report.failed > 0 {
                            tracing::info!(
                                "[retention] sweep: {} deleted, {} held, {} failed",
                                report.deleted,
                                report.held,
                                report.failed
                            );
                        }
                        JobResult::Success
                    }
                    Err(e) => JobResult::Failure(format!("{}: {}", e.code, e.message)),
                }
            }),
        );
    }

    // Shards call functions and write entity fields (issue #33). The host
    // holds the functions weakly: they hold the host for ctx.shards. Writes
    // take the entity API's pipeline, with the request loop's notifier.
    if let Some(host) = &wasm_shards {
        let notifier: Arc<dyn pylon_router::ChangeNotifier> = Arc::new(
            WsSseNotifier::with_cluster_bus(
                Arc::clone(&ws_hub),
                Arc::clone(&sse_hub),
                runtime.manifest().auth.user.clone(),
                Arc::clone(&cluster_bus),
            )
            .with_reactive(Arc::clone(&reactive_registry))
            .with_policy(Arc::clone(&policy_engine)),
        );
        host.attach_data(
            fn_ops_dyn.as_ref().map(Arc::downgrade),
            Arc::new(crate::entity_writer::EntityWriter::new(
                Arc::clone(&runtime),
                Arc::clone(&change_log),
                notifier,
                Arc::clone(&policy_engine),
                Arc::clone(&plugin_reg),
            )),
        );
    }

    // Reactive registry needs FnOps to invoke handlers for initial
    // run + re-run. Wire it now that fn_ops is built, then spawn the
    // re-runner thread. If functions aren't available (no functions/
    // dir, no Bun), reactive subscribes will fail at the FnOps lookup
    // — that's the correct behavior. The registry itself still works
    // for the rest of the codebase that holds an Arc.
    // `fn_ops_dyn` includes a test override, so reactive subscriptions run
    // through the same FnOps as `/api/fn`.
    if let Some(ref ops) = fn_ops_dyn {
        reactive_registry.set_fn_ops(Arc::clone(ops));
    }
    if let Some(ref ops) = fn_ops_maybe {
        // Register app-declared cron jobs (manifest.crons) now that functions
        // are loaded. The scheduler is already running (started above); adding
        // tasks to it is picked up on the next tick.
        crate::datastore::register_app_crons(&scheduler, ops, &runtime.manifest().crons);

        // Workflows declared in the app's workflows/ dir (reported in the
        // Bun runner's ready handshake): register each with the engine and
        // install the in-process executor — every slice dispatches through
        // the pool as the internal `__pylon_workflow_run` action, so step
        // code runs with a full ActionCtx. Before this the engine POSTed
        // to a default URL nothing served and TS workflows never executed.
        // `ctx.audit.*` and the post-commit flush of events a mutation
        // buffered write to the same store as auth events.
        ops.set_audit_store(Arc::clone(&audit));
        for runner in ops.pool.runners() {
            let store = Arc::clone(&audit);
            runner.set_audit_op_hook(Box::new(move |req, auth| {
                crate::app_audit::handle_op(&store, req, auth)
            }));
        }
        // `ctx.apiKeys.*`: keys for the app's own users, from server code,
        // in the same store the HTTP routes use.
        for runner in ops.pool.runners() {
            let store = Arc::clone(&api_keys);
            runner.set_api_key_op_hook(Box::new(move |req| {
                crate::app_api_keys::handle_op(&store, req)
            }));
        }
        // `ctx.auth.providerToken` / `ctx.auth.verifyOidcToken`: the
        // linked-account store the OAuth routes write, and this app's OIDC
        // provider (when it is one).
        for runner in ops.pool.runners() {
            let accounts = Arc::clone(&account_store);
            runner.set_auth_op_hook(Box::new(move |req, user_id| {
                crate::app_auth_ops::handle_op(&accounts, req, user_id)
            }));
        }

        let wf_infos = ops.workflow_infos();
        if !wf_infos.is_empty() {
            for info in &wf_infos {
                workflow_engine.register(crate::workflows::WorkflowDef {
                    name: info.name.clone(),
                    description: info.description.clone(),
                    file: "workflows/".to_string(),
                    max_retries: info.max_retries.unwrap_or(3),
                    step_timeout_secs: 600,
                });
            }
            tracing::info!(
                "[workflows] Registered {} workflow(s): {}",
                wf_infos.len(),
                wf_infos
                    .iter()
                    .map(|w| w.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            // ctx.workflows.start / sendEvent from app code. Installed on
            // EVERY pool runner (calls land on any of them). start()'s
            // kick enqueues the advance job, so the caller returns
            // immediately with the instance id.
            for runner in ops.pool.runners() {
                let we = Arc::clone(&workflow_engine);
                runner.set_workflow_op_hook(Box::new(move |req| {
                    crate::datastore::handle_workflow_op(&we, req)
                }));
            }

            let ops_for_wf: Arc<dyn pylon_router::FnOps> =
                Arc::clone(ops) as Arc<dyn pylon_router::FnOps>;
            workflow_engine.set_runner_hook(std::sync::Arc::new(move |request| {
                // System identity: __pylon_workflow_run is internal +
                // auth:"admin"; the workflow author's step code decides its
                // own data access (same trust model as scheduled jobs
                // enqueued by internal callers).
                let auth = pylon_functions::protocol::AuthInfo {
                    user_id: None,
                    is_admin: true,
                    tenant_id: None,
                    roles: Vec::new(),
                    is_guest: false,
                };
                ops_for_wf
                    .call(
                        "__pylon_workflow_run",
                        request.clone(),
                        auth,
                        None,
                        None,
                        None,
                    )
                    .map(|(value, _trace)| value)
                    .map_err(|e| format!("{}: {}", e.code, e.message))
            }));
        }
    }

    // Now that EVERY job handler is registered (built-in cleanup crons,
    // function handlers from `try_spawn_functions`, and app crons), start the
    // background workers and the scheduler. Doing this here — not at queue
    // construction — closes the boot race where a restored function job could
    // dead-letter against a not-yet-registered handler.
    //
    // PYLON_JOB_WORKERS sizes the pool (min 1, default 2). Two suits the
    // common app; a queue-heavy workload (agent runs fanning out LLM jobs)
    // raises it without recompiling.
    let job_workers = std::env::var("PYLON_JOB_WORKERS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, 64))
        .unwrap_or(2);
    let _worker_handles: Vec<_> = (0..job_workers)
        .map(|i| {
            let w = Worker::new(Arc::clone(&job_queue), &format!("worker-{i}"));
            w.start()
        })
        .collect();
    let _scheduler_handle = Arc::clone(&scheduler).start();

    reactive_registry.start_runner();

    // Dev mode flag. Gates a *lot* of permissive behavior: magic codes
    // appear in JSON responses, /studio is open without admin auth,
    // POST /api/auth/session can mint sessions for arbitrary user_ids,
    // OAuth callback accepts a caller-supplied email, CORS defaults to
    // `*`, etc. Defaulting to `true` meant a prod deploy that simply
    // forgot the env var was trivially compromisable — flip to safe-
    // by-default and let the CLI's `pylon dev` opt in explicitly.
    let is_dev = crate::dev_access::dev_mode_enabled();

    // CORS origin. Resolution order:
    //   1. PYLON_CORS_ORIGIN (comma-separated) — operator override.
    //   2. manifest.auth.trustedOrigins — unified declarative source
    //      that also feeds the CSRF + OAuth-redirect gates.
    //   3. Dev-mode default: empty. Loopback origins (`is_localhost_origin`)
    //      are trusted by every gate without being listed, and nothing
    //      else is. curl/Postman send no Origin and are unaffected.
    //   4. Prod with no manifest entries and no env: hard error.
    //
    // An explicit `*` (dev only) answers with a literal `*` and no
    // credentials. The request's Origin is never echoed for `*`: echoing
    // it with credentials would let any website read a signed-in
    // developer's data from their dev server.
    //
    // Wildcard + credentials is a spec violation some browsers
    // tolerate; we refuse it in prod because the server also accepts
    // `Authorization: Bearer …` so `*` would let any origin drive
    // bearer-auth APIs.
    let manifest_trusted_origins: Vec<String> = runtime.manifest().auth.trusted_origins.clone();
    let cors_origin_env = match std::env::var("PYLON_CORS_ORIGIN") {
        Ok(v) => Some(v),
        Err(_) => None,
    };
    let cors_allowlist: Vec<String> = if let Some(v) = cors_origin_env.as_deref() {
        v.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    } else if !manifest_trusted_origins.is_empty() {
        manifest_trusted_origins.clone()
    } else if is_dev {
        Vec::new()
    } else {
        return Err(
            "CORS gate has no trusted origins. Declare them in your manifest \
             (auth({trustedOrigins: [...]})) or set PYLON_CORS_ORIGIN. \
             PYLON_DEV_MODE=true relaxes this for local development."
                .into(),
        );
    };
    if !is_dev && cors_allowlist.iter().any(|o| o == "*") {
        return Err("CORS gate refuses wildcard `*` in production. \
            Declare explicit origins in manifest.auth.trustedOrigins, or \
            set PYLON_CORS_ORIGIN to a comma-separated list."
            .into());
    }
    if cors_allowlist.is_empty() && cors_origin_env.is_some() {
        return Err("CORS gate parsed an empty allowlist from PYLON_CORS_ORIGIN".into());
    }

    // File-storage env validation. Fail fast at boot if PYLON_FILES_PROVIDER
    // names a backend without its required companion vars — see
    // pylon_storage::files::validate_provider_env for the full contract.
    // Catching this here keeps deploys from booting with file uploads
    // that will silently 400 on every request.
    if let Err(msg) = pylon_storage::files::validate_provider_env() {
        return Err(msg);
    }
    // Validate each entry is a valid HTTP header value so per-request
    // header construction never panics on bad bytes.
    for origin in &cors_allowlist {
        if Header::from_bytes("Access-Control-Allow-Origin", origin.as_bytes().to_vec()).is_err() {
            return Err(format!(
                "PYLON_CORS_ORIGIN entry {origin:?} contains bytes that are not a valid HTTP header value"
            ));
        }
    }
    // Browsers forbid combining `Access-Control-Allow-Origin: *` with
    // `Access-Control-Allow-Credentials: true`. Cookie-based auth needs
    // credentials, so we only emit credentials when the allowlist
    // doesn't include `*` (which would force the wildcard-no-credentials
    // path).
    let allow_credentials = !cors_allowlist.iter().any(|o| o == "*");
    let cors_allowlist = Arc::new(cors_allowlist);

    // Admin token: read once at startup, not per-request.
    let admin_token: Option<String> = std::env::var("PYLON_ADMIN_TOKEN").ok();

    // Trusted proxy hops for resolving the real client IP behind a
    // reverse proxy (Fly LB, nginx, CloudFront, etc.). Default 0 =
    // ignore X-Forwarded-For and use the socket peer (safe-by-default;
    // an unconfigured prod deploy can't be tricked into trusting
    // attacker-supplied XFF). Set to N when there are exactly N
    // trusted proxies in front of Pylon — the resolver takes the
    // Nth-from-the-right address in XFF, which is the IP the closest
    // trusted proxy actually saw the request from. Without this, every
    // unauth caller behind the proxy shares one rate-limit bucket.
    let trust_proxy_hops: usize = trust_proxy_hops_from_env();
    if let Some(warning) = client_ip_source_warning(is_dev, trust_proxy_hops, client_ip_headers()) {
        tracing::warn!("{warning}");
    }

    // Session cookie config — built once. Cookie name defaults to
    // `${app_name}_session` so multiple Pylon apps on the same parent
    // domain don't clobber each other's cookies. Browsers receive an
    // HttpOnly+Secure+SameSite=Lax cookie by default; the same opaque
    // session token continues to work via `Authorization: Bearer …`
    // for CLI / mobile / server-to-server callers.
    let cookie_config = Arc::new({
        let app_name = runtime.manifest().name.as_str();
        pylon_auth::CookieConfig::from_env(&pylon_auth::CookieConfig::default_name_for(app_name))
    });

    // CSRF protection. Enforced inline at the HTTP layer because the
    // plugin trait's `on_request` hook doesn't see request headers.
    // For state-changing methods (POST/PATCH/PUT/DELETE) we check
    // Origin, then Referer, against the allowlist.
    //
    // Allowlist resolution (same shape as CORS / OAuth redirect — the
    // three gates share a single declarative source):
    //   1. PYLON_CSRF_ORIGINS (comma-separated) — per-gate override.
    //   2. manifest.auth.trustedOrigins ∪ CORS allowlist (every
    //      origin allowed for fetch is also allowed to drive a
    //      cross-origin POST).
    //   3. Dev uses the same list. Loopback origins are trusted by the
    //      plugin regardless of the list (see CsrfPlugin::is_allowed_origin),
    //      and dev also accepts same-origin requests (Origin matches Host),
    //      so a page opened by LAN address can post to its own server.
    let csrf_origins: Vec<String> = match std::env::var("PYLON_CSRF_ORIGINS") {
        Ok(v) => v
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        Err(_) => {
            let mut merged: Vec<String> = cors_allowlist
                .iter()
                .filter(|o| o.as_str() != "*")
                .cloned()
                .collect();
            for m in &manifest_trusted_origins {
                if !m.is_empty() && !merged.contains(m) {
                    merged.push(m.clone());
                }
            }
            merged
        }
    };
    let csrf = Arc::new(pylon_plugin::builtin::csrf::CsrfPlugin::new(csrf_origins));

    // Trusted origins for OAuth `?callback=` / `?error_callback=`
    // redirect URLs. Required if any OAuth provider is configured —
    // an unconfigured list with a configured provider means every
    // sign-in attempt 403s with UNTRUSTED_REDIRECT, which is
    // operator-visible and recoverable. We don't auto-derive from
    // PYLON_CORS_ORIGIN: the CORS origin is the API caller's origin,
    // which may differ from the dashboard's (e.g. dashboard at
    // /dashboard, API at api.example.com). Better-auth's `trustedOrigins`
    // is the model here — explicit allowlist, no implicit trust.
    // Manifest-declared trusted origins (from auth({trustedOrigins:
    // [...]}) in app.ts) get merged with the env list. Manifest is
    // the type-safe declarative source; env is the operator override
    // for ops-only deploys. Loopback origins are always auto-trusted
    // by `validate_trusted_redirect` regardless of this list, so a
    // fresh `pylon dev` completes OAuth without any config.
    let trusted_origins_env: Vec<String> = std::env::var("PYLON_TRUSTED_ORIGINS")
        .map(|v| {
            v.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut combined: Vec<String> = trusted_origins_env;
    for m in &manifest_trusted_origins {
        if !m.is_empty() && !combined.contains(m) {
            combined.push(m.clone());
        }
    }
    // The app's own public origin (PYLON_PUBLIC_URL) is always trusted:
    // it's the origin this server advertises for its OAuth callbacks and
    // email links, so redirecting the user back to it can't be an open
    // redirect. Without this, a deploy that gains a custom domain (Pylon
    // Cloud rewrites PYLON_PUBLIC_URL when one goes ready) 403s
    // UNTRUSTED_REDIRECT on absolute callbacks to its own site unless the
    // operator also hand-maintains PYLON_TRUSTED_ORIGINS.
    if let Ok(public) = std::env::var("PYLON_PUBLIC_URL") {
        if let Some(origin) = pylon_auth::http_origin_of(&public) {
            if !combined.contains(&origin) {
                combined.push(origin);
            }
        }
    }
    // A scheme-less entry ("app.example.com") never matches anything —
    // the matcher requires a parseable scheme://host[:port]. Warn at boot
    // instead of letting the operator debug a gate that silently rejects
    // every sign-in.
    for o in &combined {
        if !pylon_auth::is_valid_trusted_origin(o) {
            tracing::warn!(
                "[auth] trusted origin {o:?} is not a valid scheme://host[:port] origin \
                 and will never match — did you mean \"https://{o}\"?"
            );
        }
    }
    let trusted_origins = Arc::new(combined);

    // Start WebSocket server on port+1.
    //
    // The snapshot fetcher gives the WS reader a way to ship the current
    // CRDT snapshot to a client the instant it subscribes — without it
    // the new tab would have to wait for the next write before catching
    // up to the converged state. Encodes into the same length-prefixed
    // wire frame as the broadcast path so the client decoder is shared.
    //
    // Authz is enforced HERE, not at the WS layer: the closure runs the
    // row through `check_entity_read` against the caller's auth ctx and
    // returns None on deny. The caller (handle_crdt_control) treats
    // None as "don't subscribe" — so a denied client can't sit on a
    // subscription waiting for a future write to leak state.
    // Build the CRDT snapshot-fetcher closure once and share it with
    // both WebSocket entry points: the dedicated `:4322` listener AND
    // the HTTP-multiplexed `/api/sync/ws` route on the main port. The
    // closure does the policy + storage round-trip when a client sends
    // `crdt-subscribe` so a denied client can't sit on a subscription
    // waiting for a future write to leak state.
    let snapshot_fetcher: crate::ws::SnapshotFetcher = {
        let runtime_for_fetcher = Arc::clone(&runtime);
        let pe_for_fetcher = Arc::clone(&policy_engine);
        let auth_user_for_fetcher = runtime.manifest().auth.user.clone();
        Arc::new(move |auth_ctx, entity, row_id| {
            use pylon_http::DataStore;
            // Framework entities have no policies of their own; the entity
            // routes refuse them to everyone but admins, and so does this.
            if entity.starts_with('_') && !auth_ctx.is_admin {
                return None;
            }
            // Raw snapshots include document history. Entity-level denial
            // also protects documents stored before a field became private.
            if runtime_for_fetcher.has_private_crdt_history(entity)
                || !pylon_router::supports_crdt_replication(
                    runtime_for_fetcher.manifest(),
                    &auth_user_for_fetcher,
                    entity,
                )
            {
                return None;
            }
            // Fetch the row first so the policy engine can evaluate
            // row-level predicates (`data.authorId == auth.userId`
            // etc). Missing row → deny silently; the client just
            // never gets a frame and can't probe existence.
            let row = match runtime_for_fetcher.get_by_id(entity, row_id) {
                Ok(Some(v)) => v,
                _ => return None,
            };
            if !matches!(
                pe_for_fetcher.check_entity_read(entity, auth_ctx, Some(&row)),
                pylon_policy::PolicyResult::Allowed
            ) {
                return None;
            }
            let snap = match runtime_for_fetcher.crdt_snapshot(entity, row_id) {
                Ok(Some(bytes)) => bytes,
                _ => return None,
            };
            pylon_router::encode_crdt_frame(
                pylon_router::CRDT_FRAME_SNAPSHOT,
                entity,
                row_id,
                &snap,
            )
            .ok()
        })
    };
    // Build a shared WS auth bundle so the WS handshake resolves
    // bearer tokens the same way HTTP does — admin token, API key,
    // JWT, session. Pre-v0.3.72 the WS path only validated session
    // tokens, leaving admin/API-key/JWT bearers silently broken on
    // WS. Caught in the 2026-05-10 codex pass-3 audit (P3).
    // Second half of WS identity resolution, mirroring what the HTTP
    // handler does right after `resolve_bearer_token` (see the
    // `lift_admin` / `enrich_active_org_role` block in the request
    // path). The WS handshake resolved the bearer but stopped there, so
    // sockets carried an EMPTY `roles` vec and any read policy calling
    // `auth.hasAnyRole(...)` denied every broadcast to that client —
    // invisible in practice, because unfiltered presence frames kept
    // flowing on the same socket. Same closure is reused when a client's
    // active org changes (`hub.set_auth_enricher`), since roles are
    // per-active-org.
    let ws_enrich: crate::ws::AuthEnricher = {
        let rt = Arc::clone(&runtime);
        let accounts = Arc::clone(&account_store);
        let orgs_for_ws = Arc::clone(&orgs);
        Arc::new(move |ctx: &mut pylon_auth::AuthContext| {
            // The resolver already made an operator session no one on the
            // app's surface; this keeps a re-enriched identity the same.
            drop_operator_identity(&accounts, ctx);
            lift_admin(&rt, ctx);
            pylon_auth::org::enrich_active_org_role(&orgs_for_ws, ctx);
        })
    };
    ws_hub.set_auth_enricher(Arc::clone(&ws_enrich));
    // The one resolver every transport uses: HTTP, both sync WebSockets, the
    // SSE port, and shard connections (see `crate::request_auth`).
    let ws_auth = Arc::new(crate::request_auth::AuthResolver {
        enrich: Some(Arc::clone(&ws_enrich)),
        sessions: Arc::clone(&session_store),
        api_keys: Arc::clone(&api_keys),
        admin_token: admin_token.clone(),
        jwt_secret: jwt_secret().cloned(),
        jwt_issuer: jwt_issuer().cloned(),
        accounts: Some(Arc::clone(&account_store)),
    });
    // A WebSocket keeps the identity it authenticated with. When a session
    // ends (sign-out, revocation, password change, refresh, expiry), the
    // connections that used it are ended and their reactive subscriptions
    // dropped; the client reconnects with the token it holds now. The
    // periodic pass also catches credentials no session event reports: an
    // expired JWT, a revoked API key.
    ws_hub.set_auth_resolver(Arc::clone(&ws_auth));
    {
        let hub = Arc::downgrade(&ws_hub);
        let reactive = Arc::downgrade(&reactive_registry);
        session_store.on_session_end(Arc::new(move |user_ids: &[String]| {
            let Some(hub) = hub.upgrade() else {
                return;
            };
            let ended = hub.revalidate_users(user_ids);
            if let Some(reactive) = reactive.upgrade() {
                for id in ended {
                    reactive.disconnect_client(id);
                }
            }
        }));
    }
    {
        let hub = Arc::downgrade(&ws_hub);
        let reactive = Arc::downgrade(&reactive_registry);
        let sessions = Arc::downgrade(&session_store);
        let _ = std::thread::Builder::new()
            .name("pylon-ws-revalidate".into())
            .stack_size(128 * 1024)
            .spawn(move || loop {
                std::thread::sleep(WS_REVALIDATE_INTERVAL);
                // Expired sessions end here; the listener above ends
                // their connections.
                match sessions.upgrade() {
                    Some(sessions) => {
                        sessions.sweep_expired();
                    }
                    None => return,
                }
                let Some(hub) = hub.upgrade() else {
                    return;
                };
                let ended = hub.revalidate_all_clients();
                if let Some(reactive) = reactive.upgrade() {
                    for id in ended {
                        reactive.disconnect_client(id);
                    }
                }
            });
    }
    {
        let hub = Arc::clone(&ws_hub);
        let auth = Arc::clone(&ws_auth);
        let fetcher = snapshot_fetcher.clone();
        let reactive = Arc::clone(&reactive_registry);
        let rooms_bridge = Arc::clone(&rooms_bridge);
        let scope = listen_scope.clone();
        std::thread::spawn(move || {
            crate::ws::start_ws_server(
                hub,
                auth,
                ws_port,
                Some(fetcher),
                Some(reactive),
                Some(rooms_bridge),
                &scope,
            );
        });
    }

    // Start SSE server on port+2 unless explicitly disabled.
    //
    // SECURITY NOTE: the dedicated SSE port currently has NO
    // authentication and NO per-client tenant filtering — every
    // connected client receives every change event from every
    // tenant, including row data. The 2026-05-10 codex pass-3
    // audit flagged this as P0 for any operator who exposes the
    // port to untrusted networks. Pylon Cloud does NOT expose it
    // (only port+1 for WS is bound externally), so the cloud
    // surface is unaffected. Per-client filter + auth gate is
    // landing in v0.3.72.
    //
    // Stop-gap mitigations shipped today:
    // - PYLON_SSE_PORT_DISABLE=1 — disables the listener entirely.
    //   Use this if you don't need the SSE fallback transport
    //   (Pylon Cloud, deployments behind a private network, etc.).
    // - Loud boot-time warning when the port is bound in
    //   non-dev mode without an explicit "I-accept-the-leak" opt-in.
    let sse_disabled = std::env::var("PYLON_SSE_PORT_DISABLE")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if !sse_disabled {
        let in_prod_for_sse = !crate::dev_access::dev_mode_enabled();
        let acknowledged = std::env::var("PYLON_SSE_PORT_ACKNOWLEDGE_UNAUTH")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        // The dedicated SSE port authenticates every connection (401 for
        // anonymous callers in prod) and per-client policy-filters every change
        // event — see `sse::handle_sse_connection`. The ONLY way it serves
        // anonymous clients is when the operator sets
        // PYLON_SSE_PORT_ACKNOWLEDGE_UNAUTH=1, which DISABLES the auth gate. So
        // warn loudly in THAT (and only that) case.
        if sse_unauth_warning_warranted(in_prod_for_sse, acknowledged) {
            tracing::warn!(
                "[sse] PYLON_SSE_PORT_ACKNOWLEDGE_UNAUTH=1 — the dedicated SSE port \
                 :{sse_port} accepts UNAUTHENTICATED clients (the per-connection auth gate \
                 is disabled). Authenticated clients are still per-client policy-filtered, \
                 but anonymous clients receive every change event your read policies expose \
                 to anonymous callers. Unset the flag to require auth, or set \
                 PYLON_SSE_PORT_DISABLE=1 if you don't use this port (most deploys don't)."
            );
        }
        let hub = Arc::clone(&sse_hub);
        let auth = Arc::clone(&ws_auth);
        let cookie_name = cookie_config.name.clone();
        let cookie_trust = sse_cookie_trust(Arc::clone(&cors_allowlist));
        let scope = listen_scope.clone();
        std::thread::spawn(move || {
            crate::sse::start_sse_server(hub, auth, cookie_name, cookie_trust, sse_port, &scope);
        });
    } else {
        tracing::info!("[sse] Dedicated SSE port :{sse_port} disabled by PYLON_SSE_PORT_DISABLE=1");
    }

    // Start shard WebSocket server on port+3 when a registry is provided.
    let shard_ws_port = port + 3;
    if let Some(reg) = shard_registry.clone() {
        let auth = Arc::clone(&ws_auth);
        let scope = listen_scope.clone();
        std::thread::spawn(move || {
            crate::shard_ws::start_shard_ws_server(reg, auth, shard_ws_port, &scope);
        });
    }
    // Shard connections over WebTransport (UDP), when configured.
    if let (Some(reg), Some(wt)) = (
        shard_registry.clone(),
        crate::shard_wt::WebTransportConfig::from_env(),
    ) {
        if let Err(e) = crate::shard_wt::start(wt, reg, Arc::clone(&ws_auth)) {
            tracing::warn!("[shard-wt] WebTransport did not start: {e}");
        }
    }

    // Every backend that bootstraps tables has run by now — release the
    // cluster boot-DDL lock so a peer machine's boot can proceed.
    // No-op on SQLite (never acquired).
    crate::pg_boot_guard::release();

    // Remove CRDT snapshots nothing reads (see Runtime::prune_crdt_snapshots).
    // Once per boot, off the request path, after boot settles. Opt out with
    // PYLON_CRDT_PRUNE=0.
    let prune_enabled = std::env::var("PYLON_CRDT_PRUNE")
        .map(|v| v.trim() != "0")
        .unwrap_or(true);
    if prune_enabled && !runtime.is_in_memory() {
        let rt = Arc::clone(&runtime);
        let _ = std::thread::Builder::new()
            .name("pylon-crdt-prune".into())
            .spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(30));
                match rt.prune_crdt_snapshots(5_000, std::time::Duration::from_millis(50)) {
                    Ok(report) if report.deleted > 0 => tracing::info!(
                        deleted = report.deleted,
                        by_entity = ?report.by_entity,
                        "[crdt] pruned unused CRDT snapshots"
                    ),
                    Ok(_) => {}
                    Err(e) => tracing::warn!("[crdt] snapshot prune failed: {}", e.message),
                }
            });
    }

    // Stored results of idempotent calls (see crate::fn_calls) older than
    // fn_calls::KEEP_MS: deleted once an hour.
    {
        let rt = Arc::clone(&runtime);
        let _ = std::thread::Builder::new()
            .name("pylon-fn-calls-prune".into())
            .spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
                if let Err(e) = crate::fn_calls::prune(&rt) {
                    tracing::warn!("[fn-calls] prune failed: {e}");
                }
            });
    }

    tracing::info!("pylon dev server listening on http://localhost:{port}");
    tracing::info!("  WebSocket: ws://localhost:{ws_port}");
    tracing::info!("  Studio: http://localhost:{port}/studio");
    tracing::info!("  API:    http://localhost:{port}/api/entities/<entity>");
    tracing::info!("  Auth:   http://localhost:{port}/api/auth/session");

    // Per-request bounded concurrency. Each request now runs on its own
    // worker thread (commit follow-up of refactor 326064ff) so a slow fn
    // call can't starve /health, /metrics, or other in-flight requests.
    // The limiter caps total in-flight + per-IP so a flood of slow
    // requests can't OOM the box.
    let dispatch_limiter = DispatchLimiter::new();
    let stream_limiter = StreamLimiter::new(dispatch_limiter.global_cap);
    tracing::info!(
        "  HTTP cap: dispatch={} per_ip={}, stream={} per_ip={}",
        dispatch_limiter.global_cap,
        std::env::var("PYLON_HTTP_PER_IP_MAX")
            .ok()
            .unwrap_or_else(|| "64".to_string()),
        stream_limiter.global_cap,
        std::env::var("PYLON_STREAM_PER_IP_MAX")
            .ok()
            .unwrap_or_else(|| "16".to_string()),
    );

    // Resolve the unified full-stack server's frontend config. When the
    // project has a built `web/dist/` (or `PYLON_FRONTEND_DEV_PROXY` is
    // set for dev), non-API GETs serve the SPA on the same port. When
    // neither is configured the runtime stays API-only — backwards
    // compatible with deployments that haven't added a frontend yet.
    let frontend_config = {
        let app_dir = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        // Collect SSR routes (mode == "ssr") into a shared list so the
        // frontend dispatcher can match them on every GET. Wire fn_ops
        // through too — the SSR branch calls render_route on it.
        // Empty list + None fn_ops are both no-ops in try_handle, so
        // projects without SSR routes pay nothing.
        let ssr_routes: Vec<pylon_kernel::ManifestRoute> = shared_manifest
            .routes
            .iter()
            .filter(|r| r.mode == "ssr")
            .cloned()
            .collect();
        let fn_ops_arc: Option<Arc<dyn pylon_router::FnOps>> =
            fn_ops_override.clone().or_else(|| {
                fn_ops_maybe
                    .as_ref()
                    .map(|f| Arc::clone(f) as Arc<dyn pylon_router::FnOps>)
            });
        Arc::new(
            crate::frontend::FrontendConfig::from_env(&app_dir)
                .with_ssr(Arc::new(ssr_routes), fn_ops_arc)
                .with_session(Arc::clone(&session_store), Arc::clone(&cookie_config))
                .with_orgs(Arc::clone(&orgs))
                .with_runtime(Arc::clone(&runtime))
                .with_accounts(Arc::clone(&account_store))
                .with_offline(shared_manifest.offline.clone().map(Arc::new)),
        )
    };
    if frontend_config.is_active() {
        if let Some(dir) = frontend_config.dir.as_deref() {
            tracing::info!("  Frontend: serving from {}", dir.display());
        }
        if let Some(proxy) = frontend_config.dev_proxy.as_deref() {
            tracing::info!("  Frontend: proxying to {proxy}");
        }
    }

    // Warm the SSR client (hydration) bundle off the request path. It is
    // otherwise built lazily on the first request that needs it — a cold
    // `Bun.build` that, on a fresh artifact deploy, runs against an empty
    // `.pylon/client-build/`. That cold build racing the request timeout was a
    // contributing factor in a production first-paint outage. Building it now,
    // during boot, means the first real user request finds a ready manifest.
    // Fire-and-forget on a dedicated thread so boot isn't blocked; a failure is
    // logged and harmless because the lazy first-request path is still the
    // fallback. Only when the project actually has SSR routes + a functions
    // backend wired — API-only and legacy `web/dist` apps skip it.
    // Dev only: register the in-place reload context so a source edit can
    // respawn the function runners (and, for an SSR app, rebuild the client
    // bundle) instead of re-exec'ing `pylon dev`. Registered for every app
    // with a functions backend, not only SSR apps — an API-only app reloads
    // its functions the same way; it just has no client bundle to rebuild.
    if is_dev {
        if let Some(fn_ops_dev) = frontend_config.fn_ops.clone() {
            let app_dir = if frontend_config.ssr_routes.is_empty() {
                None
            } else {
                Some(crate::frontend::derive_app_dir(&frontend_config.ssr_routes))
            };
            crate::frontend::set_dev_rebuild_ctx(fn_ops_dev, app_dir);
        }
    }

    if !frontend_config.ssr_routes.is_empty() {
        // #277 Stage 2: drop on-disk ISR entries from previous deploys so a new
        // build never serves a prior build's HTML (cache is build-id-namespaced;
        // this reclaims the stale namespaces' disk). Cheap, synchronous, safe.
        crate::ssr_cache::wipe_stale_namespaces();
        if let Some(fn_ops_warm) = frontend_config.fn_ops.clone() {
            // The route dir the manifest was built with (`app`, or a
            // subdir like `web/app` for a namespaced full-stack app). The
            // client bundler must walk the SAME dir or it finds no routes
            // and ships no hydration bundle.
            let warm_app_dir = crate::frontend::derive_app_dir(&frontend_config.ssr_routes);
            // Render a page on every runner before `/health/ready` says yes,
            // so a deploy sends no traffic to a cold renderer. Set before the
            // listener takes a request.
            let warm_budget = crate::frontend::ssr_warm_budget();
            let warm_pages = !warm_budget.is_zero();
            if warm_pages {
                crate::frontend::begin_ssr_warm(warm_budget);
            }
            let warm_routes = frontend_config.ssr_routes.clone();
            let _ = std::thread::Builder::new()
                .name("ssr-bundle-warm".into())
                .spawn(move || {
                    let started = std::time::Instant::now();
                    // Populates the asset route's outdir cache + writes the
                    // manifest, so neither the first asset request nor the
                    // first render re-triggers the build (see warm_client_bundle).
                    match crate::frontend::warm_client_bundle(&fn_ops_warm, &warm_app_dir) {
                        Ok(()) => tracing::info!(
                            "  SSR client bundle warmed in {:?}",
                            started.elapsed()
                        ),
                        Err(e) => tracing::warn!(
                            "SSR client bundle warm failed (will build lazily on first request): {e}"
                        ),
                    }
                    if warm_pages {
                        crate::frontend::warm_ssr(&fn_ops_warm, &warm_routes);
                    }
                });
        }
    }

    let file_ops = Arc::new(LocalFileOps::new_default());

    // Use recv() in a loop instead of incoming_requests() so we can share
    // the Arc<Server> with the shutdown path (incoming_requests borrows &self
    // which prevents moving the Arc into another thread).
    //
    // When a shutdown starts, the listener closes: new connections are
    // refused, so a proxy sends them to another instance or retries. The loop
    // still serves requests already accepted and requests on open keep-alive
    // connections, until none arrives for CLOSING_QUIET or PYLON_DRAIN_SECS
    // passes.
    const CLOSING_QUIET: std::time::Duration = std::time::Duration::from_millis(500);
    let mut closing_since: Option<Instant> = None;
    loop {
        if closing_since.is_none() && SHUTDOWN.load(Ordering::Relaxed) {
            server.close_listeners();
            closing_since = Some(Instant::now());
        }

        let mut request = if let Some(since) = closing_since {
            // One PYLON_DRAIN_SECS deadline covers this phase and the drain
            // below, which counts from the same start.
            let left = drain_timeout().saturating_sub(since.elapsed());
            if left.is_zero() {
                break;
            }
            let wait = left.min(CLOSING_QUIET);
            let waiting = Instant::now();
            match server.recv_timeout(wait) {
                Ok(Some(rq)) => rq,
                // recv_timeout also returns None at once for a wake-up marker
                // that request_shutdown queued; requests may sit behind it.
                Ok(None) if waiting.elapsed() < wait => continue,
                _ => break,
            }
        } else {
            match server.recv() {
                Ok(rq) => rq,
                Err(_) => {
                    // recv() errors on either an intentional `unblock()`
                    // (shutdown) or tiny_http giving up its accept loop and
                    // dropping the listener after ~64 consecutive accept
                    // errors (an EINVAL / connection-reset storm on the `[::]`
                    // dual-stack socket). The former: start closing. The
                    // latter: rebuild the listener so the server keeps serving
                    // instead of silently going dark.
                    if SHUTDOWN.load(Ordering::Relaxed) {
                        continue;
                    }
                    // None: a shutdown was requested mid-rebuild.
                    if let Some(new_server) = rebuild_with_retry(port, &listen_scope) {
                        set_server_handle(&new_server);
                        server = new_server;
                    }
                    continue;
                }
            }
        };

        // Acquire a dispatch slot BEFORE spawning the worker. If the global
        // cap or per-IP cap is hit, respond 503 with Retry-After: 1
        // immediately on the dispatch thread — spawning would have
        // produced the same response after thread setup overhead.
        // Pre-acquisition: read client IP once so it can flow into BOTH the
        // dispatch-limiter (here) and the stream-limiter (later, inside the
        // closure). Bound name `dispatch_peer_ip` avoids conflict with the
        // body's per-request `peer_ip` String AND the access-log
        // `request_peer_ip` String — both pre-existing — we just need the
        // parsed IpAddr for the limiters.
        // A request another machine forwarded for a shard it does not run
        // carries the client's IP, signed (see shard_route).
        let shard_forwarded_ip = crate::shard_route::forwarded_client_ip(
            &request,
            wasm_shards.as_ref().and_then(|h| h.machine_id()),
        );
        let dispatch_peer_ip_str = shard_forwarded_ip
            .clone()
            .unwrap_or_else(|| resolve_client_ip(&request, trust_proxy_hops));
        let dispatch_peer_ip: std::net::IpAddr = dispatch_peer_ip_str
            .parse()
            .unwrap_or_else(|_| std::net::IpAddr::V4(std::net::Ipv4Addr::new(0, 0, 0, 0)));
        let limiter_guards = match dispatch_limiter.acquire(dispatch_peer_ip) {
            Some(g) => g,
            None => {
                let body = json_error(
                    "OVERLOADED",
                    "Server is at its per-IP or global concurrency cap. Retry shortly.",
                );
                let response = with_security_headers(
                    Response::from_string(&body)
                        .with_status_code(503u16)
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        )
                        .with_header(Header::from_bytes("Retry-After", "1").unwrap()),
                );
                let method_str = request.method().as_str().to_string();
                let _ = request.respond(response);
                metrics.record_request(&method_str, 503);
                continue;
            }
        };

        // Shadow-rebind every outer Arc<T>/Vec/etc. used by the request
        // handler so the `move ||` closure below captures the local
        // shadows (one fresh Arc::clone per iteration) rather than the
        // outer originals (which the next loop iteration still needs).
        // The existing per-iteration aliases (rt, ss, pe …) stay so the
        // body's existing references compile unchanged.
        let file_ops = Arc::clone(&file_ops);
        let runtime = Arc::clone(&runtime);
        let session_store = Arc::clone(&session_store);
        let policy_engine = Arc::clone(&policy_engine);
        let change_log = Arc::clone(&change_log);
        let ws_hub = Arc::clone(&ws_hub);
        let sse_hub = Arc::clone(&sse_hub);
        let cluster_bus = Arc::clone(&cluster_bus);
        let reactive_registry = Arc::clone(&reactive_registry);
        let shared_manifest = Arc::clone(&shared_manifest);
        let magic_codes = Arc::clone(&magic_codes);
        let plugin_reg = Arc::clone(&plugin_reg);
        let room_mgr = Arc::clone(&room_mgr);
        let rooms_bridge = Arc::clone(&rooms_bridge);
        let metrics = Arc::clone(&metrics);
        let oauth_state = Arc::clone(&oauth_state);
        let session_handoff = Arc::clone(&session_handoff);
        let account_store = Arc::clone(&account_store);
        let api_keys = Arc::clone(&api_keys);
        let orgs = Arc::clone(&orgs);
        let org_resync = org_resync.clone();
        let siwe = Arc::clone(&siwe);
        let phone_codes = Arc::clone(&phone_codes);
        let passkeys = Arc::clone(&passkeys);
        let verification = Arc::clone(&verification);
        let audit = Arc::clone(&audit);
        let retention = retention.clone();
        let trusted_devices = Arc::clone(&trusted_devices);
        let org_sso = Arc::clone(&org_sso);
        let saml = Arc::clone(&saml);
        let trusted_origins = Arc::clone(&trusted_origins);
        let cache = Arc::clone(&cache);
        let pubsub_broker = Arc::clone(&pubsub_broker);
        let job_queue = Arc::clone(&job_queue);
        let scheduler = Arc::clone(&scheduler);
        let workflow_engine = Arc::clone(&workflow_engine);
        let fn_ops_maybe = fn_ops_maybe.clone();
        let fn_ops_dyn = fn_ops_dyn.clone();
        let shard_registry = shard_registry.clone();
        let wasm_shards = wasm_shards.clone();
        let cors_allowlist = cors_allowlist.clone();
        let cookie_config = Arc::clone(&cookie_config);
        let ws_auth = Arc::clone(&ws_auth);
        let snapshot_fetcher = snapshot_fetcher.clone();
        let admin_token = admin_token.clone();
        let rate_limiter = Arc::clone(&rate_limiter);
        let csrf = Arc::clone(&csrf);
        let ai_rate_limiter = Arc::clone(&ai_rate_limiter);
        let llm_client_route = llm_client_route.clone();
        let stream_limiter = Arc::clone(&stream_limiter);
        let stream_hub = Arc::clone(&stream_hub);
        let frontend_config = Arc::clone(&frontend_config);

        // Per-request handler thread. Each request runs on its own worker;
        // a slow fn call here can't block /health or other requests.
        // `limiter_guards` is moved into the worker so the global +
        // per-IP slots stay reserved for the request's lifetime and
        // release when the worker thread exits.
        //
        // The stack is the std default (2 MiB). Only touched pages use
        // memory. Request paths make outbound TLS calls (the HIBP password
        // check, OAuth token exchange, webhooks), and a TLS handshake in a
        // debug build overflows 512 KiB.
        let _ = std::thread::Builder::new()
            .name("pylon-http-worker".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                // Hold the slots for the worker's lifetime.
                let _limiter_guards = limiter_guards;
                // Re-bind `request` as mut so the SPA hand-back path
                // (`request = returned;`) compiles — `move` capture
                // doesn't carry the outer `let mut`.
                let mut request = request;

        let rt = Arc::clone(&runtime);
        let ss = Arc::clone(&session_store);
        let pe = Arc::clone(&policy_engine);
        let cl = Arc::clone(&change_log);
        let wh = Arc::clone(&ws_hub);
        let sh = Arc::clone(&sse_hub);
        let cb = Arc::clone(&cluster_bus);
        let rr = Arc::clone(&reactive_registry);
        let sm = Arc::clone(&shared_manifest);
        let mc = Arc::clone(&magic_codes);
        let pr = Arc::clone(&plugin_reg);
        let rm = Arc::clone(&room_mgr);
        let rbr = Arc::clone(&rooms_bridge);
        let mt = Arc::clone(&metrics);
        let os = Arc::clone(&oauth_state);
        let sho = Arc::clone(&session_handoff);
        let acc = Arc::clone(&account_store);
        let ak = Arc::clone(&api_keys);
        let og = Arc::clone(&orgs);
        let ors = org_resync.clone();
        let sw = Arc::clone(&siwe);
        let pcd = Arc::clone(&phone_codes);
        let pks = Arc::clone(&passkeys);
        let vrf = Arc::clone(&verification);
        let aud = Arc::clone(&audit);
        let td = Arc::clone(&trusted_devices);
        let osso = Arc::clone(&org_sso);
        let sml = Arc::clone(&saml);
        let trusted_origins_ref = Arc::clone(&trusted_origins);
        let ca = Arc::clone(&cache);
        let ps = Arc::clone(&pubsub_broker);
        let jq = Arc::clone(&job_queue);
        let sc = Arc::clone(&scheduler);
        let we = Arc::clone(&workflow_engine);
        let fn_ops_ref = fn_ops_maybe.clone();
        let shards_ref = shard_registry.clone();
        let wasm_host_ref = wasm_shards.clone();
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
        let cookie_config = Arc::clone(&cookie_config);
        // Credentials can ride only when the response Origin is a
        // concrete value, never literal "*". The boot-time
        // `allow_credentials` flag captured "no `*` in the static
        // allowlist"; with the dev-mode origin reflection above we also
        // need to allow credentials whenever the per-request resolved
        // `cors_origin` isn't `*`.
        let allow_credentials = allow_credentials || cors_origin != "*";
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
            tracing::info!("→ {} {} from {}", method.as_str(), crate::metrics::request_log_path(&url), request_peer_ip);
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
                    .any(|h| h.field.as_str().as_str().eq_ignore_ascii_case(STUDIO_HEADER)),
            ));
        }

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
                h.field.equiv("Upgrade")
                    && h.value.as_str().eq_ignore_ascii_case("websocket")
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
                                Header::from_bytes("Location", target.as_bytes().to_vec())
                                    .unwrap(),
                            ),
                    );
                    let _ = request.respond(response);
                    mt.record_request(method.as_str(), 308);
                    return;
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
            let reply_json = |request: tiny_http::Request, status: u16, body: String| {
                let _ = request.respond(
                    Response::from_string(body)
                        .with_status_code(status)
                        .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
                );
            };
            let Some(host) = wasm_host_ref.clone() else {
                reply_json(request, 404, json_error("NOT_FOUND", "no shard host"));
                return;
            };
            let signature = request
                .headers()
                .iter()
                .find(|h| h.field.equiv(crate::shard_cluster::AUTH_HEADER))
                .map(|h| h.value.as_str().to_string());
            let mut body = Vec::new();
            let _ = std::io::Read::read_to_end(&mut request.as_reader().take(1 << 20), &mut body);
            if let Err(why) = signature
                .as_deref()
                .ok_or("missing signature")
                .and_then(|sig| {
                    let me = host.machine_id().ok_or("this machine is not in the shard directory")?;
                    crate::shard_cluster::verify(me, sig, &body)
                })
            {
                reply_json(request, 401, json_error("UNAUTHORIZED", why));
                mt.record_request("POST", 401);
                return;
            }
            let reply = match serde_json::from_slice::<crate::shard_cluster::RemoteOp>(&body) {
                Ok(op) => host.run_remote(op),
                Err(e) => crate::shard_cluster::RemoteReply::Err {
                    code: "BAD_REQUEST".into(),
                    message: e.to_string(),
                },
            };
            reply_json(request, 200, serde_json::to_string(&reply).unwrap_or_default());
            mt.record_request("POST", 200);
            return;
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
                } = host.locate(&shard_id)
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
                            Some(g) => Some(Box::new(g)),
                            None => {
                                let _ = request.respond(
                                    Response::from_string(json_error(
                                        "TOO_MANY_CONNECTIONS",
                                        "Too many shard connections from this address (PYLON_SHARD_WS_MAX_PER_IP)",
                                    ))
                                    .with_status_code(429u16),
                                );
                                mt.record_request(&method_str, 429);
                                return;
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
                                return;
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
                    return;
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
            return;
        }

        if (url == "/shard" || url.starts_with("/shard?")) && method == Method::Get {
            let respond_json = |request: tiny_http::Request, status: u16, code: &str, msg: &str| {
                let response = with_security_headers(
                    Response::from_string(json_error(code, msg))
                        .with_status_code(status)
                        .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
                );
                let _ = request.respond(response);
            };
            let Some(registry) = shards_ref.clone() else {
                respond_json(request, 503, "SHARDS_NOT_AVAILABLE", "Shard system is not configured");
                mt.record_request("GET", 503);
                return;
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
                respond_json(request, 400, "BAD_UPGRADE", "Sec-WebSocket-Key + Upgrade headers required");
                mt.record_request("GET", 400);
                return;
            };
            let Some(guard) = crate::shard_ws::admit_main_port(dispatch_peer_ip) else {
                respond_json(
                    request,
                    429,
                    "TOO_MANY_CONNECTIONS",
                    "Too many shard connections from this address (PYLON_SHARD_WS_MAX_PER_IP)",
                );
                mt.record_request("GET", 429);
                return;
            };
            let headers: Vec<(String, String)> = request
                .headers()
                .iter()
                .map(|h| (h.field.as_str().to_string(), h.value.as_str().to_string()))
                .collect();
            let mut response = tiny_http::Response::empty(101)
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
            match request.upgrade_detached("websocket", response) {
                Ok(stream) => {
                    crate::shard_ws::serve_upgraded(
                        stream,
                        guard,
                        uri,
                        headers,
                        registry,
                        Arc::clone(&ws_auth),
                    );
                    mt.record_request("GET", 101);
                }
                // TLS terminated by pylon itself, or a Unix socket: the
                // socket cannot leave tiny_http. Terminate TLS at a proxy,
                // or connect to the shard port.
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
            return;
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
                let ws_host = if is_dev {
                    request
                        .headers()
                        .iter()
                        .find(|h| h.field.equiv("Host"))
                        .map(|h| h.value.as_str().to_string())
                } else {
                    None
                };
                // The cookie counts (alone, or in place of a stale explicit
                // token) only from a trusted Origin; see `request_auth`.
                let identity = ws_auth.identify(
                    &upgrade_req.credentials,
                    crate::request_auth::Surface::App,
                    || {
                        ws_cookie_origin_trusted(
                            req_origin_header.as_deref(),
                            &cors_allowlist,
                            ws_host.as_deref(),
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
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        ),
                    );
                    let _ = request.respond(response);
                    mt.record_request("GET", 403);
                    return;
                }
                let hub = Arc::clone(&ws_hub);
                let auth = Arc::clone(&ws_auth);
                let fetcher = snapshot_fetcher.clone();
                let reactive = Arc::clone(&reactive_registry);
                let rooms_bridge = Arc::clone(&rbr);
                std::thread::Builder::new()
                    .name("ws-upgrade".into())
                    .stack_size(64 * 1024)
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
                        );
                    })
                    .ok();
                mt.record_request("GET", 101);
                return;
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
            return;
        }

        // --- Deep health: shallow /health + a 500ms responsive-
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
            let (status, state) = readiness(DRAINING.load(Ordering::SeqCst), crate::frontend::ssr_ready());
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
            return;
        }

        if url == "/health/deep" && method == Method::Get {
            let uptime = start_time.elapsed().as_secs();
            let probe = match fn_ops_ref.as_deref() {
                Some(ops) => ops.pool.health_probe(std::time::Duration::from_millis(500)),
                None => Ok(()), // no runtime configured = nothing to probe
            }
            // The database too: a pool that cannot hand out a connection
            // fails every request while the listener still answers /health.
            .and_then(|()| match rt.pg_shared_pool() {
                Some(pool) => pool
                    .health_probe(std::time::Duration::from_secs(2))
                    .map_err(|e| format!("database: {e}")),
                None => Ok(()),
            });
            let (status, runtime_status, reason) = match probe {
                Ok(()) => (200u16, "ok", String::new()),
                Err(msg) => (503u16, "degraded", msg),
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
            return;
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
            return;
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
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        ),
                );
                let _ = request.respond(response);
                return;
            }
            let prefers_prometheus = request.headers().iter().any(|h| {
                (h.field.as_str() == "Accept" || h.field.as_str() == "accept")
                    && (h.value.as_str().contains("text/plain")
                        || h.value.as_str().contains("application/openmetrics-text"))
            });
            let memory = crate::memory::snapshot();
            let (body, content_type) = if prefers_prometheus {
                let mut text = mt.prometheus();
                if let Some(m) = &memory {
                    text.push_str(&m.prometheus());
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
            return;
        }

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
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("GET", 401);
                return;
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
            return;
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
                    Some(ops) => Probe::run(|| {
                        ops.pool.health_probe(std::time::Duration::from_millis(500))
                    })
                    .to_json(),
                    None => serde_json::Value::Null,
                };
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let (_, readiness) =
                    readiness(DRAINING.load(Ordering::SeqCst), crate::frontend::ssr_ready());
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
            return;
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
                    .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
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
                    header("Host").filter(|_| is_dev).as_deref(),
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
                return;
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
            let stream_sessions = Arc::clone(&session_store);
            let stream_accounts = Arc::clone(&account_store);
            let stream_admin_token = admin_token.clone();
            let stream_cookie_config = cookie_config.clone();
            let log = Arc::clone(&cl);
            let stream_runtime = Arc::clone(&runtime);
            let stream_metrics = Arc::clone(&mt);
            let mut body = SseBody::for_request(request, false);
            let spawned = std::thread::Builder::new()
                .name("pylon-studio-changes".into())
                .stack_size(256 * 1024)
                .spawn(move || {
                    let _slot = slot;
                    // No Access-Control-Allow-Origin: another origin cannot
                    // read the stream.
                    let head = format!(
                        "HTTP/1.1 200 OK\r\n\
                         Content-Type: text/event-stream\r\n\
                         Cache-Control: no-store\r\n\
                         {}\
                         X-Accel-Buffering: no\r\n\
                         X-Content-Type-Options: nosniff\r\n\
                         X-Frame-Options: DENY\r\n\
                         Referrer-Policy: strict-origin-when-cross-origin\r\n\
                         \r\n",
                        body.head_headers()
                    );
                    if body.write_head(&head).is_ok() {
                        crate::studio_changes::run(
                            &log,
                            stream_runtime.manifest(),
                            resume_after,
                            || dev_admin_open || verify_admin_credentials(
                                stream_bearer.as_deref(), stream_cookies.as_deref(),
                                stream_admin_token.as_deref(), &stream_cookie_config,
                                &stream_sessions, &stream_accounts, stream_runtime.as_ref(),
                            ).is_some(),
                            |bytes| body.send(bytes),
                        );
                        // The terminal chunk ends the response, so the
                        // browser sees the end and reconnects.
                        let _ = body.finish();
                    }
                    stream_metrics.record_request("GET", 200);
                });
            if spawned.is_err() {
                tracing::warn!("[studio] could not start a change stream thread");
            }
            return;
        }

        // Operator management and ticket issuance require administration access.
        let operator_route = url == "/admin/operators" || url.starts_with("/admin/operators/");
        let ticket_route = url == "/admin/studio-ticket" && method == Method::Post;
        if operator_route || ticket_route {
            let credential = verify_admin_auth(
                &request,
                admin_token.as_deref(),
                &cookie_config,
                &session_store,
                &account_store,
                runtime.as_ref(),
            );
            let denial = if !dev_admin_open && credential.is_none() {
                Some((401, json_error("UNAUTHORIZED", "requires PYLON_ADMIN_TOKEN or an admin session")))
            } else if credential == Some(AdminCredential::Cookie)
                && csrf_check(&request, &csrf, is_dev).is_err()
            {
                Some((403, json_error("CSRF_REJECTED", "request origin is not allowed")))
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
                return;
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
                Response::from_string(body).with_status_code(status).with_header(
                    Header::from_bytes("Content-Type", "application/json").unwrap(),
                ),
            );
            let _ = request.respond(response);
            mt.record_request("POST", status);
            return;
        }

        if operator_route {
            let payload = if method == Method::Post {
                match read_operator_json(&mut request) {
                    Ok(value) => value,
                    Err((status, body)) => {
                        let response = with_security_headers(
                            Response::from_string(body)
                                .with_status_code(status)
                                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
                        );
                        let _ = request.respond(response);
                        mt.record_request(method.as_str(), status);
                        return;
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
                    match pylon_auth::operator::delete(&account_store, &username) {
                        Ok(op) => {
                            // Revoke every live session for the deleted operator.
                            // Removing the credential alone would leave a working
                            // cookie until it expired, which is not what anyone
                            // means by "remove this person's access".
                            let revoked = session_store.revoke_all_for_user(&op.user_id);
                            tracing::info!(
                                target: "pylon::auth",
                                "[studio] operator {username} deleted, {revoked} session(s) revoked"
                            );
                            (200, serde_json::json!({"deleted": true}).to_string())
                        }
                        Err(e) => (404, json_error("OPERATOR_NOT_FOUND", &e.to_string())),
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
            return;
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
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("GET", 401);
                return;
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
            return;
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
                    return;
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
                    return;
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
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        )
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
                return;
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
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("GET", 401);
                return;
            }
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
                    let traces = ops.recent_traces(limit);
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
            return;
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
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("GET", 401);
                return;
            }
            let path = url.split('?').next().unwrap_or(url.as_str());
            let body: String = if path == "/admin/jobs/stats" {
                serde_json::to_string(&job_queue.stats()).unwrap_or_else(|_| "{}".into())
            } else if path == "/admin/jobs/dead" {
                serde_json::to_string(&job_queue.dead_letters()).unwrap_or_else(|_| "[]".into())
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
                serde_json::to_string(&job_queue.list_jobs(status_filter, queue_filter, limit))
                    .unwrap_or_else(|_| "[]".into())
            } else if let Some(job_id) = path.strip_prefix("/admin/jobs/") {
                if job_id.is_empty() {
                    "{}".into()
                } else {
                    match job_queue.get_job(job_id) {
                        Some(job) => serde_json::to_string(&job).unwrap_or_else(|_| "{}".into()),
                        None => {
                            let nf = json_error("NOT_FOUND", "Job not found");
                            let response = with_security_headers(
                                Response::from_string(nf)
                                    .with_status_code(404u16)
                                    .with_header(
                                        Header::from_bytes("Content-Type", "application/json")
                                            .unwrap(),
                                    ),
                            );
                            let _ = request.respond(response);
                            mt.record_request("GET", 404);
                            return;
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
            return;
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
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request("GET", 401);
                return;
            }
            let path = url.split('?').next().unwrap_or(url.as_str());
            let body: String = if path == "/admin/workflows/definitions" {
                serde_json::to_string(&workflow_engine.definitions())
                    .unwrap_or_else(|_| "[]".into())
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
                serde_json::to_string(&workflow_engine.list(status_filter.as_ref()))
                    .unwrap_or_else(|_| "[]".into())
            } else if let Some(wf_id) = path.strip_prefix("/admin/workflows/") {
                if wf_id.is_empty() {
                    "{}".into()
                } else {
                    match workflow_engine.get(wf_id) {
                        Some(wf) => serde_json::to_string(&wf).unwrap_or_else(|_| "{}".into()),
                        None => {
                            let nf = json_error("NOT_FOUND", "Workflow instance not found");
                            let response = with_security_headers(
                                Response::from_string(nf)
                                    .with_status_code(404u16)
                                    .with_header(
                                        Header::from_bytes("Content-Type", "application/json")
                                            .unwrap(),
                                    ),
                            );
                            let _ = request.respond(response);
                            mt.record_request("GET", 404);
                            return;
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
            return;
        }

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
                    let response = with_security_headers(
                        crate::frontend::rate_limited_html_response(retry_after, &cors_origin),
                    );
                    let _ = request.respond(response);
                    mt.record_request(method.as_str(), 429);
                    return;
                }
                let err_body = json_error(
                    "RATE_LIMITED",
                    &format!("Too many requests. Retry after {retry_after} seconds."),
                );
                let response = with_security_headers(
                    Response::from_string(&err_body)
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
                return;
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
                    return;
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
                    return;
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
                .any(|h| h.field.as_str().as_str().eq_ignore_ascii_case(STUDIO_HEADER)),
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
                .map(|h| (h.field.as_str().as_str(), h.value.as_str())),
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
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").unwrap(),
                        ),
                );
                let _ = request.respond(response);
                mt.record_request(method.as_str(), 503);
                return;
            }
            Err(reason) => {
                let body = format!(
                    r#"{{"error":{{"code":"{reason}","message":"Bearer token is malformed, expired, or revoked"}}}}"#
                );
                let resp = tiny_http::Response::from_string(body)
                    .with_status_code(401)
                    .with_header(
                        "Content-Type: application/json"
                            .parse::<tiny_http::Header>()
                            .unwrap(),
                    );
                let _ = request.respond(resp);
                return;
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
                return;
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
            return;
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
            return;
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
            return;
        }

        // Field-encryption key status and on-demand rotation. Admin only.
        //   GET  /api/admin/encryption         → current + previous key ids
        //   POST /api/admin/encryption/rotate  → one re-encryption pass
        if url == "/api/admin/encryption" || url == "/api/admin/encryption/rotate" {
            let (status, body) = if !auth_ctx.is_admin {
                (
                    403u16,
                    json_error("FORBIDDEN", "this endpoint requires admin auth"),
                )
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
                    json_error("METHOD_NOT_ALLOWED", "GET /api/admin/encryption or POST .../rotate"),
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
            return;
        }

        // --- File upload: 3-step flow (init → client PUT → confirm) ---
        //
        // A direct-to-S3 flow so large upload bytes never buffer in pylon's
        // process (the source of OOMs):
        //
        //   1. POST /api/files/init  →  {uploadUrl, assetId, cdnUrl}
        //   2. client PUTs raw bytes to uploadUrl (S3 for Stack0,
        //      pylon's `/api/files/local-put/<id>` for local)
        //   3. POST /api/files/confirm {assetId}  →  {id, url, size}
        //
        // Bytes never transit pylon's process for Stack0. Local backend
        // still receives bytes via PUT, but as a single binary stream
        // (no multipart parsing overhead).

        // POST /api/files/init — step 1.
        if url == "/api/files/init" && method == Method::Post {
            if auth_ctx.user_id.is_none() {
                let err = json_error(
                    "AUTH_REQUIRED",
                    "/api/files/init requires an authenticated session",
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
                mt.record_request("POST", 401);
                return;
            }
            use std::io::Read;
            let mut body_bytes = Vec::new();
            let _ = request
                .as_reader()
                .take(64 * 1024)
                .read_to_end(&mut body_bytes);
            let body_str = String::from_utf8_lossy(&body_bytes);
            let v: serde_json::Value = match serde_json::from_str(&body_str) {
                Ok(v) => v,
                Err(e) => {
                    let err = json_error("INVALID_JSON", &e.to_string());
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
                    return;
                }
            };
            let filename = v["filename"].as_str().unwrap_or("upload");
            // The declared type is stored and later sent as a header, so
            // it must be a plain `type/subtype` (no line breaks, which would
            // add headers of the uploader's choosing to every download).
            let mime_type = match pylon_storage::files::normalize_media_type(
                v["mimeType"].as_str().unwrap_or("application/octet-stream"),
            ) {
                Some(t) => t,
                None => {
                    let err = json_error(
                        "INVALID_MIME_TYPE",
                        "mimeType must be a media type such as image/png",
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
                    return;
                }
            };
            let mime_type = mime_type.as_str();
            let size = v["size"].as_u64().unwrap_or(0) as usize;
            let public = match parse_file_visibility(&v["visibility"]) {
                Ok(public) => public,
                Err(message) => {
                    let err = json_error("INVALID_VISIBILITY", message);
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
                    return;
                }
            };

            // Enforce upload-max BEFORE handing out the URL. S3 binds this
            // declared size into the presigned PUT's Content-Length, while
            // Stack0 enforces its own limits server-side. Confirmation still
            // checks stored metadata as defense-in-depth across backends.
            let upload_max = upload_max_bytes();
            if size > upload_max {
                let err = json_error(
                    "PAYLOAD_TOO_LARGE",
                    &format!("size {size} exceeds upload max of {upload_max}"),
                );
                let response = with_security_headers(
                    Response::from_string(&err)
                        .with_status_code(413u16)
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
                mt.record_request("POST", 413);
                return;
            }

            let storage = &file_ops.storage;
            let (status, body) = match storage.init_upload(filename, mime_type, size) {
                Ok(init) => {
                    // Bind the freshly-minted asset to its initiator NOW so the
                    // `local-put` byte-receiver can reject a write from any
                    // OTHER user, and so a confirmed file can never later be
                    // overwritten by a different caller. Without this the
                    // owner was only recorded at confirm-time (after the PUT),
                    // leaving a window where any authed user who knew/guessed
                    // the id could overwrite another user's bytes. Ownership-
                    // less backends (Stack0/public S3 — gated by the opaque URL
                    // or intentionally public CDN) skip via
                    // `requires_owner_check()`.
                    let owner_result = if storage.requires_owner_check() {
                        match auth_ctx.user_id.as_ref() {
                            Some(uid) => storage.record_owner(
                                &init.asset_id,
                                &pylon_storage::files::FileOwner {
                                    user_id: uid.clone(),
                                    tenant_id: auth_ctx.tenant_id.clone(),
                                    public,
                                },
                            ),
                            None => Err(pylon_storage::files::FileStorageError {
                                code: "INTERNAL".into(),
                                message: "auth lost between checks".into(),
                            }),
                        }
                    } else {
                        Ok(())
                    };

                    match owner_result {
                        Ok(()) => (
                            200u16,
                            serde_json::to_string(&init).unwrap_or_else(|_| "{}".into()),
                        ),
                        Err(e) => {
                            tracing::error!(
                                file_id = %init.asset_id,
                                error = %e.message,
                                "Failed to bind file owner at init"
                            );
                            let _ = storage.delete(&init.asset_id);
                            (
                                500u16,
                                json_error("OWNERSHIP_RECORD_FAILED", &e.message),
                            )
                        }
                    }
                }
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
            return;
        }

        // POST /api/files/confirm — step 3. Ownership-tracking backends only
        // allow the exact init-time user + tenant to complete the upload.
        if url == "/api/files/confirm" && method == Method::Post {
            if auth_ctx.user_id.is_none() {
                let err = json_error(
                    "AUTH_REQUIRED",
                    "/api/files/confirm requires an authenticated session",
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
                mt.record_request("POST", 401);
                return;
            }
            use std::io::Read;
            let mut body_bytes = Vec::new();
            let _ = request
                .as_reader()
                .take(64 * 1024)
                .read_to_end(&mut body_bytes);
            let body_str = String::from_utf8_lossy(&body_bytes);
            let v: serde_json::Value = match serde_json::from_str(&body_str) {
                Ok(v) => v,
                Err(e) => {
                    let err = json_error("INVALID_JSON", &e.to_string());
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
                    return;
                }
            };
            let asset_id = match v["assetId"].as_str() {
                Some(s) if !s.is_empty() => s.to_string(),
                _ => {
                    let err = json_error("MISSING_ASSET_ID", "Body must include `assetId`");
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
                    return;
                }
            };

            let storage = &file_ops.storage;
            let storage: &dyn pylon_storage::files::FileStorage = storage.as_ref();
            let requires_owner_check = storage.requires_owner_check();
            if requires_owner_check
                && !file_confirm_authorized(
                    &storage.owner_of(&asset_id),
                    auth_ctx.user_id.as_deref(),
                    auth_ctx.tenant_id.as_deref(),
                )
            {
                let err = json_error("NOT_FOUND", "File not found");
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
                return;
            }

            let (status, body) = match storage.confirm_upload(&asset_id) {
                Ok(stored) => {
                    let upload_max = upload_max_bytes();
                    if !upload_size_allowed(stored.size, upload_max) {
                        // S3 binds the admitted size into the upload signature;
                        // this metadata check is defense-in-depth. Destructive
                        // cleanup is safe only after the owner check above has
                        // proven this caller's init-time claim. Public S3 and
                        // Stack0 have no such claim, so a caller-supplied ID
                        // must never be allowed to delete an existing asset.
                        if requires_owner_check {
                            if let Err(e) = storage.delete(&stored.id) {
                                tracing::error!(
                                    file_id = %stored.id,
                                    error = %e.message,
                                    "Failed to delete oversized upload"
                                );
                            }
                        }
                        (
                            413u16,
                            json_error(
                                "PAYLOAD_TOO_LARGE",
                                &format!(
                                    "actual size {} exceeds upload max of {upload_max}",
                                    stored.size
                                ),
                            ),
                        )
                    } else if requires_owner_check {
                        // The init-time owner is authoritative. Rewriting it
                        // here would turn confirmation into an ownership claim.
                        (
                            200u16,
                            serde_json::to_string(&stored).unwrap_or_else(|_| "{}".into()),
                        )
                    } else if let Some(uid) = auth_ctx.user_id.as_ref() {
                        // Backends without owner checks serve by URL; the
                        // flag has no effect there.
                        let owner = pylon_storage::files::FileOwner {
                            user_id: uid.clone(),
                            tenant_id: auth_ctx.tenant_id.clone(),
                            public: false,
                        };
                        if let Err(e) = storage.record_owner(&stored.id, &owner) {
                            tracing::error!(
                                file_id = %stored.id,
                                error = %e.message,
                                "Failed to record file owner on confirm"
                            );
                            let _ = storage.delete(&stored.id);
                            (500u16, json_error("OWNERSHIP_RECORD_FAILED", &e.message))
                        } else {
                            (
                                200u16,
                                serde_json::to_string(&stored).unwrap_or_else(|_| "{}".into()),
                            )
                        }
                    } else {
                        // Unreachable — we already 401'd above when user_id is None.
                        (500u16, json_error("INTERNAL", "auth lost between checks"))
                    }
                }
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
            return;
        }

        // PUT /api/files/local-put/<id> — local backend's byte
        // receiver. Stack0 callers PUT to S3 directly so this path
        // only fires for the local backend. Auth required so an
        // unauth'd attacker can't spam disk writes.
        if method == Method::Put {
            if let Some(rest) = url.strip_prefix("/api/files/local-put/") {
                let asset_id = rest.split('?').next().unwrap_or(rest);
                // Only the local backend receives bytes here. With S3 or
                // Stack0 active, uploads go to the provider; without this,
                // any signed-in user could fill the machine's disk.
                if !file_ops.storage.requires_owner_check() {
                    let err = json_error("NOT_FOUND", "Not found");
                    let response = with_security_headers(
                        Response::from_string(&err)
                            .with_status_code(404u16)
                            .with_header(
                                Header::from_bytes("Content-Type", "application/json").unwrap(),
                            ),
                    );
                    let _ = request.respond(response);
                    mt.record_request("PUT", 404);
                    return;
                }
                if auth_ctx.user_id.is_none() {
                    let err = json_error(
                        "AUTH_REQUIRED",
                        "PUT /api/files/local-put requires an authenticated session",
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
                    mt.record_request("PUT", 401);
                    return;
                }
                let upload_max = upload_max_bytes();
                if let Some(declared) = request.body_length() {
                    if declared > upload_max {
                        let err = json_error(
                            "PAYLOAD_TOO_LARGE",
                            &format!(
                                "Content-Length {declared} exceeds upload max of {upload_max}"
                            ),
                        );
                        let response = with_security_headers(
                            Response::from_string(&err)
                                .with_status_code(413u16)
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
                        mt.record_request("PUT", 413);
                        return;
                    }
                }
                use std::io::Read;
                let mut bytes: Vec<u8> = Vec::with_capacity(8192);
                let mut limited = request.as_reader().take((upload_max as u64) + 1);
                let _ = limited.read_to_end(&mut bytes);
                if bytes.len() > upload_max {
                    let err = json_error(
                        "PAYLOAD_TOO_LARGE",
                        &format!("Body exceeds upload max of {upload_max} bytes"),
                    );
                    let response = with_security_headers(
                        Response::from_string(&err)
                            .with_status_code(413u16)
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
                    mt.record_request("PUT", 413);
                    return;
                }
                let local = pylon_storage::files::local_from_env();
                // Owner gate: the byte-receiver writes only to an asset bound
                // to the caller at `/api/files/init`. A different owner, no
                // owner (a file server code saved with `store()`), or an
                // unreadable record all refuse, or any signed-in user could
                // overwrite a file whose id they had seen.
                use pylon_storage::files::FileStorage as _;
                let caller = auth_ctx.user_id.clone().unwrap_or_default();
                let prior_owner = local.owner_of(asset_id);
                // `is_unscoped_admin()`, not bare `is_admin`: an admin acting
                // WITHIN a tenant context must stay scoped to the owner check
                // (the #354/#355 access-control rule). Only an admin with NO
                // active tenant may overwrite another user's asset.
                if local_put_owned_by_other(
                    &prior_owner,
                    &caller,
                    auth_ctx.tenant_id.as_deref(),
                    auth_ctx.is_unscoped_admin(),
                ) {
                    // 404 (not 403) to avoid confirming the asset exists —
                    // matches the GET/DELETE owner-mismatch behaviour.
                    let err = json_error("NOT_FOUND", "File not found");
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
                    mt.record_request("PUT", 404);
                    return;
                }
                let (status, body) = match local.write_bytes(asset_id, &bytes) {
                    Ok(()) => (204u16, String::new()),
                    Err(e) => (500u16, json_error(&e.code, &e.message)),
                };
                let response = with_security_headers(
                    Response::from_string(&body)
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
                mt.record_request("PUT", status);
                return;
            }
        }

        // DELETE /api/files/<assetId> — owner-gated delete that
        // routes through the active backend.
        if method == Method::Delete {
            if let Some(rest) = url.strip_prefix("/api/files/") {
                let asset_id = rest.split('?').next().unwrap_or(rest);
                if auth_ctx.user_id.is_none() {
                    let err = json_error(
                        "AUTH_REQUIRED",
                        "DELETE /api/files requires an authenticated session",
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
                    mt.record_request("DELETE", 401);
                    return;
                }
                let storage = &file_ops.storage;
                let storage: &dyn pylon_storage::files::FileStorage = storage.as_ref();
                // Owner check: backends that record ownership (local) must
                // match the requester. Stack0 returns None and we fall
                // through — its API-key gate covers access.
                if storage.requires_owner_check() {
                    match storage.owner_of(asset_id) {
                        Ok(Some(owner)) => {
                            // `is_unscoped_admin()`, not bare `is_admin`: an
                            // admin acting within a tenant context stays scoped
                            // to the owner check (#354/#355). Only an admin with
                            // no active tenant may delete another user's asset.
                            if !auth_ctx.is_unscoped_admin()
                                && !file_owner_matches(
                                    &owner,
                                    auth_ctx.user_id.as_deref(),
                                    auth_ctx.tenant_id.as_deref(),
                                )
                            {
                                let err = json_error("NOT_FOUND", "File not found");
                                let response = with_security_headers(
                                    Response::from_string(&err)
                                        .with_status_code(404u16)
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
                                mt.record_request("DELETE", 404);
                                return;
                            }
                        }
                        Ok(None) => {
                            // No owner record — for local backend this means
                            // the file doesn't exist OR predates ownership
                            // tracking. Either way: 404 to avoid leaking
                            // existence.
                            let err = json_error("NOT_FOUND", "File not found");
                            let response = with_security_headers(
                                Response::from_string(&err)
                                    .with_status_code(404u16)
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
                            mt.record_request("DELETE", 404);
                            return;
                        }
                        Err(e) => {
                            tracing::error!(
                                file_id = %asset_id,
                                error = %e.message,
                                "Failed to authorize file deletion"
                            );
                            let err = json_error(
                                "FILE_AUTH_FAILED",
                                "Unable to authorize file deletion",
                            );
                            let response = with_security_headers(
                                Response::from_string(&err)
                                    .with_status_code(500u16)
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
                            mt.record_request("DELETE", 500);
                            return;
                        }
                    }
                }
                let (status, body) = match storage.delete(asset_id) {
                    Ok(true) => (204u16, String::new()),
                    Ok(false) => (404u16, json_error("NOT_FOUND", "File not found")),
                    Err(e) => (500u16, json_error(&e.code, &e.message)),
                };
                let response = with_security_headers(
                    Response::from_string(&body)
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
                mt.record_request("DELETE", status);
                return;
            }
        }

        // GET /api/files/<id> — retrieve a file. For backends with a
        // CDN URL (Stack0), 302-redirect to it so bytes go direct
        // from the CDN to the client. For local backend, stream the
        // bytes from disk through pylon. Owner check enforced for
        // backends that require it.
        if method == Method::Get {
            if let Some(rest) = url.strip_prefix("/api/files/") {
                let asset_id = rest.split('?').next().unwrap_or(rest);
                // Skip the reserved sub-paths handled separately above
                // (e.g. /api/files/init, /api/files/confirm,
                // /api/files/local-put/...).
                let is_reserved = asset_id == "init"
                    || asset_id == "confirm"
                    || asset_id.starts_with("local-put/");
                if !asset_id.is_empty() && !is_reserved {
                    // Signed URL (ctx.files.signedUrl): a valid, unexpired
                    // HMAC over (asset_id, exp) authorizes the read WITHOUT a
                    // session or owner match — server functions mint these
                    // behind app-side authorization (e.g. an organizer
                    // reviewing a speaker's upload gets a URL from a
                    // membership-gated function). Invalid or expired
                    // signatures fall through to the ordinary auth + owner
                    // path rather than erroring, so an owner's stale link
                    // still serves and nothing new becomes enumerable.
                    let signed_ok = url
                        .split_once('?')
                        .and_then(|(_, q)| crate::file_urls::sig_params(q))
                        .map(|(sig, exp)| crate::file_urls::verify(asset_id, &exp, &sig))
                        .unwrap_or(false);
                    let storage = &file_ops.storage;
                    let storage: &dyn pylon_storage::files::FileStorage = storage.as_ref();
                    // Ownership-tracking backends: read the owner once. A file
                    // its uploader marked public (`visibility: "public"` at
                    // /api/files/init) is served to anyone, signed in or not.
                    let owner_lookup = if !signed_ok && storage.requires_owner_check() {
                        Some(storage.owner_of(asset_id))
                    } else {
                        None
                    };
                    let public_ok = owner_lookup.as_ref().is_some_and(file_is_public);
                    if !signed_ok && !public_ok && auth_ctx.user_id.is_none() {
                        let err = json_error(
                            "AUTH_REQUIRED",
                            "GET /api/files requires an authenticated session",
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
                        return;
                    }
                    // Owner check for backends that track ownership. FAIL
                    // CLOSED: serve only when the asset has a recorded owner
                    // that matches the caller. Previously this denied only on
                    // a present-but-mismatched owner and fell through (served
                    // the bytes) when owner_of returned Ok(None) — no owner
                    // recorded, e.g. a file written via local-put before
                    // /confirm, or any store()'d file — or Err (unreadable
                    // sidecar). That let any authenticated user read those
                    // assets (IDOR). The sibling DELETE handler already fails
                    // closed on Ok(None); GET now matches it.
                    // `is_unscoped_admin()`, not bare `is_admin`: an admin
                    // acting within a tenant context stays scoped to the owner
                    // check (#354/#355). Only an admin with no active tenant
                    // gets the cross-owner read bypass.
                    if !signed_ok
                        && !public_ok
                        && storage.requires_owner_check()
                        && !auth_ctx.is_unscoped_admin()
                    {
                        let owned_by_caller = owner_lookup.as_ref().is_some_and(|lookup| {
                            file_read_authorized(
                                lookup,
                                auth_ctx.user_id.as_deref(),
                                auth_ctx.tenant_id.as_deref(),
                            )
                        });
                        if !owned_by_caller {
                            {
                                let err = json_error("NOT_FOUND", "File not found");
                                let response = with_security_headers(
                                    Response::from_string(&err)
                                        .with_status_code(404u16)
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
                                mt.record_request("GET", 404);
                                return;
                            }
                        }
                    }
                    // CDN-backed backends: 302 redirect to direct_url so
                    // bytes never transit pylon. Pre-0.3.91 pylon's
                    // get() proxied bytes through the process — a
                    // 30MB asset doubled memory pressure for no reason.
                    match storage.direct_url(asset_id) {
                        Ok(Some(target)) => {
                            let response = with_security_headers(
                                Response::from_string("")
                                    .with_status_code(302u16)
                                    .with_header(
                                        Header::from_bytes("Location", target.as_bytes().to_vec())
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
                            mt.record_request("GET", 302);
                            return;
                        }
                        Ok(None) => {}
                        Err(e) => {
                            let err = json_error(&e.code, &e.message);
                            let response = with_security_headers(
                                Response::from_string(&err)
                                    .with_status_code(500u16)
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
                            mt.record_request("GET", 500);
                            return;
                        }
                    }
                    // No direct URL — local backend. Stream the bytes.
                    //
                    // Served through the same responder as `public/`, which
                    // answers a Range request with 206 and always advertises
                    // Accept-Ranges. Mobile browsers range-request media
                    // before playing and refuse a 200; desktop tolerates it,
                    // which hides the problem until someone opens a phone.
                    //
                    // A public file is the same bytes for every reader, so
                    // shared caches may keep it.
                    let cache = if public_ok {
                        public_file_cache_control()
                    } else {
                        "private, max-age=0, must-revalidate".to_string()
                    };
                    let etag = storage.entity_tag(asset_id);
                    if crate::frontend::client_has_current_copy(&request, etag.as_deref()) {
                        if let Some(etag) = etag.as_deref() {
                            mt.record_request("GET", 304);
                            crate::frontend::respond_not_modified(
                                request,
                                etag,
                                &cache,
                                &cors_origin,
                            );
                            return;
                        }
                    }
                    // A backend whose bytes are a file on this machine hands
                    // over the handle, so the response streams from disk.
                    // Other backends return the bytes in memory.
                    type Body = Box<dyn ReadSeek>;
                    let opened: Result<(Body, usize), pylon_storage::files::FileStorageError> =
                        match storage.open(asset_id) {
                            Some(Ok((file, length))) => usize::try_from(length)
                                .map(|length| (Box::new(file) as Body, length))
                                .map_err(|_| pylon_storage::files::FileStorageError {
                                    code: "READ_FAILED".into(),
                                    message: "File is too large".into(),
                                }),
                            Some(Err(e)) => Err(e),
                            None => storage.get(asset_id).map(|content| {
                                let length = content.len();
                                (Box::new(std::io::Cursor::new(content)) as Body, length)
                            }),
                        };
                    match opened {
                        Ok((body, length)) => {
                            let ct = stored_content_type(storage, asset_id);
                            mt.record_request("GET", 200);
                            crate::frontend::respond_user_file(
                                request,
                                body,
                                length,
                                &ct,
                                &cache,
                                etag.as_deref(),
                                &cors_origin,
                            );
                            return;
                        }
                        Err(e) => {
                            let (status, body) = if e.code == "NOT_FOUND" {
                                (404u16, json_error("NOT_FOUND", "File not found"))
                            } else {
                                (500u16, json_error(&e.code, &e.message))
                            };
                            let response = with_security_headers(
                                Response::from_string(&body)
                                    .with_status_code(status)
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
                            mt.record_request("GET", status);
                            return;
                        }
                    }
                }
            }
        }

        // Deprecated multipart upload — the 3-endpoint flow above replaces
        // it. Returns a clear migration hint so any old client sees a
        // useful error instead of a 404.
        if url == "/api/files/upload" && method == Method::Post {
            let err = json_error(
                "UPLOAD_DEPRECATED",
                "POST /api/files/upload was removed in pylon 0.3.91 — the multipart proxy OOM'd on large uploads. \
                 Use the new 3-step flow: POST /api/files/init → client PUTs bytes to the returned uploadUrl → POST /api/files/confirm. \
                 See https://docs.pylonsync.com/concepts/files.",
            );
            let response = with_security_headers(
                Response::from_string(&err)
                    .with_status_code(410u16)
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
            mt.record_request("POST", 410);
            return;
        }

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
                return;
            }
        }

        let mut body = String::new();
        if !matches!(
            method,
            Method::Get | Method::Head | Method::Options | Method::Delete
        ) {
            use std::io::Read;
            let mut limited = request.as_reader().take((max_body_size as u64) + 1);
            let _ = limited.read_to_string(&mut body);
        }
        // Stamp bytes_in for the shipper's per-request rollup. The
        // central dispatch loop is the only path that reads the body,
        // so this is the single right place to capture its size.
        crate::metrics::set_current_request_bytes(body.len());

        if body.len() > max_body_size {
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
            return;
        }

        // (auth_token + auth_ctx were resolved above, before the fast paths.)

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
                        return;
                    }
                    let shards = match &shards_ref {
                        Some(s) => Arc::clone(s),
                        None => {
                            let err = json_error(
                                "SHARDS_NOT_AVAILABLE",
                                "Shard system is not configured",
                            );
                            let response = with_security_headers(
                                Response::from_string(&err)
                                    .with_status_code(503u16)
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
                            mt.record_request("GET", 503);
                            return;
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
                            mt.record_request("GET", 404);
                            return;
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
                        return;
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

                    let (tx, streaming_body) =
                        bounded_stream(SHARD_STREAM_BUFFER_CAPACITY);

                    // A shard ticket from X-Pylon-Shard-Ticket or `?ticket=`
                    // (EventSource cannot set headers; tickets are short-lived).
                    let ticket = request
                        .headers()
                        .iter()
                        .find(|h| h.field.equiv("X-Pylon-Shard-Ticket"))
                        .map(|h| h.value.as_str().to_string())
                        .or_else(|| {
                            url.split_once('?').and_then(|(_, q)| {
                                q.split('&').find_map(|kv| {
                                    kv.strip_prefix("ticket=").map(percent_decode_str)
                                })
                            })
                        });
                    let shard_auth = match crate::shard_tickets::shard_auth(&auth_ctx, ticket.as_deref()) {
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
                            return;
                        }
                    };
                    let queue = match shard.add_queued_subscriber(subscriber_id.clone(), &shard_auth) {
                        Ok(q) => q,
                        Err(e) => {
                            let (status, code) = match &e {
                                pylon_realtime::ShardError::Unauthorized(_) => {
                                    (403u16, "UNAUTHORIZED")
                                }
                                _ => (429u16, "SUBSCRIBE_FAILED"),
                            };
                            let err = json_error(code, &e.to_string());
                            let response = with_security_headers(
                                Response::from_string(&err)
                                    .with_status_code(status)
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
                            mt.record_request("GET", status);
                            return;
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
                        std::thread::spawn(move || {
                            'pump: loop {
                                let chunk = match queue.pop_blocking(std::time::Duration::from_secs(30)) {
                                    Some(frame) => {
                                        // Format as SSE with an id: line carrying the tick
                                        // number so clients can resume with Last-Event-ID.
                                        let mut chunk = format!("id: {}\ndata: ", frame.tick).into_bytes();
                                        chunk.extend_from_slice(&frame.bytes);
                                        chunk.extend_from_slice(b"\n\n");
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
                        tiny_http::StatusCode(200),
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
                        Arc::clone(&mt),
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
                    return;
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

            let respond_json = |request: tiny_http::Request, status: u16, body: String| {
                let response = with_security_headers(
                    Response::from_string(&body)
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
            };

            let not_found = json_error("STREAM_NOT_FOUND", "Unknown or expired stream id");
            let Some(entry) = stream_hub.get(&stream_id) else {
                respond_json(request, 404, not_found);
                return;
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
                return;
            }

            // Cursor: Last-Event-ID (what EventSource sends on its own
            // reconnects) wins; explicit ?since= for fetch-based
            // clients; default 0 = full replay.
            let last_event_id = request
                .headers()
                .iter()
                .find(|h| {
                    h.field
                        .as_str()
                        .as_str()
                        .eq_ignore_ascii_case("Last-Event-ID")
                })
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
                return;
            }

            if let Err(request) = spawn_hub_sse(
                request,
                Arc::clone(&stream_hub),
                entry,
                stream_id,
                since,
                false, // resume connections are cursor-aware by definition
                "GET",
                &stream_limiter,
                dispatch_peer_ip,
                Arc::clone(&mt),
                cors_origin.clone(),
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
            return;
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
                    return;
                }
                // 1b. `internal: true` functions reachable only from
                // admin contexts. The non-streaming router path (in
                // routes/functions.rs) already enforces this; the
                // SSE fast path missed the same gate, which let any
                // caller invoke an internal function by setting
                // `Accept: text/event-stream`. Caught in the
                // 2026-05-09 codex security audit.
                //
                // Match the router's response shape exactly: 404
                // FN_NOT_FOUND, NOT 403 FN_INTERNAL. A 403 confirms
                // the function exists, letting an attacker enumerate
                // the internal-function namespace by scanning for
                // 403-vs-404. Caught in the 2026-05-10 codex pass-2
                // audit (P2 regression).
                if let Some(def) = fn_def.as_ref() {
                    if def.internal && !auth_ctx.is_admin {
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
                        return;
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
                        return;
                    }
                }
                // 2. Per-function rate limit. Match router identity:
                // user_id when authed, peer_ip when anonymous, "anon"
                // only as a last-resort fallback. Previously the SSE
                // path used a global "anon" bucket — one bad actor
                // would rate-limit every other anonymous caller off
                // the SSE endpoint. Caught in the 2026-05-10 codex
                // pass-2 audit (P2 regression). `peer_ip` is bound
                // earlier in the request loop from `resolve_client_ip`.
                let identity = auth_ctx.user_id.as_deref().unwrap_or_else(|| {
                    if peer_ip.is_empty() {
                        "anon"
                    } else {
                        peer_ip.as_str()
                    }
                });
                if let Err(retry_after) =
                    pylon_router::FnOps::check_rate_limit(fn_ops.as_ref(), &fn_name, identity)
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
                    return;
                }

                let args: serde_json::Value =
                    serde_json::from_str(&body).unwrap_or(serde_json::json!({}));

                let auth = pylon_functions::protocol::AuthInfo {
                    user_id: auth_ctx.user_id.clone(),
                    is_admin: auth_ctx.is_admin,
                    tenant_id: auth_ctx.tenant_id.clone(),
                    roles: auth_ctx.roles.clone(),
                    is_guest: auth_ctx.is_guest,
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
                // negotiation. `None` from create means the hub is full
                // of live streams — the StreamLimiter would refuse the
                // connection anyway, so answer 503 the same way.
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
                            Response::from_string(&body).with_status_code(500u16).with_header(
                                Header::from_bytes("Content-Type", "application/json").unwrap(),
                            ),
                        );
                        let _ = request.respond(resp);
                        mt.record_request("POST", 500);
                        return;
                    }
                    use std::fmt::Write as _;
                    let mut hex = String::with_capacity(43);
                    hex.push_str("st_");
                    for b in bytes {
                        let _ = write!(hex, "{b:02x}");
                    }
                    hex
                };
                let Some(stream_entry) = stream_hub.create(
                    stream_id.clone(),
                    &fn_name,
                    auth.user_id.as_deref(),
                    auth.tenant_id.as_deref(),
                ) else {
                    let body = json_error(
                        "STREAM_OVERLOADED",
                        "Server is at its streaming buffer cap. Retry shortly.",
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
                    mt.record_request("POST", 503);
                    return;
                };

                let (ev_tx, ev_rx) =
                    std::sync::mpsc::sync_channel::<FnEvent>(FINITE_STREAM_BUFFER_CAPACITY);

                let fn_ops_cl = Arc::clone(fn_ops);
                let ev_tx_call = ev_tx.clone();
                let hub_call = Arc::clone(&stream_hub);
                let entry_call = Arc::clone(&stream_entry);
                let sid_for_call = stream_id.clone();
                std::thread::spawn(move || {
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
                            &serde_json::json!({"code": e.code, "message": e.message})
                                .to_string(),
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
                        if let Err(request) = spawn_hub_sse(
                            request,
                            Arc::clone(&stream_hub),
                            stream_entry,
                            stream_id,
                            0,
                            true, // legacy_quiet: old clients read this path
                            "POST",
                            &stream_limiter,
                            dispatch_peer_ip,
                            Arc::clone(&mt),
                            cors_origin.clone(),
                        ) {
                            let body = json_error(
                                "STREAM_OVERLOADED",
                                "Server is at its streaming concurrency cap. Retry shortly.",
                            );
                            let resp = with_security_headers(
                                Response::from_string(&body)
                                    .with_status_code(503u16)
                                    .with_header(
                                        Header::from_bytes("Content-Type", "application/json")
                                            .unwrap(),
                                    )
                                    .with_header(
                                        Header::from_bytes("Retry-After", "1").unwrap(),
                                    ),
                            );
                            let _ = request.respond(resp);
                            mt.record_request("POST", 503);
                        }
                    }
                }
                return;
            }
        }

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
            let reply = |request: tiny_http::Request, status: u16, body: String| {
                let _ = request.respond(with_security_headers(
                    Response::from_string(body)
                        .with_status_code(status)
                        .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                        .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap()),
                ));
            };
            let expected = std::env::var("PYLON_CONNECTIONS_TOKEN").ok().filter(|t| t.len() >= 32);
            let Some(expected) = expected else {
                reply(request, 404, json_error("NOT_FOUND", "Not found"));
                mt.record_request(method.as_str(), 404);
                return;
            };
            let presented = request
                .headers()
                .iter()
                .find(|h| h.field.equiv("Authorization"))
                .and_then(|h| h.value.as_str().strip_prefix("Bearer ").map(str::to_string))
                .unwrap_or_default();
            if !pylon_auth::constant_time_eq(presented.as_bytes(), expected.as_bytes()) {
                reply(request, 401, json_error("UNAUTHORIZED", "PYLON_CONNECTIONS_TOKEN bearer required"));
                mt.record_request(method.as_str(), 401);
                return;
            }
            let Some(mgr) = crate::datastore::build_connection_manager(&runtime) else {
                reply(request, 200, serde_json::json!({ "connections": [] }).to_string());
                mt.record_request(method.as_str(), 200);
                return;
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
                    None => Err(crate::connections::ConnectionError::UnknownConnection { name: name.into() }),
                    Some(d) if d.owner != crate::connections::ConnectionOwner::App => Err(
                        crate::connections::ConnectionError::Forbidden(format!(
                            "Connection \"{name}\" belongs to a user, not the app"
                        )),
                    ),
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
                                        .row_from_credentials(name, crate::connections::APP_OWNER, &creds, true)
                                        .map_err(fail),
                                }
                            } else if !mgr.encryption_configured() {
                                Err(fail(crate::connections::ConnectionError::EncryptionRequired))
                            } else {
                                match serde_json::from_value::<crate::connections::HandedTokens>(v) {
                                    Err(_) => Err((400, json_error("INVALID_REQUEST", "unreadable token body"))),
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
            return;
        }

        // --- POST /api/connections/<name>/auth-url ---
        //
        // A user connection needs a signed-in session; an app
        // connection needs an admin. Mints a CSRF state token,
        // persists payload, returns the URL the browser should
        // navigate to. The consent flow then redirects to /callback.
        if method == Method::Post
            && url.starts_with("/api/connections/")
            && url.ends_with("/auth-url")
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
                    return;
                }
            };
            let caller = auth_ctx.user_id.as_deref().filter(|_| !auth_ctx.is_guest);
            let result = mgr
                .owner_for(name, caller, auth_ctx.is_admin, true)
                .and_then(|owner| mgr.build_auth_url(name, &owner, post_redirect.as_deref()));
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
            return;
        }

        // --- GET /api/connections/<name>/callback?code=...&state=... ---
        //
        // Called by the OAuth provider after consent. No prior auth
        // session — the user might land here in an unauth'd
        // incognito window — so the state token serves as the only
        // identity binding (mapped back to user_id via the state
        // payload). On success: stores the row + redirects to the
        // app-supplied post-callback URL or `/`.
        if method == Method::Get
            && url.starts_with("/api/connections/")
            && url.contains("/callback")
        {
            let path_no_query = url.split('?').next().unwrap_or(&url);
            let name = path_no_query
                .trim_start_matches("/api/connections/")
                .trim_end_matches("/callback");
            let qs = url.split_once('?').map(|(_, q)| q).unwrap_or("");
            let mut params: std::collections::HashMap<String, String> = std::collections::HashMap::new();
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
                    return;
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
                    return;
                }
            };
            let runtime_for_store = Arc::clone(&runtime);
            let outcome = mgr.complete_callback(&code, &state, &params, move |row| {
                crate::datastore::save_connection_row(&runtime_for_store, &row.user_id, &row.name, row)
            });
            // The state names the connection; a callback path naming a
            // different one is a forged or crossed link.
            let outcome = outcome.and_then(|o| {
                if o.connection_name == name {
                    Ok(o)
                } else {
                    Err(crate::connections::ConnectionError::AuthFailed(
                        "callback path does not match the state".into(),
                    ))
                }
            });
            let (status, location, body): (u16, Option<String>, String) = match outcome {
                Ok(o) => {
                    // Defense-in-depth: even though build_auth_url
                    // validated post_redirect before minting state,
                    // re-validate here. If the state row was tampered,
                    // refuse to honor a foreign-origin redirect.
                    let redirect = if o.post_redirect.is_empty()
                        || !crate::connections::is_safe_relative_redirect(&o.post_redirect)
                    {
                        "/".to_string()
                    } else {
                        o.post_redirect.clone()
                    };
                    (302, Some(redirect), String::new())
                }
                Err(e) => {
                    let status = match e.code() {
                        "AUTH_FAILED" => 400,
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
            resp =
                resp.with_header(Header::from_bytes("Content-Type", "application/json").unwrap());
            let response = with_security_headers(resp);
            let _ = request.respond(response);
            mt.record_request("GET", status);
            return;
        }

        // --- POST /api/llm/complete — non-streaming LLM completion ---
        //
        // Anthropic-shaped JSON in/out. Supports tool_use loops via
        // content blocks. Same auth + rate-limit + model-allowlist
        // gates as /api/ai/stream — clients that already authed for
        // streaming can use this when they don't need progressive
        // output (sync agent loops, batch jobs).
        if url == "/api/llm/complete" && method == Method::Post {
            if auth_ctx.user_id.is_none() {
                let err = json_error(
                    "AUTH_REQUIRED",
                    "/api/llm/complete requires an authenticated session",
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
                mt.record_request("POST", 401);
                return;
            }
            let ai_identity = auth_ctx.user_id.as_deref().unwrap_or(&peer_ip);
            if !auth_ctx.is_admin {
                if let Err(retry_after) = ai_rate_limiter.check(ai_identity) {
                    let body = format!(
                        r#"{{"error":{{"code":"RATE_LIMITED","message":"AI requests rate limit exceeded","retry_after_secs":{retry_after}}}}}"#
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
                    return;
                }
            }
            let client = match llm_client_route.clone() {
                Some(c) => c,
                None => {
                    let err = json_error(
                        "LLM_NOT_CONFIGURED",
                        "Set PYLON_LLM_PROVIDER + ANTHROPIC_API_KEY (or OPENAI_API_KEY)",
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
                    return;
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
                    return;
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
                        return;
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
                        return;
                    }
                }
            }
            let req_obj: crate::llm::LlmCompleteRequest = match serde_json::from_value(parsed) {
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
                    return;
                }
            };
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
            return;
        }

        // --- POST /api/ai/stream — SSE streaming AI completion ---
        if url == "/api/ai/stream" && method == Method::Post {
            // AI endpoints spend real money per call. Require auth so a
            // drive-by caller can't burn through the provider budget.
            if auth_ctx.user_id.is_none() {
                let err = json_error(
                    "AUTH_REQUIRED",
                    "/api/ai/stream requires an authenticated session",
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
                mt.record_request("POST", 401);
                return;
            }
            // Per-user rate limit. Default 30/hour caps a runaway client
            // (or compromised session) at ~$5/day on typical pricing.
            // Admins skip the limit so internal tooling isn't blocked.
            let ai_identity = auth_ctx.user_id.as_deref().unwrap_or(&peer_ip);
            if !auth_ctx.is_admin {
                if let Err(retry_after) = ai_rate_limiter.check(ai_identity) {
                    let body = format!(
                        r#"{{"error":{{"code":"RATE_LIMITED","message":"AI requests rate limit exceeded","retry_after_secs":{retry_after}}}}}"#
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
                    return;
                }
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
                return;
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
                    return;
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
                    return;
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
                        return;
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
                        return;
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

            // Spawn the provider request on a background thread. Each chunk
            // is formatted as an SSE event and pushed through the channel.
            std::thread::spawn(move || {
                let result = proxy.stream_completion(&messages, &mut |chunk| {
                    let sse = format!(
                        "data: {}

",
                        serde_json::json!({
                            "choices": [{"index": 0, "delta": {"content": chunk}}]
                        })
                    );
                    let _ = tx.send(sse.into_bytes());
                });

                // Send a final event indicating completion or error.
                match result {
                    Ok(_) => {
                        let _ = tx.send(
                            b"data: [DONE]

"
                            .to_vec(),
                        );
                    }
                    Err(e) => {
                        let err_event = format!(
                            "data: {}

",
                            serde_json::json!({"error": {"message": e, "type": "stream_error"}})
                        );
                        let _ = tx.send(err_event.into_bytes());
                    }
                }
                // tx is dropped here, which causes StreamingBody::read to return 0 (EOF).
            });

            let response = with_security_headers(Response::new(
                tiny_http::StatusCode(200),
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
            if let Err(request) = spawn_streaming_response(
                request,
                response,
                &stream_limiter,
                dispatch_peer_ip,
                Arc::clone(&mt),
                "POST".to_string(),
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
                mt.record_request("POST", 503);
            }
            return;
        }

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
                    let session = session_store.create(user_id);
                    tracing::info!(target: "pylon::auth", "[studio] ticket sign-in");
                    let response = with_security_headers(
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
                    let response = with_security_headers(
                        Response::from_string("")
                            .with_status_code(303u16)
                            .with_header(
                                Header::from_bytes("Location", "/studio/login").unwrap(),
                            ),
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
                let response = with_security_headers(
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
            let response = with_security_headers(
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
            let decision = pylon_auth::rate_limit::AuthRateLimiter::shared().check(
                pylon_auth::rate_limit::AuthBucket::Login,
                &dispatch_peer_ip_str,
                Some(&username),
            );
            if let pylon_auth::rate_limit::RateLimitDecision::Deny { retry_after_secs } = decision {
                let response = with_security_headers(
                    Response::from_string(studio_login_html(
                        Some("Too many sign-in attempts. Wait a minute and try again."),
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
                    let session = session_store.create(op.user_id.clone());
                    tracing::info!(
                        target: "pylon::auth",
                        "[studio] operator {} signed in", op.username
                    );
                    let response = with_security_headers(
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
                    mt.record_request("POST", 303);
                }
                None => {
                    // One message for both "no such operator" and "wrong
                    // password" — `verify` already equalizes the timing, and a
                    // distinct message would hand back what the timing doesn't.
                    let response = with_security_headers(
                        Response::from_string(studio_login_html(Some("Incorrect username or password."), true))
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
        if url == "/studio/logout" && (method == Method::Get || method == Method::Post) {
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
                                && pylon_auth::operator::find_by_user_id(
                                    &account_store,
                                    &s.user_id,
                                )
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
            let response = with_security_headers(response);
            let _ = request.respond(response);
            mt.record_request("GET", 303);
            return;
        }

        // HEAD /studio: respond 200 with empty body. Health checks
        // (Fly probes, uptime monitors, Vercel rewrite warmups) commonly
        // probe with HEAD; without this they get 404 and the dashboard
        // metrics show a phantom error rate. Skipping the full studio
        // HTML generation keeps the probe path cheap, and per RFC 7231
        // a HEAD response MUST omit the body anyway.
        if (url == "/studio" || url == "/studio/") && method == Method::Head {
            let response = with_security_headers(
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
        ) = if is_studio_shell_path(
            &url,
        ) && method == Method::Get
        {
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
                    let response = with_security_headers(
                        Response::from_string(html)
                            .with_status_code(403u16)
                            .with_header(
                                Header::from_bytes("Content-Type", "text/html; charset=utf-8")
                                    .unwrap(),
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
                    let response = with_security_headers(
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
                let response = with_security_headers(
                    Response::from_string(&body)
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
            } else if let Some((s, b)) =
                pr.try_handle_route(method.as_str(), &url, &body, &auth_ctx)
            {
                // Plugin handled the route.
                (s, b, "application/json".into(), false, Vec::new())
            } else {
                let notifier = WsSseNotifier::with_cluster_bus(
                    Arc::clone(&wh),
                    Arc::clone(&sh),
                    rt.manifest().auth.user.clone(),
                    Arc::clone(&cb),
                )
                .with_reactive(Arc::clone(&rr))
                .with_policy(Arc::clone(&pe));
                let _ = &sm; // sm is plumbed through for future use; hubs own projection now
                let openapi_gen = RuntimeOpenApiGenerator {
                    manifest: rt.manifest(),
                };
                let cache_adapter = CacheAdapter(Arc::clone(&ca));
                let pubsub_adapter = PubSubAdapter(Arc::clone(&ps));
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
                let plugin_hooks = PluginHooksAdapter(Arc::clone(&pr));
                // Snapshot request headers as (name, value) pairs for the
                // router to forward into webhook-invoked actions. Header
                // names are left as-sent; the router lowercases + merges
                // duplicates per RFC 7230 when constructing RequestInfo.
                let request_headers: Vec<(String, String)> = request
                    .headers()
                    .iter()
                    .map(|h| (h.field.as_str().to_string(), h.value.as_str().to_string()))
                    .collect();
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
                    notifier: &notifier,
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
                    peer_ip: peer_ip.as_str(),
                    cookie_config: cookie_config.as_ref(),
                    response_headers: std::cell::RefCell::new(Vec::new()),
                };
                let http_method = HttpMethod::from_str(method.as_str());
                let (s, b, ct) = pylon_router::route(
                    &router_ctx,
                    http_method,
                    &url,
                    &body,
                    auth_token.as_deref(),
                );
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
                Header::from_bytes("Content-Type", content_type.as_bytes().to_vec())
                    .unwrap_or_else(|_| {
                        Header::from_bytes("Content-Type", "application/json").unwrap()
                    }),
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
            response = response
                .with_header(Header::from_bytes(BEARER_REJECTED_HEADER, "1").unwrap());
        }
        if let Some(encoding) = content_encoding {
            response = response
                .with_header(Header::from_bytes("Content-Encoding", encoding).unwrap());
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
                .with_header(
                    Header::from_bytes("Access-Control-Allow-Credentials", "true").unwrap(),
                )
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
        if !handler_set_cache && (sets_cookie || url.starts_with("/api/")) {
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
            }); // end of thread::spawn closure
    }

    tracing::warn!("Shutting down gracefully...");

    // --- Drain phase ---
    // Stop accepting new work, let in-flight finish, close subsystems cleanly.
    let drain_timeout = drain_timeout();
    // Counted from when the listener closed, so serving the requests already
    // accepted and this wait share one PYLON_DRAIN_SECS.
    let start = closing_since.unwrap_or_else(Instant::now);

    // Stop any running shards so their tick loops exit.
    if let Some(host) = &wasm_shards {
        host.stop_all();
    }
    if let Some(reg) = &shard_registry {
        for id in reg.ids() {
            if let Some(shard) = reg.get(&id) {
                shard.stop();
            }
        }
    }

    // Let the scheduler finish its current cycle.
    let _ = &scheduler; // drop Arc at end of scope

    // Wait for in-flight HTTP workers AND background jobs to drain. The
    // HTTP workers are the new piece: pre-refactor the dispatch loop
    // was single-threaded so shutdown blocked recv() implicitly; now
    // each request runs on its own worker thread and we need to wait
    // for the active set to clear before we close the runtime. Stream
    // workers are intentionally not waited on — they're long-lived by
    // design and would always hit the drain_timeout. If they outlive
    // the cap, they get killed alongside the process; that's
    // acceptable for a graceful-shutdown signal vs. SIGKILL.
    // Jobs in the shared Postgres queue outlive this process (another
    // machine, or this one after the restart, runs them), and a job
    // scheduled for later is pending for good: only the in-memory queue's
    // jobs are waited for.
    let pending_here = || {
        if job_queue.is_distributed() {
            0
        } else {
            job_queue.stats().pending
        }
    };
    while start.elapsed() < drain_timeout {
        let pending_jobs = pending_here();
        let in_flight_http = dispatch_limiter.in_flight();
        if pending_jobs == 0 && in_flight_http == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    let elapsed = start.elapsed();
    let final_in_flight = dispatch_limiter.in_flight();
    let final_pending = pending_here();
    let final_streams = stream_limiter
        .in_flight
        .load(std::sync::atomic::Ordering::Acquire);
    tracing::warn!(
        "Drain complete in {:.1}s (timeout {}s, in-flight http={}, pending jobs={}, streams={})",
        elapsed.as_secs_f32(),
        drain_timeout.as_secs(),
        final_in_flight,
        final_pending,
        final_streams,
    );

    // Flush the change-log persister BEFORE the WAL checkpoint. The
    // persister batches appends on a background thread (off the
    // mutation hot path), so at shutdown the last few events may still
    // be sitting in its channel. Draining them here is what makes a
    // clean redeploy durable — without it, the final messages before a
    // restart die in the channel and the next boot's hydration misses
    // them ("send a message, restart, refresh, it's gone", narrowed to
    // the shutdown window). Bounded by the same drain timeout; a
    // timeout just means we exit with a few events un-persisted, same
    // as a hard kill.
    // The requests that finished during the drain are in the request log;
    // write them, so the next process has them.
    crate::log_ring::flush();

    if change_log.flush(drain_timeout) {
        tracing::info!("Change-log persister flushed");
    } else {
        tracing::warn!(
            "Change-log persister flush timed out after {}s; some events may not have persisted",
            drain_timeout.as_secs()
        );
    }

    // Force-checkpoint the WAL so the next boot doesn't have to recover
    // any uncommitted journal pages. The wedge we hit on dev.db.jobs.db
    // came from skipping this step on abrupt termination — for graceful
    // shutdown we leave the DB in a clean state. Logged-not-fatal: if
    // checkpoint fails (e.g., another conn still holds a lock) we want
    // to exit anyway. busy_timeout=5000 means the operator-visible cap
    // is bounded.
    match runtime.checkpoint_wal() {
        Ok(()) => tracing::info!("WAL checkpoint (TRUNCATE) complete"),
        Err(e) => tracing::warn!(
            "WAL checkpoint failed (next boot will recover): {} {}",
            e.code,
            e.message
        ),
    }
    Ok(())
}

// The route() function has been extracted to the `pylon-router` crate.
// See `pylon_router::route()` for the platform-agnostic routing logic.
// The server now delegates to it via a `RouterContext`.

/// The CSRF Origin/Referer check that a request authenticated by the
/// session cookie must pass. Safe methods (GET, HEAD, OPTIONS) pass. In dev,
/// an Origin that matches the Host also passes (see the CSRF allowlist
/// comment at boot).
fn csrf_check(
    request: &tiny_http::Request,
    csrf: &pylon_plugin::builtin::csrf::CsrfPlugin,
    is_dev: bool,
) -> Result<(), pylon_plugin::PluginError> {
    let header = |name: &str| {
        request
            .headers()
            .iter()
            .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str().to_string())
    };
    let host = if is_dev { header("Host") } else { None };
    csrf.check_with_host(
        request.method().as_str(),
        header("Origin").as_deref(),
        header("Referer").as_deref(),
        host.as_deref(),
    )
}

fn json_error(code: &str, message: &str) -> String {
    pylon_router::json_error(code, message)
}

/// Construct the cluster bus from env.
///
/// Resolution order:
///  - `PYLON_CLUSTER_BUS=relay` / `durable-object` → [`pylon_cluster::RelayBus`]
///    using the existing PylonSync Durable Object.
///  - `PYLON_CLUSTER_BUS=postgres` / `pg` (reusing `DATABASE_URL`) or
///    `postgres://...` / `postgresql://...` → [`crate::pg_bus::PgBus`]
///    (Postgres `LISTEN`/`NOTIFY` + `_pylon_cluster_outbox`). Requires a
///    **session-affine** Postgres endpoint (direct Postgres or session-mode
///    pooler); transaction-mode poolers (e.g. PgBouncer transaction pooling)
///    cannot maintain `LISTEN` subscriptions — point `PYLON_CLUSTER_BUS` at a
///    separate direct/session-pooled URL in those deployments.
///  - `PYLON_CLUSTER_BUS=redis://...` → [`pylon_cluster::RedisBus`].
///  - unset or empty → [`pylon_cluster::NoopBus`].
///
/// `PYLON_CLUSTER_NAMESPACE` optionally prefixes the Redis channel —
/// set this when multiple unrelated pylon deploys share a Redis
/// instance (otherwise their mutations cross-talk and every machine
/// rebroadcasts every other deploy's events).
///
/// Connection failures are fatal at boot — pylon refuses to start if
/// you ask for cluster fanout but Redis is unreachable. Better to
/// surface the misconfiguration loudly than to silently degrade to
/// single-machine mode where peer machines stay deaf.
fn build_cluster_bus(
    manifest_name: &str,
) -> (
    Arc<dyn pylon_cluster::ClusterBus>,
    Option<Arc<crate::pg_bus::PgBus>>,
) {
    let url = std::env::var("PYLON_CLUSTER_BUS").unwrap_or_default();
    if url.is_empty() {
        let required = std::env::var("PYLON_CLUSTER_REQUIRED")
            .map(|value| matches!(value.as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        if required {
            tracing::error!(
                "[cluster] PYLON_CLUSTER_REQUIRED is set but PYLON_CLUSTER_BUS is empty. Refusing to boot."
            );
            std::process::exit(1);
        }
        tracing::info!(
            "[cluster] PYLON_CLUSTER_BUS unset — running with single-machine fanout (NoopBus)"
        );
        return (Arc::new(pylon_cluster::NoopBus::new()), None);
    }
    let namespace = std::env::var("PYLON_CLUSTER_NAMESPACE").ok();
    if url == "relay" || url == "durable-object" {
        let relay_url = std::env::var("PYLON_SYNC_RELAY_URL").unwrap_or_default();
        let relay_secret = std::env::var("PYLON_SYNC_RELAY_SECRET").unwrap_or_default();
        let relay_app = std::env::var("PYLON_SYNC_RELAY_APP")
            .ok()
            .filter(|value| !value.is_empty())
            .or_else(|| {
                std::env::var("PYLON_PROJECT_ID")
                    .ok()
                    .filter(|value| !value.is_empty())
            })
            .unwrap_or_else(|| manifest_name.to_string());
        match pylon_cluster::RelayBus::connect(&relay_url, &relay_secret, &relay_app) {
            Ok(bus) => (Arc::new(bus), None),
            Err(error) => {
                tracing::error!(
                    "[cluster] durable relay failed to connect: {error}. Refusing to boot."
                );
                std::process::exit(1);
            }
        }
    } else if url == "postgres"
        || url == "pg"
        || url.starts_with("postgres://")
        || url.starts_with("postgresql://")
    {
        let pg_url =
            match resolve_pg_cluster_bus_url(&url, std::env::var("DATABASE_URL").ok().as_deref()) {
                Ok(u) => u,
                Err(e) => {
                    tracing::error!("[cluster] {e}. Refusing to boot.");
                    std::process::exit(1);
                }
            };
        let pg_namespace = namespace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let m = manifest_name.trim();
                (!m.is_empty()).then_some(m)
            });
        match crate::pg_bus::PgBus::connect_deferred(&pg_url, pg_namespace) {
            Ok(bus) => {
                let pg = Arc::new(bus);
                let dyn_bus: Arc<dyn pylon_cluster::ClusterBus> = pg.clone();
                (dyn_bus, Some(pg))
            }
            Err(e) => {
                tracing::error!(
                    "[cluster] PYLON_CLUSTER_BUS (postgres {}) failed to connect: {e}. \
                     Refusing to boot — multi-machine deploys MUST have a working bus, \
                     and falling back to NoopBus would silently break cross-machine sync. \
                     Either fix the URL or unset PYLON_CLUSTER_BUS to run single-machine.",
                    crate::pg_bus::redact_url_credentials(&pg_url)
                );
                std::process::exit(1);
            }
        }
    } else if url.starts_with("redis://") || url.starts_with("rediss://") {
        match pylon_cluster::RedisBus::connect(&url, namespace.as_deref()) {
            Ok(bus) => (Arc::new(bus), None),
            Err(e) => {
                tracing::error!(
                    "[cluster] PYLON_CLUSTER_BUS=\"{}\" failed to connect: {e}. \
                     Refusing to boot — multi-machine deploys MUST have a working bus, \
                     and falling back to NoopBus would silently break cross-machine sync. \
                     Either fix the URL or unset PYLON_CLUSTER_BUS to run single-machine.",
                    crate::pg_bus::redact_url_credentials(&url)
                );
                std::process::exit(1);
            }
        }
    } else {
        tracing::error!(
            "[cluster] PYLON_CLUSTER_BUS=\"{}\" — use postgres, postgres://, postgresql://, relay, redis://, or rediss://. \
             Refusing to boot.",
            crate::pg_bus::redact_url_credentials(&url)
        );
        std::process::exit(1);
    }
}

/// Resolve `PYLON_CLUSTER_BUS` when configured for Postgres `LISTEN`/`NOTIFY`.
/// Accepts `"postgres"` / `"pg"` (reusing `DATABASE_URL`) or a direct
/// `postgres://` / `postgresql://` connection URL.
///
/// Note: Postgres `LISTEN` requires a session-affine endpoint (direct Postgres
/// or session-mode pooler). When `DATABASE_URL` uses transaction pooling,
/// configure `PYLON_CLUSTER_BUS` with a separate direct/session-pooled URL.
fn resolve_pg_cluster_bus_url(bus_env: &str, database_url: Option<&str>) -> Result<String, String> {
    if bus_env == "postgres" || bus_env == "pg" {
        let Some(db_url) = database_url.map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(format!(
                "PYLON_CLUSTER_BUS=\"{bus_env}\" requires DATABASE_URL to be set to a postgres:// or postgresql:// URL"
            ));
        };
        if db_url.starts_with("postgres://") || db_url.starts_with("postgresql://") {
            return Ok(db_url.to_string());
        }
        return Err(format!(
            "PYLON_CLUSTER_BUS=\"{bus_env}\" requires a Postgres DATABASE_URL, got \"{}\"",
            crate::pg_bus::redact_url_credentials(db_url)
        ));
    }
    if bus_env.starts_with("postgres://") || bus_env.starts_with("postgresql://") {
        return Ok(bus_env.to_string());
    }
    Err(format!(
        "unsupported Postgres cluster bus value \"{}\"",
        crate::pg_bus::redact_url_credentials(bus_env)
    ))
}

/// Verify a request carries one of: PYLON_ADMIN_TOKEN bearer,
/// PYLON_METRICS_TOKEN bearer, or a session cookie resolving to an
/// admin user (per `auth.user.adminField` OR PYLON_ADMIN_EMAILS
/// allowlist + emailVerified).
///
/// Returns `true` if authorized. The three paths are the same set
/// `/metrics` accepts: this helper exists so other read-only admin
/// surfaces (e.g. `/admin/logs/tail`) can opt into the same set
/// without re-implementing the auth shape and drifting from it.
///
/// Dev-mode bypass is the caller's responsibility — this helper
/// always enforces, so test harnesses that want open access in dev
/// must check `is_dev` before calling.
/// Whether dev mode should leave the `/admin/*` + `/metrics` endpoints open
/// (no auth). True ONLY in dev AND when no operator token is configured —
/// an empty-string token counts as unset. In production a token is always
/// set, so an accidental `PYLON_DEV_MODE=true` there still enforces auth
/// instead of silently exposing admin/metrics data.
fn dev_admin_endpoints_open(
    is_dev: bool,
    admin_token: Option<&str>,
    metrics_token: Option<&str>,
) -> bool {
    let unset = |t: Option<&str>| t.map(|s| s.trim().is_empty()).unwrap_or(true);
    is_dev && unset(admin_token) && unset(metrics_token)
}

#[cfg(test)]
mod dev_admin_gate_tests {
    use super::dev_admin_endpoints_open;

    #[test]
    fn dev_admin_open_only_when_dev_and_no_token() {
        // Prod: always enforce (never open), token or not.
        assert!(!dev_admin_endpoints_open(false, None, None));
        assert!(!dev_admin_endpoints_open(false, Some("tok"), None));
        // Dev, no token configured → open (local convenience).
        assert!(dev_admin_endpoints_open(true, None, None));
        assert!(dev_admin_endpoints_open(true, Some("  "), Some("")));
        // Dev BUT a token is configured (the accidental-prod case) → enforce.
        assert!(!dev_admin_endpoints_open(true, Some("admintok"), None));
        assert!(!dev_admin_endpoints_open(true, None, Some("metricstok")));
        assert!(!dev_admin_endpoints_open(true, Some("a"), Some("m")));
    }

    #[test]
    fn resolve_pg_cluster_bus_url_handles_shorthand_direct_and_errors() {
        use super::resolve_pg_cluster_bus_url;

        assert_eq!(
            resolve_pg_cluster_bus_url("postgres", Some("postgres://u:p@db/app")).unwrap(),
            "postgres://u:p@db/app"
        );
        assert_eq!(
            resolve_pg_cluster_bus_url("pg", Some("postgresql://u:p@db/app")).unwrap(),
            "postgresql://u:p@db/app"
        );
        assert_eq!(
            resolve_pg_cluster_bus_url("postgres://u:p@other/bus", None).unwrap(),
            "postgres://u:p@other/bus"
        );
        assert!(resolve_pg_cluster_bus_url("postgres", None).is_err());
        let err =
            resolve_pg_cluster_bus_url("postgres", Some("sqlite://secret@local.db")).unwrap_err();
        assert!(
            !err.contains("secret"),
            "error must redact credentials: {err}"
        );
    }
}

/// Whether to warn at boot that the dedicated SSE port serves UNAUTHENTICATED
/// clients. The port authenticates every connection by default (401 for anon
/// in prod) and per-client policy-filters every event — see
/// `sse::handle_sse_connection`. The ONLY way it serves anonymous clients is
/// when the operator sets `PYLON_SSE_PORT_ACKNOWLEDGE_UNAUTH=1`, which DISABLES
/// that auth gate. So the warning must fire on that opt-in, NOT on the safe
/// default — warning on the safe default would push operators to "silence" it
/// by setting the very flag that opens the leak.
fn sse_unauth_warning_warranted(in_prod: bool, acknowledged_unauth: bool) -> bool {
    in_prod && acknowledged_unauth
}

#[cfg(test)]
mod sse_unauth_warning_tests {
    use super::sse_unauth_warning_warranted;

    #[test]
    fn warns_only_when_the_unauth_flag_is_actually_set() {
        // Safe default (prod, flag unset): the port requires auth → NO warning.
        // Pre-fix this case warned falsely AND advised the leak-opening flag.
        assert!(!sse_unauth_warning_warranted(true, false));
        // Operator opted into anonymous SSE (flag set) in prod → WARN loudly.
        assert!(sse_unauth_warning_warranted(true, true));
        // Dev: anonymous SSE is expected locally → no prod-leak warning either way.
        assert!(!sse_unauth_warning_warranted(false, false));
        assert!(!sse_unauth_warning_warranted(false, true));
    }
}

const OPERATOR_BODY_MAX_BYTES: u64 = 64 * 1024;

fn read_operator_json(
    request: &mut tiny_http::Request,
) -> Result<serde_json::Value, (u16, String)> {
    let content_type = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Content-Type"))
        .map(|h| h.value.as_str().split(';').next().unwrap_or("").trim());
    if !content_type.is_some_and(|ct| ct.eq_ignore_ascii_case("application/json")) {
        return Err((
            415,
            json_error("UNSUPPORTED_MEDIA_TYPE", "requires application/json"),
        ));
    }
    let too_large = || {
        (
            413,
            json_error("BODY_TOO_LARGE", "operator request exceeds 64 KiB"),
        )
    };
    if request
        .body_length()
        .is_some_and(|len| len as u64 > OPERATOR_BODY_MAX_BYTES)
    {
        return Err(too_large());
    }
    let mut body = Vec::new();
    request
        .as_reader()
        .take(OPERATOR_BODY_MAX_BYTES + 1)
        .read_to_end(&mut body)
        .map_err(|_| {
            (
                400,
                json_error("INVALID_BODY", "could not read request body"),
            )
        })?;
    if body.len() as u64 > OPERATOR_BODY_MAX_BYTES {
        return Err(too_large());
    }
    serde_json::from_slice(&body)
        .map_err(|_| (400, json_error("INVALID_JSON", "invalid JSON body")))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AdminCredential {
    Explicit,
    Cookie,
}

fn admin_bearer(request: &tiny_http::Request) -> Option<&str> {
    let value = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Authorization"))?
        .value
        .as_str();
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("Bearer") && !token.trim().is_empty()).then(|| token.trim())
}

fn verify_admin_or_metrics_auth(
    request: &tiny_http::Request,
    admin_token: Option<&str>,
    cookie_config: &pylon_auth::CookieConfig,
    session_store: &pylon_auth::SessionStore,
    accounts: &pylon_auth::AccountStore,
    runtime: &Runtime,
) -> bool {
    let metrics = std::env::var("PYLON_METRICS_TOKEN").unwrap_or_default();
    if admin_bearer(request).is_some_and(|token| {
        !metrics.is_empty() && pylon_auth::constant_time_eq(token.as_bytes(), metrics.as_bytes())
    }) {
        return true;
    }
    verify_admin_auth(
        request,
        admin_token,
        cookie_config,
        session_store,
        accounts,
        runtime,
    )
    .is_some()
}

fn verify_admin_auth(
    request: &tiny_http::Request,
    admin_token: Option<&str>,
    cookie_config: &pylon_auth::CookieConfig,
    session_store: &pylon_auth::SessionStore,
    accounts: &pylon_auth::AccountStore,
    runtime: &Runtime,
) -> Option<AdminCredential> {
    verify_admin_credentials(
        admin_bearer(request),
        request
            .headers()
            .iter()
            .find(|h| h.field.equiv("Cookie"))
            .map(|h| h.value.as_str()),
        admin_token,
        cookie_config,
        session_store,
        accounts,
        runtime,
    )
}

fn verify_admin_credentials(
    bearer: Option<&str>,
    cookies: Option<&str>,
    admin_token: Option<&str>,
    cookie_config: &pylon_auth::CookieConfig,
    session_store: &pylon_auth::SessionStore,
    accounts: &pylon_auth::AccountStore,
    runtime: &Runtime,
) -> Option<AdminCredential> {
    let is_admin_session = |token: &str| {
        session_store
            .get(token)
            .is_some_and(|session| admin_session_user(&session.user_id, accounts, runtime))
    };
    if let Some(token) = bearer {
        let token_matches = admin_token.is_some_and(|admin| {
            !admin.is_empty() && pylon_auth::constant_time_eq(token.as_bytes(), admin.as_bytes())
        });
        if token_matches || is_admin_session(token) {
            return Some(AdminCredential::Explicit);
        }
    }
    let cookies = cookies?;
    let token = pylon_auth::extract_session_cookie(cookies, &studio_cookie_name(cookie_config))
        .or_else(|| pylon_auth::extract_session_cookie(cookies, &cookie_config.name))?;
    is_admin_session(&token).then_some(AdminCredential::Cookie)
}

fn verify_global_admin_or_metrics_auth(
    request: &tiny_http::Request,
    admin_token: Option<&str>,
    cookie_config: &pylon_auth::CookieConfig,
    session_store: &pylon_auth::SessionStore,
    accounts: &pylon_auth::AccountStore,
    runtime: &Runtime,
) -> bool {
    let metrics = std::env::var("PYLON_METRICS_TOKEN").ok();
    verify_global_admin_or_metrics_auth_with_tokens(
        request,
        admin_token,
        metrics.as_deref(),
        cookie_config,
        session_store,
        accounts,
        runtime,
    )
}

fn verify_global_admin_or_metrics_auth_with_tokens(
    request: &tiny_http::Request,
    admin_token: Option<&str>,
    metrics_token: Option<&str>,
    cookie_config: &pylon_auth::CookieConfig,
    session_store: &pylon_auth::SessionStore,
    accounts: &pylon_auth::AccountStore,
    runtime: &Runtime,
) -> bool {
    // Preserve PYLON_METRICS_TOKEN for Stack0 Cloud's Data browser and `pylon data`
    // until the Cloud control plane provisions a dedicated data-browse/admin credential.
    if admin_bearer(request).is_some_and(|token| {
        metrics_token.is_some_and(|metrics| {
            !metrics.is_empty()
                && pylon_auth::constant_time_eq(token.as_bytes(), metrics.as_bytes())
        })
    }) {
        return true;
    }
    verify_global_admin_auth(
        request,
        admin_token,
        cookie_config,
        session_store,
        accounts,
        runtime,
    )
    .is_some()
}

fn verify_global_admin_auth(
    request: &tiny_http::Request,
    admin_token: Option<&str>,
    cookie_config: &pylon_auth::CookieConfig,
    session_store: &pylon_auth::SessionStore,
    accounts: &pylon_auth::AccountStore,
    runtime: &Runtime,
) -> Option<AdminCredential> {
    let is_global_admin_session = |token: &str| {
        session_store.get(token).is_some_and(|session| {
            session.tenant_id.is_none() && admin_session_user(&session.user_id, accounts, runtime)
        })
    };
    if let Some(token) = admin_bearer(request) {
        let token_matches = admin_token.is_some_and(|admin| {
            !admin.is_empty() && pylon_auth::constant_time_eq(token.as_bytes(), admin.as_bytes())
        });
        if token_matches || is_global_admin_session(token) {
            return Some(AdminCredential::Explicit);
        }
    }
    let cookies = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Cookie"))?
        .value
        .as_str();
    let token = pylon_auth::extract_session_cookie(cookies, &studio_cookie_name(cookie_config))
        .or_else(|| pylon_auth::extract_session_cookie(cookies, &cookie_config.name))?;
    is_global_admin_session(&token).then_some(AdminCredential::Cookie)
}

fn is_browsable_admin_entity(manifest: &pylon_kernel::AppManifest, name: &str) -> bool {
    !name.starts_with('_') && manifest.entities.iter().any(|e| e.name == name)
}

fn redact_admin_entity_row(
    manifest: &pylon_kernel::AppManifest,
    entity: &str,
    row: serde_json::Value,
) -> serde_json::Value {
    let entity_def = manifest.entities.iter().find(|e| e.name == entity);
    let non_null_encrypted: std::collections::HashSet<&str> = entity_def
        .into_iter()
        .flat_map(|def| def.fields.iter())
        .filter(|f| f.encrypted)
        .filter(|f| row.get(&f.name).is_some_and(|v| !v.is_null()))
        .map(|f| f.name.as_str())
        .collect();

    let mut projected =
        pylon_router::project_row_for_wire(manifest, &manifest.auth.user, entity, row);

    if let Some(obj) = projected.as_object_mut() {
        if entity == manifest.auth.user.entity {
            for key in [
                "passwordHash",
                "password_hash",
                "totpSecret",
                "totp_secret",
                "totpBackupCodes",
                "totp_backup_codes",
            ] {
                obj.remove(key);
            }
        }
        if let Some(def) = entity_def {
            for field in def.fields.iter().filter(|f| f.encrypted) {
                if non_null_encrypted.contains(field.name.as_str()) {
                    obj.insert(
                        field.name.clone(),
                        serde_json::Value::String("[encrypted]".into()),
                    );
                } else {
                    obj.remove(&field.name);
                }
            }
        }
    }
    projected
}

#[cfg(test)]
mod admin_entities_tests {
    use super::*;
    use pylon_kernel::{AppManifest, ManifestEntity, ManifestField};
    use serde_json::json;

    fn field(name: &str, field_type: &str) -> ManifestField {
        ManifestField {
            name: name.into(),
            field_type: field_type.into(),
            optional: true,
            unique: false,
            crdt: None,
            server_only: false,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
        }
    }

    fn test_manifest() -> AppManifest {
        let mut manifest = AppManifest {
            manifest_version: 1,
            name: "admin-entities-unit".into(),
            version: "0.1.0".into(),
            ..Default::default()
        };
        manifest.entities = vec![
            ManifestEntity {
                name: "User".into(),
                fields: vec![
                    field("isAdmin", "bool"),
                    field("email", "string"),
                    field("passwordHash", "string"),
                    field("password_hash", "string"),
                    field("totpSecret", "string"),
                    field("totp_secret", "string"),
                    field("totpBackupCodes", "string"),
                    field("totp_backup_codes", "string"),
                ],
                ..Default::default()
            },
            ManifestEntity {
                name: "Note".into(),
                fields: vec![
                    field("name", "string"),
                    ManifestField {
                        server_only: true,
                        ..field("internalFlag", "string")
                    },
                    ManifestField {
                        encrypted: true,
                        server_only: true,
                        ..field("secret", "string")
                    },
                    ManifestField {
                        encrypted: true,
                        server_only: false,
                        ..field("syntheticEncrypted", "string")
                    },
                ],
                ..Default::default()
            },
            ManifestEntity {
                name: "_Connection".into(),
                fields: vec![field("provider", "string")],
                ..Default::default()
            },
        ];
        manifest.auth.user.entity = "User".into();
        manifest.auth.user.admin_field = Some("isAdmin".into());
        manifest
    }

    fn request_with_header(name: &str, value: &str) -> tiny_http::Request {
        tiny_http::Request::from(
            tiny_http::TestRequest::new()
                .with_method(Method::Get)
                .with_path("/admin/entities/Note")
                .with_header(Header::from_bytes(name, value).unwrap()),
        )
    }

    #[test]
    fn browsable_admin_entity_rejects_underscore_and_undeclared() {
        let manifest = test_manifest();
        assert!(is_browsable_admin_entity(&manifest, "User"));
        assert!(is_browsable_admin_entity(&manifest, "Note"));
        assert!(!is_browsable_admin_entity(&manifest, "_Connection"));
        assert!(!is_browsable_admin_entity(&manifest, "_Unknown"));
        assert!(!is_browsable_admin_entity(&manifest, "NonExistent"));
        assert!(!is_browsable_admin_entity(&manifest, ""));
    }

    #[test]
    fn redact_admin_entity_row_strips_secrets_and_masks_encrypted() {
        let manifest = test_manifest();

        let note_row = json!({
            "id": "note-1",
            "name": "public-title",
            "internalFlag": "server-only-secret",
            "secret": "decrypted-api-key",
            "syntheticEncrypted": null,
            "undeclaredCol": "should-drop",
            "_internal": "should-drop"
        });
        let redacted_note = redact_admin_entity_row(&manifest, "Note", note_row);
        assert_eq!(redacted_note.get("id"), Some(&json!("note-1")));
        assert_eq!(redacted_note.get("name"), Some(&json!("public-title")));
        assert_eq!(redacted_note.get("secret"), Some(&json!("[encrypted]")));
        assert!(redacted_note.get("internalFlag").is_none());
        assert!(redacted_note.get("syntheticEncrypted").is_none());
        assert!(redacted_note.get("undeclaredCol").is_none());
        assert!(redacted_note.get("_internal").is_none());

        let note_null_secret = json!({
            "id": "note-2",
            "name": "no-secret",
            "secret": null,
            "syntheticEncrypted": "raw-plaintext"
        });
        let redacted_null = redact_admin_entity_row(&manifest, "Note", note_null_secret);
        assert!(redacted_null.get("secret").is_none());
        assert_eq!(
            redacted_null.get("syntheticEncrypted"),
            Some(&json!("[encrypted]"))
        );

        let user_row = json!({
            "id": "u-1",
            "email": "admin@example.test",
            "isAdmin": true,
            "passwordHash": "$argon2id$hash",
            "password_hash": "$argon2id$hash2",
            "totpSecret": "JBSWY3DPEHPK3PXP",
            "totp_secret": "JBSWY3DPEHPK3PXP",
            "totpBackupCodes": "code1,code2",
            "totp_backup_codes": "code3,code4"
        });
        let redacted_user = redact_admin_entity_row(&manifest, "User", user_row);
        assert_eq!(redacted_user.get("id"), Some(&json!("u-1")));
        assert_eq!(
            redacted_user.get("email"),
            Some(&json!("admin@example.test"))
        );
        for secret_key in [
            "passwordHash",
            "password_hash",
            "totpSecret",
            "totp_secret",
            "totpBackupCodes",
            "totp_backup_codes",
        ] {
            assert!(
                redacted_user.get(secret_key).is_none(),
                "{secret_key} leaked in redacted User row: {redacted_user}"
            );
        }
    }

    #[test]
    fn global_admin_or_metrics_auth_enforces_scope_and_tokens() {
        let mut manifest = AppManifest {
            manifest_version: 1,
            name: "admin-entities-auth-unit".into(),
            version: "0.1.0".into(),
            ..Default::default()
        };
        manifest.entities = vec![ManifestEntity {
            name: "User".into(),
            fields: vec![field("isAdmin", "bool"), field("email", "string")],
            ..Default::default()
        }];
        manifest.auth.user.entity = "User".into();
        manifest.auth.user.admin_field = Some("isAdmin".into());
        let runtime = Runtime::in_memory(manifest).unwrap();
        let admin_id = runtime
            .insert(
                "User",
                &json!({"email": "admin@example.test", "isAdmin": true}),
            )
            .unwrap();
        let regular_id = runtime
            .insert(
                "User",
                &json!({"email": "user@example.test", "isAdmin": false}),
            )
            .unwrap();

        let cookie_config = pylon_auth::CookieConfig {
            name: "test_session".into(),
            domain: None,
            secure: false,
            same_site: pylon_auth::SameSite::Lax,
            max_age_secs: 3600,
            path: "/".into(),
        };
        let sessions = pylon_auth::SessionStore::new();
        let accounts = pylon_auth::AccountStore::new();

        let unscoped_admin = sessions.create(admin_id.clone());
        let tenant_admin = sessions.create(admin_id);
        assert!(sessions.set_tenant(&tenant_admin.token, Some("org-1".into())));
        let regular_session = sessions.create(regular_id);

        let admin_tok = Some("unit-admin-token");
        let metrics_tok = Some("unit-metrics-token");

        // Metrics token accepted by verify_global_admin_or_metrics_auth_with_tokens,
        // rejected by verify_global_admin_auth.
        let metrics_req = request_with_header("Authorization", "Bearer unit-metrics-token");
        assert!(verify_global_admin_or_metrics_auth_with_tokens(
            &metrics_req,
            admin_tok,
            metrics_tok,
            &cookie_config,
            &sessions,
            &accounts,
            &runtime,
        ));
        assert!(verify_global_admin_auth(
            &metrics_req,
            admin_tok,
            &cookie_config,
            &sessions,
            &accounts,
            &runtime,
        )
        .is_none());

        // Admin token accepted.
        let admin_req = request_with_header("Authorization", "Bearer unit-admin-token");
        assert!(verify_global_admin_or_metrics_auth_with_tokens(
            &admin_req,
            admin_tok,
            metrics_tok,
            &cookie_config,
            &sessions,
            &accounts,
            &runtime,
        ));

        // Unscoped admin session accepted via bearer and cookie.
        let unscoped_bearer =
            request_with_header("Authorization", &format!("Bearer {}", unscoped_admin.token));
        assert!(verify_global_admin_or_metrics_auth_with_tokens(
            &unscoped_bearer,
            admin_tok,
            metrics_tok,
            &cookie_config,
            &sessions,
            &accounts,
            &runtime,
        ));
        let unscoped_cookie = request_with_header(
            "Cookie",
            &format!("{}={}", cookie_config.name, unscoped_admin.token),
        );
        assert!(verify_global_admin_or_metrics_auth_with_tokens(
            &unscoped_cookie,
            admin_tok,
            metrics_tok,
            &cookie_config,
            &sessions,
            &accounts,
            &runtime,
        ));

        // Tenant-scoped admin session rejected via bearer and cookie.
        let scoped_bearer =
            request_with_header("Authorization", &format!("Bearer {}", tenant_admin.token));
        assert!(!verify_global_admin_or_metrics_auth_with_tokens(
            &scoped_bearer,
            admin_tok,
            metrics_tok,
            &cookie_config,
            &sessions,
            &accounts,
            &runtime,
        ));
        let scoped_cookie = request_with_header(
            "Cookie",
            &format!("{}={}", cookie_config.name, tenant_admin.token),
        );
        assert!(!verify_global_admin_or_metrics_auth_with_tokens(
            &scoped_cookie,
            admin_tok,
            metrics_tok,
            &cookie_config,
            &sessions,
            &accounts,
            &runtime,
        ));

        // Regular non-admin session rejected.
        let regular_req = request_with_header(
            "Authorization",
            &format!("Bearer {}", regular_session.token),
        );
        assert!(!verify_global_admin_or_metrics_auth_with_tokens(
            &regular_req,
            admin_tok,
            metrics_tok,
            &cookie_config,
            &sessions,
            &accounts,
            &runtime,
        ));
    }
}

fn admin_session_user(uid: &str, accounts: &pylon_auth::AccountStore, runtime: &Runtime) -> bool {
    // Studio operators are admins of the deployment by definition, and own no
    // row in the app's User entity for the checks below to find. Without this,
    // an operator loads Studio and every /admin/* panel in it 401s.
    if pylon_auth::operator::find_by_user_id(accounts, uid).is_some() {
        return true;
    }
    let user_entity = runtime.manifest().auth.user.entity.as_str();
    use pylon_http::DataStore as _;
    let row = runtime.get_by_id(user_entity, uid).ok().flatten();
    let admin_field = runtime
        .manifest()
        .auth
        .user
        .admin_field
        .as_deref()
        .filter(|f| !f.is_empty());
    let field_ok = match (admin_field, row.as_ref()) {
        (Some(field), Some(row)) => match row.get(field) {
            Some(v) if v.is_boolean() => v.as_bool().unwrap_or(false),
            Some(v) if v.is_string() => {
                let s = v.as_str().unwrap_or("").to_ascii_lowercase();
                s == "true" || s == "1" || s == "admin"
            }
            _ => false,
        },
        _ => false,
    };
    if field_ok {
        return true;
    }
    // PYLON_ADMIN_EMAILS allowlist (case-insensitive, emailVerified
    // required). Matches the dispatcher's promotion rules — same
    // user set "is admin" via either path.
    let allow: Vec<String> = std::env::var("PYLON_ADMIN_EMAILS")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if allow.is_empty() {
        return false;
    }
    let Some(row) = row else {
        return false;
    };
    let email = row
        .get("email")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let verified = row
        .get("emailVerified")
        .or_else(|| row.get("email_verified"))
        .map(|v| match v {
            serde_json::Value::Bool(b) => *b,
            serde_json::Value::String(s) => !s.is_empty() && !s.eq_ignore_ascii_case("false"),
            _ => false,
        })
        .unwrap_or(false);
    verified && email.map(|e| allow.contains(&e)).unwrap_or(false)
}

/// The frame of the Studio pages that the server renders itself: sign in, no
/// operators, and access denied. The server refuses to serve the Studio
/// bundle on these pages, so they are plain HTML with no script.
///
/// The colors are the ones the Studio bundle uses
/// (`crates/studio_api/web/src/index.css`). `light-dark()` follows the system
/// color scheme.
const STUDIO_PAGE_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark">
<title>__TITLE__</title>
<style>
  :root {
    color-scheme: light dark;
    --bg: light-dark(oklch(0.981 0.001 270), oklch(0.13 0.003 270));
    --panel: light-dark(oklch(1 0 0), oklch(0.155 0.003 270));
    --fg: light-dark(oklch(0.21 0.006 270), oklch(0.93 0.003 270));
    --muted: light-dark(oklch(0.5 0.008 270), oklch(0.66 0.008 270));
    --border: light-dark(oklch(0.916 0.002 270), oklch(0.26 0.005 270));
    --input: light-dark(oklch(0.86 0.003 270), oklch(0.33 0.006 270));
    --code: light-dark(oklch(0.966 0.001 270), oklch(0.205 0.004 270));
    --primary: light-dark(oklch(0.52 0.19 257), oklch(0.66 0.17 255));
    --primary-fg: light-dark(oklch(0.99 0 0), oklch(0.16 0.02 255));
    --err: light-dark(oklch(0.53 0.2 27), oklch(0.72 0.17 22));
  }
  * { box-sizing: border-box; }
  body { margin: 0; min-height: 100vh; display: grid; place-items: center; padding: 24px 16px; background: var(--bg); color: var(--fg); font: 13px/1.45 ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif; -webkit-font-smoothing: antialiased; }
  main { width: 100%; max-width: 360px; }
  .brand { display: flex; align-items: center; gap: 8px; margin-bottom: 16px; font-weight: 600; }
  .mark { display: grid; place-items: center; width: 20px; height: 20px; border-radius: 4px; background: var(--primary); color: var(--primary-fg); }
  .card { padding: 20px; background: var(--panel); border: 1px solid var(--border); border-radius: 8px; }
  h1 { margin: 0 0 4px; font-size: 15px; font-weight: 600; }
  p { margin: 0 0 12px; color: var(--muted); }
  ol { margin: 0 0 12px; padding-left: 18px; color: var(--muted); }
  li { margin-bottom: 8px; }
  label { display: block; margin: 12px 0 4px; font-size: 12px; font-weight: 500; }
  input { width: 100%; height: 32px; padding: 0 8px; font: inherit; color: inherit; background: var(--panel); border: 1px solid var(--input); border-radius: 6px; }
  input:focus-visible, button:focus-visible, a:focus-visible { outline: 2px solid var(--primary); outline-offset: 1px; }
  button, a.btn { display: block; width: 100%; height: 32px; margin-top: 16px; padding: 0 12px; font: inherit; font-weight: 500; line-height: 32px; text-align: center; text-decoration: none; color: var(--primary-fg); background: var(--primary); border: 0; border-radius: 6px; cursor: default; }
  button:hover, a.btn:hover { filter: brightness(1.08); }
  pre { margin: 6px 0 0; padding: 8px 10px; background: var(--code); border: 1px solid var(--border); border-radius: 6px; overflow-x: auto; color: var(--fg); }
  code { font-family: ui-monospace, "SF Mono", Menlo, Consolas, monospace; font-size: 12px; }
  .hint { margin: 16px 0 0; padding-top: 12px; border-top: 1px solid var(--border); font-size: 12px; color: var(--muted); }
  @media (max-width: 767px) { input { height: 36px; font-size: 16px; } button, a.btn { height: 36px; line-height: 36px; } }
  .err { margin: 12px 0 0; padding: 8px 10px; border: 1px solid color-mix(in oklab, var(--err) 45%, transparent); background: color-mix(in oklab, var(--err) 10%, transparent); border-radius: 6px; color: var(--err); }
</style>
</head>
<body>
<main>
<div class="brand"><span class="mark" aria-hidden="true"><svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round"><path d="M13 2 4 14h7l-1 8 9-12h-7z"/></svg></span>Pylon Studio</div>
__BODY__
</main>
</body>
</html>"##;

/// Fill [`STUDIO_PAGE_HTML`]. `title` and `body` are trusted HTML: the caller
/// escapes any value that comes from a request.
fn studio_page_html(title: &str, body: &str) -> String {
    // The body goes in last, so text inside it is never read as a placeholder.
    STUDIO_PAGE_HTML
        .replace("__TITLE__", title)
        .replace("__BODY__", body)
}

/// The operator sign-in form.
///
/// The field is the operator's own password. A leaked form gives up one
/// credential that can be revoked, not the superuser secret of the deployment.
///
/// `any_operators` changes the page for a Pylon that has no operator: there is
/// nothing to sign in as, and a browser cannot create an operator. Creating
/// the first operator takes local access or the admin token, so the page
/// shows the command to run.
fn studio_login_html(error: Option<&str>, any_operators: bool) -> String {
    let err_html = error
        .map(|e| format!(r#"<div class="err" role="alert">{}</div>"#, html_escape(e)))
        .unwrap_or_default();
    let body = if any_operators {
        r##"<form class="card" method="POST" action="/studio/login" autocomplete="off">
  <h1>Sign in</h1>
  <p>Use your Studio operator account.</p>
  __ERR__
  <label for="username">Username</label>
  <input id="username" name="username" type="text" autocomplete="username" autofocus required>
  <label for="password">Password</label>
  <input id="password" name="password" type="password" autocomplete="current-password" required>
  <button type="submit">Sign in</button>
  <p class="hint">To reset a password, run <code>pylon admin passwd &lt;username&gt;</code> in the project directory.</p>
</form>"##
    } else {
        r##"<div class="card">
  <h1>No operators yet</h1>
  <p>Studio needs an operator account. This Pylon has none.</p>
  __ERR__
  <ol>
    <li>Run this command on the machine that runs Pylon:
      <pre><code>pylon admin create &lt;username&gt;</code></pre>
    </li>
    <li>Reload this page and sign in.</li>
  </ol>
  <p class="hint">If Pylon does not run at <code>http://127.0.0.1:4321</code>, add <code>--url &lt;url&gt;</code> to the command. If Pylon runs with <code>PYLON_ADMIN_TOKEN</code>, set the same variable for the command. If the admins of the app are app users, set <code>PYLON_ADMIN_EMAILS</code> or <code>auth.user.adminField</code> and sign in through the app.</p>
</div>"##
    };
    studio_page_html(
        "Pylon Studio &middot; sign in",
        &body.replace("__ERR__", &err_html),
    )
}

/// HTML-escape for values interpolated into the pages above.
fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Does this URL want the Studio shell HTML?
///
/// Studio routes client-side but writes real URLs (`/studio/health`,
/// `/studio/e/User`), so every path under `/studio/` that isn't one of the
/// framework's own endpoints has to return the shell — otherwise a refresh or
/// a pasted deep link 404s, which is exactly what the URL scheme was added to
/// fix.
///
/// Endpoints carved out here serve their own thing and must not be shadowed:
/// `logout` redirects, `extensions.js` is JavaScript. They're matched exactly,
/// because a `starts_with` would also swallow a page id that merely begins
/// with the same letters.
///
/// Note the deliberate absence of a `starts_with("/studio")` anywhere: that
/// exact bug once made the runtime swallow app routes like `/studios` and
/// `/studio-tour`. The prefix must be `/studio/` with the slash, or the whole
/// string `/studio`.
/// Header the Studio page sets on its API calls, so the server knows the
/// call is Studio's and may use the operator session.
pub(crate) const STUDIO_HEADER: &str = "x-pylon-studio";

/// Cookie that carries a Studio operator's session. Separate from the app's
/// session cookie, so signing in to Studio does not sign anyone in to the
/// app, and signing out of the app does not end the Studio session.
pub(crate) fn studio_cookie_name(cookie: &pylon_auth::CookieConfig) -> String {
    format!("{}_studio", cookie.name)
}

/// Whether a request is Studio's: a Studio page or endpoint (`/studio`,
/// `/studio/...`), the admin API (`/admin/...`, `/api/admin/...`), or an API
/// call carrying [`STUDIO_HEADER`]. Only these may act as an operator.
pub(crate) fn is_studio_request(url: &str, has_studio_header: bool) -> bool {
    let path = url.split('?').next().unwrap_or(url);
    has_studio_header
        || path == "/studio"
        || path.starts_with("/studio/")
        || path.starts_with("/admin/")
        || path.starts_with("/api/admin/")
}

/// Make an operator session anonymous. Operators own no row in the app's
/// User entity; on the app's routes their session must not act as a user.
pub(crate) fn drop_operator_identity(
    accounts: &pylon_auth::AccountStore,
    auth_ctx: &mut pylon_auth::AuthContext,
) {
    if auth_ctx.is_api_key_auth() {
        return;
    }
    let Some(uid) = auth_ctx.user_id.as_deref() else {
        return;
    };
    // The prefix check keeps app users off the store lookup; the lookup keeps
    // an app whose own ids start with `op_` from losing its users.
    if pylon_auth::operator::is_operator_user_id(uid)
        && pylon_auth::operator::find_by_user_id(accounts, uid).is_some()
    {
        *auth_ctx = pylon_auth::AuthContext::anonymous();
    }
}

/// Response header set when the request's bearer token resolved to no one:
/// an unknown, expired or revoked session token, or an operator session on
/// an app route. A client that stored the token clears it on this header.
pub(crate) const BEARER_REJECTED_HEADER: &str = "X-Pylon-Bearer-Rejected";

fn is_studio_shell_path(url: &str) -> bool {
    let path = url.split('?').next().unwrap_or(url);
    if path == "/studio" || path == "/studio/" {
        return true;
    }
    let Some(rest) = path.strip_prefix("/studio/") else {
        return false;
    };
    !matches!(
        rest.trim_end_matches('/'),
        "login" | "logout" | "extensions.js"
    ) && !rest.starts_with("modules/")
}

#[cfg(test)]
mod studio_shell_path_tests {
    use super::is_studio_shell_path;

    #[test]
    fn serves_the_shell_for_client_routes() {
        for p in [
            "/studio",
            "/studio/",
            "/studio/overview",
            "/studio/health",
            "/studio/e/User",
            "/studio/e/User/",
            "/studio/custom-extension-page",
            "/studio/health?tab=1",
        ] {
            assert!(is_studio_shell_path(p), "{p} should render the shell");
        }
    }

    #[test]
    fn does_not_shadow_the_frameworks_own_studio_endpoints() {
        for p in [
            "/studio/login",
            "/studio/logout",
            "/studio/extensions.js",
            "/studio/modules/react.js",
        ] {
            assert!(!is_studio_shell_path(p), "{p} must keep its own handler");
        }
    }

    #[test]
    fn does_not_swallow_app_routes_that_merely_start_with_studio() {
        // The prefix trap this file has hit before: a bare
        // `starts_with("/studio")` 404'd legitimate app pages.
        for p in ["/studios", "/studio-tour", "/studiox/y", "/", "/api/studio"] {
            assert!(!is_studio_shell_path(p), "{p} belongs to the app");
        }
    }

    #[test]
    fn a_page_id_beginning_like_a_reserved_endpoint_still_routes() {
        // `logout-history` starts with "logout"; exact matching is what keeps
        // it a page rather than a redirect.
        for p in ["/studio/logout-history", "/studio/extensions.json"] {
            assert!(is_studio_shell_path(p), "{p} should render the shell");
        }
    }
}

/// Who may load Studio.
///
/// Studio renders live rows, the whole schema, and operational controls, so it
/// requires a *person*: a signed-in user that this app's own admin designation
/// — `auth.user.adminField` or `PYLON_ADMIN_EMAILS`, both applied by
/// [`lift_admin`] — considers an admin.
///
/// Deliberately NOT sufficient:
///
/// - **`PYLON_ADMIN_TOKEN`.** A shared secret is not an identity. It has no
///   user row, no email, and nothing to attribute a destructive row edit to,
///   and reaching Studio with it meant pasting the production superuser secret
///   into a browser form that parked it in `localStorage`, readable by any XSS
///   on the origin. The token stays valid for the machine-facing `/admin/*`
///   endpoints, whose callers are deploy scripts with no session to speak of.
///   [`pylon_auth::AuthContext::admin`] fabricates the user id `__admin__`,
///   which owns no row in the User entity — that is what the row check rejects.
/// - **Guests.** A guest id exists so a cart can outlive a page load, not to
///   identify anyone.
/// - **API keys.** A `pk.*` token carries the scope its issuer chose;
///   `lift_admin` already refuses to promote one, and Studio is not a scope.
/// - **Dev mode.** The previous gate skipped every check whenever
///   `PYLON_DEV_MODE` was set, so `pylon dev` served the entire data model —
///   every entity, field, function and policy name — to any unauthenticated
///   caller that could reach the port. A LAN peer, an ngrok tunnel and a
///   forwarded Codespace port all qualify.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StudioAccess {
    /// Signed-in admin user. Serve Studio.
    Granted,
    /// A real user, but not an admin of this app. Say so rather than bouncing
    /// them back through a login they already passed.
    NotAdmin,
    /// No usable identity. Send them to the app's login page.
    Anonymous,
}

/// Resolve [`StudioAccess`] for a request whose `auth_ctx` has already been
/// through [`lift_admin`].
// ---------------------------------------------------------------------------
// Studio access tickets — one-command owner sign-in (`pylon studio`)
//
// The operator never sees the app's admin token. The control plane (which
// holds the token) POSTs /admin/studio-ticket to mint a single-use,
// short-lived ticket; the browser then GETs /studio/enter?ticket=<t>, which
// consumes it and mints an operator session. The ticket is bound to a
// reserved `cloud-owner` operator, so the existing studio_access() operator
// grant applies unchanged — no new grant path in the security-critical gate.
// ---------------------------------------------------------------------------

/// Username of the reserved operator that studio tickets sign in as. It is
/// created on first ticket mint. Its password is random and never surfaced,
/// so it is a ticket-only identity, not a standing password login.
const STUDIO_TICKET_OPERATOR: &str = "cloud-owner";

/// A minted ticket's lifetime. The control plane mints it and opens the
/// browser at once, so two minutes is ample and keeps the window tight.
const STUDIO_TICKET_TTL_SECS: u64 = 120;

fn studio_epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[allow(clippy::type_complexity)]
fn studio_ticket_store(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, (String, u64)>> {
    static STORE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, (String, u64)>>,
    > = std::sync::OnceLock::new();
    STORE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Mint a single-use studio ticket bound to `operator_user_id`. Returns the
/// opaque ticket string (64 hex chars from the platform CSPRNG).
fn mint_studio_ticket(operator_user_id: &str) -> String {
    use rand::RngCore as _;
    let mut raw = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut raw);
    let ticket: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let now = studio_epoch_secs();
    let mut store = studio_ticket_store().lock().unwrap();
    // Prune expired entries so unclaimed tickets can't grow the map unbounded.
    store.retain(|_, (_, exp)| *exp > now);
    store.insert(
        ticket.clone(),
        (operator_user_id.to_string(), now + STUDIO_TICKET_TTL_SECS),
    );
    ticket
}

/// Consume a studio ticket. Returns the bound operator user id when the ticket
/// is present and unexpired, and removes it so it works only once.
fn consume_studio_ticket(ticket: &str) -> Option<String> {
    if ticket.is_empty() {
        return None;
    }
    let mut store = studio_ticket_store().lock().unwrap();
    let (user_id, expiry) = store.remove(ticket)?;
    if expiry <= studio_epoch_secs() {
        return None;
    }
    Some(user_id)
}

/// Find or create the reserved studio-ticket operator, returning its user id.
fn ensure_studio_ticket_operator(accounts: &pylon_auth::AccountStore) -> Option<String> {
    let find = || {
        pylon_auth::operator::list(accounts)
            .into_iter()
            .find(|o| o.username == STUDIO_TICKET_OPERATOR)
            .map(|o| o.user_id)
    };
    if let Some(uid) = find() {
        return Some(uid);
    }
    // First mint: create it with a random, never-returned password. On a lost
    // race with a concurrent mint, `create` errors and we look it up instead.
    use rand::RngCore as _;
    let mut raw = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut raw);
    let pw: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    match pylon_auth::operator::create(accounts, STUDIO_TICKET_OPERATOR, &pw) {
        Ok(op) => Some(op.user_id),
        Err(_) => find(),
    }
}

#[cfg(test)]
mod studio_ticket_tests {
    use super::*;

    #[test]
    fn ticket_is_single_use() {
        let uid = "op_single_use".to_string();
        let t = mint_studio_ticket(&uid);
        assert_eq!(consume_studio_ticket(&t), Some(uid)); // first use signs in
        assert_eq!(consume_studio_ticket(&t), None); // reuse is rejected
    }

    #[test]
    fn ticket_rejects_empty_unknown_and_expired() {
        assert_eq!(consume_studio_ticket(""), None);
        assert_eq!(consume_studio_ticket("not-a-real-ticket"), None);
        // An already-expired entry is rejected, not signed in.
        studio_ticket_store()
            .lock()
            .unwrap()
            .insert("stale".into(), ("op_x".into(), 1));
        assert_eq!(consume_studio_ticket("stale"), None);
    }
}

pub(crate) fn studio_access(
    runtime: &Runtime,
    accounts: &pylon_auth::AccountStore,
    auth_ctx: &pylon_auth::AuthContext,
) -> StudioAccess {
    // `is_authenticated()` is already "real user id AND not a guest".
    let authenticated = auth_ctx.is_authenticated();
    let uid = auth_ctx.user_id.clone().unwrap_or_default();
    let is_operator =
        authenticated && pylon_auth::operator::find_by_user_id(accounts, &uid).is_some();
    let user_row_exists = authenticated
        && !is_operator
        && runtime
            .get_by_id(runtime.manifest().auth.user.entity.as_str(), &uid)
            .ok()
            .flatten()
            .is_some();
    studio_access_for(
        auth_ctx.is_api_key_auth(),
        authenticated,
        user_row_exists,
        is_operator,
        auth_ctx.is_admin,
    )
}

/// Pure core of [`studio_access`]. Split out from the store lookups so the
/// table below can drive every combination without standing up a Runtime.
///
/// An operator needs no `is_admin` check: being an operator is the grant.
/// [`lift_operator`] sets `is_admin` on the context for the API calls Studio
/// then makes, but this gate must not depend on that having run — a Studio
/// that opens only because a second, separate function did its job is one
/// refactor away from opening when it didn't.
fn studio_access_for(
    is_api_key: bool,
    is_authenticated: bool,
    user_row_exists: bool,
    is_operator: bool,
    is_admin: bool,
) -> StudioAccess {
    if is_api_key || !is_authenticated {
        return StudioAccess::Anonymous;
    }
    if is_operator {
        return StudioAccess::Granted;
    }
    if !user_row_exists {
        return StudioAccess::Anonymous;
    }
    if is_admin {
        StudioAccess::Granted
    } else {
        StudioAccess::NotAdmin
    }
}

/// Lift `is_admin` for a Studio operator's session.
///
/// Runs alongside [`lift_admin`], which can't do this job: it resolves the
/// app's User entity, and an operator deliberately owns no row there. Without
/// it an operator would pass the Studio gate and then watch every panel fail —
/// `/api/entities/*` is policy-gated and `/admin/*` needs admin, so a Studio
/// that loads but reads nothing is not access.
///
/// Scoped to the API dispatcher on purpose. SSR auth
/// (`frontend::resolve_request_auth`) does not lift operators, so ops staff
/// don't silently become admins of the app's own pages. An operator credential
/// exists to run the deployment, not to browse the product as a superuser.
pub(crate) fn lift_operator(
    accounts: &pylon_auth::AccountStore,
    auth_ctx: &mut pylon_auth::AuthContext,
) {
    if auth_ctx.is_admin || auth_ctx.is_api_key_auth() || !auth_ctx.is_authenticated() {
        return;
    }
    let Some(uid) = auth_ctx.user_id.clone() else {
        return;
    };
    // Cheap prefix check first: almost every session is an app user, and none
    // of them should pay a store lookup for a branch that cannot apply.
    if !pylon_auth::operator::is_operator_user_id(&uid) {
        return;
    }
    if pylon_auth::operator::find_by_user_id(accounts, &uid).is_some() {
        auth_ctx.is_admin = true;
        if !auth_ctx.roles.iter().any(|r| r == "admin") {
            auth_ctx.roles.push("admin".into());
        }
    }
}

#[cfg(test)]
mod studio_access_tests {
    use super::{studio_access_for, StudioAccess};

    /// Named args — a bare `studio_access_for(false, true, true, true)` at each
    /// call site is unreadable and easy to transpose.
    fn access(
        is_api_key: bool,
        is_authenticated: bool,
        user_row_exists: bool,
        is_admin: bool,
    ) -> StudioAccess {
        studio_access_for(
            is_api_key,
            is_authenticated,
            user_row_exists,
            /* is_operator */ false,
            is_admin,
        )
    }

    /// Same, for a session that resolved to a Studio operator.
    fn operator_access(is_api_key: bool, is_authenticated: bool) -> StudioAccess {
        studio_access_for(
            is_api_key,
            is_authenticated,
            /* user_row_exists */ false,
            /* is_operator */ true,
            /* is_admin */ false,
        )
    }

    #[test]
    fn signed_in_admin_user_is_the_only_way_in() {
        assert_eq!(access(false, true, true, true), StudioAccess::Granted);
    }

    #[test]
    fn admin_token_alone_never_opens_studio() {
        // `AuthContext::admin()` — what PYLON_ADMIN_TOKEN produces — is
        // authenticated and is_admin, but its `__admin__` user id owns no row
        // in the User entity. Studio is for people; the token keeps working on
        // /admin/* where the caller is a script.
        assert_eq!(
            access(false, true, /* user_row_exists */ false, true),
            StudioAccess::Anonymous
        );
    }

    #[test]
    fn anonymous_is_refused() {
        assert_eq!(access(false, false, false, false), StudioAccess::Anonymous);
    }

    #[test]
    fn guest_is_refused() {
        // `is_authenticated()` is already false for a guest, so a guest looks
        // identical to anonymous here. Pinned so a future change that starts
        // treating guests as authenticated has to confront this line.
        assert_eq!(access(false, false, true, false), StudioAccess::Anonymous);
    }

    #[test]
    fn api_key_is_refused_even_for_an_admin_user() {
        // A scoped `pk.*` token minted for an admin's account must not inherit
        // Studio. Belt and braces: `lift_admin` also refuses to promote an
        // API-key context, so `is_admin` should already be false — this pins
        // the outcome even if that ever regresses.
        assert_eq!(
            access(/* is_api_key */ true, true, true, true),
            StudioAccess::Anonymous
        );
    }

    #[test]
    fn signed_in_non_admin_is_told_so_not_redirected() {
        // Distinct from Anonymous on purpose: bouncing a signed-in user to a
        // login they already passed is a loop, not a fix.
        assert_eq!(access(false, true, true, false), StudioAccess::NotAdmin);
    }

    #[test]
    fn an_operator_gets_in_without_an_app_user_row() {
        // The whole point of operators: a Pylon with no users at all — an
        // API-only backend, a brand-new project — still has a way in.
        assert_eq!(
            operator_access(/* is_api_key */ false, /* is_authenticated */ true),
            StudioAccess::Granted
        );
    }

    #[test]
    fn an_operator_grant_does_not_depend_on_is_admin_having_been_lifted() {
        // `lift_operator` sets is_admin for the API calls Studio makes, but the
        // gate resolves the operator itself. If this ever starts requiring
        // is_admin, an ordering change elsewhere silently locks operators out.
        assert_eq!(
            studio_access_for(false, true, false, true, /* is_admin */ false),
            StudioAccess::Granted
        );
    }

    #[test]
    fn an_operator_presenting_an_api_key_is_still_refused() {
        // Operators are a login, not a scope. A `pk.*` token must not inherit
        // Studio just because it resolved to an operator's id.
        assert_eq!(
            operator_access(/* is_api_key */ true, true),
            StudioAccess::Anonymous
        );
    }

    #[test]
    fn a_deleted_operator_loses_access_even_with_a_live_session() {
        // `pylon admin rm` deletes the credential; the cookie can outlive it.
        // Once the operator no longer resolves, `is_operator` is false and
        // there's no app User row to fall back on.
        assert_eq!(
            studio_access_for(false, true, false, /* is_operator */ false, false),
            StudioAccess::Anonymous
        );
    }

    #[test]
    fn a_session_whose_user_row_was_deleted_is_refused() {
        // Deleting the User row is how an operator revokes a person. The
        // session cookie can outlive it; access must not.
        assert_eq!(
            access(false, true, /* user_row_exists */ false, true),
            StudioAccess::Anonymous
        );
    }
}

/// The page for a signed-in user who is not an admin. The session works, so
/// the server does not send the user back to the sign-in page. The page says
/// what is wrong and links to sign out.
fn studio_no_access_html() -> String {
    studio_page_html(
        "Pylon Studio &middot; access denied",
        r##"<div class="card">
  <h1>Studio access denied</h1>
  <p>Your account is signed in, but it is not an admin of this Pylon.</p>
  <a class="btn" href="/studio/logout">Sign out</a>
  <p class="hint">To get access, ask the person who runs this Pylon to make your account an admin.</p>
</div>"##,
    )
}

/// Tiny URL-decoder for form-encoded field values.
/// Handles `%xx` escapes; `+` → space conversion happens at the
/// caller. Doesn't allocate when there's nothing to decode.
fn percent_decode_str(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_digit(bytes[i + 1]), hex_digit(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Bundle of the four auth-state stores. Built in one place so backend
/// selection (Postgres vs. SQLite) is consistent across them — there's
/// no scenario where sessions live in PG but accounts live in a sibling
/// SQLite file. Selection rules, in priority:
///
/// 1. `DATABASE_URL=postgres://…` → all four stores point at PG.
/// 2. `PYLON_SESSION_DB=path/to/file.db` → SQLite, explicit path.
/// 3. `<app_db_path>.sessions.db` → SQLite alongside the app DB.
/// 4. `PYLON_SESSION_IN_MEMORY=1` or no app DB → in-memory.
struct AuthStores {
    session_store: Arc<SessionStore>,
    magic_codes: Arc<pylon_auth::MagicCodeStore>,
    oauth_state: Arc<pylon_auth::OAuthStateStore>,
    session_handoff: Arc<pylon_auth::session_handoff::SessionHandoffStore>,
    account_store: Arc<pylon_auth::AccountStore>,
    api_keys: Arc<pylon_auth::api_key::ApiKeyStore>,
    siwe: Arc<pylon_auth::siwe::NonceStore>,
    phone_codes: Arc<pylon_auth::phone::PhoneCodeStore>,
    passkeys: Arc<pylon_auth::webauthn::PasskeyStore>,
    verification: Arc<pylon_auth::verification::VerificationStore>,
    audit: Arc<pylon_auth::audit::AuditStore>,
    trusted_devices: Arc<dyn pylon_auth::trusted_device::TrustedDeviceStore>,
    /// Tokens this app issues as an OIDC provider. Installed into the
    /// provider singleton at boot; see `oidc_provider::install_token_store`.
    oidc_tokens: Arc<dyn pylon_auth::oidc_tokens::OidcTokenStore>,
    org_sso: Arc<dyn pylon_auth::org_sso::OrgSsoStore>,
    saml: Arc<dyn pylon_auth::saml::SamlStore>,
}

// Memoized env reads — auth resolver runs PER REQUEST so we can't
// afford `std::env::var` syscalls there. OnceLock initialized
// lazily on first lookup; tests that mutate env between cases
// should use process-level isolation, not in-process mutation.
fn jwt_secret() -> Option<&'static String> {
    static CELL: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    CELL.get_or_init(|| {
        std::env::var("PYLON_JWT_SECRET")
            .ok()
            .filter(|s| !s.is_empty())
    })
    .as_ref()
}

fn jwt_issuer() -> Option<&'static String> {
    static CELL: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    CELL.get_or_init(|| {
        std::env::var("PYLON_JWT_ISSUER")
            .ok()
            .filter(|s| !s.is_empty())
    })
    .as_ref()
}

fn build_auth_stores(
    app_db_path: Option<&str>,
    session_lifetime: u64,
    pg_pool: Option<std::sync::Arc<pylon_storage::pg_datastore::PgPool>>,
) -> Result<AuthStores, String> {
    // Forced in-memory escape hatch — used by integration tests that
    // never want to touch disk.
    let force_in_memory = std::env::var("PYLON_SESSION_IN_MEMORY")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);

    // Postgres path — the auth stores share the runtime's OWN entity-store
    // pool when it is Postgres-backed, so the whole app opens one pool of
    // connections instead of the pool PLUS one per auth backend. `pylon
    // start` opens the runtime on DATABASE_URL, so a set-and-PG DATABASE_URL
    // always yields Some here. Wins over PYLON_SESSION_DB so a multi-replica
    // deploy doesn't fall back to per-replica SQLite.
    if let Some(pool) = pg_pool {
        if force_in_memory {
            // Tests that explicitly opt out of persistence shouldn't be
            // overridden by an ambient DATABASE_URL in CI.
            return in_memory_auth_stores(session_lifetime);
        }
        return build_pg_auth_stores(pool, session_lifetime);
    }

    // Fallback: DATABASE_URL is Postgres but the runtime is not PG-backed.
    // This does not happen via `pylon start` (it opens the runtime on
    // DATABASE_URL), but keep it so no caller silently loses Postgres auth.
    // Open a small dedicated pool the auth backends still SHARE among
    // themselves — not one connection each.
    let pg_url = std::env::var("DATABASE_URL")
        .ok()
        .filter(|u| u.starts_with("postgres://") || u.starts_with("postgresql://"));

    if let Some(url) = pg_url {
        if force_in_memory {
            return in_memory_auth_stores(session_lifetime);
        }
        let pool = pylon_storage::pg_datastore::PgPool::connect(
            &url,
            4,
            std::time::Duration::from_secs(10),
        )
        .map_err(|e| format!("[pylon] auth Postgres pool connect failed: {}", e.message))?;
        return build_pg_auth_stores(pool, session_lifetime);
    }

    let sqlite_path = std::env::var("PYLON_SESSION_DB")
        .ok()
        .or_else(|| app_db_path.map(|p| format!("{p}.sessions.db")));

    match (force_in_memory, sqlite_path) {
        (true, _) => in_memory_auth_stores(session_lifetime),
        (false, Some(path)) => build_sqlite_auth_stores(&path, session_lifetime),
        // No persistent backend configured. In dev this is fine — ephemeral
        // sessions match the ephemeral in-memory datastore. In a production
        // boot it's a silent footgun: sessions evaporate on every restart and
        // are NOT shared across replicas, so users get logged out at random
        // and multi-machine auth breaks — but it looks fine in a single-box
        // demo. Refuse to boot rather than degrade silently (mirrors the
        // SQLite/Postgres fail-fast). Operators who genuinely want ephemeral
        // sessions in prod opt in explicitly with PYLON_SESSION_IN_MEMORY=1.
        (false, None) => {
            ephemeral_sessions_boot_check(force_in_memory, crate::frontend::is_dev_mode())?;
            in_memory_auth_stores(session_lifetime)
        }
    }
}

/// Boot policy for when NO persistent session backend is configured (no
/// Postgres `DATABASE_URL`, no SQLite path). In-memory sessions are only
/// acceptable in dev, or with an explicit opt-in: a production boot must fail
/// fast rather than silently losing sessions on every restart and failing to
/// share them across replicas (users randomly logged out; multi-machine auth
/// broken — but it looks fine in a single-box demo). Returns `Ok(())` to allow
/// the ephemeral fallback or `Err(msg)` to refuse the boot.
fn ephemeral_sessions_boot_check(force_in_memory: bool, is_dev: bool) -> Result<(), String> {
    if force_in_memory || is_dev {
        Ok(())
    } else {
        Err(
            "[pylon] Refusing to boot with in-memory sessions outside dev: \
             sessions would be lost on every restart and not shared across replicas \
             (users randomly logged out; multi-machine auth broken). Configure a \
             database — DATABASE_URL=postgres://… or PYLON_SESSION_DB=/path/to/sessions.db \
             — or set PYLON_SESSION_IN_MEMORY=1 to explicitly accept ephemeral sessions."
                .to_string(),
        )
    }
}

/// Decide whether a `local-put` byte write must be REFUSED: the asset is
/// owned by another user or tenant, has no owner record, or its record is
/// unreadable. Only an unscoped admin bypasses the owner match.
fn local_put_owned_by_other(
    prior_owner: &Result<
        Option<pylon_storage::files::FileOwner>,
        pylon_storage::files::FileStorageError,
    >,
    caller: &str,
    caller_tenant_id: Option<&str>,
    is_admin: bool,
) -> bool {
    match prior_owner {
        Ok(Some(owner)) => !is_admin && !file_owner_matches(owner, Some(caller), caller_tenant_id),
        // No owner record: a file server code saved with `store()` (init
        // always records one). Only an unscoped admin may replace it.
        Ok(None) => !is_admin,
        Err(_) => true,
    }
}

/// The sign-in code length from `PYLON_AUTH_CODE_LENGTH`, with the
/// wrong-guess ledger the magic-code and phone stores share. An invalid
/// length stops the boot.
fn code_guard(
    ledger: Arc<dyn pylon_auth::code_policy::CodeFailureLedger>,
) -> Result<pylon_auth::code_policy::CodeGuard, String> {
    let policy =
        pylon_auth::code_policy::CodePolicy::from_env().map_err(|e| format!("[pylon] {e}"))?;
    Ok(pylon_auth::code_policy::CodeGuard::new(policy, ledger))
}

/// Every auth store in memory. Only for tests and explicit
/// `PYLON_SESSION_IN_MEMORY=1`, where all auth state is ephemeral anyway.
fn in_memory_auth_stores(session_lifetime: u64) -> Result<AuthStores, String> {
    let guard = code_guard(Arc::new(
        pylon_auth::code_policy::InMemoryCodeFailureLedger::new(),
    ))?;
    Ok(AuthStores {
        session_store: Arc::new(SessionStore::new().with_lifetime(session_lifetime)),
        magic_codes: Arc::new(pylon_auth::MagicCodeStore::new().with_guard(guard.clone())),
        oauth_state: Arc::new(pylon_auth::OAuthStateStore::new()),
        session_handoff: Arc::new(pylon_auth::session_handoff::SessionHandoffStore::new()),
        account_store: Arc::new(pylon_auth::AccountStore::new()),
        api_keys: Arc::new(pylon_auth::api_key::ApiKeyStore::new()),
        siwe: pylon_auth::siwe::NonceStore::new(),
        phone_codes: Arc::new(pylon_auth::phone::PhoneCodeStore::new().with_guard(guard)),
        passkeys: Arc::new(pylon_auth::webauthn::PasskeyStore::new()),
        verification: Arc::new(pylon_auth::verification::VerificationStore::new()),
        audit: Arc::new(pylon_auth::audit::AuditStore::new()),
        trusted_devices: Arc::new(pylon_auth::trusted_device::InMemoryTrustedDeviceStore::new()),
        oidc_tokens: Arc::new(pylon_auth::oidc_tokens::InMemoryOidcTokenStore::new()),
        org_sso: Arc::new(pylon_auth::org_sso::InMemoryOrgSsoStore::new()),
        saml: Arc::new(pylon_auth::saml::InMemorySamlStore::new()),
    })
}

/// Open every SQLite-backed auth store at `path`. Fails fast at boot
/// if any one can't be opened — pre-0.3.93 we silently fell back to
/// in-memory, which produced cross-process state loss that surfaced
/// later as `OAUTH_INVALID_STATE` (state minted on one process,
/// validated on a different one after a machine restart). No more
/// silent degradation.
fn build_sqlite_auth_stores(path: &str, session_lifetime: u64) -> Result<AuthStores, String> {
    let map_err = |what: &str, e: String| format!("[pylon] {what} SQLite backend at {path}: {e}");

    let session_store = SessionStore::with_backend(Box::new(
        crate::session_backend::SqliteSessionBackend::open(path)
            .map_err(|e| map_err("session", e))?,
    ))
    .with_lifetime(session_lifetime);
    tracing::info!("[pylon] Auth state (SQLite): {path}");
    let guard = code_guard(Arc::new(
        crate::code_failure_backend::SqliteCodeFailureLedger::open(path)
            .map_err(|e| map_err("code-failure", e))?,
    ))?;
    let magic_codes = pylon_auth::MagicCodeStore::with_backend(Box::new(
        crate::magic_code_backend::SqliteMagicCodeBackend::open(path)
            .map_err(|e| map_err("magic-code", e))?,
    ))
    .with_guard(guard.clone());
    let oauth_state = pylon_auth::OAuthStateStore::with_backend(Box::new(
        crate::oauth_backend::SqliteOAuthBackend::open(path)
            .map_err(|e| map_err("OAuth state", e))?,
    ));
    let session_handoff = pylon_auth::session_handoff::SessionHandoffStore::with_backend(Box::new(
        crate::session_handoff_backend::SqliteSessionHandoffBackend::open(path)
            .map_err(|e| map_err("session handoff", e))?,
    ));
    let account_store = pylon_auth::AccountStore::with_backend(Box::new(
        crate::account_backend::SqliteAccountBackend::open(path)
            .map_err(|e| map_err("account-link", e))?,
    ));
    let api_keys = pylon_auth::api_key::ApiKeyStore::with_backend(Box::new(
        crate::api_key_backend::SqliteApiKeyBackend::open(path)
            .map_err(|e| map_err("api-key", e))?,
    ));
    let siwe = pylon_auth::siwe::NonceStore::with_backend(Box::new(
        crate::siwe_backend::SqliteSiweNonceBackend::open(path)
            .map_err(|e| map_err("SIWE nonce", e))?,
    ));
    let phone_codes = pylon_auth::phone::PhoneCodeStore::with_backend(Box::new(
        crate::phone_code_backend::SqlitePhoneCodeBackend::open(path)
            .map_err(|e| map_err("phone-code", e))?,
    ))
    .with_guard(guard);
    let passkeys = pylon_auth::webauthn::PasskeyStore::with_backend(Box::new(
        crate::passkey_backend::SqlitePasskeyBackend::open(path)
            .map_err(|e| map_err("passkey", e))?,
    ));
    let verification = pylon_auth::verification::VerificationStore::with_backend(Box::new(
        crate::verification_backend::SqliteVerificationBackend::open(path)
            .map_err(|e| map_err("verification", e))?,
    ));
    let audit = pylon_auth::audit::AuditStore::with_backend(Box::new(
        crate::audit_backend::SqliteAuditBackend::open(path).map_err(|e| map_err("audit", e))?,
    ));
    let trusted_devices: Arc<dyn pylon_auth::trusted_device::TrustedDeviceStore> = Arc::new(
        crate::trusted_device_backend::SqliteTrustedDeviceBackend::open(path)
            .map_err(|e| map_err("trusted-device", e))?,
    );
    let oidc_tokens: Arc<dyn pylon_auth::oidc_tokens::OidcTokenStore> = Arc::new(
        crate::oidc_token_backend::SqliteOidcTokenBackend::open(path)
            .map_err(|e| map_err("OIDC token", e))?,
    );
    let org_sso: Arc<dyn pylon_auth::org_sso::OrgSsoStore> = Arc::new(
        crate::org_sso_backend::SqliteOrgSsoBackend::open(path)
            .map_err(|e| map_err("org-SSO", e))?,
    );
    let saml: Arc<dyn pylon_auth::saml::SamlStore> = Arc::new(
        crate::saml_backend::SqliteSamlBackend::open(path).map_err(|e| map_err("SAML", e))?,
    );
    Ok(AuthStores {
        session_store: Arc::new(session_store),
        magic_codes: Arc::new(magic_codes),
        oauth_state: Arc::new(oauth_state),
        session_handoff: Arc::new(session_handoff),
        account_store: Arc::new(account_store),
        api_keys: Arc::new(api_keys),
        siwe,
        phone_codes: Arc::new(phone_codes),
        passkeys: Arc::new(passkeys),
        verification: Arc::new(verification),
        audit: Arc::new(audit),
        trusted_devices,
        oidc_tokens,
        org_sso,
        saml,
    })
}

/// Connect every Postgres-backed auth store on the runtime's SHARED
/// connection pool. Fail-fast at boot if any backend's schema bootstrap
/// fails — pre-0.3.93 we silently fell back to in-memory backends per-store,
/// which is exactly the OAUTH_INVALID_STATE failure pylon-cloud hit: PG error
/// at boot → state lives in-process → machine auto-stop + cold boot wipes
/// state → every OAuth callback fails with "Invalid, expired, or
/// already-consumed state" and the operator has no signal.
///
/// Every backend checks a connection out of `pool` per operation instead of
/// holding its own dedicated one. So an app's steady-state Postgres footprint
/// is the pool size plus the scheduler-leader session — not the pool size
/// plus one connection per auth backend (~10). On a small managed Postgres
/// (PlanetScale PS_5, ~25 connections) that headroom is what lets a redeploy
/// or burst get a connection instead of being refused.
/// Create every auth table on Postgres, the same way boot does. Used by
/// `db_copy` before it copies auth rows from SQLite.
pub(crate) fn create_pg_auth_tables(
    pool: std::sync::Arc<pylon_storage::pg_datastore::PgPool>,
) -> Result<(), String> {
    build_pg_auth_stores(pool, 0).map(|_| ())
}

fn build_pg_auth_stores(
    pool: std::sync::Arc<pylon_storage::pg_datastore::PgPool>,
    session_lifetime: u64,
) -> Result<AuthStores, String> {
    let map_err = |what: &str, e: String| {
        format!(
            "[pylon] {what} Postgres backend: {e}. The shared connection pool \
             is up but this backend's schema bootstrap failed — pylon refuses \
             to boot rather than silently fall back to in-memory state that \
             would lose every OAuth flow on restart."
        )
    };

    let session_store = SessionStore::with_backend(Box::new(
        crate::session_backend::PostgresSessionBackend::with_pool(pool.clone())
            .map_err(|e| map_err("session", e))?,
    ))
    .with_lifetime(session_lifetime);
    tracing::info!(
        "[pylon] Auth state (Postgres): sharing the entity-store pool ({} conns)",
        pool.max_size()
    );
    let guard = code_guard(Arc::new(
        crate::code_failure_backend::PostgresCodeFailureLedger::with_pool(pool.clone())
            .map_err(|e| map_err("code-failure", e))?,
    ))?;
    let magic_codes = pylon_auth::MagicCodeStore::with_backend(Box::new(
        crate::magic_code_backend::PostgresMagicCodeBackend::with_pool(pool.clone())
            .map_err(|e| map_err("magic-code", e))?,
    ))
    .with_guard(guard.clone());
    let oauth_state = pylon_auth::OAuthStateStore::with_backend(Box::new(
        crate::oauth_backend::PostgresOAuthBackend::with_pool(pool.clone())
            .map_err(|e| map_err("OAuth state", e))?,
    ));
    let session_handoff = pylon_auth::session_handoff::SessionHandoffStore::with_backend(Box::new(
        crate::session_handoff_backend::PostgresSessionHandoffBackend::with_pool(pool.clone())
            .map_err(|e| map_err("session handoff", e))?,
    ));
    let account_store = pylon_auth::AccountStore::with_backend(Box::new(
        crate::account_backend::PostgresAccountBackend::with_pool(pool.clone())
            .map_err(|e| map_err("account-link", e))?,
    ));
    let api_keys = pylon_auth::api_key::ApiKeyStore::with_backend(Box::new(
        crate::api_key_backend::PostgresApiKeyBackend::with_pool(pool.clone())
            .map_err(|e| map_err("api-key", e))?,
    ));
    let siwe = pylon_auth::siwe::NonceStore::with_backend(Box::new(
        crate::siwe_backend::PostgresSiweNonceBackend::with_pool(pool.clone())
            .map_err(|e| map_err("SIWE nonce", e))?,
    ));
    let phone_codes = pylon_auth::phone::PhoneCodeStore::with_backend(Box::new(
        crate::phone_code_backend::PostgresPhoneCodeBackend::with_pool(pool.clone())
            .map_err(|e| map_err("phone-code", e))?,
    ))
    .with_guard(guard);
    let passkeys = pylon_auth::webauthn::PasskeyStore::with_backend(Box::new(
        crate::passkey_backend::PostgresPasskeyBackend::with_pool(pool.clone())
            .map_err(|e| map_err("passkey", e))?,
    ));
    let verification = pylon_auth::verification::VerificationStore::with_backend(Box::new(
        crate::verification_backend::PostgresVerificationBackend::with_pool(pool.clone())
            .map_err(|e| map_err("verification", e))?,
    ));
    let audit = pylon_auth::audit::AuditStore::with_backend(Box::new(
        crate::audit_backend::PostgresAuditBackend::with_pool(pool.clone())
            .map_err(|e| map_err("audit", e))?,
    ));
    let trusted_devices: Arc<dyn pylon_auth::trusted_device::TrustedDeviceStore> = Arc::new(
        crate::trusted_device_backend::PostgresTrustedDeviceBackend::with_pool(pool.clone())
            .map_err(|e| map_err("trusted-device", e))?,
    );
    let oidc_tokens: Arc<dyn pylon_auth::oidc_tokens::OidcTokenStore> = Arc::new(
        crate::oidc_token_backend::PostgresOidcTokenBackend::with_pool(pool.clone())
            .map_err(|e| map_err("OIDC token", e))?,
    );
    let org_sso: Arc<dyn pylon_auth::org_sso::OrgSsoStore> = Arc::new(
        crate::org_sso_backend::PostgresOrgSsoBackend::with_pool(pool.clone())
            .map_err(|e| map_err("org-SSO", e))?,
    );
    let saml: Arc<dyn pylon_auth::saml::SamlStore> = Arc::new(
        crate::saml_backend::PostgresSamlBackend::with_pool(pool.clone())
            .map_err(|e| map_err("SAML", e))?,
    );
    Ok(AuthStores {
        session_store: Arc::new(session_store),
        magic_codes: Arc::new(magic_codes),
        oauth_state: Arc::new(oauth_state),
        session_handoff: Arc::new(session_handoff),
        account_store: Arc::new(account_store),
        api_keys: Arc::new(api_keys),
        siwe,
        phone_codes: Arc::new(phone_codes),
        passkeys: Arc::new(passkeys),
        verification: Arc::new(verification),
        audit: Arc::new(audit),
        trusted_devices,
        oidc_tokens,
        org_sso,
        saml,
    })
}

/// Build the session store. Persists by default for file-backed runtimes —
/// sessions live in a sibling `<db>.sessions.db` file next to the app DB
/// unless `PYLON_SESSION_DB` overrides the path or
/// `PYLON_SESSION_IN_MEMORY=1` opts out. In-memory runtimes (tests)
/// get an in-memory session store.
///
/// Persistent by default: without it, tokens in browser localStorage resolve
/// to anonymous after a restart — pulls come back empty under policy and
/// mutations 400 with UNAUTHENTICATED.
#[allow(dead_code)]
fn build_session_store(app_db_path: Option<&str>) -> SessionStore {
    if std::env::var("PYLON_SESSION_IN_MEMORY")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false)
    {
        return SessionStore::new();
    }
    let explicit = std::env::var("PYLON_SESSION_DB").ok();
    let default_path = app_db_path.map(|p| format!("{p}.sessions.db"));
    let path = match explicit.or(default_path) {
        Some(p) => p,
        None => return SessionStore::new(),
    };
    match crate::session_backend::SqliteSessionBackend::open(&path) {
        Ok(backend) => {
            tracing::info!("[pylon] Session persistence enabled: {path}");
            SessionStore::with_backend(Box::new(backend))
        }
        Err(e) => {
            tracing::warn!(
                "[pylon] could not open session DB {path}: {e}. Falling back to in-memory sessions."
            );
            SessionStore::new()
        }
    }
}

#[cfg(test)]
mod http_listener_rebuild_tests {
    use super::build_http_server;
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
    use std::time::Duration;
    use tiny_http::Response;

    /// #346: when tiny_http gives up its accept loop under a connection-reset
    /// storm and drops its listener, the recv loop rebuilds a fresh `Server` on
    /// the same port and keeps serving instead of silently going dark. The
    /// recv-loop rebuild rests on one property: that `build_http_server` can
    /// re-bind the same port after the old listener is gone and serve a real
    /// request over it. This proves exactly that. (tiny_http's internal
    /// 64-EINVAL give-up can't be forced deterministically, so we stand in for
    /// it by dropping the first listener explicitly.)
    #[test]
    fn rebuilt_listener_binds_same_port_and_serves() {
        // Bind an ephemeral port, learn it, then drop the server to free the
        // port — standing in for tiny_http dropping its listener on give-up.
        let first = build_http_server(0, &crate::listen::ListenScope::All).expect("initial bind");
        let port = first.server_addr().to_ip().expect("ip addr").port();
        drop(first);

        // Rebuild on the SAME port. A freshly-vacated port can briefly linger
        // in TIME_WAIT, so retry with a short backoff — the same shape as
        // `rebuild_with_retry`, but bounded so the test can never hang.
        let mut rebuilt = None;
        for _ in 0..100 {
            match build_http_server(port, &crate::listen::ListenScope::All) {
                Ok(s) => {
                    rebuilt = Some(s);
                    break;
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        let server = rebuilt.expect("rebuild on same port within budget");
        let bound = server.server_addr().to_ip().expect("rebuilt addr");

        // Serve exactly one request on a worker thread, then exit.
        let worker = std::thread::spawn(move || {
            if let Ok(req) = server.recv() {
                let _ = req.respond(Response::from_string("pong"));
            }
        });

        // Connect to the rebuilt listener over the loopback of the bound
        // family (`[::1]` for a dual-stack `[::]` bind, `127.0.0.1` for the
        // v4-only fallback) so the test holds on both macOS and Linux.
        let connect_addr: SocketAddr = if bound.is_ipv6() {
            (Ipv6Addr::LOCALHOST, port).into()
        } else {
            (Ipv4Addr::LOCALHOST, port).into()
        };
        let mut stream = None;
        for _ in 0..100 {
            match TcpStream::connect(connect_addr) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        let mut stream = stream.expect("connect to rebuilt listener");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        // HTTP/1.0 (no keep-alive) so the server closes after one response and
        // `read_to_string` returns rather than blocking on a kept-alive socket.
        stream
            .write_all(b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n")
            .expect("write request");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("read response");

        assert!(
            response.contains("200 OK"),
            "rebuilt listener should serve 200; got: {response}"
        );
        assert!(
            response.contains("pong"),
            "rebuilt listener should serve the body; got: {response}"
        );

        worker.join().expect("worker thread joins");
    }

    /// #361: the main HTTP server runs on tiny_http, whose internal (unnamed)
    /// accept thread used std `TcpListener::accept()` — which PANICS on a
    /// truncated macOS dual-stack `[::]` sockaddr (a peer that RSTs mid-accept).
    /// #345 fixed our ws/sse/shard accept loops via `accept_tcp` but NOT
    /// tiny_http's, so a fresh `pylon dev` on macOS still crashed
    /// (`assertion failed: len >= size_of::<sockaddr_in6>()`). The vendored
    /// `Listener::accept()` is now panic-safe (libc::accept with a null addr +
    /// a strict-length getpeername). Boot the REAL server (`build_http_server`,
    /// the production dual-stack bind), hammer it with connect-then-abort, then
    /// confirm a normal request is STILL served — proving the accept thread
    /// survived. On macOS this drives the truncation path directly; on Linux
    /// it's a survives-aborts smoke test (Linux accept never truncates).
    #[test]
    fn server_accept_survives_a_burst_of_aborted_connections() {
        let server = build_http_server(0, &crate::listen::ListenScope::All).expect("bind");
        let bound = server.server_addr().to_ip().expect("addr");
        let port = bound.port();
        let connect_addr: SocketAddr = if bound.is_ipv6() {
            (Ipv6Addr::LOCALHOST, port).into()
        } else {
            (Ipv4Addr::LOCALHOST, port).into()
        };

        // Serve exactly one REAL request. Aborted connections never reach
        // recv() — tiny_http discards them inside its accept thread, the very
        // place that used to panic.
        let worker = std::thread::spawn(move || {
            if let Ok(req) = server.recv() {
                let _ = req.respond(Response::from_string("pong"));
            }
        });

        // Hammer: open then immediately drop a burst of connections to hit the
        // accept-time truncation window. A rapid open/close burst (the shape of
        // a browser / HMR client reconnecting) is exactly what crashed the
        // original `pylon dev` on macOS ::1.
        for _ in 0..300 {
            if let Ok(s) = TcpStream::connect(connect_addr) {
                drop(s);
            }
        }

        // A normal request must still be accepted + answered. If the accept
        // thread had panicked, recv() would never fire and this read would
        // block until the timeout, failing the test.
        let mut stream = None;
        for _ in 0..100 {
            match TcpStream::connect(connect_addr) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        let mut stream = stream.expect("connect a real request after the abort burst");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .write_all(b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n")
            .expect("write request");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("read response");
        assert!(
            response.contains("200 OK") && response.contains("pong"),
            "server did not serve after the abort burst (accept thread died?); got: {response}"
        );
        worker.join().expect("worker thread joins");
    }
}

#[cfg(test)]
mod auth_store_persistence_tests {
    use super::build_sqlite_auth_stores;
    use pylon_auth::webauthn::{ChallengeKind, Passkey};

    #[test]
    fn sqlite_auth_stores_persist_passkeys_phone_codes_and_siwe_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let path_str = path.to_str().unwrap();

        let (challenge, phone_code, siwe_nonce) = {
            let stores = build_sqlite_auth_stores(path_str, 3600).expect("open sqlite auth stores");
            stores
                .passkeys
                .store_passkey(Passkey {
                    id: "cred-restart".into(),
                    user_id: "user-1".into(),
                    public_key: vec![0xa5, 0x01, 0x02, 0x03, 0x26],
                    sign_count: 1,
                    name: "Key".into(),
                    created_at: 1_700_000_000,
                    last_used_at: None,
                })
                .unwrap();
            assert!(stores.passkeys.record_use("cred-restart", 4).unwrap());
            let challenge = stores
                .passkeys
                .mint_challenge("user-1".into(), ChallengeKind::Assertion)
                .unwrap();
            let phone_code = stores.phone_codes.try_create("+15551234567").unwrap();
            let siwe_nonce = stores
                .siwe
                .issue("0x1111222233334444555566667777888899990000")
                .unwrap();
            (challenge, phone_code, siwe_nonce)
        };

        let reopened = build_sqlite_auth_stores(path_str, 3600).expect("reopen sqlite auth stores");
        let pk = reopened
            .passkeys
            .get_passkey("cred-restart")
            .unwrap()
            .expect("passkey survived restart");
        assert_eq!(pk.sign_count, 4);
        assert_eq!(pk.public_key, vec![0xa5, 0x01, 0x02, 0x03, 0x26]);
        assert!(pk.last_used_at.is_some());
        assert!(reopened
            .passkeys
            .take_challenge(&challenge, ChallengeKind::Assertion)
            .unwrap()
            .is_some());
        assert!(reopened
            .phone_codes
            .try_verify("+15551234567", &phone_code)
            .is_ok());
        assert_eq!(
            reopened
                .siwe
                .take("0x1111222233334444555566667777888899990000")
                .as_deref(),
            Some(siwe_nonce.as_str())
        );

        // Every table created in the auth SQLite DB must be listed in db_copy::AUTH_TABLES.
        let conn = rusqlite::Connection::open(path_str).unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
            )
            .unwrap();
        let tables: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        for table in &tables {
            assert!(
                crate::db_copy::AUTH_TABLES.contains(&table.as_str()),
                "auth SQLite table {table} missing from db_copy::AUTH_TABLES"
            );
        }
    }
}
