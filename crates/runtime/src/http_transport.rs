//! HTTP transport boundary for `pylon-runtime`.
//!
//! All server, route, frontend, WebSocket-upgrade, image-optimization, and
//! cache-server code talks to the types in this module (`Server`, `Request`,
//! `Response`, `ResponseStream`, `PendingUpgrade`, `UpgradedStream`, `Header`,
//! `Method`, `StatusCode`, `HTTPVersion`, `TestRequest`) rather than importing
//! a concrete HTTP server crate directly.
//!
//! Backed by `hyper` 1.x + Tokio (`http1` + `http2` via `hyper-util`'s auto
//! connection builder), accepting across all bound listeners asynchronously
//! while preserving a simple synchronous `Server::recv` / `Request::respond`
//! boundary for the runtime's request worker pool.

use std::fmt;
use std::future::Future;
use std::io::{self, Cursor, Read, Write};
use std::net::{SocketAddr, TcpListener, ToSocketAddrs};
use std::pin::Pin;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use bytes::{Buf, Bytes};
use http::header::{HeaderName, HeaderValue as HttpHeaderValue};
use http::HeaderMap;
use http_body::{Body, Frame, SizeHint};
use hyper::service::service_fn;

use crate::http_conns::{
    ActiveRequest, BodyPace, Conn, ConnLimits, ConnTable, WRITE_STALL_TIMEOUT,
};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder as AutoConnBuilder;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf, ReadHalf, WriteHalf};
use tokio::sync::{mpsc as tokio_mpsc, oneshot, watch};

/// Maximum buffered response size read eagerly on the handler thread before
/// switching to chunked/streamed delivery via an async channel.
const EAGER_BODY_MAX_BYTES: usize = 1024 * 1024;

/// Idle / header-read timeout for HTTP/1.x connections and initial protocol
/// detection (Slowloris defense and keep-alive idle eviction).
const HTTP1_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(50);

/// Fixed-length request bodies up to this size are read asynchronously before
/// enqueueing the request into the synchronous worker pool, so a slow client
/// does not hold a dispatch slot while it sends. Bodies over
/// [`SMALL_BODY_MAX`] take their bytes from
/// [`crate::http_conns::body_budget`]; when it is used up, the worker reads
/// the body.
const BODY_PREBUFFER_MAX: usize = 1024 * 1024;

/// Bodies up to this size do not count against the budget.
const SMALL_BODY_MAX: usize = 1024;

/// Deadline for a body of at most [`SMALL_BODY_MAX`].
const SMALL_BODY_READ_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum consecutive accept errors on a listener before exiting the accept
/// loop and signaling listener failure when no healthy listener remains.
/// Errors that pass by themselves do not count ([`is_passing_accept_error`]).
const MAX_CONSECUTIVE_ACCEPT_ERRORS: u32 = 64;

/// The longest wait before the next accept after errors that pass.
const MAX_ACCEPT_BACKOFF: Duration = Duration::from_secs(1);

/// The unsent bytes the kernel holds for one connection. It keeps the time
/// between two accepted writes short on a slow link, which the write stall
/// check measures.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const MAX_UNSENT_BYTES: libc::c_int = 256 * 1024;

/// Maximum time an aborted streaming response waits for previously queued
/// frames to make socket write progress before forcing abrupt termination.
const STREAM_ABORT_FLUSH_TIMEOUT: Duration = Duration::from_millis(250);

/// Shared multi-thread Tokio runtime dedicated to HTTP socket I/O.
///
/// Process-wide and lazy so tests that spin up dozens of ephemeral `Server`s
/// do not multiply OS thread pools, while production workloads get a dedicated
/// I/O reactor isolated from synchronous SQLite / SSR / WASM workers.
fn http_runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 8))
            .unwrap_or(4);
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .thread_name("pylon-http-io")
            .enable_all()
            .build()
            .expect("failed to initialize HTTP transport Tokio runtime")
    })
}

/// HTTP status code (e.g. `200`, `404`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StatusCode(pub u16);

impl From<u16> for StatusCode {
    fn from(code: u16) -> Self {
        Self(code)
    }
}

impl From<i32> for StatusCode {
    fn from(code: i32) -> Self {
        Self(u16::try_from(code).unwrap_or(500))
    }
}

/// HTTP protocol version `(major, minor)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HTTPVersion(pub u8, pub u8);

impl HTTPVersion {
    fn from_http(v: http::Version) -> Self {
        match v {
            http::Version::HTTP_09 => Self(0, 9),
            http::Version::HTTP_10 => Self(1, 0),
            http::Version::HTTP_11 => Self(1, 1),
            http::Version::HTTP_2 => Self(2, 0),
            http::Version::HTTP_3 => Self(3, 0),
            _ => Self(1, 1),
        }
    }
}

/// Returns true iff `b` is a valid HTTP token character (`tchar`, RFC 9110 §5.6.2).
fn is_http_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// HTTP request method.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Method {
    Get,
    Head,
    Post,
    Put,
    Delete,
    Connect,
    Options,
    Trace,
    Patch,
    NonStandard(String),
}

impl Method {
    pub fn as_str(&self) -> &str {
        match self {
            Method::Get => "GET",
            Method::Head => "HEAD",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Delete => "DELETE",
            Method::Connect => "CONNECT",
            Method::Options => "OPTIONS",
            Method::Trace => "TRACE",
            Method::Patch => "PATCH",
            Method::NonStandard(s) => s.as_str(),
        }
    }

    fn from_http(m: &http::Method) -> Self {
        match *m {
            http::Method::GET => Method::Get,
            http::Method::HEAD => Method::Head,
            http::Method::POST => Method::Post,
            http::Method::PUT => Method::Put,
            http::Method::DELETE => Method::Delete,
            http::Method::CONNECT => Method::Connect,
            http::Method::OPTIONS => Method::Options,
            http::Method::TRACE => Method::Trace,
            http::Method::PATCH => Method::Patch,
            _ => Method::NonStandard(m.as_str().to_string()),
        }
    }

