//! Fetch a URL a function named into a temporary file, for
//! `ctx.files.storeFromUrl`.
//!
//! The URL comes from app code and often from a third party (a generation
//! provider's result), so the fetch is guarded against reaching the host's
//! own network:
//!   - every connection goes through [`pylon_kernel::net_guard::resolve_guarded`],
//!     which drops loopback, private, link-local (cloud metadata), CGNAT and
//!     other non-public addresses, so a DNS rebind cannot reach them either;
//!   - redirects are followed by hand, at most [`MAX_REDIRECTS`], and each
//!     target is parsed and checked again;
//!   - only `http` and `https`, and no credentials in the URL;
//!   - the body is cut off past the size limit;
//!   - the whole fetch, redirects and body included, ends by a deadline:
//!     the calling function's own, so a source that sends one byte a
//!     second cannot keep the host busy after the function gave up.
//!
//! The body goes to a temporary file, so its size is known before the
//! upload starts (Stack0 and S3 need it) and a large file is never held in
//! memory.

use std::io::{Read, Seek, SeekFrom};
use std::time::{Duration, Instant};

/// Redirects followed before the fetch fails.
pub(crate) const MAX_REDIRECTS: u32 = 5;

/// A fetched body, rewound to its start.
#[derive(Debug)]
pub(crate) struct Fetched {
    pub file: std::fs::File,
    pub size: u64,
    /// The response's media type, normalized, when it sent a valid one.
    pub content_type: Option<String>,
}

/// An error as `(code, message)`, the shape `ctx.files` replies with.
pub(crate) type FetchError = (String, String);

fn err(code: &str, message: impl Into<String>) -> FetchError {
    (code.to_string(), message.into())
}

/// How to reach hosts. Production passes
/// [`pylon_kernel::net_guard::resolve_guarded`]; tests pass a resolver that
/// maps a test host name to a local server.
pub(crate) type Resolve = fn(&str) -> std::io::Result<Vec<std::net::SocketAddr>>;

/// Fetch `url` into a temporary file, refusing a body over `max_bytes`.
/// The fetch fails with `FETCH_TIMEOUT` once `deadline` passes.
pub(crate) fn fetch_to_temp(
    url: &str,
    max_bytes: u64,
    deadline: Instant,
) -> Result<Fetched, FetchError> {
    fetch_with(
        url,
        max_bytes,
        deadline,
        pylon_kernel::net_guard::resolve_guarded,
    )
}

pub(crate) fn fetch_with(
    url: &str,
    max_bytes: u64,
    deadline: Instant,
    resolve: Resolve,
) -> Result<Fetched, FetchError> {
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .resolver(resolve)
        .timeout_connect(Duration::from_secs(10))
        // A stalled source fails; a slow but moving one may run until the
        // deadline.
        .timeout_read(Duration::from_secs(60))
        .user_agent(concat!("pylon-files/", env!("CARGO_PKG_VERSION")))
        .build();

    let mut current = checked_url(url)?;
    let mut redirects = 0u32;
    let response = loop {
        // ureq applies a request timeout to the connection and to every
        // read of the body, so it bounds the whole hop.
        let remaining = remaining_until(deadline)?;
        let response = match agent.get(current.as_str()).timeout(remaining).call() {
            Ok(r) => r,
            Err(ureq::Error::Status(code, _)) => {
                return Err(err(
                    "FETCH_FAILED",
                    format!("the source answered HTTP {code}"),
                ))
            }
            Err(ureq::Error::Transport(t)) => {
                if Instant::now() >= deadline {
                    return Err(timed_out());
                }
                return Err(err(
                    "FETCH_FAILED",
                    format!("could not fetch the source: {t}"),
                ));
            }
        };
        if !(300..400).contains(&response.status()) {
            break response;
        }
        redirects += 1;
        if redirects > MAX_REDIRECTS {
            return Err(err(
                "FETCH_FAILED",
                format!("the source redirected more than {MAX_REDIRECTS} times"),
            ));
        }
        let location = response
            .header("location")
            .ok_or_else(|| err("FETCH_FAILED", "the source redirected without a Location"))?;
        let next = current
            .join(location)
            .map_err(|_| err("FETCH_FAILED", "the source redirected to an invalid URL"))?;
        current = checked_url(next.as_str())?;
    };

    if let Some(declared) = response
        .header("content-length")
        .and_then(|v| v.trim().parse::<u64>().ok())
    {
        if declared > max_bytes {
            return Err(too_large(max_bytes));
        }
    }
    let content_type = response
        .header("content-type")
        .and_then(pylon_storage::files::normalize_media_type);

    let mut file = tempfile::tempfile().map_err(|e| {
        err(
            "FETCH_FAILED",
            format!("could not create a temporary file: {e}"),
        )
    })?;
    // One byte past the limit tells a body over it from one at it. Saturating:
    // the limit comes from the environment and may be u64::MAX.
    let mut body = UntilDeadline {
        inner: response.into_reader(),
        deadline,
    }
    .take(max_bytes.saturating_add(1));
    let size = std::io::copy(&mut body, &mut file).map_err(|e| {
        if e.kind() == std::io::ErrorKind::TimedOut || Instant::now() >= deadline {
            timed_out()
        } else {
            err("FETCH_FAILED", format!("could not read the source: {e}"))
        }
    })?;
    if size > max_bytes {
        return Err(too_large(max_bytes));
    }
    file.seek(SeekFrom::Start(0)).map_err(|e| {
        err(
            "FETCH_FAILED",
            format!("could not read the temporary file: {e}"),
        )
    })?;
    Ok(Fetched {
        file,
        size,
        content_type,
    })
}

