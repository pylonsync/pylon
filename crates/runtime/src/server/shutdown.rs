//! Graceful server shutdown, signal handling, and HTTP listener rebuild with retry.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tiny_http::Server;

/// Global shutdown flag. Set via `request_shutdown()` to trigger graceful exit.
pub(super) static SHUTDOWN: AtomicBool = AtomicBool::new(false);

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
pub(super) static DRAINING: AtomicBool = AtomicBool::new(false);

/// The `/health/ready` answer: draining wins over warming, which wins over
/// ready.
pub(super) fn readiness(draining: bool, ssr_ready: bool) -> (u16, &'static str) {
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
pub(super) fn shutdown_delay(env: Option<&str>) -> std::time::Duration {
    std::time::Duration::from_secs(env.and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// How long a shutdown waits for in-flight work: `PYLON_DRAIN_SECS`,
/// default 10, counted from when the listener closes. One deadline covers
/// serving the requests already accepted and the wait for in-flight requests
/// and jobs.
pub(super) fn drain_timeout() -> std::time::Duration {
    std::time::Duration::from_secs(
        std::env::var("PYLON_DRAIN_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(10),
    )
}

/// The graceful shutdown a signal starts: report draining, keep serving for
/// `delay`, then [`request_shutdown`].
pub(super) fn begin_shutdown(delay: std::time::Duration) {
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
pub(super) fn install_shutdown_signals() {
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
pub(super) fn install_shutdown_signals() {}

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
pub(super) static SERVER_HANDLE: Mutex<Option<Arc<Server>>> = Mutex::new(None);

/// Snapshot the live server handle (clones the Arc under the lock so callers
/// don't hold the mutex across `unblock()`).
pub(super) fn current_server_handle() -> Option<Arc<Server>> {
    SERVER_HANDLE.lock().ok().and_then(|g| g.clone())
}

/// Install `srv` as the live server handle, replacing any previous one.
pub(super) fn set_server_handle(srv: &Arc<Server>) {
    if let Ok(mut g) = SERVER_HANDLE.lock() {
        *g = Some(Arc::clone(srv));
    }
}

/// Build a `tiny_http::Server` bound dual-stack (`[::]:port`), falling back to
/// v4-only (`0.0.0.0:port`) when IPv6 sockets aren't available. Shared by the
/// initial boot and the recv-loop rebuild path so both bind identically.
pub(super) fn build_http_server(
    port: u16,
    scope: &crate::listen::ListenScope,
) -> Result<Arc<Server>, String> {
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
pub(super) fn rebuild_with_retry(
    port: u16,
    scope: &crate::listen::ListenScope,
) -> Option<Arc<Server>> {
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