    fn validate_synthetic(&self) {
        if let Method::NonStandard(s) = self {
            assert!(
                !s.is_empty() && s.bytes().all(is_http_tchar),
                "invalid HTTP extension method: {s:?}"
            );
        }
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Case-insensitive HTTP header field name.
#[derive(Debug, Clone, Eq)]
pub struct HeaderField(String);

impl HeaderField {
    #[allow(clippy::result_unit_err)]
    pub fn from_bytes<B: AsRef<[u8]>>(bytes: B) -> Result<Self, ()> {
        let raw = bytes.as_ref();
        if raw.is_empty() || !raw.iter().all(|&b| is_http_tchar(b)) {
            return Err(());
        }
        let s = std::str::from_utf8(raw).map_err(|_| ())?;
        Ok(Self(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    pub fn equiv(&self, other: &str) -> bool {
        self.0.eq_ignore_ascii_case(other)
    }
}

impl PartialEq for HeaderField {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

impl PartialEq<&str> for HeaderField {
    fn eq(&self, other: &&str) -> bool {
        self.0.eq_ignore_ascii_case(other)
    }
}

impl fmt::Display for HeaderField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for HeaderField {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, ()> {
        Self::from_bytes(s.as_bytes())
    }
}

/// ASCII HTTP header value (rejects CR/LF/NUL to prevent header injection).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderValue(String);

impl HeaderValue {
    #[allow(clippy::result_unit_err)]
    pub fn from_bytes<B: AsRef<[u8]>>(bytes: B) -> Result<Self, ()> {
        let raw = bytes.as_ref();
        if !raw
            .iter()
            .all(|&b| b.is_ascii() && b != b'\r' && b != b'\n' && b != 0)
        {
            return Err(());
        }
        // Also ensure compatibility with `http::HeaderValue` (forbids CTLs
        // other than HTAB).
        if HttpHeaderValue::from_bytes(raw).is_err() {
            return Err(());
        }
        let s = std::str::from_utf8(raw).map_err(|_| ())?;
        Ok(Self(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Display for HeaderValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An HTTP header (`field: value`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub field: HeaderField,
    pub value: HeaderValue,
}

impl Header {
    #[allow(clippy::result_unit_err)]
    pub fn from_bytes<B1: AsRef<[u8]>, B2: AsRef<[u8]>>(field: B1, value: B2) -> Result<Self, ()> {
        let field = HeaderField::from_bytes(field)?;
        let value = HeaderValue::from_bytes(value)?;
        Ok(Self { field, value })
    }

    fn to_http_pair(&self) -> Option<(HeaderName, HttpHeaderValue)> {
        let name = HeaderName::from_bytes(self.field.as_str().as_bytes()).ok()?;
        let val = HttpHeaderValue::from_bytes(self.value.as_str().as_bytes()).ok()?;
        Some((name, val))
    }
}

impl FromStr for Header {
    type Err = ();

    fn from_str(input: &str) -> Result<Self, ()> {
        let (name, val) = input.split_once(':').ok_or(())?;
        let field = HeaderField::from_str(name)?;
        let value = HeaderValue::from_bytes(val.trim().as_bytes())?;
        Ok(Self { field, value })
    }
}

impl fmt::Display for Header {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.value)
    }
}

/// An HTTP response with a readable body `R`.
pub struct Response<R: Read> {
    status_code: StatusCode,
    headers: Vec<Header>,
    reader: R,
    data_length: Option<usize>,
}

impl<R: Read> Response<R> {
    pub fn new<S: Into<StatusCode>>(
        status_code: S,
        headers: Vec<Header>,
        data: R,
        data_length: Option<usize>,
        additional_headers: Option<usize>,
    ) -> Self {
        let mut resp = Self {
            status_code: status_code.into(),
            headers: Vec::with_capacity(headers.len() + additional_headers.unwrap_or(0)),
            reader: data,
            data_length,
        };
        for h in headers {
            resp.add_header(h);
        }
        resp
    }

    pub fn add_header<H: Into<Header>>(&mut self, header: H) {
        let header = header.into();
        // Match HTTP/1.1 framing rules: hop-by-hop framing headers are owned
        // by the transport, Content-Length updates data_length, and repeated
        // Content-Type replaces the earlier value (e.g. from_string's default).
        if header.field.equiv("Connection")
            || header.field.equiv("Trailer")
            || header.field.equiv("Transfer-Encoding")
            || header.field.equiv("Upgrade")
        {
            return;
        }
        if header.field.equiv("Content-Length") {
            if let Ok(val) = usize::from_str(header.value.as_str()) {
                self.data_length = Some(val);
            }
            return;
        }
        if header.field.equiv("Content-Type") {
            if let Some(existing) = self
                .headers
                .iter_mut()
                .find(|h| h.field.equiv("Content-Type"))
            {
                existing.value = header.value;
                return;
            }
        }
        self.headers.push(header);
    }

    pub fn with_header<H: Into<Header>>(mut self, header: H) -> Self {
        self.add_header(header);
        self
    }

    pub fn with_status_code<S: Into<StatusCode>>(mut self, code: S) -> Self {
        self.status_code = code.into();
        self
    }

    pub fn status_code(&self) -> StatusCode {
        self.status_code
    }

    pub fn headers(&self) -> &[Header] {
        &self.headers
    }
}

impl Response<Cursor<Vec<u8>>> {
    pub fn from_data<D: Into<Vec<u8>>>(data: D) -> Self {
        let data = data.into();
        let len = data.len();
        Self::new(
            StatusCode(200),
            Vec::new(),
            Cursor::new(data),
            Some(len),
            None,
        )
    }

    pub fn from_string<S: Into<String>>(data: S) -> Self {
        let data = data.into();
        let len = data.len();
        Self::new(
            StatusCode(200),
            vec![Header::from_bytes("Content-Type", "text/plain; charset=UTF-8").unwrap()],
            Cursor::new(data.into_bytes()),
            Some(len),
            None,
        )
    }
}

impl Response<io::Empty> {
    pub fn empty<S: Into<StatusCode>>(status_code: S) -> Self {
        Self::new(status_code, Vec::new(), io::empty(), Some(0), None)
    }
}

// ---------------------------------------------------------------------------
// Connection flush tracker, abort signal & Hyper response body
// ---------------------------------------------------------------------------

struct WriteTracker {
    /// Set whenever bytes are written to the underlying socket and cleared
    /// once `poll_flush` completes, incrementing `flushes`.
    wrote_since_flush: AtomicBool,
    flushes: AtomicU64,
    waker: Mutex<Option<Waker>>,
    /// Set by an independent 250ms HTTP/1.x abort timer if hyper is stalled
    /// waiting for socket write capacity and cannot reach `poll_frame`.
    force_abort: AtomicBool,
    io_waker: Mutex<Option<Waker>>,
    /// When the socket last took no bytes although there were some to write.
    /// None while it takes them.
    blocked_since: Mutex<Option<std::time::Instant>>,
    last_write: Mutex<std::time::Instant>,
}

impl WriteTracker {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            wrote_since_flush: AtomicBool::new(false),
            flushes: AtomicU64::new(0),
            waker: Mutex::new(None),
            force_abort: AtomicBool::new(false),
            io_waker: Mutex::new(None),
            blocked_since: Mutex::new(None),
            last_write: Mutex::new(std::time::Instant::now()),
        })
    }

    fn flush_count(&self) -> u64 {
        self.flushes.load(Ordering::Acquire)
    }

    fn record_write(&self, n: usize) {
        if n > 0 {
            self.wrote_since_flush.store(true, Ordering::Release);
        }
    }

    /// Note whether the socket took bytes.
    fn record_progress(&self, took_bytes: bool) {
        let mut since = self.blocked_since.lock().unwrap_or_else(|p| p.into_inner());
        if took_bytes {
            *since = None;
            *self.last_write.lock().unwrap_or_else(|p| p.into_inner()) = std::time::Instant::now();
        } else if since.is_none() {
            *since = Some(std::time::Instant::now());
        }
    }

    /// How long the client has accepted no bytes.
    fn blocked_for(&self) -> Duration {
        self.blocked_since
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .map_or(Duration::ZERO, |since| since.elapsed())
    }

    /// Whether bytes wait for the client to read.
    fn is_blocked(&self) -> bool {
        self.blocked_since
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some()
    }

    /// How long ago the socket last took bytes.
    fn since_last_write(&self) -> Duration {
        self.last_write
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .elapsed()
    }

    fn record_flush(&self) {
        if self.wrote_since_flush.swap(false, Ordering::AcqRel) {
            self.flushes.fetch_add(1, Ordering::Release);
            if let Some(w) = self.waker.lock().unwrap_or_else(|p| p.into_inner()).take() {
                w.wake();
            }
        }
    }

    fn register_waker(&self, waker: &Waker) {
        *self.waker.lock().unwrap_or_else(|p| p.into_inner()) = Some(waker.clone());
    }

    fn is_force_aborted(&self) -> bool {
        self.force_abort.load(Ordering::Acquire)
    }

    fn register_io_waker(&self, waker: &Waker) {
        *self.io_waker.lock().unwrap_or_else(|p| p.into_inner()) = Some(waker.clone());
    }

    fn trigger_force_abort(&self) {
        self.force_abort.store(true, Ordering::Release);
        if let Some(w) = self
            .io_waker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            w.wake();
        }
        if let Some(w) = self.waker.lock().unwrap_or_else(|p| p.into_inner()).take() {
            w.wake();
        }
    }
}

struct TrackedStream<S> {
    inner: S,
    tracker: Arc<WriteTracker>,
}

impl<S: AsyncRead + Unpin> AsyncRead for TrackedStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for TrackedStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.tracker.is_force_aborted() {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "stream abort flush deadline exceeded",
            )));
        }
        let poll = Pin::new(&mut self.inner).poll_write(cx, buf);
        match &poll {
            Poll::Ready(Ok(n)) => {
                self.tracker.record_write(*n);
                self.tracker.record_progress(true);
            }
            Poll::Pending => {
                self.tracker.record_progress(false);
                self.tracker.register_io_waker(cx.waker());
                if self.tracker.is_force_aborted() {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "stream abort flush deadline exceeded",
                    )));
                }
            }
            _ => {}
        }
        poll
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.tracker.is_force_aborted() {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "stream abort flush deadline exceeded",
            )));
        }
        let poll = Pin::new(&mut self.inner).poll_flush(cx);
        match &poll {
            Poll::Ready(Ok(())) => self.tracker.record_flush(),
            Poll::Pending => {
                self.tracker.register_io_waker(cx.waker());
                if self.tracker.is_force_aborted() {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "stream abort flush deadline exceeded",
                    )));
                }
            }
            _ => {}
        }
        poll
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Shared abort state between [`ResponseStream`] and [`TransportBody`].
///
/// Records the instant `abort()` was called and, on HTTP/1.x connections,
/// arms an independent Tokio timer so a stalled peer blocked in socket I/O
/// still tears down within [`STREAM_ABORT_FLUSH_TIMEOUT`] even if hyper is
/// not currently polling `poll_frame`. On HTTP/2, `http1_abort_hook` is `None`
/// so aborting one stream never tears down sibling multiplexed streams.
struct AbortSignal {
    aborted_at: Mutex<Option<std::time::Instant>>,
    done: AtomicBool,
    /// Runs once when the body ends or its client leaves.
    on_done: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    http1_abort_hook: Option<(tokio::runtime::Handle, Arc<WriteTracker>)>,
}

impl AbortSignal {
    fn new(http1_abort_hook: Option<(tokio::runtime::Handle, Arc<WriteTracker>)>) -> Arc<Self> {
        Arc::new(Self {
            aborted_at: Mutex::new(None),
            done: AtomicBool::new(false),
            on_done: Mutex::new(None),
            http1_abort_hook,
        })
    }

    fn mark_done(&self) {
        let mut on_done = self.on_done.lock().unwrap_or_else(|p| p.into_inner());
        self.done.store(true, Ordering::Release);
        let run = on_done.take();
        drop(on_done);
        if let Some(run) = run {
            run();
        }
    }

    /// Run `f` when the body ends, or now when it has.
    fn when_done(&self, f: impl FnOnce() + Send + 'static) {
        let mut on_done = self.on_done.lock().unwrap_or_else(|p| p.into_inner());
        if self.is_done() {
            drop(on_done);
            f();
        } else {
            *on_done = Some(Box::new(f));
        }
    }

    fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    fn mark_aborted(self: &Arc<Self>) {
        let should_arm = {
            let mut guard = self.aborted_at.lock().unwrap_or_else(|p| p.into_inner());
            if guard.is_none() {
                *guard = Some(std::time::Instant::now());
                true
            } else {
                false
            }
        };
        if should_arm {
            if let Some((rt, tracker)) = &self.http1_abort_hook {
                let sig = Arc::clone(self);
                let tracker = Arc::clone(tracker);
                rt.spawn(async move {
                    tokio::time::sleep(STREAM_ABORT_FLUSH_TIMEOUT).await;
                    if !sig.is_done() {
                        tracker.trigger_force_abort();
                    }
                });
            }
        }
    }

