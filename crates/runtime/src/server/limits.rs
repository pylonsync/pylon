//! HTTP dispatch concurrency limits, streaming response helpers, and SSE body framing.

use std::sync::Arc;

use crate::live_connections::{EndsWith, WatchGuard};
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
// `HttpCaps` holds the defaults and the env overrides.
// ---------------------------------------------------------------------------

/// Default request slots, on every machine size. The slots hold threads that
/// mostly wait on I/O. A browser sends the scripts and the first sync of one
/// page as 30 to 40 requests at once over HTTP/2, and the per-IP cap is a
/// quarter of the slots, so fewer slots refuse an ordinary page load.
const DEFAULT_DISPATCH_CAP: usize = 256;
const DEFAULT_DISPATCH_PER_IP_CAP: u32 = 64;
/// An office behind one address shares it. Function streams also have a cap for
/// each user.
const DEFAULT_STREAM_PER_IP_CAP: u32 = 64;

/// The concurrency caps of one server.
pub(super) struct HttpCaps {
    /// `PYLON_HTTP_INFLIGHT_MAX`
    pub(super) dispatch: usize,
    /// `PYLON_HTTP_PER_IP_MAX`, at most a quarter of `dispatch`
    pub(super) dispatch_per_ip: u32,
    /// `PYLON_STREAM_INFLIGHT_MAX`
    pub(super) stream: usize,
    /// `PYLON_STREAM_PER_IP_MAX`
    pub(super) stream_per_ip: u32,
    pub(super) dispatch_per_ip_configured: bool,
    pub(super) stream_per_ip_configured: bool,
}

impl HttpCaps {
    pub(super) fn from_env() -> Self {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        Self::resolve(cores, |name| std::env::var(name).ok())
    }

    fn resolve(cores: usize, var: impl Fn(&str) -> Option<String>) -> Self {
        let configured_dispatch: Option<usize> = parsed(var("PYLON_HTTP_INFLIGHT_MAX"));
        let dispatch = configured_dispatch.unwrap_or(DEFAULT_DISPATCH_CAP);
        let set_dispatch_per_ip: Option<u32> = parsed(var("PYLON_HTTP_PER_IP_MAX"));
        let dispatch_per_ip = set_dispatch_per_ip
            .unwrap_or(DEFAULT_DISPATCH_PER_IP_CAP)
            // One client never holds more than a quarter of the slots.
            .min((dispatch / 4).max(1) as u32);
        // A stream holds its thread until the client leaves, so the default
        // follows the machine size.
        let default_stream = 4 * configured_dispatch.unwrap_or((cores * 16).clamp(32, 256));
        let stream = parsed(var("PYLON_STREAM_INFLIGHT_MAX")).unwrap_or(default_stream);
        let set_stream_per_ip: Option<u32> = parsed(var("PYLON_STREAM_PER_IP_MAX"));
        let stream_per_ip = set_stream_per_ip.unwrap_or(DEFAULT_STREAM_PER_IP_CAP);
        Self {
            dispatch,
            dispatch_per_ip,
            stream,
            stream_per_ip,
            dispatch_per_ip_configured: set_dispatch_per_ip.is_some(),
            stream_per_ip_configured: set_stream_per_ip.is_some(),
        }
    }
}

fn parsed<T: std::str::FromStr>(value: Option<String>) -> Option<T> {
    value?.parse().ok()
}

pub(super) struct DispatchLimiter {
    /// Total in-flight worker threads across all clients.
    in_flight: std::sync::atomic::AtomicUsize,
    /// Hard cap on `in_flight`.
    pub(super) global_cap: usize,
    /// Per-IP cap reuses the streaming limiter's pattern.
    per_ip: Arc<crate::ip_limit::IpConnCounter>,
    /// Requests whose worker reads the body at the client's speed. They get
    /// at most half of the slots, so slow uploads leave room for the rest.
    streamed_bodies: Arc<crate::ip_limit::ConnSlots>,
}

