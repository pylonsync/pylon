//! Standalone cache server.
//!
//! Runs a lightweight HTTP server that exposes only cache and pub/sub
//! endpoints. This allows the cache to be deployed independently of the
//! main pylon server for horizontal scaling.
//!
//! # Usage
//!
//! ```text
//! pylon cache --port 6380 --max-keys 100000 --max-history 100
//! ```
//!
//! # Endpoints
//!
//! - `POST /cache`              -- execute a cache command (same protocol as `/api/cache`)
//! - `GET  /cache/:key`         -- shorthand GET
//! - `DELETE /cache/:key`       -- shorthand DELETE
//! - `POST /pubsub/publish`     -- publish a message
//! - `GET  /pubsub/channels`    -- list channels
//! - `GET  /pubsub/history/:ch` -- channel history
//! - `GET  /health`             -- health check
//!
//! # Access
//!
//! Without a token the server listens on loopback only. With one, clients
//! send `Authorization: Bearer <token>` and the server can listen on any
//! address. It refuses requests that a browser sends for a web page.

use std::io::Read;
use std::sync::Arc;

use crate::auth_failures::{check_secret_length, AuthFailures};
use crate::http_transport::{Header, Method, Request, Response, Server};
use crate::listen::ListenScope;
use pylon_plugin::builtin::cache::CachePlugin;

use crate::cache_handlers::{
    handle_cache_command, handle_cache_delete, handle_cache_get, handle_pubsub_channels,
    handle_pubsub_history, handle_pubsub_publish,
};
use crate::pubsub::PubSubBroker;

/// Redis-protocol port when only that server runs and no port is given.
const DEFAULT_RESP_PORT: u16 = 6379;

/// Threads that serve HTTP requests. A client that sends its body slowly
/// holds one of them.
const HTTP_WORKERS: usize = 32;

/// Largest accepted request body.
const MAX_CACHE_BODY: u64 = 32 * 1024 * 1024;

/// Settings for [`start_cache_server`].
#[derive(Debug, Clone)]
pub struct CacheServerOptions {
    /// HTTP port.
    pub port: u16,
    pub max_keys: usize,
    /// Pub/sub messages kept per channel.
    pub max_history: usize,
    /// Interfaces the HTTP server listens on. `None` means loopback without a
    /// token, and every interface with one.
    pub http_bind: Option<ListenScope>,
    /// Token that HTTP clients send as `Authorization: Bearer <token>`.
    /// Required when `http_bind` is not loopback.
    pub http_token: Option<String>,
    /// Port of the Redis-protocol server. `None` starts none.
    pub resp_port: Option<u16>,
    /// Start only the Redis-protocol server.
    pub resp_only: bool,
    /// Address of the Redis-protocol server. `None` means loopback.
    pub resp_bind: Option<String>,
    /// Password for the Redis-protocol server (`AUTH <password>`). Required
    /// when `resp_bind` is not loopback.
    pub resp_requirepass: Option<String>,
}

impl CacheServerOptions {
    /// HTTP only, on loopback, with no token.
    pub fn new(port: u16, max_keys: usize, max_history: usize) -> Self {
        Self {
            port,
            max_keys,
            max_history,
            http_bind: None,
            http_token: None,
            resp_port: None,
            resp_only: false,
            resp_bind: None,
            resp_requirepass: None,
        }
    }

    fn token(&self) -> Option<&str> {
        self.http_token.as_deref().filter(|t| !t.is_empty())
    }

    /// Interfaces the HTTP server listens on. An address that other machines
    /// can reach needs a token.
    pub fn http_scope(&self) -> Result<ListenScope, String> {
        let has_token = self.token().is_some();
        let scope = self.http_bind.clone().unwrap_or(if has_token {
            ListenScope::All
        } else {
            ListenScope::Loopback
        });
        if !has_token && !scope.is_loopback_only() {
            return Err(format!(
                "The cache server needs a token to listen on {}. Set PYLON_CACHE_REQUIRE_TOKEN, \
                 or listen on localhost.",
                scope.display_host()
            ));
        }
        if let Some(token) = self.token().filter(|_| !scope.is_loopback_only()) {
            check_secret_length("PYLON_CACHE_REQUIRE_TOKEN", token)?;
        }
        Ok(scope)
    }