    fn aborted_at(&self) -> Option<std::time::Instant> {
        *self.aborted_at.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn remaining_flush_budget(&self) -> Option<Duration> {
        let at = self.aborted_at()?;
        Some(STREAM_ABORT_FLUSH_TIMEOUT.saturating_sub(at.elapsed()))
    }
}

struct PendingAbort {
    err: io::Error,
    target_flush: u64,
    deadline: Pin<Box<tokio::time::Sleep>>,
}

enum TransportBody {
    Empty,
    Full(Option<Bytes>),
    Stream {
        rx: tokio_mpsc::Receiver<Result<Bytes, io::Error>>,
        abort_signal: Arc<AbortSignal>,
        write_tracker: Option<Arc<WriteTracker>>,
        finished: bool,
        pending_abort: Option<PendingAbort>,
        delivered_since_pending: bool,
        flush_at_last_frame: u64,
    },
}

impl Body for TransportBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match self.get_mut() {
            TransportBody::Empty => Poll::Ready(None),
            TransportBody::Full(opt) => match opt.take() {
                Some(b) if !b.is_empty() => Poll::Ready(Some(Ok(Frame::data(b)))),
                _ => Poll::Ready(None),
            },
            TransportBody::Stream {
                rx,
                abort_signal,
                write_tracker,
                finished,
                pending_abort,
                delivered_since_pending,
                flush_at_last_frame,
            } => {
                if *finished {
                    return Poll::Ready(None);
                }
                // If `abort()` was called and its flush budget has already
                // elapsed (e.g. a stalled peer), abort immediately without
                // draining more queued frames.
                if let Some(rem) = abort_signal.remaining_flush_budget() {
                    if rem.is_zero() {
                        *finished = true;
                        let err = pending_abort.take().map_or_else(
                            || io::Error::new(io::ErrorKind::ConnectionAborted, "stream aborted"),
                            |pa| pa.err,
                        );
                        return Poll::Ready(Some(Err(err)));
                    }
                }
                if let Some(mut pa) = pending_abort.take() {
                    let flushed = write_tracker
                        .as_ref()
                        .is_none_or(|t| t.flush_count() > pa.target_flush);
                    if flushed || pa.deadline.as_mut().poll(cx).is_ready() {
                        *finished = true;
                        return Poll::Ready(Some(Err(pa.err)));
                    }
                    if let Some(t) = write_tracker.as_ref() {
                        t.register_waker(cx.waker());
                        // Re-check after registering waker to avoid missed wakeups.
                        if t.flush_count() > pa.target_flush {
                            *finished = true;
                            return Poll::Ready(Some(Err(pa.err)));
                        }
                    }
                    *pending_abort = Some(pa);
                    return Poll::Pending;
                }
                match rx.poll_recv(cx) {
                    Poll::Ready(Some(Ok(bytes))) => {
                        if bytes.is_empty() {
                            cx.waker().wake_by_ref();
                            Poll::Pending
                        } else {
                            *delivered_since_pending = true;
                            *flush_at_last_frame =
                                write_tracker.as_ref().map_or(0, |t| t.flush_count());
                            Poll::Ready(Some(Ok(Frame::data(bytes))))
                        }
                    }
                    Poll::Ready(Some(Err(err))) => {
                        let budget = abort_signal
                            .remaining_flush_budget()
                            .unwrap_or(STREAM_ABORT_FLUSH_TIMEOUT);
                        let need_flush = !budget.is_zero()
                            && *delivered_since_pending
                            && write_tracker
                                .as_ref()
                                .is_some_and(|t| t.flush_count() <= *flush_at_last_frame);
                        if need_flush {
                            *delivered_since_pending = false;
                            if let Some(t) = write_tracker.as_ref() {
                                t.register_waker(cx.waker());
                            }
                            let mut deadline = Box::pin(tokio::time::sleep(budget));
                            let _ = deadline.as_mut().poll(cx);
                            *pending_abort = Some(PendingAbort {
                                err,
                                target_flush: *flush_at_last_frame,
                                deadline,
                            });
                            Poll::Pending
                        } else {
                            *finished = true;
                            Poll::Ready(Some(Err(err)))
                        }
                    }
                    Poll::Ready(None) => {
                        if let Some(budget) = abort_signal.remaining_flush_budget() {
                            let err =
                                io::Error::new(io::ErrorKind::ConnectionAborted, "stream aborted");
                            let need_flush = !budget.is_zero()
                                && *delivered_since_pending
                                && write_tracker
                                    .as_ref()
                                    .is_some_and(|t| t.flush_count() <= *flush_at_last_frame);
                            if need_flush {
                                *delivered_since_pending = false;
                                if let Some(t) = write_tracker.as_ref() {
                                    t.register_waker(cx.waker());
                                }
                                let mut deadline = Box::pin(tokio::time::sleep(budget));
                                let _ = deadline.as_mut().poll(cx);
                                *pending_abort = Some(PendingAbort {
                                    err,
                                    target_flush: *flush_at_last_frame,
                                    deadline,
                                });
                                Poll::Pending
                            } else {
                                *finished = true;
                                Poll::Ready(Some(Err(err)))
                            }
                        } else {
                            *finished = true;
                            Poll::Ready(None)
                        }
                    }
                    Poll::Pending => {
                        *delivered_since_pending = false;
                        Poll::Pending
                    }
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            TransportBody::Empty => true,
            TransportBody::Full(opt) => opt.as_ref().is_none_or(Bytes::is_empty),
            TransportBody::Stream { finished, .. } => *finished,
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            TransportBody::Empty => SizeHint::with_exact(0),
            TransportBody::Full(Some(b)) => SizeHint::with_exact(b.len() as u64),
            TransportBody::Full(None) => SizeHint::with_exact(0),
            TransportBody::Stream { .. } => SizeHint::default(),
        }
    }
}

impl Drop for TransportBody {
    fn drop(&mut self) {
        if let TransportBody::Stream {
            rx, abort_signal, ..
        } = self
        {
            // First, so `is_closed` answers true to whoever `mark_done` wakes.
            rx.close();
            abort_signal.mark_done();
        }
    }
}

/// Holds one request of a connection after hyper has taken a response in
/// full. The last bytes can still wait for the client, so the connection
/// counts as in use until [`Sent::release`]. One is enough for any number of
/// responses.
#[derive(Default)]
struct Sent(Mutex<Option<ActiveRequest>>);

impl Sent {
    fn held(&self) -> std::sync::MutexGuard<'_, Option<ActiveRequest>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Call after hyper has written what the socket takes. Over HTTP/2 a
    /// response can also wait for the client's window, which does not show on
    /// the socket: there a time without writes tells that it is sent.
    fn release(&self, tracker: &WriteTracker, http2: bool) {
        let waits = || {
            tracker.is_blocked() || (http2 && tracker.since_last_write() < HTTP2_QUIET_BEFORE_IDLE)
        };
        let mut held = self.held();
        if held.is_some() && !waits() {
            *held = None;
        }
    }
}

const HTTP2_QUIET_BEFORE_IDLE: Duration = Duration::from_secs(5);

/// A response body that keeps its connection counted as in use until the
/// response is sent.
struct CountedBody {
    body: TransportBody,
    active: Option<ActiveRequest>,
    sent: Arc<Sent>,
}

impl Drop for CountedBody {
    fn drop(&mut self) {
        let mut held = self.sent.held();
        if held.is_none() {
            *held = self.active.take();
        }
    }
}

impl Body for CountedBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.get_mut().body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

/// Queue one part of a response body. Fails when the client accepts no part
/// for [`WRITE_STALL_TIMEOUT`], so a client that stops reading does not hold
/// the calling thread.
fn send_frame(tx: &tokio_mpsc::Sender<Result<Bytes, io::Error>>, bytes: Bytes) -> io::Result<()> {
    let gone = || io::Error::new(io::ErrorKind::BrokenPipe, "client disconnected");
    let frame = match tx.try_send(Ok(bytes)) {
        Ok(()) => return Ok(()),
        Err(tokio_mpsc::error::TrySendError::Closed(_)) => return Err(gone()),
        Err(tokio_mpsc::error::TrySendError::Full(frame)) => frame,
    };
    match http_runtime()
        .block_on(async { tokio::time::timeout(WRITE_STALL_TIMEOUT, tx.send(frame)).await })
    {
        Ok(sent) => sent.map_err(|_| gone()),
        Err(_) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the client stopped reading the response",
        )),
    }
}

/// Unbuffered streaming response writer (SSE, shard relay, live-reload).
///
/// Every [`ResponseStream::send`] pushes a frame directly to `hyper`, which
/// writes and flushes it immediately over HTTP/1.1 (chunked), HTTP/1.0
/// (close-delimited), or HTTP/2 (`DATA` frames). Calling [`finish`] emits the
/// clean stream terminator (`0\r\n\r\n` / close / `END_STREAM`); calling
/// [`abort`] signals a stream error without blocking so `hyper` terminates the
/// response without a terminal chunk (or sends `RST_STREAM` on HTTP/2).
pub struct ResponseStream {
    tx: Option<tokio_mpsc::Sender<Result<Bytes, io::Error>>>,
    abort_signal: Arc<AbortSignal>,
}

impl ResponseStream {
    pub fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let Some(tx) = &self.tx else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "response stream closed",
            ));
        };
        send_frame(tx, Bytes::copy_from_slice(bytes)).inspect_err(|e| {
            if e.kind() == io::ErrorKind::TimedOut {
                self.abort_signal.mark_aborted();
            }
        })
    }

    /// Whether the client has left: nothing sent arrives any more.
    pub fn is_closed(&self) -> bool {
        self.tx.as_ref().is_none_or(|tx| tx.is_closed())
    }

    /// Run `f` once, soon after the client leaves or the response ends.
    pub fn when_done(&self, f: impl FnOnce() + Send + 'static) {
        self.abort_signal.when_done(f);
    }

    /// Cleanly end the response body (emits HTTP/1.1 terminal chunk, closes
    /// HTTP/1.0 close-delimited connection, or sets HTTP/2 `END_STREAM`).
    pub fn finish(mut self) -> io::Result<()> {
        self.tx.take();
        Ok(())
    }

    /// Abort the response mid-stream so the client observes truncation rather
    /// than a clean EOF (no HTTP/1.1 terminal chunk; HTTP/2 `RST_STREAM`).
    /// Non-blocking even when a stalled peer has filled the body channel.
    pub fn abort(mut self) {
        self.abort_signal.mark_aborted();
        if let Some(tx) = self.tx.take() {
            let err = io::Error::new(io::ErrorKind::ConnectionAborted, "stream aborted");
            let _ = tx.try_send(Err(err));
        }
    }
}

// ---------------------------------------------------------------------------
// WebSocket / protocol upgrade handles
// ---------------------------------------------------------------------------

/// A pending HTTP `101 Switching Protocols` upgrade whose response headers
/// have already been dispatched to `hyper`.
pub struct PendingUpgrade {
    on_upgrade: hyper::upgrade::OnUpgrade,
}

impl PendingUpgrade {
    /// Complete the upgrade asynchronously and return the raw duplex stream.
    pub async fn into_stream(self) -> io::Result<UpgradedStream> {
        let upgraded = self
            .on_upgrade
            .await
            .map_err(|e| io::Error::other(format!("HTTP upgrade failed: {e}")))?;
        Ok(UpgradedStream(TokioIo::new(upgraded)))
    }
}

/// Async duplex I/O stream yielded by a completed HTTP `101` upgrade.
pub struct UpgradedStream(TokioIo<hyper::upgrade::Upgraded>);

impl AsyncRead for UpgradedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for UpgradedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

/// How long a client may take to close after the server sent its last frame.
const CLOSE_GRACE: Duration = Duration::from_secs(5);

struct UpgradedReadBridge {
    rt: tokio::runtime::Handle,
    half: ReadHalf<UpgradedStream>,
    /// The write half holds the sender; it drops when the server is done.
    writer: tokio::sync::watch::Receiver<()>,
}

