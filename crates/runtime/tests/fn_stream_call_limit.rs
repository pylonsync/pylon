//! The limit on the streaming calls of one client, through the real request
//! loop with a stub `FnOps`, behind a proxy.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_functions::protocol::FnType;
use pylon_functions::registry::{FnAuthMode, FnDef};
use pylon_functions::runner::{FnCallError, StreamChunk};
use pylon_kernel::AppManifest;
use pylon_runtime::Runtime;

/// The server also listens on the three ports after it.
fn free_port() -> u16 {
    for _ in 0..200 {
        let base = 30_000 + rand::random::<u16>() % 8_000;
        if (0..4).all(|o| pylon_runtime::listen::port_is_free(base + o)) {
            return base;
        }
    }
    panic!("no free port block");
}

/// `slow` streams one chunk and runs until `release` lets one call end.
struct StubFnOps {
    running: Arc<AtomicUsize>,
    release: Arc<AtomicUsize>,
}

impl pylon_router::FnOps for StubFnOps {
    fn get_fn(&self, name: &str) -> Option<FnDef> {
        (name == "slow").then(|| FnDef {
            name: name.into(),
            fn_type: FnType::Action,
            args_schema: None,
            internal: false,
            auth: FnAuthMode::Public,
            timeout_secs: None,
        })
    }

    fn list_fns(&self) -> Vec<FnDef> {
        vec![]
    }

    fn call(
        &self,
        _fn_name: &str,
        _args: serde_json::Value,
        _auth: pylon_functions::protocol::AuthInfo,
        mut on_stream: Option<pylon_functions::runner::StreamCallback>,
        _request: Option<pylon_functions::protocol::RequestInfo>,
        _stream_id: Option<String>,
    ) -> Result<(serde_json::Value, pylon_functions::trace::FnTrace), FnCallError> {
        self.running.fetch_add(1, Ordering::SeqCst);
        on_stream.as_mut().unwrap()(StreamChunk {
            data: "started",
            event: None,
        });
        while self
            .release
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_err()
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        Err(FnCallError {
            code: "RELEASED".into(),
            message: "released".into(),
        })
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
        _auth: pylon_functions::protocol::AuthInfo,
        _on_response_start: Option<pylon_functions::runner::ResponseStartCallback>,
        _on_chunk: pylon_functions::runner::ByteStreamCallback,
    ) -> Result<(), FnCallError> {
        unreachable!("no forms in this test")
    }

    fn recent_traces(&self, _limit: usize) -> Vec<pylon_functions::trace::FnTrace> {
        vec![]
    }
}

/// Start a call as `client`, and return the answer up to `needle`.
fn call(port: u16, client: &str, needle: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "POST /api/fn/slow HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Forwarded-For: {client}\r\n\
         Accept: text/event-stream\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\
         Connection: close\r\n\r\n{{}}"
    )
    .unwrap();
    let mut answer = String::new();
    let mut buf = [0u8; 4096];
    while !answer.contains(needle) {
        let n = stream.read(&mut buf).expect("an answer");
        assert!(n > 0, "closed before {needle:?}: {answer}");
        answer.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    answer
}

#[test]
fn a_client_that_leaves_its_streams_does_not_start_more_than_its_limit() {
    // SAFETY: set before the server starts a thread.
    unsafe {
        std::env::set_var("PYLON_DEV_MODE", "1");
        std::env::set_var("PYLON_TRUST_PROXY_HOPS", "1");
        std::env::set_var("PYLON_STREAM_PER_USER_MAX", "1");
    }
    let running = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(AtomicUsize::new(0));
    let ops: Arc<dyn pylon_router::FnOps> = Arc::new(StubFnOps {
        running: Arc::clone(&running),
        release: Arc::clone(&release),
    });
    let port = free_port();
    let rt = Arc::new(Runtime::in_memory(AppManifest::default()).unwrap());
    std::thread::spawn(move || {
        let _ = pylon_runtime::server::start_server_for_test_with_fn_ops(rt, port, ops);
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < deadline, "the server never started");
        std::thread::sleep(Duration::from_millis(50));
    }

    // An address has twice the limit of a user. Each connection closes, and
    // its function goes on.
    for _ in 0..2 {
        call(port, "203.0.113.7", "data: started");
    }
    let refused = call(port, "203.0.113.7", "PYLON_STREAM_PER_USER_MAX");
    assert!(refused.starts_with("HTTP/1.1 429"), "{refused}");
    assert!(refused.contains("TOO_MANY_STREAMS"), "{refused}");
    assert_eq!(running.load(Ordering::SeqCst), 2, "no function started");

    // Another client is not affected.
    call(port, "198.51.100.9", "data: started");

    // Every call that ends frees its slot.
    release.store(3, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(10);
    while release.load(Ordering::SeqCst) > 0 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(200));
    call(port, "203.0.113.7", "data: started");
    release.store(1, Ordering::SeqCst);
}
