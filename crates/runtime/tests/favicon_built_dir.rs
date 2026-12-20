//! `GET /favicon.ico` when the built frontend dir holds a `favicon.ico` left
//! by an earlier build, and the app has a dynamic SSR route (`/:slug`),
//! against the REAL request loop with a stub `FnOps` (no Bun):
//!
//! - With a dev proxy, the dev server answers it.
//! - After a failed build, the build-failed page answers it.
//!
//! In neither case does the `/:slug` page render. The frontend config and
//! the build state are process-wide, so the phases run in ONE test
//! function, in order.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pylon_functions::protocol::AuthInfo;
use pylon_functions::registry::FnDef;
use pylon_kernel::{AppManifest, ManifestRoute};
use pylon_runtime::Runtime;

struct StubFnOps {
    renders: Arc<AtomicUsize>,
}

impl pylon_router::FnOps for StubFnOps {
    fn get_fn(&self, _name: &str) -> Option<FnDef> {
        None
    }

    fn list_fns(&self) -> Vec<FnDef> {
        vec![]
    }

    fn call(
        &self,
        fn_name: &str,
        _args: serde_json::Value,
        _auth: AuthInfo,
        _on_stream: Option<pylon_functions::runner::StreamCallback>,
        _request: Option<pylon_functions::protocol::RequestInfo>,
        _stream_id: Option<String>,
    ) -> Result<
        (serde_json::Value, pylon_functions::trace::FnTrace),
        pylon_functions::runner::FnCallError,
    > {
        panic!("unexpected fn call {fn_name}");
    }