impl Read for UpgradedReadBridge {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Self { rt, half, writer } = self;
        rt.block_on(async {
            tokio::select! {
                read = half.read(buf) => read,
                _ = async {
                    while writer.changed().await.is_ok() {}
                    tokio::time::sleep(CLOSE_GRACE).await;
                } => Ok(0),
            }
        })
    }
}

/// Run one socket write. Fails when the client accepts no bytes for
/// [`WRITE_STALL_TIMEOUT`].
async fn within_stall_limit<T>(write: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    tokio::time::timeout(WRITE_STALL_TIMEOUT, write)
        .await
        .unwrap_or_else(|_| {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the client stopped reading",
            ))
        })
}

struct UpgradedWriteBridge {
    rt: tokio::runtime::Handle,
    half: WriteHalf<UpgradedStream>,
    _alive: tokio::sync::watch::Sender<()>,
}

impl Write for UpgradedWriteBridge {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.rt.block_on(within_stall_limit(self.half.write(buf)))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.rt.block_on(within_stall_limit(self.half.flush()))
    }
}

impl Drop for UpgradedWriteBridge {
    fn drop(&mut self) {
        let _ = self.rt.block_on(async {
            tokio::time::timeout(Duration::from_millis(200), self.half.shutdown()).await
        });
    }
}

// ---------------------------------------------------------------------------
// Request body reader bridge (hyper::body::Incoming -> std::io::Read)
// ---------------------------------------------------------------------------

enum RequestBody {
    Hyper(HyperBodyReader),
    Memory {
        bytes: Cursor<Vec<u8>>,
        /// Its share of the body budget, until the body is dropped.
        _budget: Option<tokio::sync::OwnedSemaphorePermit>,
    },
}

impl Read for RequestBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            RequestBody::Hyper(r) => r.read(buf),
            RequestBody::Memory { bytes, .. } => Read::read(bytes, buf),
        }
    }
}

struct HyperBodyReader {
    rt: tokio::runtime::Handle,
    body: hyper::body::Incoming,
    buf: Bytes,
    eof: bool,
    pace: BodyPace,
}

impl Read for HyperBodyReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if !self.buf.is_empty() {
            let n = self.buf.len().min(out.len());
            out[..n].copy_from_slice(&self.buf[..n]);
            self.buf.advance(n);
            return Ok(n);
        }
        if self.eof {
            return Ok(0);
        }
        loop {
            let asked = std::time::Instant::now();
            let next = self.rt.block_on(async {
                tokio::time::timeout(
                    BodyPace::PAUSE,
                    std::future::poll_fn(|cx| Pin::new(&mut self.body).poll_frame(cx)),
                )
                .await
            });
            let next = match next {
                Ok(frame_opt) => frame_opt,
                Err(_) => {
                    self.eof = true;
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "request body read timed out",
                    ));
                }
            };
            match next {
                None => {
                    self.eof = true;
                    return Ok(0);
                }
                Some(Ok(frame)) => {
                    if let Ok(mut data) = frame.into_data() {
                        if !self.pace.received(data.len(), asked.elapsed()) {
                            self.eof = true;
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "the request body arrives too slowly",
                            ));
                        }
                        if data.is_empty() {
                            continue;
                        }
                        let n = data.len().min(out.len());
                        out[..n].copy_from_slice(&data[..n]);
                        data.advance(n);
                        if !data.is_empty() {
                            self.buf = data;
                        }
                        return Ok(n);
                    }
                    // Ignore trailing headers frame.
                }
                Some(Err(e)) => {
                    self.eof = true;
                    return Err(io::Error::other(e));
                }
            }
        }
    }
}

/// Normalize HTTP/2 split `Cookie` header fields per RFC 9113 §8.2.3 by
/// joining multiple `Cookie` entries with `"; "` before exposing headers to
/// HTTP/1.1-style route and session readers.
fn normalize_http2_cookies(headers: &mut HeaderMap) {
    let cookie_values: Vec<&[u8]> = headers
        .get_all(http::header::COOKIE)
        .iter()
        .map(|value| value.as_bytes())
        .collect();
    if cookie_values.len() > 1 {
        let joined = cookie_values.join(&b"; "[..]);
        if let Ok(value) = HttpHeaderValue::from_bytes(&joined) {
            headers.remove(http::header::COOKIE);
            headers.insert(http::header::COOKIE, value);
        }
    }
}

/// Collect a fixed-length request body asynchronously before handing the
/// request to the synchronous worker pool. Returns `Err(408)` when it stops or
/// arrives too slowly, or `Err(400)` on premature EOF / stream error / size
/// mismatch.
async fn collect_body(
    mut body: hyper::body::Incoming,
    expected_len: usize,
) -> Result<Vec<u8>, http::StatusCode> {
    // The length is the client's claim: grow as the bytes arrive.
    let mut out = Vec::with_capacity(expected_len.min(64 * 1024));
    let mut pace = BodyPace::default();
    loop {
        let asked = std::time::Instant::now();
        let next = tokio::time::timeout(
            BodyPace::PAUSE,
            std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)),
        )
        .await
        .map_err(|_| http::StatusCode::REQUEST_TIMEOUT)?;
        let Some(frame) = next else { break };
        let frame = frame.map_err(|_| http::StatusCode::BAD_REQUEST)?;
        if let Ok(data) = frame.into_data() {
            if out.len().saturating_add(data.len()) > expected_len {
                return Err(http::StatusCode::BAD_REQUEST);
            }
            out.extend_from_slice(&data);
            if !pace.received(data.len(), asked.elapsed()) {
                return Err(http::StatusCode::REQUEST_TIMEOUT);
            }
        }
    }
    if out.len() != expected_len {
        return Err(http::StatusCode::BAD_REQUEST);
    }
    Ok(out)
}

/// The body of a request as its worker reads it: in memory when it is small
/// enough and the budget has room, else from the connection.
async fn prepare_body(
    incoming: hyper::body::Incoming,
    body_length: Option<usize>,
    rt: &tokio::runtime::Handle,
) -> Result<RequestBody, http::StatusCode> {
    match body_length {
        Some(n) if n > 0 && n <= SMALL_BODY_MAX => {
            let bytes = tokio::time::timeout(SMALL_BODY_READ_TIMEOUT, collect_body(incoming, n))
                .await
                .map_err(|_| http::StatusCode::REQUEST_TIMEOUT)??;
            return Ok(RequestBody::Memory {
                bytes: Cursor::new(bytes),
                _budget: None,
            });
        }
        Some(n) if n > 0 && n <= BODY_PREBUFFER_MAX => {
            let budget = Arc::clone(crate::http_conns::body_budget());
            if let Ok(permit) = budget.try_acquire_many_owned(n as u32) {
                let bytes = collect_body(incoming, n).await?;
                return Ok(RequestBody::Memory {
                    bytes: Cursor::new(bytes),
                    _budget: Some(permit),
                });
            }
        }
        _ => {}
    }
    Ok(RequestBody::Hyper(HyperBodyReader {
        rt: rt.clone(),
        body: incoming,
        buf: Bytes::new(),
        eof: false,
        pace: BodyPace::default(),
    }))
}

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

struct LiveResponder {
    tx: oneshot::Sender<http::Response<TransportBody>>,
    on_upgrade: Option<hyper::upgrade::OnUpgrade>,
    rt: tokio::runtime::Handle,
    write_tracker: Arc<WriteTracker>,
}

struct RequestInner {
    method: Method,
    url: String,
    raw_headers: HeaderMap,
    /// Materialized lazily on the first `.headers()` call so rejected or
    /// rate-limited requests never copy header strings before admission.
    headers_cache: OnceLock<Vec<Header>>,
    remote_addr: Option<SocketAddr>,
    http_version: HTTPVersion,
    body_length: Option<usize>,
    body: RequestBody,
    responder: Option<LiveResponder>,
}

/// An incoming HTTP request abstracted over the underlying transport.
///
/// Heap-boxed so moving `Request` across route handlers (`Option<Request>` /
/// `Result<(), Request>`) is a single pointer move rather than copying the
/// full header map and body reader on the stack.
pub struct Request(Box<RequestInner>);

impl Request {
    fn from_parts_and_body(
        mut parts: http::request::Parts,
        body: RequestBody,
        body_length: Option<usize>,
        on_upgrade: Option<hyper::upgrade::OnUpgrade>,
        remote_addr: SocketAddr,
        tx: oneshot::Sender<http::Response<TransportBody>>,
        rt: tokio::runtime::Handle,
        write_tracker: Arc<WriteTracker>,
    ) -> Self {
        let method = Method::from_http(&parts.method);
        let http_version = HTTPVersion::from_http(parts.version);

        // HTTP/2 carries the request host in `:authority`, fills `uri` with
        // scheme + authority + path, and permits split `Cookie` header fields
        // (RFC 9113 §8.2.3). Normalize all three so downstream routing, auth,
        // CORS, and CSRF checks behave identically on HTTP/1.1 and HTTP/2.
        let url = if parts.version == http::Version::HTTP_2 {
            normalize_http2_cookies(&mut parts.headers);
            if !parts.headers.contains_key(http::header::HOST) {
                if let Some(auth) = parts.uri.authority() {
                    if let Ok(val) = HttpHeaderValue::from_str(auth.as_str()) {
                        parts.headers.insert(http::header::HOST, val);
                    }
                }
            }
            parts
                .uri
                .path_and_query()
                .map(|pq| pq.as_str().to_string())
                .unwrap_or_else(|| "/".to_string())
        } else {
            parts.uri.to_string()
        };

        Self(Box::new(RequestInner {
            method,
            url,
            raw_headers: parts.headers,
            headers_cache: OnceLock::new(),
            remote_addr: Some(remote_addr),
            http_version,
            body_length,
            body,
            responder: Some(LiveResponder {
                tx,
                on_upgrade,
                rt,
                write_tracker,
            }),
        }))
    }

    pub fn method(&self) -> &Method {
        &self.0.method
    }

    pub fn url(&self) -> &str {
        &self.0.url
    }

    pub fn headers(&self) -> &[Header] {
        self.0
            .headers_cache
            .get_or_init(|| {
                self.0
                    .raw_headers
                    .iter()
                    .filter_map(|(name, val)| {
                        let v = val.to_str().ok()?;
                        Some(Header {
                            field: HeaderField(name.as_str().to_string()),
                            value: HeaderValue(v.to_string()),
                        })
                    })
                    .collect()
            })
            .as_slice()
    }