    /// Address of the Redis-protocol server. An address that other machines
    /// can reach needs a password.
    fn resp_address(&self) -> Result<String, String> {
        let bind = self
            .resp_bind
            .clone()
            .unwrap_or_else(|| crate::resp_server::DEFAULT_RESP_BIND.to_string());
        if crate::resp_server::is_loopback_addr(&bind) {
            return Ok(bind);
        }
        match self.resp_requirepass.as_deref().filter(|p| !p.is_empty()) {
            None => Err(format!(
                "The RESP server needs a password to listen on {bind}. Set \
                 PYLON_RESP_REQUIREPASS, or listen on 127.0.0.1."
            )),
            Some(password) => {
                check_secret_length("PYLON_RESP_REQUIREPASS", password)?;
                Ok(bind)
            }
        }
    }
}

/// Start a standalone cache server. Blocks the calling thread.
///
/// It has no entities, no sync and no user sessions. The HTTP token and the
/// RESP password are its only access checks.
pub fn start_cache_server(options: CacheServerOptions) -> Result<(), String> {
    let cache = Arc::new(CachePlugin::new(options.max_keys));
    let pubsub = Arc::new(PubSubBroker::new(options.max_history));

    // Both addresses are checked before either server starts.
    let http_scope = if options.resp_only {
        None
    } else {
        Some(options.http_scope()?)
    };
    let resp_port = options
        .resp_port
        .or(options.resp_only.then_some(DEFAULT_RESP_PORT));
    let resp = match resp_port {
        Some(port) => Some((port, options.resp_address()?)),
        None => None,
    };

    let Some(scope) = http_scope else {
        if let Some((port, bind)) = resp {
            tracing::warn!("[cache] RESP-only mode -- no HTTP server started");
            crate::resp_server::start_resp_server(
                cache,
                port,
                Some(bind),
                options.resp_requirepass,
            );
        }
        return Ok(());
    };

    if let Some((port, bind)) = resp {
        let cache = Arc::clone(&cache);
        let requirepass = options.resp_requirepass.clone();
        std::thread::spawn(move || {
            crate::resp_server::start_resp_server(cache, port, Some(bind), requirepass);
        });
    }

    let port = options.port;
    let listeners = crate::listen::bind_listeners(port, &scope)
        .map_err(|e| format!("Failed to start cache server: {e}"))?;
    let server = Server::from_listeners(listeners)
        .map_err(|e| format!("Failed to start cache server: {e}"))?;

    let host = scope.display_host();
    tracing::warn!("pylon cache server listening on http://{host}:{port}");
    tracing::warn!("  Cache:  POST http://{host}:{port}/cache");
    tracing::warn!("  PubSub: POST http://{host}:{port}/pubsub/publish");
    tracing::warn!("  Health: GET  http://{host}:{port}/health");
    if options.token().is_some() {
        tracing::warn!("  Auth:   Bearer token required (PYLON_CACHE_REQUIRE_TOKEN)");
    }

    serve_http(server, cache, pubsub, options.token().map(str::to_string));
    Ok(())
}

/// Serve requests on [`HTTP_WORKERS`] threads until the server closes.
fn serve_http(
    server: Server,
    cache: Arc<CachePlugin>,
    pubsub: Arc<PubSubBroker>,
    token: Option<String>,
) {
    let failures = AuthFailures::new();
    std::thread::scope(|threads| {
        for _ in 0..HTTP_WORKERS {
            threads.spawn(|| {
                for request in server.incoming_requests() {
                    serve_request(request, &cache, &pubsub, token.as_deref(), &failures);
                }
            });
        }
    });
}

/// Answer one request. The access checks read only the head, so a refused
/// client cannot hold a worker with its body.
fn serve_request(
    mut request: Request,
    cache: &CachePlugin,
    pubsub: &PubSubBroker,
    token: Option<&str>,
    failures: &AuthFailures,
) {
    let method = request.method().clone();
    let url = request.url().to_string();
    let (status, body) = match check_access(&request, &method, &url, token, failures) {
        Err(refused) => refused,
        // The only routes with a body are POST routes.
        Ok(()) if method == Method::Post => match read_body(&mut request) {
            Ok(body) => route_request(cache, pubsub, &method, &url, &body),
            Err(refused) => refused,
        },
        Ok(()) => route_request(cache, pubsub, &method, &url, ""),
    };
    let response = Response::from_string(&body)
        .with_status_code(status)
        .with_header(Header::from_bytes("Content-Type", "application/json").unwrap());
    let _ = request.respond(response);
}

