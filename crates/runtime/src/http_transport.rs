//! HTTP transport boundary for `pylon-runtime`.
//!
//! All server, route, frontend, WebSocket-upgrade, image-optimization, and
//! cache-server code talks to the types in this module (`Server`, `Request`,
//! `Response`, `Header`, `Method`, `StatusCode`, `HTTPVersion`, `TestRequest`)
//! rather than importing a concrete HTTP server crate directly.
//!
//! Currently backed by `tiny_http`; keeping the concrete transport quarantined
//! here allows swapping the underlying server engine (e.g. to `hyper` 1.x)
//! without rewriting the ~20 route, frontend, and middleware modules.

use std::fmt;
use std::io::{self, Cursor, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::str::FromStr;
use std::sync::OnceLock;
use std::time::Duration;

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

    fn from_tiny(m: &tiny_http::Method) -> Self {
        match m {
            tiny_http::Method::Get => Method::Get,
            tiny_http::Method::Head => Method::Head,
            tiny_http::Method::Post => Method::Post,
            tiny_http::Method::Put => Method::Put,
            tiny_http::Method::Delete => Method::Delete,
            tiny_http::Method::Connect => Method::Connect,
            tiny_http::Method::Options => Method::Options,
            tiny_http::Method::Trace => Method::Trace,
            tiny_http::Method::Patch => Method::Patch,
            tiny_http::Method::NonStandard(s) => Method::NonStandard(s.as_str().to_string()),
        }
    }

    fn to_tiny(&self) -> tiny_http::Method {
        match self {
            Method::Get => tiny_http::Method::Get,
            Method::Head => tiny_http::Method::Head,
            Method::Post => tiny_http::Method::Post,
            Method::Put => tiny_http::Method::Put,
            Method::Delete => tiny_http::Method::Delete,
            Method::Connect => tiny_http::Method::Connect,
            Method::Options => tiny_http::Method::Options,
            Method::Trace => tiny_http::Method::Trace,
            Method::Patch => tiny_http::Method::Patch,
            Method::NonStandard(s) => {
                assert!(
                    !s.is_empty() && s.bytes().all(is_http_tchar),
                    "invalid HTTP extension method: {s:?}"
                );
                tiny_http::Method::from_str(s).expect("validated ASCII HTTP token method")
            }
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
    pub fn from_bytes<B: AsRef<[u8]>>(bytes: B) -> Result<Self, ()> {
        let raw = bytes.as_ref();
        if !raw
            .iter()
            .all(|&b| b.is_ascii() && b != b'\r' && b != b'\n' && b != 0)
        {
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
    pub fn from_bytes<B1: AsRef<[u8]>, B2: AsRef<[u8]>>(field: B1, value: B2) -> Result<Self, ()> {
        let field = HeaderField::from_bytes(field)?;
        let value = HeaderValue::from_bytes(value)?;
        Ok(Self { field, value })
    }

    fn from_tiny(h: &tiny_http::Header) -> Self {
        Self {
            field: HeaderField(h.field.as_str().as_str().to_string()),
            value: HeaderValue(h.value.as_str().to_string()),
        }
    }

    fn to_tiny(&self) -> tiny_http::Header {
        tiny_http::Header::from_bytes(
            self.field.as_str().as_bytes(),
            self.value.as_str().as_bytes(),
        )
        .expect("validated ASCII HTTP header")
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
    chunked_threshold: Option<usize>,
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
            chunked_threshold: None,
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

    pub fn with_chunked_threshold(mut self, threshold: usize) -> Self {
        self.chunked_threshold = Some(threshold);
        self
    }

    pub fn status_code(&self) -> StatusCode {
        self.status_code
    }

    pub fn headers(&self) -> &[Header] {
        &self.headers
    }

    fn into_tiny(self) -> tiny_http::Response<R> {
        let tiny_headers: Vec<tiny_http::Header> =
            self.headers.iter().map(Header::to_tiny).collect();
        let mut resp = tiny_http::Response::new(
            tiny_http::StatusCode(self.status_code.0),
            tiny_headers,
            self.reader,
            self.data_length,
            None,
        );
        if let Some(threshold) = self.chunked_threshold {
            resp = resp.with_chunked_threshold(threshold);
        }
        resp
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

/// An incoming HTTP request abstracted over the underlying transport.
pub struct Request {
    inner: tiny_http::Request,
    method: Method,
    /// Materialized lazily on the first `.headers()` call so rejected or
    /// rate-limited requests never copy header strings before admission.
    headers: OnceLock<Vec<Header>>,
    http_version: HTTPVersion,
}

impl Request {
    fn from_tiny(inner: tiny_http::Request) -> Self {
        let method = Method::from_tiny(inner.method());
        let v = inner.http_version();
        let http_version = HTTPVersion(v.0, v.1);
        Self {
            inner,
            method,
            headers: OnceLock::new(),
            http_version,
        }
    }

    pub fn method(&self) -> &Method {
        &self.method
    }

    pub fn url(&self) -> &str {
        self.inner.url()
    }

    pub fn headers(&self) -> &[Header] {
        self.headers
            .get_or_init(|| self.inner.headers().iter().map(Header::from_tiny).collect())
            .as_slice()
    }

    /// Case-insensitive lookup for the first header matching `name`.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.inner
            .headers()
            .iter()
            .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }

    pub fn remote_addr(&self) -> Option<&SocketAddr> {
        self.inner.remote_addr()
    }

    pub fn http_version(&self) -> &HTTPVersion {
        &self.http_version
    }

    pub fn body_length(&self) -> Option<usize> {
        self.inner.body_length()
    }

    pub fn as_reader(&mut self) -> &mut dyn Read {
        self.inner.as_reader()
    }

    pub fn respond<R: Read>(self, response: Response<R>) -> io::Result<()> {
        self.inner.respond(response.into_tiny())
    }

    pub fn into_writer(self) -> Box<dyn Write + Send> {
        self.inner.into_writer()
    }

    pub fn into_detached_stream(self) -> Result<TcpStream, Self> {
        match self.inner.into_detached_stream() {
            Ok(stream) => Ok(stream),
            Err(inner) => Err(Self {
                inner,
                method: self.method,
                headers: self.headers,
                http_version: self.http_version,
            }),
        }
    }

    pub fn upgrade_detached(
        self,
        protocol: &str,
        response: Response<io::Empty>,
    ) -> Result<TcpStream, Self> {
        match self.inner.upgrade_detached(protocol, response.into_tiny()) {
            Ok(stream) => Ok(stream),
            Err(inner) => Err(Self {
                inner,
                method: self.method,
                headers: self.headers,
                http_version: self.http_version,
            }),
        }
    }

    pub fn upgrade_split(
        self,
        protocol: &str,
        response: Response<io::Empty>,
    ) -> (Box<dyn Read + Send>, Box<dyn Write + Send>) {
        self.inner.upgrade_split(protocol, response.into_tiny())
    }
}

/// Synthetic request builder used by unit tests and background SSR revalidation.
pub struct TestRequest {
    inner: tiny_http::TestRequest,
}

impl TestRequest {
    pub fn new() -> Self {
        Self {
            inner: tiny_http::TestRequest::new(),
        }
    }

    pub fn with_method(self, method: Method) -> Self {
        Self {
            inner: self.inner.with_method(method.to_tiny()),
        }
    }

    pub fn with_path(self, path: &str) -> Self {
        Self {
            inner: self.inner.with_path(path),
        }
    }

    pub fn with_header<H: Into<Header>>(self, header: H) -> Self {
        let header = header.into();
        Self {
            inner: self.inner.with_header(header.to_tiny()),
        }
    }

    pub fn with_body(self, body: &'static str) -> Self {
        Self {
            inner: self.inner.with_body(body),
        }
    }

    pub fn with_remote_addr(self, addr: SocketAddr) -> Self {
        Self {
            inner: self.inner.with_remote_addr(addr),
        }
    }
}

impl Default for TestRequest {
    fn default() -> Self {
        Self::new()
    }
}

impl From<TestRequest> for Request {
    fn from(tr: TestRequest) -> Self {
        Self::from_tiny(tiny_http::Request::from(tr.inner))
    }
}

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

/// HTTP server listener abstracted over the underlying transport.
pub struct Server {
    inner: tiny_http::Server,
}

impl Server {
    pub fn from_listeners(listeners: Vec<TcpListener>) -> Result<Self, String> {
        let inner = tiny_http::Server::from_listeners(
            listeners
                .into_iter()
                .map(tiny_http::Listener::from)
                .collect(),
            None,
        )
        .map_err(|e| format!("Failed to start server: {e}"))?;
        Ok(Self { inner })
    }

    pub fn http<A: ToSocketAddrs>(addr: A) -> Result<Self, String> {
        let inner = tiny_http::Server::http(addr)
            .map_err(|e| format!("Failed to start HTTP server: {e}"))?;
        Ok(Self { inner })
    }

    pub fn server_addr(&self) -> ListenAddr {
        match self.inner.server_addr() {
            tiny_http::ListenAddr::IP(addr) => ListenAddr::IP(addr),
            other => ListenAddr::Other(format!("{other:?}")),
        }
    }

    pub fn recv(&self) -> io::Result<Request> {
        self.inner.recv().map(Request::from_tiny)
    }

    pub fn recv_timeout(&self, timeout: Duration) -> io::Result<Option<Request>> {
        self.inner
            .recv_timeout(timeout)
            .map(|opt| opt.map(Request::from_tiny))
    }

    pub fn incoming_requests(&self) -> IncomingRequests<'_> {
        IncomingRequests {
            inner: self.inner.incoming_requests(),
        }
    }

    pub fn close_listeners(&self) {
        self.inner.close_listeners();
    }

    pub fn unblock(&self) {
        self.inner.unblock();
    }
}

pub struct IncomingRequests<'a> {
    inner: tiny_http::IncomingRequests<'a>,
}

impl<'a> Iterator for IncomingRequests<'a> {
    type Item = Request;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(Request::from_tiny)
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
}