    /// All headers whose value is UTF-8, in the order received, when a value
    /// is not ASCII. `None` when all are ASCII: [`Request::headers`] then has
    /// the same headers.
    pub fn utf8_headers(&self) -> Option<Vec<(String, String)>> {
        let headers = &self.0.raw_headers;
        if headers.values().all(|value| value.to_str().is_ok()) {
            return None;
        }
        Some(
            headers
                .iter()
                .filter_map(|(name, value)| {
                    let value = std::str::from_utf8(value.as_bytes()).ok()?;
                    Some((name.as_str().to_string(), value.to_string()))
                })
                .collect(),
        )
    }

    /// Case-insensitive O(1) lookup for the first header matching `name`.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.0.raw_headers.get(name).and_then(|v| v.to_str().ok())
    }

    pub fn remote_addr(&self) -> Option<&SocketAddr> {
        self.0.remote_addr.as_ref()
    }

    pub fn http_version(&self) -> &HTTPVersion {
        &self.0.http_version
    }

    pub fn body_length(&self) -> Option<usize> {
        self.0.body_length
    }

    /// Whether the worker reads the body from the connection, at the client's
    /// speed.
    pub(crate) fn has_streamed_body(&self) -> bool {
        matches!(self.0.body, RequestBody::Hyper(_)) && self.0.body_length != Some(0)
    }

    pub fn as_reader(&mut self) -> &mut dyn Read {
        &mut self.0.body
    }

    pub fn respond<R: Read>(self, mut response: Response<R>) -> io::Result<()> {
        let inner = *self.0;
        let Some(responder) = inner.responder else {
            // Synthetic `TestRequest`: no wire socket to write to.
            return Ok(());
        };
        let status_u16 = response.status_code.0;
        let status = http::StatusCode::from_u16(status_u16)
            .unwrap_or(http::StatusCode::INTERNAL_SERVER_ERROR);
        let mut builder = http::Response::builder().status(status);
        for h in &response.headers {
            if let Some((name, val)) = h.to_http_pair() {
                builder = builder.header(name, val);
            }
        }

        let no_body_status =
            (100..200).contains(&status_u16) || status_u16 == 204 || status_u16 == 304;

        if inner.method == Method::Head || no_body_status {
            if inner.method == Method::Head {
                if let Some(len) = response.data_length {
                    builder = builder.header(http::header::CONTENT_LENGTH, len.to_string());
                }
            }
            let http_resp = builder
                .body(TransportBody::Empty)
                .map_err(io::Error::other)?;
            return responder
                .tx
                .send(http_resp)
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "client disconnected"));
        }

        match response.data_length {
            Some(0) => {
                builder = builder.header(http::header::CONTENT_LENGTH, "0");
                let http_resp = builder
                    .body(TransportBody::Empty)
                    .map_err(io::Error::other)?;
                responder
                    .tx
                    .send(http_resp)
                    .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "client disconnected"))
            }
            Some(len) if len <= EAGER_BODY_MAX_BYTES => {
                let mut buf = Vec::with_capacity(len);
                response.reader.take(len as u64).read_to_end(&mut buf)?;
                if buf.len() != len {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!(
                            "response body ended early: declared {len} bytes, read {}",
                            buf.len()
                        ),
                    ));
                }
                builder = builder.header(http::header::CONTENT_LENGTH, len.to_string());
                let http_resp = builder
                    .body(TransportBody::Full(Some(Bytes::from(buf))))
                    .map_err(io::Error::other)?;
                responder
                    .tx
                    .send(http_resp)
                    .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "client disconnected"))
            }
            other_len => {
                if let Some(len) = other_len {
                    builder = builder.header(http::header::CONTENT_LENGTH, len.to_string());
                } else if inner.http_version < HTTPVersion(1, 1) {
                    builder = builder.header(http::header::CONNECTION, "close");
                }
                let (tx, rx) = tokio_mpsc::channel::<Result<Bytes, io::Error>>(16);
                let http1_hook = if inner.http_version < HTTPVersion(2, 0) {
                    Some((responder.rt.clone(), Arc::clone(&responder.write_tracker)))
                } else {
                    None
                };
                let abort_signal = AbortSignal::new(http1_hook);
                let http_resp = builder
                    .body(TransportBody::Stream {
                        rx,
                        abort_signal: Arc::clone(&abort_signal),
                        write_tracker: Some(Arc::clone(&responder.write_tracker)),
                        finished: false,
                        pending_abort: None,
                        delivered_since_pending: false,
                        flush_at_last_frame: 0,
                    })
                    .map_err(io::Error::other)?;
                responder.tx.send(http_resp).map_err(|_| {
                    io::Error::new(io::ErrorKind::BrokenPipe, "client disconnected")
                })?;

                let mut remaining = other_len;
                let mut chunk_buf = [0u8; 8192];
                loop {
                    let max_read = match remaining {
                        Some(0) => break,
                        Some(r) => r.min(chunk_buf.len()),
                        None => chunk_buf.len(),
                    };
                    match response.reader.read(&mut chunk_buf[..max_read]) {
                        Ok(0) => {
                            if let Some(missing) = remaining.filter(|&r| r > 0) {
                                abort_signal.mark_aborted();
                                let err = io::Error::new(
                                    io::ErrorKind::UnexpectedEof,
                                    format!("response body truncated: {missing} bytes remaining"),
                                );
                                let _ =
                                    tx.try_send(Err(io::Error::new(err.kind(), err.to_string())));
                                return Err(err);
                            }
                            break;
                        }
                        Ok(n) => {
                            if let Some(r) = &mut remaining {
                                *r -= n;
                            }
                            if let Err(e) = send_frame(&tx, Bytes::copy_from_slice(&chunk_buf[..n]))
                            {
                                if e.kind() == io::ErrorKind::TimedOut {
                                    abort_signal.mark_aborted();
                                }
                                return Err(e);
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            abort_signal.mark_aborted();
                            let _ = tx.try_send(Err(io::Error::new(e.kind(), e.to_string())));
                            return Err(e);
                        }
                    }
                }
                Ok(())
            }
        }
    }

    /// Start an unbuffered streaming response (SSE, shard stream proxy, dev
    /// live-reload). Headers are sent to `hyper` immediately, and every
    /// [`ResponseStream::send`] flushes a frame with zero buffering.
    pub fn into_streaming_response(
        self,
        status_code: StatusCode,
        headers: Vec<Header>,
        content_length: Option<u64>,
        close_connection: bool,
    ) -> io::Result<ResponseStream> {
        let (tx, rx) = tokio_mpsc::channel::<Result<Bytes, io::Error>>(32);
        let inner = *self.0;
        let Some(responder) = inner.responder else {
            return Ok(ResponseStream {
                tx: Some(tx),
                abort_signal: AbortSignal::new(None),
            });
        };
        let http1_hook = if inner.http_version < HTTPVersion(2, 0) {
            Some((responder.rt.clone(), Arc::clone(&responder.write_tracker)))
        } else {
            None
        };
        let abort_signal = AbortSignal::new(http1_hook);
        let status = http::StatusCode::from_u16(status_code.0)
            .unwrap_or(http::StatusCode::INTERNAL_SERVER_ERROR);
        let mut builder = http::Response::builder().status(status);
        for h in &headers {
            if h.field.equiv("Connection")
                || h.field.equiv("Trailer")
                || h.field.equiv("Transfer-Encoding")
                || h.field.equiv("Upgrade")
                || h.field.equiv("Content-Length")
            {
                continue;
            }
            if let Some((name, val)) = h.to_http_pair() {
                builder = builder.header(name, val);
            }
        }
        if let Some(len) = content_length {
            builder = builder.header(http::header::CONTENT_LENGTH, len.to_string());
        }
        // RFC 9113 forbids connection-specific headers on HTTP/2.
        if inner.http_version < HTTPVersion(2, 0)
            && (close_connection
                || (content_length.is_none() && inner.http_version < HTTPVersion(1, 1)))
        {
            builder = builder.header(http::header::CONNECTION, "close");
        }
        let http_resp = builder
            .body(TransportBody::Stream {
                rx,
                abort_signal: Arc::clone(&abort_signal),
                write_tracker: Some(Arc::clone(&responder.write_tracker)),
                finished: false,
                pending_abort: None,
                delivered_since_pending: false,
                flush_at_last_frame: 0,
            })
            .map_err(io::Error::other)?;
        responder
            .tx
            .send(http_resp)
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "client disconnected"))?;
        Ok(ResponseStream {
            tx: Some(tx),
            abort_signal,
        })
    }

    /// Perform an HTTP `101 Switching Protocols` upgrade and return a
    /// [`PendingUpgrade`] for async consumers (`shard_ws`, `shard_route`).
    pub fn upgrade_async(
        mut self,
        protocol: &str,
        response: Response<io::Empty>,
    ) -> Result<PendingUpgrade, Self> {
        let can_upgrade = self.0.http_version == HTTPVersion(1, 1)
            && self
                .0
                .responder
                .as_ref()
                .is_some_and(|r| r.on_upgrade.is_some());
        if !can_upgrade {
            return Err(self);
        }
        let responder = self.0.responder.take().unwrap();
        let on_upgrade = responder.on_upgrade.unwrap();
        let http_resp = match build_upgrade_response(protocol, &response) {
            Ok(r) => r,
            Err(_) => {
                self.0.responder = Some(LiveResponder {
                    tx: responder.tx,
                    on_upgrade: Some(on_upgrade),
                    rt: responder.rt,
                    write_tracker: responder.write_tracker,
                });
                return Err(self);
            }
        };
        if responder.tx.send(http_resp).is_err() {
            return Err(self);
        }
        Ok(PendingUpgrade { on_upgrade })
    }

    /// Perform an HTTP `101 Switching Protocols` upgrade and split the upgraded
    /// duplex stream into independent synchronous read and write halves so a
    /// blocking reader thread and a broadcast writer thread can run concurrently.
    pub fn upgrade_split(
        self,
        protocol: &str,
        response: Response<io::Empty>,
    ) -> io::Result<(Box<dyn Read + Send>, Box<dyn Write + Send>)> {
        let rt = self
            .0
            .responder
            .as_ref()
            .map(|r| r.rt.clone())
            .ok_or_else(|| io::Error::other("cannot upgrade synthetic request"))?;
        let pending = self
            .upgrade_async(protocol, response)
            .map_err(|_| io::Error::other("HTTP upgrade unavailable on this connection"))?;
        let stream = rt
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(10), pending.into_stream()).await
            })
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "HTTP upgrade timed out"))??;
        let (read_half, write_half) = tokio::io::split(stream);
        let (alive, writer) = tokio::sync::watch::channel(());
        Ok((
            Box::new(UpgradedReadBridge {
                rt: rt.clone(),
                half: read_half,
                writer,
            }),
            Box::new(UpgradedWriteBridge {
                rt,
                half: write_half,
                _alive: alive,
            }),
        ))
    }
}