/// The slots of one request.
pub(super) struct DispatchSlots {
    _global: GlobalSlot,
    _client: crate::ip_limit::IpConnGuard,
    _body: Option<crate::ip_limit::ConnSlot>,
}

/// A per-address counter. The default cap does not apply to an address that
/// many users share; a cap the operator set applies to every address.
fn per_client(cap: u32, configured: bool) -> crate::ip_limit::IpConnCounter {
    if configured {
        crate::ip_limit::IpConnCounter::new(cap)
    } else {
        crate::ip_limit::IpConnCounter::for_clients(cap)
    }
}

impl DispatchLimiter {
    pub(super) fn new(caps: &HttpCaps) -> Arc<Self> {
        Arc::new(Self {
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            global_cap: caps.dispatch,
            per_ip: Arc::new(per_client(
                caps.dispatch_per_ip,
                caps.dispatch_per_ip_configured,
            )),
            streamed_bodies: crate::ip_limit::ConnSlots::new(
                (caps.dispatch / 2).max(1),
                per_client(
                    (caps.dispatch_per_ip / 2).max(1),
                    caps.dispatch_per_ip_configured,
                ),
            ),
        })
    }

    /// Try to acquire one global slot + one per-IP slot, and a body slot when
    /// the worker reads the request body from the connection. The slots free
    /// when the returned value drops. Returns None if a cap is hit — caller
    /// responds 503.
    pub(super) fn acquire(
        self: &Arc<Self>,
        ip: std::net::IpAddr,
        streamed_body: bool,
    ) -> Option<DispatchSlots> {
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
        let body = if streamed_body {
            Some(self.streamed_bodies.acquire(ip).ok()?)
        } else {
            None
        };
        Some(DispatchSlots {
            _global: global,
            _client: ip_guard,
            _body: body,
        })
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
// This limiter has its own counters and caps (see `HttpCaps`). A single
// client typically opens 1–3 streams per tab. The helper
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
    pub(super) fn new(caps: &HttpCaps) -> Arc<Self> {
        Arc::new(Self {
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            global_cap: caps.stream,
            per_ip: Arc::new(per_client(
                caps.stream_per_ip,
                caps.stream_per_ip_configured,
            )),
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

/// One stream's place under both caps. Threads that work for the same stream
/// share it, and it frees when the last one ends.
pub(super) type StreamSlot = Arc<(StreamGlobalSlot, crate::ip_limit::IpConnGuard)>;

/// The readers of the resumable streams, each with its [`StreamSlot`].
#[derive(Default)]
pub(super) struct StreamReaders {
    by_stream: std::sync::Mutex<std::collections::HashMap<String, Vec<Arc<Reader>>>>,
}

struct Reader {
    client: std::net::IpAddr,
    /// None once another reader has taken its place.
    slot: std::sync::Mutex<Option<StreamSlot>>,
}

/// One reader's place. Dropping it frees the slot.
pub(super) struct ReaderPlace {
    readers: Arc<StreamReaders>,
    stream_id: String,
    reader: Arc<Reader>,
}

impl StreamReaders {
    /// A reader with a slot it already has.
    pub(super) fn add(
        self: &Arc<Self>,
        stream_id: &str,
        ip: std::net::IpAddr,
        slot: StreamSlot,
    ) -> ReaderPlace {
        let mut by_stream = self.by_stream.lock().unwrap_or_else(|p| p.into_inner());
        self.insert(&mut by_stream, stream_id, ip, slot)
    }

    /// A slot of its own for a reader, or at a cap, the one of a reader of
    /// the same stream at the same address, which then ends. A client whose
    /// network changed or stopped can so resume before the server sees that
    /// its earlier connection is gone.
    pub(super) fn attach(
        self: &Arc<Self>,
        limiter: &Arc<StreamLimiter>,
        stream: &crate::stream_hub::StreamEntry,
        stream_id: &str,
        ip: std::net::IpAddr,
    ) -> Option<ReaderPlace> {
        let mut by_stream = self.by_stream.lock().unwrap_or_else(|p| p.into_inner());
        let slot = match limiter.acquire(ip) {
            Some(slot) => Arc::new(slot),
            None => {
                let client = crate::ip_limit::client_key(ip);
                let slot = by_stream
                    .get(stream_id)?
                    .iter()
                    .filter(|r| r.client == client)
                    .find_map(|r| r.take_slot())?;
                stream.wake();
                slot
            }
        };
        Some(self.insert(&mut by_stream, stream_id, ip, slot))
    }

    fn insert(
        self: &Arc<Self>,
        by_stream: &mut std::collections::HashMap<String, Vec<Arc<Reader>>>,
        stream_id: &str,
        ip: std::net::IpAddr,
        slot: StreamSlot,
    ) -> ReaderPlace {
        let reader = Arc::new(Reader {
            client: crate::ip_limit::client_key(ip),
            slot: std::sync::Mutex::new(Some(slot)),
        });
        by_stream
            .entry(stream_id.to_string())
            .or_default()
            .push(Arc::clone(&reader));
        ReaderPlace {
            readers: Arc::clone(self),
            stream_id: stream_id.to_string(),
            reader,
        }
    }
}

impl Reader {
    fn take_slot(&self) -> Option<StreamSlot> {
        self.slot.lock().unwrap_or_else(|p| p.into_inner()).take()
    }
}

impl ReaderPlace {
    /// Whether another reader has the slot now.
    fn is_lost(&self) -> bool {
        self.reader
            .slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_none()
    }
}

impl Drop for ReaderPlace {
    fn drop(&mut self) {
        let mut by_stream = self
            .readers
            .by_stream
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(readers) = by_stream.get_mut(&self.stream_id) {
            readers.retain(|r| !Arc::ptr_eq(r, &self.reader));
            if readers.is_empty() {
                by_stream.remove(&self.stream_id);
            }
        }
        // Under the lock, so an `attach` sees the reader or its free slot.
        self.reader.take_slot();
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
        Some(g) => Arc::new(g),
        None => return Err(request),
    };
    stream_response_with_slot(request, response, slot, metrics, method, status);
    Ok(())
}

/// [`spawn_streaming_response`] for a caller that already has its slot,
/// because it starts the work that fills the body first.
pub(super) fn stream_response_with_slot<R: std::io::Read + Send + 'static>(
    request: crate::http_transport::Request,
    response: crate::http_transport::Response<R>,
    slot: StreamSlot,
    metrics: Arc<Metrics>,
    method: String,
    status: u16,
) {
    let _ = std::thread::Builder::new()
        .name("pylon-stream".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let _slot = slot;
            let _ = request.respond(response);
            metrics.record_request(&method, status);
        });
}

/// How often every WebSocket's credential is re-checked (and expired
/// sessions swept). Session events end connections at once; this bounds
/// how long an expired credential or changed role or admin status keeps
/// one open.
pub(super) const WS_REVALIDATE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// How often expired verification tokens (password resets, magic links) are
/// deleted.
pub(super) const TOKEN_PURGE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(600);

/// HTTP/1.x chunked/close-delimited SSE body framing helper retained for
/// unit tests of raw upstream/downstream relay framing. Production SSE streams
/// use [`crate::http_transport::Request::into_streaming_response`] directly on
/// `hyper`.
#[cfg(test)]
pub(crate) struct SseBody<W: std::io::Write> {
    inner: W,
    chunked: bool,
    owned: Option<std::net::TcpStream>,
}

#[cfg(test)]
impl<W: std::io::Write> SseBody<W> {
    /// A body over any writer, framed for `http_version` (tests).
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

    /// End the response without ending the body.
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

    /// Write `bytes` as body data and flush.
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

    /// End the body.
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

/// Whether the credential that opened a function stream still stands.
pub(super) struct StreamWatch {
    ended: Arc<std::sync::atomic::AtomicBool>,
    _guard: Option<WatchGuard>,
}

impl StreamWatch {
    pub(super) fn new(
        auth: &crate::request_auth::AuthResolver,
        token: Option<&str>,
        surface: crate::request_auth::Surface,
        identity: &pylon_auth::AuthContext,
        stream: &Arc<crate::stream_hub::StreamEntry>,
    ) -> Self {
        let stream = Arc::clone(stream);
        let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&ended);
        Self {
            _guard: auth.watch(token, surface, identity, EndsWith::User, move || {
                flag.store(true, std::sync::atomic::Ordering::Release);
                stream.wake();
            }),
            ended,
        }
    }

    fn has_ended(&self) -> bool {
        self.ended.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// Serve a hub-backed resumable stream as SSE.
///
/// Replays frames after `since`, then live-tails with heartbeats until
/// the stream reaches its terminal frame or the client disconnects.
/// Written via [`crate::http_transport::Request::into_streaming_response`]
/// with immediate per-frame flushing over HTTP/1.0, HTTP/1.1, and HTTP/2.
///
/// The producer never blocks on this connection: frames come from the
/// hub's ring, and a disconnect just drops the subscriber while the
/// handler keeps filling the buffer for a later resume.
///
/// The stream stops when the caller's session ends.
///
/// Holds `place` for the connection's lifetime, and ends when another reader
/// takes it.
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
    watch: StreamWatch,
    method: &'static str,
    place: ReaderPlace,
    metrics: Arc<Metrics>,
    cors_origin: String,
) {
    let mut headers = vec![
        crate::http_transport::Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
        crate::http_transport::Header::from_bytes("Cache-Control", "no-cache").unwrap(),
        crate::http_transport::Header::from_bytes("X-Accel-Buffering", "no").unwrap(),
        crate::http_transport::Header::from_bytes("X-Content-Type-Options", "nosniff").unwrap(),
        crate::http_transport::Header::from_bytes("X-Frame-Options", "DENY").unwrap(),
        crate::http_transport::Header::from_bytes(
            "Referrer-Policy",
            "strict-origin-when-cross-origin",
        )
        .unwrap(),
        crate::http_transport::Header::from_bytes(
            "Access-Control-Expose-Headers",
            "X-Pylon-Stream-Id",
        )
        .unwrap(),
    ];
    if let Ok(h) = crate::http_transport::Header::from_bytes("X-Pylon-Stream-Id", &stream_id) {
        headers.push(h);
    }
    if let Ok(h) =
        crate::http_transport::Header::from_bytes("Access-Control-Allow-Origin", &cors_origin)
    {
        headers.push(h);
    }
    let Ok(mut body) = request.into_streaming_response(
        crate::http_transport::StatusCode(200),
        headers,
        None,
        false,
    ) else {
        metrics.record_request(method, 200);
        return;
    };
    // A client that leaves while nothing is sent frees its slot at once.
    body.when_done({
        let entry = Arc::clone(&entry);
        move || entry.wake()
    });
    let _ = std::thread::Builder::new()
        .name("pylon-fn-stream".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let prelude = if legacy_quiet { "" } else { "retry: 1000\n\n" };
            if body.send(prelude.as_bytes()).is_err() {
                metrics.record_request(method, 200);
                return;
            }
            let mut after = since;
            loop {
                let next =
                    hub.wait_frames(&entry, after, std::time::Duration::from_secs(15), || {
                        watch.has_ended() || body.is_closed() || place.is_lost()
                    });
                match next {
                    crate::stream_hub::WaitOutcome::Stopped if !watch.has_ended() => break,
                    crate::stream_hub::WaitOutcome::Stopped => {
                        let frame = format!(
                            "event: error\ndata: {}\n\n",
                            serde_json::json!({
                                "code": "SESSION_ENDED",
                                "message": "the session that opened this stream has ended",
                            })
                        );
                        if body.send(frame.as_bytes()).is_ok() {
                            let _ = body.finish();
                        }
                        break;
                    }
                    crate::stream_hub::WaitOutcome::Frames(frames, ended) => {
                        let mut out = Vec::new();
                        for f in &frames {
                            out.extend_from_slice(format!("id: {}\n", f.seq).as_bytes());
                            if let Some(ev) = &f.event {
                                crate::sse_frame::push_event(&mut out, ev);
                            }
                            crate::sse_frame::push_data(&mut out, f.data.as_bytes());
                            out.push(b'\n');
                            after = f.seq;
                        }
                        if body.send(&out).is_err() {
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

#[cfg(test)]
mod http_caps_tests {
    use super::{DispatchLimiter, HttpCaps};

    /// Requests a browser sends at once for one dashboard page.
    const PAGE_LOAD_BURST: usize = 40;

    fn caps(cores: usize, vars: &[(&str, &str)]) -> HttpCaps {
        HttpCaps::resolve(cores, |name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
        })
    }

    #[test]
    fn a_one_core_machine_serves_a_page_load_from_one_address() {
        let limiter = DispatchLimiter::new(&caps(1, &[]));
        let ip = "203.0.113.7".parse().unwrap();
        let held: Vec<_> = (0..PAGE_LOAD_BURST)
            .map(|_| limiter.acquire(ip, false))
            .collect();
        assert!(held.iter().all(Option::is_some));
    }

    #[test]
    fn one_address_holds_at_most_a_quarter_of_the_slots() {
        for cores in [1, 4, 64] {
            let caps = caps(cores, &[]);
            assert!(caps.dispatch_per_ip as usize <= caps.dispatch / 4);
        }
        let raised = caps(
            1,
            &[
                ("PYLON_HTTP_INFLIGHT_MAX", "100"),
                ("PYLON_HTTP_PER_IP_MAX", "90"),
            ],
        );
        assert_eq!((raised.dispatch, raised.dispatch_per_ip), (100, 25));
    }

    #[test]
    fn slow_uploads_leave_slots_for_other_requests() {
        let limiter = DispatchLimiter::new(&caps(1, &[("PYLON_HTTP_INFLIGHT_MAX", "8")]));
        // Behind a proxy with no client address, everyone has this one.
        let proxy = "127.0.0.1".parse().unwrap();
        let uploads: Vec<_> = (0..8)
            .filter_map(|_| limiter.acquire(proxy, true))
            .collect();
        assert_eq!(uploads.len(), 4);
        let rest: Vec<_> = (0..8)
            .filter_map(|_| limiter.acquire(proxy, false))
            .collect();
        assert_eq!(rest.len(), 4);
    }

    #[test]
    fn a_shared_address_has_a_per_client_cap_only_when_it_is_set() {
        let proxy = "10.0.0.1".parse().unwrap();
        let held = |vars: &[(&str, &str)]| {
            let limiter = DispatchLimiter::new(&caps(1, vars));
            (0..200)
                .map(|_| limiter.acquire(proxy, false))
                .collect::<Vec<_>>()
                .iter()
                .filter(|slot| slot.is_some())
                .count()
        };
        assert_eq!(held(&[]), 200);
        assert_eq!(held(&[("PYLON_HTTP_PER_IP_MAX", "10")]), 10);
    }

    #[test]
    fn stream_slots_follow_the_machine_size_unless_configured() {
        assert_eq!(caps(1, &[]).stream, 128);
        assert_eq!(caps(8, &[]).stream, 512);
        assert_eq!(caps(1, &[("PYLON_HTTP_INFLIGHT_MAX", "100")]).stream, 400);
        assert_eq!(caps(1, &[("PYLON_STREAM_INFLIGHT_MAX", "7")]).stream, 7);
    }
}
