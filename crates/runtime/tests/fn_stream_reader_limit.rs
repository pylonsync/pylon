//! A client at its limit of streamed responses resumes a stream whose
//! function still runs, through the real request loop with a stub `FnOps`.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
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

/// `slow` streams one chunk and runs until `release` is set.
struct StubFnOps {
    release: Arc<AtomicBool>,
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
        on_stream.as_mut().unwrap()(StreamChunk {
            data: "started",
            event: None,
        });
        while !self.release.load(Ordering::SeqCst) {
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

/// Send `head` with an empty JSON body, and read the answer up to `needle`.
fn send(port: u16, head: &str, needle: &str) -> (String, TcpStream) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "{head} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: text/event-stream\r\n\
         Content-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
    )
    .unwrap();
    let answer = read_until(&mut stream, needle);
    (answer, stream)
}

fn read_until(stream: &mut TcpStream, needle: &str) -> String {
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
fn a_client_at_its_limit_resumes_a_running_stream() {
    // SAFETY: set before the server starts a thread.
    unsafe {
        std::env::set_var("PYLON_DEV_MODE", "1");
        std::env::set_var("PYLON_STREAM_PER_IP_MAX", "1");
    }
    let release = Arc::new(AtomicBool::new(false));
    let ops: Arc<dyn pylon_router::FnOps> = Arc::new(StubFnOps {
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

    let (first, conn) = send(port, "POST /api/fn/slow", "data: started");
    let id = first
        .lines()
        .find_map(|l| l.strip_prefix("X-Pylon-Stream-Id: "))
        .unwrap()
        .trim();
    let resume = format!("GET /api/fn-streams/{id}?since=0");

    // The client leaves while the function sends nothing.
    drop(conn);
    let (_, mut second) = send(port, &resume, "data: started");

    // The connection stopped working and the server does not know: the new
    // reader takes its place, and the earlier one ends.
    let (_, mut third) = send(port, &resume, "data: started");
    let mut rest = Vec::new();
    second.read_to_end(&mut rest).unwrap();

    // The reader does not make room for another function.
    let (refused, _) = send(port, "POST /api/fn/slow", "STREAM_OVERLOADED");
    assert!(refused.starts_with("HTTP/1.1 503"), "{refused}");

    release.store(true, Ordering::SeqCst);
    read_until(&mut third, "RELEASED");
    drop(third);

    // With the reader gone and the function ended, both slots are free.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (answer, _) = send(port, "POST /api/fn/slow", "\r\n\r\n");
        if answer.starts_with("HTTP/1.1 200") {
            break;
        }
        assert!(Instant::now() < deadline, "{answer}");
        std::thread::sleep(Duration::from_millis(50));
    }
}