fn build_upgrade_response(
    protocol: &str,
    response: &Response<io::Empty>,
) -> Result<http::Response<TransportBody>, http::Error> {
    let mut builder = http::Response::builder()
        .status(http::StatusCode::SWITCHING_PROTOCOLS)
        .header(http::header::UPGRADE, protocol)
        .header(http::header::CONNECTION, "Upgrade");
    for h in &response.headers {
        if let Some((name, val)) = h.to_http_pair() {
            builder = builder.header(name, val);
        }
    }
    builder.body(TransportBody::Empty)
}

// ---------------------------------------------------------------------------
// TestRequest (pure in-memory synthetic request — tests + production SWR)
// ---------------------------------------------------------------------------

/// Synthetic request builder used by unit tests and background SSR revalidation.
pub struct TestRequest {
    method: Method,
    path: String,
    headers: HeaderMap,
    body: Vec<u8>,
    remote_addr: Option<SocketAddr>,
    http_version: HTTPVersion,
}

impl TestRequest {
    pub fn new() -> Self {
        Self {
            method: Method::Get,
            path: "/".to_string(),
            headers: HeaderMap::new(),
            body: Vec::new(),
            remote_addr: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
            http_version: HTTPVersion(1, 1),
        }
    }

    pub fn with_method(mut self, method: Method) -> Self {
        method.validate_synthetic();
        self.method = method;
        self
    }

    pub fn with_path(mut self, path: &str) -> Self {
        self.path = path.to_string();
        self
    }

    pub fn with_header<H: Into<Header>>(mut self, header: H) -> Self {
        let header = header.into();
        if let Some((name, val)) = header.to_http_pair() {
            self.headers.append(name, val);
        }
        self
    }

    pub fn with_body(mut self, body: &'static str) -> Self {
        self.body = body.as_bytes().to_vec();
        self
    }

    pub fn with_remote_addr(mut self, addr: SocketAddr) -> Self {
        self.remote_addr = Some(addr);
        self
    }
}

impl Default for TestRequest {
    fn default() -> Self {
        Self::new()
    }
}

impl From<TestRequest> for Request {
    fn from(tr: TestRequest) -> Self {
        let body_len = tr.body.len();
        Self(Box::new(RequestInner {
            method: tr.method,
            url: tr.path,
            raw_headers: tr.headers,
            headers_cache: OnceLock::new(),
            remote_addr: tr.remote_addr,
            http_version: tr.http_version,
            body_length: Some(body_len),
            body: RequestBody::Memory {
                bytes: Cursor::new(tr.body),
                _budget: None,
            },
            responder: None,
        }))
    }
}

// ---------------------------------------------------------------------------
// Server & listener management
// ---------------------------------------------------------------------------

/// Bound listener address reported by [`Server::server_addr`].
#[derive(Debug, Clone)]
pub enum ListenAddr {
    IP(SocketAddr),
    Other(String),
}

impl ListenAddr {
    pub fn to_ip(&self) -> Option<SocketAddr> {
        match self {
            ListenAddr::IP(addr) => Some(*addr),
            ListenAddr::Other(_) => None,
        }
    }
}

enum QueueItem {
    Request(Request),
    Unblock,
    ListenerFailed,
}

struct AcceptGroup {
    stop_tx: watch::Sender<bool>,
    handles: Vec<tokio::task::JoinHandle<()>>,
    /// Disconnected once every accept task has dropped its `TcpListener`.
    closed_rx: mpsc::Receiver<()>,
}

/// HTTP server listener backed by `hyper` 1.x + Tokio.
pub struct Server {
    addr: ListenAddr,
    rx: Mutex<mpsc::Receiver<QueueItem>>,
    tx: mpsc::Sender<QueueItem>,
    conns: Arc<ConnTable>,
    accept_group: Mutex<Option<AcceptGroup>>,
}

impl AcceptGroup {
    /// Accept on every listener, one task each.
    fn start(
        listeners: Vec<TcpListener>,
        tx: &mpsc::Sender<QueueItem>,
        conns: &Arc<ConnTable>,
    ) -> Result<Self, String> {
        let handle = http_runtime().handle().clone();
        let (stop_tx, stop_rx) = watch::channel(false);
        let (closed_tx, closed_rx) = mpsc::channel::<()>();

        let mut tokio_listeners = Vec::with_capacity(listeners.len());
        {
            let _enter = handle.enter();
            for listener in listeners {
                listener
                    .set_nonblocking(true)
                    .map_err(|e| format!("Failed to set listener non-blocking: {e}"))?;
                let tl = tokio::net::TcpListener::from_std(listener)
                    .map_err(|e| format!("Failed to register listener with Tokio: {e}"))?;
                tokio_listeners.push(tl);
            }
        }

        let active_listeners = Arc::new(AtomicUsize::new(tokio_listeners.len()));
        let handles = tokio_listeners
            .into_iter()
            .map(|listener| {
                handle.spawn(accept_loop(
                    listener,
                    stop_rx.clone(),
                    tx.clone(),
                    Arc::clone(conns),
                    Arc::clone(&active_listeners),
                    closed_tx.clone(),
                ))
            })
            .collect();
        // `closed_tx` drops here, so `closed_rx` disconnects as soon as every
        // accept task exits and drops its listener.
        Ok(Self {
            stop_tx,
            handles,
            closed_rx,
        })
    }
}

/// Whether an accept error passes by itself: the process or the system is out
/// of descriptors or buffers for now, or the client left before the accept.
/// The listener still works after one.
fn is_passing_accept_error(e: &io::Error) -> bool {
    if matches!(
        e.kind(),
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::Interrupted
            | io::ErrorKind::OutOfMemory
    ) {
        return true;
    }
    #[cfg(unix)]
    {
        matches!(
            e.raw_os_error(),
            Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM)
        )
    }
    #[cfg(not(unix))]
    {
        false
    }
}

