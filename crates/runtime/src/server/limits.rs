//! HTTP dispatch concurrency limits, streaming response helpers, and SSE body framing.

use std::sync::Arc;

use crate::metrics::Metrics;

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

pub(super) struct DispatchLimiter {
    /// Total in-flight worker threads across all clients.
    in_flight: std::sync::atomic::AtomicUsize,
    /// Hard cap on `in_flight`.
    pub(super) global_cap: usize,
    /// Per-IP cap reuses the streaming limiter's pattern.
    per_ip: Arc<crate::ip_limit::IpConnCounter>,
}

impl DispatchLimiter {
    pub(super) fn new() -> Arc<Self> {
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
    pub(super) fn acquire(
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
    pub(super) fn in_flight(&self) -> usize {
        self.in_flight.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// RAII guard for the global in-flight slot. Decrements on drop.
pub(super) struct GlobalSlot {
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

pub(super) struct StreamLimiter {
    in_flight: std::sync::atomic::AtomicUsize,
    pub(super) global_cap: usize,
    per_ip: Arc<crate::ip_limit::IpConnCounter>,
}

impl StreamLimiter {
    pub(super) fn new(dispatch_global_cap: usize) -> Arc<Self> {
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

    pub(super) fn acquire(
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

    pub(super) fn in_flight(&self) -> usize {
        self.in_flight.load(std::sync::atomic::Ordering::Acquire)
    }
}

pub(super) struct StreamGlobalSlot {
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
pub(super) fn spawn_streaming_response<R: std::io::Read + Send + 'static>(
    request: crate::http_transport::Request,
    response: crate::http_transport::Response<R>,
    stream_limiter: &Arc<StreamLimiter>,
    peer_ip: std::net::IpAddr,
    metrics: Arc<Metrics>,
    method: String,
    status: u16,
) -> Result<(), crate::http_transport::Request> {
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
pub(super) const WS_REVALIDATE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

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
/// ([`crate::http_transport::Request::into_detached_stream`]) and closes it when the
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
    pub(crate) fn for_request(
        request: crate::http_transport::Request,
        own_connection: bool,
    ) -> Self {
        let chunked = *request.http_version() >= crate::http_transport::HTTPVersion(1, 1);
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
    pub(crate) fn new(inner: W, http_version: &crate::http_transport::HTTPVersion) -> Self {
        Self {
            inner,
            chunked: *http_version >= crate::http_transport::HTTPVersion(1, 1),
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
pub(super) fn spawn_hub_sse(
    request: crate::http_transport::Request,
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
) -> Result<(), crate::http_transport::Request> {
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
pub(super) const SHARD_STREAM_BUFFER_CAPACITY: usize = 8;

/// Function and AI streams are finite and ordered, so their producers apply
/// backpressure when this many chunks are waiting for the HTTP writer.
pub(super) const FINITE_STREAM_BUFFER_CAPACITY: usize = 64;

/// A streaming response body backed by an MPSC channel.
///
/// When used as the body of a `crate::http_transport::Response`, it causes the server to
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

pub(super) fn bounded_stream(
    capacity: usize,
) -> (std::sync::mpsc::SyncSender<Vec<u8>>, StreamingBody) {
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
        let mut body = SseBody::new(&mut out, &crate::http_transport::HTTPVersion(1, 1));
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
        let mut body = SseBody::new(&mut out, &crate::http_transport::HTTPVersion(1, 0));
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