    #[allow(clippy::too_many_arguments)]
    fn render_route(
        &self,
        _component: &str,
        _layouts: Vec<String>,
        _route_path: &str,
        _url: &str,
        host: &str,
        _params: serde_json::Value,
        _search_params: serde_json::Value,
        _headers: HashMap<String, String>,
        _cookies: HashMap<String, String>,
        _auth: AuthInfo,
        _session_present: bool,
        _initial_status: Option<u16>,
        _design: bool,
        on_response_start: Option<pylon_functions::runner::ResponseStartCallback>,
        mut on_chunk: pylon_functions::runner::ByteStreamCallback,
    ) -> Result<(), pylon_functions::runner::FnCallError> {
        let _ = host;
        self.renders.fetch_add(1, Ordering::SeqCst);
        if let Some(mut start) = on_response_start {
            let mut headers = HashMap::new();
            headers.insert(
                "content-type".to_string(),
                "text/html; charset=utf-8".to_string(),
            );
            start(200, headers);
        }
        on_chunk(b"<!DOCTYPE html><html><body>PAGE</body></html>");
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_form(
        &self,
        _component: &str,
        _route_path: &str,
        _method: &str,
        _url: &str,
        _params: serde_json::Value,
        _search_params: serde_json::Value,
        _form: serde_json::Value,
        _body: String,
        _headers: HashMap<String, String>,
        _cookies: HashMap<String, String>,
        _auth: AuthInfo,
        _on_response_start: Option<pylon_functions::runner::ResponseStartCallback>,
        _on_chunk: pylon_functions::runner::ByteStreamCallback,
    ) -> Result<(), pylon_functions::runner::FnCallError> {
        Err(pylon_functions::runner::FnCallError {
            code: "STUB".into(),
            message: "stub FnOps does not serve forms".into(),
        })
    }

    fn recent_traces(&self, _limit: usize) -> Vec<pylon_functions::trace::FnTrace> {
        vec![]
    }
}

fn manifest() -> AppManifest {
    AppManifest {
        required_env: Vec::new(),
        build: Default::default(),
        shards: Vec::new(),
        services: Vec::new(),
        offline: None,
        manifest_version: 1,
        name: "favicon-built".into(),
        version: "0.1.0".into(),
        entities: vec![],
        routes: ["/", "/:slug"]
            .into_iter()
            .map(|path| ManifestRoute {
                path: path.into(),
                mode: "ssr".into(),
                query: None,
                auth: None,
                component: Some("app/page".into()),
                layouts: vec![],
                kind: None,
            })
            .collect(),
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

fn available_port() -> u16 {
    // One 1000-port lane per test binary (see fn_sse_content_negotiation).
    static NEXT: AtomicU16 = AtomicU16::new(43_000);
    for _ in 0..200 {
        let base = NEXT.fetch_add(4, Ordering::Relaxed);
        let ok = (0..4).all(|off| pylon_runtime::listen::port_is_free(base + off));
        if ok {
            return base;
        }
    }
    panic!("no free 4-port block");
}

fn start_server(renders: Arc<AtomicUsize>) -> u16 {
    let port = available_port();
    let rt = Arc::new(Runtime::in_memory(manifest()).unwrap());
    let fn_ops: Arc<dyn pylon_router::FnOps> = Arc::new(StubFnOps { renders });
    std::thread::spawn(move || {
        let _ = pylon_runtime::server::start_server_for_test_with_fn_ops(rt, port, fn_ops);
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while std::time::Instant::now() < deadline {
        if get(port, "/health").0 == 200 {
            return port;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("test server on 127.0.0.1:{port} never answered GET /health");
}

/// (status, body) of `GET path`, or (0, "") when the server did not answer.
fn get(port: u16, path: &str) -> (u16, String) {
    let Ok(mut stream) = TcpStream::connect(format!("127.0.0.1:{port}")) else {
        return (0, String::new());
    };
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return (0, String::new());
    }
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (status, body)
}

/// A dev server that answers every request with `DEV-SERVER-ICON`.
fn start_dev_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut conn in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let _ = conn.read(&mut buf);
            let body = "DEV-SERVER-ICON";
            let _ = conn.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/x-icon\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        }
    });
    port
}

#[test]
fn a_stale_built_favicon_goes_to_the_dev_server_or_the_build_failed_page() {
    let tmp = std::env::temp_dir().join(format!(
        "pylon-favicon-built-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let dist = tmp.join("dist");
    std::fs::create_dir_all(&dist).unwrap();
    std::fs::write(dist.join("favicon.ico"), b"STALE-ICON").unwrap();
    std::fs::write(dist.join("index.html"), b"<!doctype html>").unwrap();
    let dev = start_dev_server();
    unsafe {
        std::env::set_var("PYLON_DEV_MODE", "1");
        std::env::set_var("PYLON_FRONTEND_DIR", &dist);
        std::env::set_var(
            "PYLON_FRONTEND_DEV_PROXY",
            format!("http://127.0.0.1:{dev}"),
        );
    }

    // Dev proxy: the dev server answers, not the stale file or the page.
    let renders = Arc::new(AtomicUsize::new(0));
    let port = start_server(Arc::clone(&renders));
    // The boot may warm a page; count from here.
    let before = renders.load(Ordering::SeqCst);
    let (status, body) = get(port, "/favicon.ico");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("DEV-SERVER-ICON"), "{body}");
    assert_eq!(
        renders.load(Ordering::SeqCst),
        before,
        "the /:slug page rendered"
    );

    // Failed build, no dev proxy: the build-failed page answers.
    unsafe {
        std::env::remove_var("PYLON_FRONTEND_DEV_PROXY");
    }
    pylon_runtime::frontend::mark_build_failed(
        &pylon_runtime::frontend::shared_build_state(),
        "build broke".into(),
    );
    let renders = Arc::new(AtomicUsize::new(0));
    let port = start_server(Arc::clone(&renders));
    // The boot may warm a page; count from here.
    let before = renders.load(Ordering::SeqCst);
    let (status, body) = get(port, "/favicon.ico");
    assert_eq!(status, 500, "{body}");
    assert!(!body.contains("STALE-ICON"), "{body}");
    assert_eq!(
        renders.load(Ordering::SeqCst),
        before,
        "the /:slug page rendered"
    );

    pylon_runtime::frontend::mark_build_ready(&pylon_runtime::frontend::shared_build_state());
}