async fn accept_loop(
    listener: tokio::net::TcpListener,
    mut stop: watch::Receiver<bool>,
    tx: mpsc::Sender<QueueItem>,
    conns: Arc<ConnTable>,
    active_listeners: Arc<AtomicUsize>,
    _closed: mpsc::Sender<()>,
) {
    let mut consecutive_errors: u32 = 0;
    let mut backoff = Duration::from_millis(5);
    loop {
        let accepted = tokio::select! {
            biased;
            _ = stop.changed() => break,
            res = listener.accept() => res,
        };
        match accepted {
            Ok((stream, peer_addr)) => {
                consecutive_errors = 0;
                backoff = Duration::from_millis(5);
                // With no place left, dropping the stream closes it.
                if let Some(conn) = conns.admit(peer_addr.ip()) {
                    tokio::spawn(serve_connection(stream, peer_addr, conn, tx.clone()));
                }
            }
            Err(e) if is_passing_accept_error(&e) => {
                if backoff == MAX_ACCEPT_BACKOFF {
                    tracing::warn!("[http] cannot accept connections: {e}");
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_ACCEPT_BACKOFF);
            }
            Err(_) => {
                consecutive_errors = consecutive_errors.saturating_add(1);
                if consecutive_errors >= MAX_CONSECUTIVE_ACCEPT_ERRORS {
                    // Listener appears permanently unusable: exit this accept
                    // task and notify the receive loop if no healthy listener
                    // remains so `server.rs` can replace the listener.
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }
    drop(listener);
    if !*stop.borrow() && active_listeners.fetch_sub(1, Ordering::AcqRel) == 1 {
        let _ = tx.send(QueueItem::ListenerFailed);
    }
}

/// Serve one connection until it ends, stops moving, stays idle too long, or
/// loses its place to another.
async fn serve_connection(
    stream: tokio::net::TcpStream,
    peer_addr: SocketAddr,
    conn: Conn,
    tx: mpsc::Sender<QueueItem>,
) {
    let _ = stream.set_nodelay(true);
    limit_unsent_bytes(&stream);
    tokio::select! {
        _ = conn.evicted() => {}
        _ = drive_connection(stream, peer_addr, &conn, tx) => {}
    }
}

/// Cap the unsent bytes that the kernel holds for `stream`. A platform with no
/// such option keeps its default.
fn limit_unsent_bytes(stream: &tokio::net::TcpStream) {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::fd::AsRawFd;
        #[cfg(target_os = "linux")]
        const TCP_NOTSENT_LOWAT: libc::c_int = libc::TCP_NOTSENT_LOWAT;
        // <netinet/tcp.h>; the libc crate does not have it.
        #[cfg(target_os = "macos")]
        const TCP_NOTSENT_LOWAT: libc::c_int = 0x201;
        // SAFETY: the descriptor is open and the value is one c_int.
        unsafe {
            libc::setsockopt(
                stream.as_raw_fd(),
                libc::IPPROTO_TCP,
                TCP_NOTSENT_LOWAT,
                (&MAX_UNSENT_BYTES as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = stream;
}

async fn drive_connection(
    stream: tokio::net::TcpStream,
    peer_addr: SocketAddr,
    conn: &Conn,
    tx: mpsc::Sender<QueueItem>,
) {
    // Bound the pre-protocol-detection idle window so a peer that connects and
    // sends zero bytes cannot pin a socket and task beyond
    // `HTTP1_HEADER_READ_TIMEOUT`. Healthy SSE and WebSocket connections pass
    // this gate on their very first byte.
    let mut first_byte = [0u8; 1];
    match tokio::time::timeout(HTTP1_HEADER_READ_TIMEOUT, stream.peek(&mut first_byte)).await {
        Ok(Ok(n)) if n > 0 => {}
        _ => return,
    }

    let tracker = WriteTracker::new();
    let io = TokioIo::new(TrackedStream {
        inner: stream,
        tracker: Arc::clone(&tracker),
    });
    let mut builder = AutoConnBuilder::new(TokioExecutor::new());
    builder
        .http1()
        .keep_alive(true)
        .header_read_timeout(HTTP1_HEADER_READ_TIMEOUT)
        .timer(TokioTimer::new())
        .title_case_headers(true);
    builder
        .http2()
        .timer(TokioTimer::new())
        .keep_alive_interval(Some(Duration::from_secs(30)))
        .keep_alive_timeout(Duration::from_secs(10));
    let requests = conn.request();
    let service_tracker = Arc::clone(&tracker);
    let sent = Arc::new(Sent::default());
    let is_http2 = Arc::new(AtomicBool::new(false));
    let (service_sent, service_http2) = (Arc::clone(&sent), Arc::clone(&is_http2));
    let service = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
        service_http2.store(req.version() == http::Version::HTTP_2, Ordering::Release);
        let sent = Arc::clone(&service_sent);
        let started = requests.start().map(|active| {
            let answer = answer_request(req, peer_addr, tx.clone(), Arc::clone(&service_tracker));
            (active, answer)
        });
        async move {
            // An error closes the connection with no answer, so the client
            // knows that the request did not run.
            let (active, answer) = started.ok_or("the connection is closing")?;
            let response = answer.await;
            Ok::<_, &'static str>(response.map(|body| CountedBody {
                body,
                active: Some(active),
                sent,
            }))
        }
    });

    let limits = conn.limits();
    let serving = builder.serve_connection_with_upgrades(io, service);
    tokio::pin!(serving);
    let mut check = tokio::time::interval(limits.check_every);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut closing = false;
    loop {
        tokio::select! {
            _ = std::future::poll_fn(|cx| {
                let done = serving.as_mut().poll(cx);
                sent.release(&tracker, is_http2.load(Ordering::Acquire));
                done.map(|_| ())
            }) => return,
            _ = check.tick() => {
                if tracker.blocked_for() >= limits.write_stall {
                    return;
                }
                if conn.is_idle_too_long() {
                    if closing {
                        return;
                    }
                    // Tells an HTTP/2 client to open a new connection for its
                    // next request (GOAWAY).
                    serving.as_mut().graceful_shutdown();
                    closing = true;
                }
            }
        }
    }
}

/// Hand one request to the workers and wait for its response.
async fn answer_request(
    mut req: hyper::Request<hyper::body::Incoming>,
    peer_addr: SocketAddr,
    tx: mpsc::Sender<QueueItem>,
    tracker: Arc<WriteTracker>,
) -> http::Response<TransportBody> {
    let bare = |status: http::StatusCode| {
        let mut response = http::Response::new(TransportBody::Empty);
        *response.status_mut() = status;
        response
    };
    let on_upgrade = req
        .headers()
        .contains_key(http::header::UPGRADE)
        .then(|| hyper::upgrade::on(&mut req));
    let (parts, incoming) = req.into_parts();
    let body_length = match parts.headers.get(http::header::CONTENT_LENGTH) {
        Some(cl) => cl
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|n| usize::try_from(n).unwrap_or(usize::MAX)),
        None => incoming
            .size_hint()
            .exact()
            .and_then(|n| usize::try_from(n).ok()),
    };
    let rt = tokio::runtime::Handle::current();
    // An upgrade request's connection becomes a raw stream, so its body stays
    // on the connection.
    let prebuffered = if on_upgrade.is_none() {
        body_length
    } else {
        None
    };
    let body = match prepare_body(incoming, prebuffered, &rt).await {
        Ok(body) => body,
        Err(status) => return bare(status),
    };

    let (resp_tx, resp_rx) = oneshot::channel::<http::Response<TransportBody>>();
    let request = Request::from_parts_and_body(
        parts,
        body,
        body_length,
        on_upgrade,
        peer_addr,
        resp_tx,
        rt,
        tracker,
    );
    if tx.send(QueueItem::Request(request)).is_err() {
        return bare(http::StatusCode::SERVICE_UNAVAILABLE);
    }
    match resp_rx.await {
        Ok(resp) => resp,
        Err(_) => bare(http::StatusCode::INTERNAL_SERVER_ERROR),
    }
}

impl Server {
    pub fn from_listeners(listeners: Vec<TcpListener>) -> Result<Self, String> {
        Self::with_limits(listeners, ConnLimits::default())
    }

    pub(crate) fn with_limits(
        listeners: Vec<TcpListener>,
        limits: ConnLimits,
    ) -> Result<Self, String> {
        if listeners.is_empty() {
            return Err("Failed to start server: no listeners provided".to_string());
        }
        let first_addr = listeners[0]
            .local_addr()
            .map_err(|e| format!("Failed to read listener address: {e}"))?;
        let (tx, rx) = mpsc::channel::<QueueItem>();
        let conns = ConnTable::new(limits);
        let group = AcceptGroup::start(listeners, &tx, &conns)?;
        Ok(Self {
            addr: ListenAddr::IP(first_addr),
            rx: Mutex::new(rx),
            tx,
            conns,
            accept_group: Mutex::new(Some(group)),
        })
    }

    /// Accept on `listeners` from now on. Connections that are open continue:
    /// their requests arrive at this server as before.
    pub fn replace_listeners(&self, listeners: Vec<TcpListener>) -> Result<(), String> {
        self.close_listeners();
        let group = AcceptGroup::start(listeners, &self.tx, &self.conns)?;
        *self.accept_group.lock().unwrap_or_else(|p| p.into_inner()) = Some(group);
        Ok(())
    }

    pub fn http<A: ToSocketAddrs>(addr: A) -> Result<Self, String> {
        let listener =
            TcpListener::bind(addr).map_err(|e| format!("Failed to start HTTP server: {e}"))?;
        Self::from_listeners(vec![listener])
    }

    pub fn server_addr(&self) -> ListenAddr {
        self.addr.clone()
    }

    pub fn recv(&self) -> io::Result<Request> {
        let rx = self.rx.lock().unwrap_or_else(|p| p.into_inner());
        match rx.recv() {
            Ok(QueueItem::Request(req)) => Ok(req),
            Ok(QueueItem::Unblock) => Err(io::Error::new(io::ErrorKind::Interrupted, "unblocked")),
            Ok(QueueItem::ListenerFailed) => Err(io::Error::other("HTTP listener failed")),
            Err(_) => Err(io::Error::new(io::ErrorKind::BrokenPipe, "server closed")),
        }
    }

    pub fn recv_timeout(&self, timeout: Duration) -> io::Result<Option<Request>> {
        let rx = self.rx.lock().unwrap_or_else(|p| p.into_inner());
        match rx.recv_timeout(timeout) {
            Ok(QueueItem::Request(req)) => Ok(Some(req)),
            Ok(QueueItem::Unblock) => Ok(None),
            Ok(QueueItem::ListenerFailed) => Err(io::Error::other("HTTP listener failed")),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "server closed"))
            }
        }
    }

    pub fn incoming_requests(&self) -> IncomingRequests<'_> {
        IncomingRequests { server: self }
    }

    /// Stop accepting new TCP connections and release the bound listener
    /// sockets immediately, while allowing already-open keep-alive connections
    /// to finish draining requests.
    pub fn close_listeners(&self) {
        let group = self
            .accept_group
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(group) = group {
            let _ = group.stop_tx.send(true);
            for handle in &group.handles {
                handle.abort();
            }
            // Wait briefly for accept tasks to drop their TcpListeners so the
            // OS immediately refuses new connects and releases the bound port.
            let _ = group.closed_rx.recv_timeout(Duration::from_secs(1));
        }
    }

    pub fn unblock(&self) {
        let _ = self.tx.send(QueueItem::Unblock);
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.close_listeners();
    }
}

pub struct IncomingRequests<'a> {
    server: &'a Server,
}

impl<'a> Iterator for IncomingRequests<'a> {
    type Item = Request;