fn error_body(status: u16, code: &str, message: &str) -> (u16, String) {
    (
        status,
        serde_json::json!({ "error": { "code": code, "message": message } }).to_string(),
    )
}

/// Decide from the request head whether to serve the request.
///
/// Browsers are not clients of this server. They send `Origin` on every
/// cross-origin request that can change data, so a request that carries it is
/// refused. Without a token, the `Host` header must also name this machine:
/// a site whose DNS name points at 127.0.0.1 sends its own name there.
fn check_access(
    request: &Request,
    method: &Method,
    url: &str,
    token: Option<&str>,
    failures: &AuthFailures,
) -> Result<(), (u16, String)> {
    let peer = request.remote_addr().map(|a| a.ip());
    if request.header("Origin").is_some() {
        return Err(error_body(
            403,
            "ORIGIN_NOT_ALLOWED",
            "The cache server does not accept requests from a browser.",
        ));
    }
    match token {
        None => {
            if !request
                .header("Host")
                .is_none_or(crate::dev_access::is_loopback_host)
            {
                return Err(error_body(
                    403,
                    "HOST_NOT_ALLOWED",
                    "Without a token, the cache server accepts only a localhost address.",
                ));
            }
            Ok(())
        }
        // Load balancer probes carry no token.
        Some(_) if *method == Method::Get && url == "/health" => Ok(()),
        Some(_) if failures.blocked(peer) => Err(error_body(
            429,
            "TOO_MANY_FAILURES",
            "This address sent too many wrong tokens. Try again in one minute.",
        )),
        Some(expected) if check_bearer(request, expected) => Ok(()),
        Some(_) => {
            failures.record(peer);
            Err(error_body(
                401,
                "UNAUTHORIZED",
                "Missing or invalid bearer token",
            ))
        }
    }
}

fn read_body(request: &mut Request) -> Result<String, (u16, String)> {
    let mut body = Vec::new();
    std::io::Read::take(request.as_reader(), MAX_CACHE_BODY + 1)
        .read_to_end(&mut body)
        .map_err(|_| error_body(400, "BODY_READ_FAILED", "The request body did not arrive."))?;
    if body.len() as u64 > MAX_CACHE_BODY {
        return Err(error_body(
            413,
            "PAYLOAD_TOO_LARGE",
            "request body exceeds 32 MiB",
        ));
    }
    String::from_utf8(body)
        .map_err(|_| error_body(400, "INVALID_BODY", "The request body is not UTF-8."))
}

/// Constant-time compare of the `Authorization: Bearer <token>` header
/// against the configured token. Returns false if the header is missing,
/// malformed, or the token doesn't match.
fn check_bearer(request: &Request, expected: &str) -> bool {
    let Some(presented) = request
        .header("Authorization")
        .and_then(|h| h.strip_prefix("Bearer "))
    else {
        return false;
    };
    let presented = presented.trim();

    pylon_auth::constant_time_eq(presented.as_bytes(), expected.as_bytes())
}