/// Time left before `deadline`, or `FETCH_TIMEOUT` when none is.
fn remaining_until(deadline: Instant) -> Result<Duration, FetchError> {
    match deadline.checked_duration_since(Instant::now()) {
        Some(left) if !left.is_zero() => Ok(left),
        _ => Err(timed_out()),
    }
}

fn timed_out() -> FetchError {
    err(
        "FETCH_TIMEOUT",
        "the source did not finish sending before the function's deadline",
    )
}

/// A reader that fails with `TimedOut` once `deadline` passes. ureq bounds
/// each read by the request timeout too; this check also covers a source
/// that keeps every single read short.
struct UntilDeadline<R> {
    inner: R,
    deadline: Instant,
}

impl<R: Read> Read for UntilDeadline<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if Instant::now() >= self.deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the deadline passed",
            ));
        }
        self.inner.read(buf)
    }
}

fn too_large(max_bytes: u64) -> FetchError {
    err(
        "FILE_TOO_LARGE",
        format!("ctx.files.storeFromUrl accepts at most {max_bytes} bytes"),
    )
}

/// Parse a URL and refuse what the fetch must not follow.
fn checked_url(raw: &str) -> Result<url::Url, FetchError> {
    let parsed = url::Url::parse(raw).map_err(|_| err("INVALID_URL", "not a valid URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(err(
            "INVALID_URL",
            "only http and https URLs can be fetched",
        ));
    }
    if parsed.host_str().map_or(true, str::is_empty) {
        return Err(err("INVALID_URL", "the URL has no host"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(err("INVALID_URL", "the URL must not hold credentials"));
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{SocketAddr, TcpListener};
    use std::sync::OnceLock;

    /// The local test server's address, which `test_resolve` answers for
    /// every host. The guarded resolver would refuse it: it is loopback.
    static SERVER: OnceLock<SocketAddr> = OnceLock::new();

    fn test_resolve(_netloc: &str) -> std::io::Result<Vec<SocketAddr>> {
        Ok(vec![*SERVER.get().expect("server started")])
    }

    /// A server that answers each path from a fixed table, for the life of
    /// the test process.
    fn server() -> SocketAddr {
        *SERVER.get_or_init(|| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { continue };
                    std::thread::spawn(move || answer(stream));
                }
            });
            addr
        })
    }

    /// Read one request's line and headers, then answer it from the table.
    fn answer(stream: std::net::TcpStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut reader = BufReader::new(stream);
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
            return;
        }
        loop {
            let mut header = String::new();
            match reader.read_line(&mut header) {
                Ok(0) | Err(_) => return,
                Ok(_) if header == "\r\n" || header == "\n" => break,
                Ok(_) => {}
            }
        }
        let path = request_line
            .split_whitespace()
            .nth(1)
            .unwrap_or("/")
            .to_string();
        let mut stream = reader.into_inner();
        if path == "/trickle" {
            // One byte at a time, slower than the tests' deadline.
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n");
            for _ in 0..100 {
                if stream.write_all(b"x").is_err() {
                    return;
                }
                let _ = stream.flush();
                std::thread::sleep(Duration::from_millis(100));
            }
            return;
        }
        let reply: Vec<u8> = match path.as_str() {
                        "/clip.mp4" => [
                            b"HTTP/1.1 200 OK\r\nContent-Type: video/MP4; codecs=avc1\r\nContent-Length: 10\r\nConnection: close\r\n\r\n".as_slice(),
                            b"0123456789",
                        ]
                        .concat(),
                        "/no-length" => b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nabcdefghijklmnop".to_vec(),
                        "/hop" => b"HTTP/1.1 302 Found\r\nLocation: /clip.mp4\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                        "/loop" => b"HTTP/1.1 302 Found\r\nLocation: /loop\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                        "/to-file" => b"HTTP/1.1 302 Found\r\nLocation: file:///etc/passwd\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    };
        let _ = stream.write_all(&reply);
    }

    fn fetch_within(path: &str, max: u64, within: Duration) -> Result<Fetched, FetchError> {
        let addr = server();
        fetch_with(
            &format!("http://media.test:{}{path}", addr.port()),
            max,
            Instant::now() + within,
            test_resolve,
        )
    }

    fn fetch(path: &str, max: u64) -> Result<Fetched, FetchError> {
        fetch_within(path, max, Duration::from_secs(30))
    }

    fn body(mut fetched: Fetched) -> Vec<u8> {
        let mut out = Vec::new();
        fetched.file.read_to_end(&mut out).unwrap();
        out
    }

    #[test]
    fn fetches_the_body_and_its_media_type() {
        let fetched = fetch("/clip.mp4", 1024).unwrap();
        assert_eq!(fetched.size, 10);
        assert_eq!(fetched.content_type.as_deref(), Some("video/mp4"));
        assert_eq!(body(fetched), b"0123456789");
    }

    #[test]
    fn follows_a_redirect() {
        assert_eq!(body(fetch("/hop", 1024).unwrap()), b"0123456789");
    }

    #[test]
    fn refuses_a_body_over_the_limit() {
        // Declared length over the limit: refused before reading.
        assert_eq!(fetch("/clip.mp4", 9).unwrap_err().0, "FILE_TOO_LARGE");
        // No declared length: refused once the body passes the limit.
        assert_eq!(fetch("/no-length", 8).unwrap_err().0, "FILE_TOO_LARGE");
        assert_eq!(fetch("/no-length", 16).unwrap().size, 16);
        // The largest limit the environment can give does not wrap.
        assert_eq!(fetch("/no-length", u64::MAX).unwrap().size, 16);
    }

    #[test]
    fn stops_a_slow_source_at_the_deadline() {
        let started = Instant::now();
        let e = fetch_within("/trickle", 1024, Duration::from_millis(500)).unwrap_err();
        assert_eq!(e.0, "FETCH_TIMEOUT", "{}", e.1);
        // The source needs 10 s; the fetch ends near its 0.5 s deadline.
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        // A deadline already past fails before connecting.
        let past = fetch_within("/clip.mp4", 1024, Duration::ZERO).unwrap_err();
        assert_eq!(past.0, "FETCH_TIMEOUT");
    }

    #[test]
    fn stops_following_redirects() {
        let e = fetch("/loop", 1024).unwrap_err();
        assert_eq!(e.0, "FETCH_FAILED");
        assert!(e.1.contains("redirected more than"), "{}", e.1);
    }

    #[test]
    fn refuses_a_redirect_to_another_scheme() {
        assert_eq!(fetch("/to-file", 1024).unwrap_err().0, "INVALID_URL");
    }

    #[test]
    fn reports_an_error_status() {
        let e = fetch("/missing", 1024).unwrap_err();
        assert_eq!(e.0, "FETCH_FAILED");
        assert!(e.1.contains("404"), "{}", e.1);
    }

    #[test]
    fn refuses_urls_it_must_not_fetch() {
        for url in [
            "not a url",
            "file:///etc/passwd",
            "ftp://example.com/a",
            "http://user:pass@example.com/a",
        ] {
            assert_eq!(
                fetch_to_temp(url, 1024, Instant::now() + Duration::from_secs(5))
                    .unwrap_err()
                    .0,
                "INVALID_URL",
                "{url}"
            );
        }
    }

    #[test]
    fn the_real_resolver_refuses_the_host_network() {
        // Loopback, cloud metadata and private addresses never connect,
        // whether named directly or reached through a redirect.
        for url in [
            "http://127.0.0.1/",
            "http://localhost/",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/",
            "http://[::1]/",
        ] {
            assert_eq!(
                fetch_to_temp(url, 1024, Instant::now() + Duration::from_secs(5))
                    .unwrap_err()
                    .0,
                "FETCH_FAILED",
                "{url}"
            );
        }
    }
}