    fn next(&mut self) -> Option<Self::Item> {
        self.server.recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_rejects_crlf_nul_and_non_token_names() {
        assert!(Header::from_bytes("X-Test_1", "ok").is_ok());
        assert!(Header::from_bytes("X-Test", "bad\r\nSet-Cookie: evil=1").is_err());
        assert!(Header::from_bytes("X-Test", "bad\nline").is_err());
        assert!(Header::from_bytes("X-Test", "bad\0nul").is_err());
        assert!(Header::from_bytes("Bad Name", "ok").is_err());
        assert!(Header::from_bytes("", "ok").is_err());
        assert!(Header::from_bytes("X:Bad", "ok").is_err());
        assert!(Header::from_bytes("X/Test", "ok").is_err());
        assert!(Header::from_bytes("X(Bad)", "ok").is_err());
    }

    #[test]
    fn response_from_string_deduplicates_content_type_and_strips_hop_by_hop() {
        let resp = Response::from_string("{\"ok\":true}")
            .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
            .with_header(Header::from_bytes("Connection", "close").unwrap())
            .with_header(Header::from_bytes("X-Custom", "1").unwrap());
        let ct_headers: Vec<&Header> = resp
            .headers()
            .iter()
            .filter(|h| h.field.equiv("Content-Type"))
            .collect();
        assert_eq!(ct_headers.len(), 1);
        assert_eq!(ct_headers[0].value.as_str(), "application/json");
        assert!(!resp.headers().iter().any(|h| h.field.equiv("Connection")));
        assert!(resp
            .headers()
            .iter()
            .any(|h| h.field.equiv("X-Custom") && h.value.as_str() == "1"));
    }

    fn quick_limits() -> ConnLimits {
        ConnLimits {
            max: 100,
            per_peer: 100,
            idle: Duration::from_secs(60),
            write_stall: Duration::from_secs(60),
            check_every: Duration::from_millis(20),
        }
    }

    fn serve_with(limits: ConnLimits) -> (Server, SocketAddr) {
        let server =
            Server::with_limits(vec![TcpListener::bind("127.0.0.1:0").unwrap()], limits).unwrap();
        let addr = server.server_addr().to_ip().unwrap();
        (server, addr)
    }

    /// Whether the server closes `socket` within a few seconds.
    fn closes(socket: &mut std::net::TcpStream) -> bool {
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut buf = [0u8; 4096];
        loop {
            match socket.read(&mut buf) {
                Ok(0) => return true,
                Ok(_) => {}
                Err(e) => return e.kind() == io::ErrorKind::ConnectionReset,
            }
        }
    }

    #[test]
    fn sent_responses_of_a_busy_connection_hold_one_request() {
        let conn = ConnTable::new(quick_limits())
            .admit("127.0.0.1".parse().unwrap())
            .unwrap();
        let requests = conn.request();
        let sent = Arc::new(Sent::default());
        let tracker = WriteTracker::new();
        for _ in 0..1000 {
            drop(CountedBody {
                body: TransportBody::Empty,
                active: requests.start(),
                sent: Arc::clone(&sent),
            });
            tracker.record_progress(true);
            sent.release(&tracker, true);
            assert_eq!(conn.active(), 1);
        }
        sent.release(&tracker, false);
        assert_eq!(conn.active(), 0);
    }

    /// Not on Windows: a loopback socket there takes the whole body at once, so
    /// no response stays unsent.
    #[cfg(not(windows))]
    #[test]
    fn a_connection_with_an_unread_response_does_not_lose_its_place() {
        let (server, addr) = serve_with(ConnLimits {
            max: 1,
            ..quick_limits()
        });
        // Hyper takes a body of this size in one part, more than the socket
        // takes.
        const SIZE: usize = 1000 << 10;
        // Set before the connect, so the system does not make it larger.
        let slow =
            socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        slow.set_recv_buffer_size(1 << 14).unwrap();
        slow.connect(&addr.into()).unwrap();
        let mut slow = std::net::TcpStream::from(slow);
        write!(slow, "GET / HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let request = server.recv().unwrap();
        request
            .respond(Response::from_string("x".repeat(SIZE)))
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));

        let mut other = std::net::TcpStream::connect(addr).unwrap();
        assert!(closes(&mut other), "there is no place for it");
        let mut read = 0;
        let mut buf = vec![0u8; 1 << 16];
        slow.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        while read < SIZE {
            let n = slow.read(&mut buf).unwrap();
            assert!(n > 0, "the response ended after {read} bytes");
            read += n;
        }

        // Read in full, it makes room.
        std::thread::sleep(Duration::from_millis(200));
        let mut other = std::net::TcpStream::connect(addr).unwrap();
        assert!(closes(&mut slow));
        write!(other, "GET /2 HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        assert_eq!(server.recv().unwrap().url(), "/2");
    }

    #[test]
    fn a_body_of_a_megabyte_arrives_before_the_request_reaches_a_worker() {
        let (server, addr) = serve_with(quick_limits());
        let mut client = std::net::TcpStream::connect(addr).unwrap();
        let body = vec![b'x'; 200_000];
        write!(
            client,
            "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .unwrap();
        client.write_all(&body[..100_000]).unwrap();
        assert!(server
            .recv_timeout(Duration::from_millis(200))
            .unwrap()
            .is_none());
        client.write_all(&body[100_000..]).unwrap();
        let mut request = server
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .expect("the request");
        assert!(!request.has_streamed_body());
        let mut read = Vec::new();
        request.as_reader().read_to_end(&mut read).unwrap();
        assert_eq!(read, body);
    }

    #[test]
    fn a_large_body_is_read_by_the_worker() {
        let (server, addr) = serve_with(quick_limits());
        let mut client = std::net::TcpStream::connect(addr).unwrap();
        write!(
            client,
            "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n",
            BODY_PREBUFFER_MAX + 1
        )
        .unwrap();
        let request = server
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .expect("the request");
        assert!(request.has_streamed_body());
        // It stays open: a connection that ends drops its request.
        let mut other = std::net::TcpStream::connect(addr).unwrap();
        write!(other, "GET / HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let get = server.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!get.expect("the request").has_streamed_body());
    }

    #[test]
    fn a_client_that_stops_reading_frees_the_worker() {
        let (server, addr) = serve_with(ConnLimits {
            write_stall: Duration::from_millis(300),
            ..quick_limits()
        });
        let mut client = std::net::TcpStream::connect(addr).unwrap();
        write!(client, "GET / HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let request = server.recv().unwrap();
        let started = std::time::Instant::now();
        let endless = Response::new(StatusCode(200), Vec::new(), io::repeat(b'x'), None, None);
        assert!(request.respond(endless).is_err());
        assert!(started.elapsed() < Duration::from_secs(20));
        drop(client);
    }

    #[test]
    fn a_slow_reader_that_moves_gets_the_whole_response() {
        let (server, addr) = serve_with(ConnLimits {
            write_stall: Duration::from_millis(800),
            ..quick_limits()
        });
        const LEN: usize = 8 * 1024 * 1024;
        let worker = std::thread::spawn(move || {
            let request = server.recv().unwrap();
            let body = io::repeat(b'x').take(LEN as u64);
            let sent = request.respond(Response::new(
                StatusCode(200),
                Vec::new(),
                body,
                Some(LEN),
                None,
            ));
            (server, sent.is_ok())
        });
        let mut client = std::net::TcpStream::connect(addr).unwrap();
        write!(
            client,
            "GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut buf = vec![0u8; 256 * 1024];
        let mut got = 0;
        loop {
            let n = client.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            got += n;
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(got > LEN, "{got}");
        assert!(worker.join().unwrap().1);
    }

    #[test]
    fn an_idle_connection_closes_and_one_with_a_request_stays() {
        let (server, addr) = serve_with(ConnLimits {
            idle: Duration::from_millis(200),
            ..quick_limits()
        });
        let mut idle = std::net::TcpStream::connect(addr).unwrap();
        write!(idle, "GET / HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let _ = server.recv().unwrap().respond(Response::from_string("ok"));
        assert!(closes(&mut idle));

        let mut busy = std::net::TcpStream::connect(addr).unwrap();
        write!(
            busy,
            "GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let request = server.recv().unwrap();
        std::thread::sleep(Duration::from_millis(600));
        request.respond(Response::from_string("late")).unwrap();
        let mut reply = String::new();
        busy.read_to_string(&mut reply).unwrap();
        assert!(reply.ends_with("late"), "{reply}");
    }

    #[test]
    fn a_new_connection_takes_the_place_of_an_idle_one() {
        let (server, addr) = serve_with(ConnLimits {
            max: 1,
            ..quick_limits()
        });
        let mut idle = std::net::TcpStream::connect(addr).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let mut next = std::net::TcpStream::connect(addr).unwrap();
        write!(next, "GET / HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let request = server.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(request.is_some());
        assert!(closes(&mut idle));
        // The one place has an open request now.
        let mut refused = std::net::TcpStream::connect(addr).unwrap();
        assert!(closes(&mut refused));
    }

    #[test]
    fn open_connections_survive_a_new_listener() {
        let (server, addr) = serve_with(quick_limits());
        let mut client = std::net::TcpStream::connect(addr).unwrap();
        write!(client, "GET /1 HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let _ = server.recv().unwrap().respond(Response::from_string("one"));
        server
            .replace_listeners(vec![TcpListener::bind("127.0.0.1:0").unwrap()])
            .unwrap();
        write!(client, "GET /2 HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let request = server
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .expect("the open connection still reaches the server");
        assert_eq!(request.url(), "/2");
    }

    #[cfg(unix)]
    #[test]
    fn running_out_of_descriptors_passes_and_a_bad_listener_does_not() {
        let error = io::Error::from_raw_os_error;
        for code in [
            libc::EMFILE,
            libc::ENFILE,
            libc::ENOBUFS,
            libc::ENOMEM,
            libc::ECONNABORTED,
            libc::EINTR,
        ] {
            assert!(is_passing_accept_error(&error(code)), "{code}");
        }
        for code in [libc::EINVAL, libc::EBADF] {
            assert!(!is_passing_accept_error(&error(code)), "{code}");
        }
    }

    #[test]
    fn test_request_roundtrips_headers_and_method() {
        let req = Request::from(
            TestRequest::new()
                .with_method(Method::Post)
                .with_path("/api/hello?x=1")
                .with_header(Header::from_bytes("X-Token", "abc").unwrap()),
        );
        assert_eq!(req.method(), &Method::Post);
        assert_eq!(req.url(), "/api/hello?x=1");
        assert_eq!(req.header("x-token"), Some("abc"));
    }

    #[test]
    fn test_request_preserves_valid_extension_method() {
        let req = Request::from(
            TestRequest::new()
                .with_method(Method::NonStandard("PROPFIND".to_string()))
                .with_path("/dav"),
        );
        assert_eq!(req.method(), &Method::NonStandard("PROPFIND".to_string()));
        assert_eq!(req.method().as_str(), "PROPFIND");
    }

    #[test]
    #[should_panic(expected = "invalid HTTP extension method")]
    fn test_request_rejects_non_ascii_extension_method() {
        let _ = TestRequest::new().with_method(Method::NonStandard("GËT".to_string()));
    }

    #[test]
    fn utf8_headers_keep_the_order_and_leave_out_other_encodings() {
        let ascii = || TestRequest::new().with_header(Header::from_bytes("x-tag", "a").unwrap());
        assert_eq!(Request::from(ascii()).utf8_headers(), None);

        let mut test = ascii();
        for value in ["Łódź".as_bytes(), b"Montr\xe9al", b"London"] {
            test.headers.append(
                HeaderName::from_static("x-tag"),
                HttpHeaderValue::from_bytes(value).unwrap(),
            );
        }
        let req = Request::from(test);
        let ascii: Vec<&str> = req.headers().iter().map(|h| h.value.as_str()).collect();
        assert_eq!(ascii, ["a", "London"]);
        let all = req.utf8_headers().unwrap();
        let all: Vec<&str> = all.iter().map(|(_, value)| value.as_str()).collect();
        assert_eq!(all, ["a", "Łódź", "London"]);
    }

    #[test]
    fn http2_split_cookie_headers_are_joined_with_semicolon_space() {
        let mut headers = HeaderMap::new();
        headers.append(http::header::COOKIE, HttpHeaderValue::from_static("a=1"));
        headers.append(
            http::header::COOKIE,
            HttpHeaderValue::from_static("pylon_session=tok123"),
        );
        headers.append(http::header::COOKIE, HttpHeaderValue::from_static("c=3"));
        normalize_http2_cookies(&mut headers);
        let all: Vec<&str> = headers
            .get_all(http::header::COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(all, vec!["a=1; pylon_session=tok123; c=3"]);
    }
}