/// Route a request to the appropriate handler.
fn route_request(
    cache: &CachePlugin,
    pubsub: &PubSubBroker,
    method: &Method,
    url: &str,
    body: &str,
) -> (u16, String) {
    // Health check
    if url == "/health" && *method == Method::Get {
        let info = cache.info();
        return (
            200,
            serde_json::json!({
                "status": "ok",
                "mode": "standalone",
                "keys": cache.dbsize(),
                "stats": info,
            })
            .to_string(),
        );
    }

    // POST /cache -- execute a cache command
    if url == "/cache" && *method == Method::Post {
        return handle_cache_command(cache, body);
    }

    // GET or DELETE /cache/:key
    if let Some(key) = url.strip_prefix("/cache/") {
        let key = key.split('?').next().unwrap_or(key);
        if !key.is_empty() {
            if *method == Method::Get {
                return handle_cache_get(cache, key);
            }
            if *method == Method::Delete {
                return handle_cache_delete(cache, key);
            }
        }
    }

    // POST /pubsub/publish
    if url == "/pubsub/publish" && *method == Method::Post {
        return handle_pubsub_publish(pubsub, body);
    }

    // GET /pubsub/channels
    if url == "/pubsub/channels" && *method == Method::Get {
        return handle_pubsub_channels(pubsub);
    }

    // GET /pubsub/history/:channel
    if let Some(channel) = url.strip_prefix("/pubsub/history/") {
        let channel = channel.split('?').next().unwrap_or(channel);
        if *method == Method::Get && !channel.is_empty() {
            return handle_pubsub_history(pubsub, channel, url);
        }
    }

    (
        404,
        serde_json::json!({
            "error": {
                "code": "NOT_FOUND",
                "message": "Not found"
            }
        })
        .to_string(),
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (CachePlugin, PubSubBroker) {
        (CachePlugin::new(1000), PubSubBroker::new(100))
    }

    #[test]
    fn health_check() {
        let (cache, pubsub) = setup();
        let (status, body) = route_request(&cache, &pubsub, &Method::Get, "/health", "");
        assert_eq!(status, 200);
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["status"], "ok");
        assert_eq!(parsed["mode"], "standalone");
    }

    #[test]
    fn cache_command_via_route() {
        let (cache, pubsub) = setup();
        let (status, _) = route_request(
            &cache,
            &pubsub,
            &Method::Post,
            "/cache",
            r#"{"cmd": "SET", "key": "x", "value": "1"}"#,
        );
        assert_eq!(status, 200);

        let (status, body) = route_request(&cache, &pubsub, &Method::Get, "/cache/x", "");
        assert_eq!(status, 200);
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["result"], "1");
    }

    #[test]
    fn delete_via_route() {
        let (cache, pubsub) = setup();
        cache.set("del_me", "val", None);
        let (status, _) = route_request(&cache, &pubsub, &Method::Delete, "/cache/del_me", "");
        assert_eq!(status, 200);
        assert!(cache.get("del_me").is_none());
    }

    #[test]
    fn pubsub_publish_via_route() {
        let (cache, pubsub) = setup();
        let (status, body) = route_request(
            &cache,
            &pubsub,
            &Method::Post,
            "/pubsub/publish",
            r#"{"channel": "test", "message": "hi"}"#,
        );
        assert_eq!(status, 200);
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["ok"], true);
    }

    #[test]
    fn pubsub_channels_via_route() {
        let (cache, pubsub) = setup();
        let (status, body) = route_request(&cache, &pubsub, &Method::Get, "/pubsub/channels", "");
        assert_eq!(status, 200);
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["ok"], true);
    }

    #[test]
    fn pubsub_history_via_route() {
        let (cache, pubsub) = setup();
        pubsub.publish("events", "e1");
        let (status, body) = route_request(
            &cache,
            &pubsub,
            &Method::Get,
            "/pubsub/history/events?limit=10",
            "",
        );
        assert_eq!(status, 200);
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["result"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn not_found() {
        let (cache, pubsub) = setup();
        let (status, _) = route_request(&cache, &pubsub, &Method::Get, "/nonexistent", "");
        assert_eq!(status, 404);
    }

    fn options(token: Option<&str>, bind: Option<&str>) -> CacheServerOptions {
        CacheServerOptions {
            http_token: token.map(str::to_string),
            http_bind: bind.map(|b| ListenScope::parse(b).unwrap()),
            ..CacheServerOptions::new(0, 10, 10)
        }
    }

    #[test]
    fn without_a_token_the_server_listens_on_loopback_only() {
        assert_eq!(
            options(None, None).http_scope().unwrap(),
            ListenScope::Loopback
        );
        assert_eq!(
            options(Some(""), None).http_scope().unwrap(),
            ListenScope::Loopback
        );
        for bind in ["0.0.0.0", "192.168.1.20"] {
            let err = options(None, Some(bind)).http_scope().unwrap_err();
            assert!(err.contains("PYLON_CACHE_REQUIRE_TOKEN"), "{err}");
            // The start function applies the same check before it binds.
            assert!(start_cache_server(options(None, Some(bind))).is_err());
        }
        assert_eq!(
            options(Some("a-token-of-20-chars!"), None)
                .http_scope()
                .unwrap(),
            ListenScope::All
        );
        // A short token is enough on this machine only.
        assert!(options(Some("t"), None).http_scope().is_err());
        assert_eq!(
            options(Some("t"), Some("localhost")).http_scope().unwrap(),
            ListenScope::Loopback
        );
    }

    #[test]
    fn the_resp_server_needs_a_password_off_loopback() {
        let mut opts = CacheServerOptions {
            resp_only: true,
            resp_bind: Some("0.0.0.0".into()),
            ..CacheServerOptions::new(0, 10, 10)
        };
        let err = start_cache_server(opts.clone()).unwrap_err();
        assert!(err.contains("PYLON_RESP_REQUIREPASS"), "{err}");
        opts.resp_requirepass = Some("pw".into());
        assert!(opts.resp_address().is_err());
        opts.resp_requirepass = Some("a-long-resp-password".into());
        assert_eq!(opts.resp_address().unwrap(), "0.0.0.0");
        opts.resp_requirepass = None;
        opts.resp_bind = None;
        assert_eq!(opts.resp_address().unwrap(), "127.0.0.1");
    }

    /// Start the HTTP server on an ephemeral loopback port.
    fn serve(token: Option<&str>) -> std::net::SocketAddr {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = Server::from_listeners(vec![listener]).unwrap();
        let (cache, pubsub) = setup();
        let token = token.map(str::to_string);
        std::thread::spawn(move || serve_http(server, Arc::new(cache), Arc::new(pubsub), token));
        addr
    }

    fn send(addr: std::net::SocketAddr, raw: &str) -> String {
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        std::io::Write::write_all(&mut stream, raw.as_bytes()).unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).unwrap();
        out
    }

    #[test]
    fn a_slow_body_does_not_hold_the_server() {
        for token in [Some("secret"), None] {
            let addr = serve(token);
            // Heads that promise a body and never send it.
            let _stalled: Vec<_> = (0..4)
                .map(|_| {
                    let mut s = std::net::TcpStream::connect(addr).unwrap();
                    std::io::Write::write_all(
                        &mut s,
                        b"POST /cache HTTP/1.1\r\nHost: localhost\r\nContent-Length: 5000\r\n\r\n",
                    )
                    .unwrap();
                    s
                })
                .collect();
            std::thread::sleep(std::time::Duration::from_millis(100));
            let health = send(
                addr,
                "GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            );
            assert!(health.starts_with("HTTP/1.1 200"), "{health}");
        }
    }

    #[test]
    fn the_token_is_checked_before_the_body_is_read() {
        let addr = serve(Some("secret"));
        // The body never arrives. The answer does. The worker reads a body of
        // this size from the connection.
        let refused = send(
            addr,
            "POST /cache HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2097152\r\nConnection: close\r\n\r\n",
        );
        assert!(refused.starts_with("HTTP/1.1 401"), "{refused}");
        let ok = send(
            addr,
            "GET /pubsub/channels HTTP/1.1\r\nHost: cache.internal\r\nAuthorization: Bearer secret\r\nConnection: close\r\n\r\n",
        );
        assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
    }

    #[test]
    fn a_web_page_cannot_use_the_cache() {
        let addr = serve(None);
        let body = r#"{"cmd":"KEYS"}"#;
        let post = |host: &str, extra: &str| {
            send(
                addr,
                &format!(
                    "POST /cache HTTP/1.1\r\nHost: {host}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ),
            )
        };
        let local = post("localhost:6380", "");
        assert!(local.starts_with("HTTP/1.1 200"), "{local}");
        assert!(
            !local.to_ascii_lowercase().contains("access-control"),
            "{local}"
        );
        for origin in ["https://site.example", "null"] {
            let refused = post("localhost:6380", &format!("Origin: {origin}\r\n"));
            assert!(refused.starts_with("HTTP/1.1 403"), "{refused}");
        }
        // A name of another site that resolves to this machine.
        let rebound = post("site.example:6380", "");
        assert!(rebound.starts_with("HTTP/1.1 403"), "{rebound}");
    }
}
