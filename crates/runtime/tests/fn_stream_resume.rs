//! Resumable fn streams end-to-end: `POST /api/fn/:name` (SSE) buffers
//! every frame in the StreamHub with monotonically increasing `id:`
//! lines; a client that disconnects mid-stream reconnects to
//! `GET /api/fn-streams/<id>` with `Last-Event-ID` and catches up —
//! including the terminal `result` frame after the handler finished.
//!
//! Drives the REAL request loop with a stub `FnOps` (no Bun), same
//! harness as fn_sse_content_negotiation.rs.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use pylon_functions::protocol::FnType;
use pylon_functions::registry::{FnAuthMode, FnDef};
use pylon_kernel::AppManifest;
use pylon_runtime::Runtime;

struct StubFnOps;

fn stub_trace(name: &str) -> pylon_functions::trace::FnTrace {
    pylon_functions::trace::FnTrace {
        call_id: "stub".into(),
        fn_name: name.into(),
        fn_type: FnType::Action,
        user_id: None,
        started_at: 0,
        duration_ms: 0.0,
        outcome: pylon_functions::trace::FnOutcome::Ok { value: None },
        ops: vec![],
        ops_omitted: 0,
        schedules_omitted: 0,
        stream_bytes: 0,
        stream_chunks: 0,
        schedules: vec![],
    }
}

fn def(name: &str) -> FnDef {
    FnDef {
        name: name.into(),
        fn_type: FnType::Action,
        args_schema: None,
        internal: false,
        auth: FnAuthMode::Public,
        timeout_secs: None,
        webhook: false,
    }
}

impl pylon_router::FnOps for StubFnOps {
    fn get_fn(&self, name: &str) -> Option<FnDef> {
        match name {
            "slowFn" | "eventFn" | "quietFn" | "quietErrFn" | "quietTimeoutFn" | "quietSlowFn"
            | "quietPanicFn" | "unreadFn" => Some(def(name)),
            _ => None,
        }
    }

    fn list_fns(&self) -> Vec<FnDef> {
        vec![]
    }

    fn call(
        &self,
        fn_name: &str,
        _args: serde_json::Value,
        _auth: pylon_functions::protocol::AuthInfo,
        mut on_stream: Option<pylon_functions::runner::StreamCallback>,
        _request: Option<pylon_functions::protocol::RequestInfo>,
        stream_id: Option<String>,
    ) -> Result<
        (serde_json::Value, pylon_functions::trace::FnTrace),
        pylon_functions::runner::FnCallError,
    > {
        use pylon_functions::runner::{StreamChunk, StreamEvent};
        match fn_name {
            // Streams one chunk, pauses long enough for the client to
            // disconnect, streams two more, returns.
            "slowFn" => {
                let cb = on_stream.as_mut().expect("SSE call passes on_stream");
                cb(StreamEvent::Chunk(StreamChunk {
                    data: "alpha",
                    event: None,
                }));
                std::thread::sleep(Duration::from_millis(400));
                cb(StreamEvent::Chunk(StreamChunk {
                    data: "beta",
                    event: None,
                }));
                cb(StreamEvent::Chunk(StreamChunk {
                    data: "line1\nline2",
                    event: None,
                }));
                Ok((serde_json::json!({"done": true}), stub_trace(fn_name)))
            }
            // Exercises writeEvent's typed frames.
            "eventFn" => {
                let cb = on_stream.as_mut().expect("SSE call passes on_stream");
                cb(StreamEvent::Chunk(StreamChunk {
                    data: "{\"n\":1}",
                    event: Some("tick"),
                }));
                cb(StreamEvent::Chunk(StreamChunk {
                    data: "plain",
                    event: None,
                }));
                Ok((serde_json::json!(null), stub_trace(fn_name)))
            }
            // The quiet fns end without a single write. Each records the
            // `ctx.stream.id` it was given, as a handler that stores it
            // on a row would.
            "quietFn" => {
                record_stream_id(fn_name, stream_id, &mut on_stream);
                Ok((serde_json::json!({"quiet": true}), stub_trace(fn_name)))
            }
            "quietErrFn" => {
                record_stream_id(fn_name, stream_id, &mut on_stream);
                Err(pylon_functions::runner::FnCallError {
                    code: "NO_PROVIDER".into(),
                    message: "no model provider is configured".into(),
                })
            }
            "quietTimeoutFn" => {
                record_stream_id(fn_name, stream_id, &mut on_stream);
                Err(pylon_functions::runner::FnCallError {
                    code: "FN_TIMEOUT".into(),
                    message: "function timed out".into(),
                })
            }
            // Ends after the client has already hung up.
            "quietSlowFn" => {
                record_stream_id(fn_name, stream_id, &mut on_stream);
                std::thread::sleep(Duration::from_millis(400));
                Ok((serde_json::json!({"late": true}), stub_trace(fn_name)))
            }
            "quietPanicFn" => {
                record_stream_id(fn_name, stream_id, &mut on_stream);
                panic!("handler crashed before its first write");
            }
            // Ends without a write and without reading `ctx.stream.id`, as
            // a plain JSON handler called by a client that accepts SSE
            // (an MCP client) does. The test keeps the id the host made.
            "unreadFn" => {
                keep_unread_stream_id(fn_name, stream_id);
                Ok((serde_json::json!({"unread": true}), stub_trace(fn_name)))
            }
            other => panic!("unexpected fn {other}"),
        }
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

/// The stream id each quiet fn was handed, keyed by fn name (each test
/// calls its own fn, so parallel tests do not share an entry).
static STREAM_IDS: std::sync::Mutex<Option<HashMap<String, String>>> = std::sync::Mutex::new(None);

/// Read `ctx.stream.id` the way the runner reports it, then keep it.
fn record_stream_id(
    fn_name: &str,
    stream_id: Option<String>,
    on_stream: &mut Option<pylon_functions::runner::StreamCallback>,
) {
    let cb = on_stream.as_mut().expect("SSE call passes on_stream");
    cb(pylon_functions::runner::StreamEvent::IdRead);
    keep_unread_stream_id(fn_name, stream_id);
}

/// Keep the id the host made for the call, without the handler reading it.
fn keep_unread_stream_id(fn_name: &str, stream_id: Option<String>) {
    let id = stream_id.expect("an SSE call hands the handler its stream id");
    STREAM_IDS
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .insert(fn_name.to_string(), id);
}

fn recorded_stream_id(fn_name: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(id) = STREAM_IDS
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|m| m.get(fn_name).cloned())
        {
            return id;
        }
        assert!(Instant::now() < deadline, "{fn_name} never ran");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn empty_manifest() -> AppManifest {
    AppManifest {
        required_env: Vec::new(),
        build: Default::default(),
        shards: Vec::new(),
        services: Vec::new(),
        offline: None,
        manifest_version: 1,
        name: "fn-stream-resume".into(),
        version: "0.1.0".into(),
        entities: vec![],
        routes: vec![],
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
    static NEXT: AtomicU16 = AtomicU16::new(27_000);
    for _ in 0..200 {
        let base = NEXT.fetch_add(4, Ordering::Relaxed);
        let ok = (0..4).all(|off| pylon_runtime::listen::port_is_free(base + off));
        if ok {
            return base;
        }
    }
    panic!("no free 4-port block");
}

fn start_stub_server() -> u16 {
    let port = available_port();
    static ENV: std::sync::Once = std::sync::Once::new();
    ENV.call_once(|| unsafe {
        std::env::set_var("PYLON_DEV_MODE", "1");
    });
    let rt = std::sync::Arc::new(Runtime::in_memory(empty_manifest()).unwrap());
    let fn_ops: std::sync::Arc<dyn pylon_router::FnOps> = std::sync::Arc::new(StubFnOps);
    std::thread::spawn(move || {
        let _ = pylon_runtime::server::start_server_for_test_with_fn_ops(rt, port, fn_ops);
    });
    // Bound the wall clock, not the attempt count: a failed connect is
    // not instant on every platform (see csrf_form_route.rs).
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        if TcpStream::connect(format!("127.0.0.1:{port}")).is_ok() {
            return port;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("test server never bound 127.0.0.1:{port}");
}

/// Open the SSE POST and read until `needle` appears (or timeout), then
/// return what was read WITHOUT waiting for the response to finish —
/// dropping the returned stream simulates a mid-stream disconnect.
fn sse_post_until(port: u16, fn_name: &str, needle: &str) -> (String, TcpStream) {
    let host_port = format!("127.0.0.1:{port}");
    let body = "{}";
    let request = format!(
        "POST /api/fn/{fn_name} HTTP/1.1\r\nHost: {host_port}\r\n\
         Accept: text/event-stream\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(&host_port).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_millis(200)))
        .ok();
    stream.write_all(request.as_bytes()).expect("write");
    let mut acc = String::new();
    let start = Instant::now();
    let mut buf = [0u8; 4096];
    while !acc.contains(needle) {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {needle:?}; got so far: {acc}"
        );
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => acc.push_str(&String::from_utf8_lossy(&buf[..n])),
            Err(_) => {} // read timeout — poll again
        }
    }
    (acc, stream)
}

/// Decode a chunked HTTP/1.1 body. Returns `None` while the terminal
/// chunk has not arrived.
fn dechunk(body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut rest = body;
    loop {
        let line_end = rest.windows(2).position(|w| w == b"\r\n")?;
        let size =
            usize::from_str_radix(std::str::from_utf8(&rest[..line_end]).ok()?.trim(), 16).ok()?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            return rest.starts_with(b"\r\n").then_some(out);
        }
        if rest.len() < size + 2 {
            return None;
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
    }
}

/// Head + body of a raw response, with a chunked body decoded.
fn decode_response(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let Some(split) = text.find("\r\n\r\n") else {
        return text.into_owned();
    };
    let head = &text[..split + 4];
    if !head.contains("Transfer-Encoding: chunked") {
        return text.into_owned();
    }
    let body = dechunk(&raw[split + 4..]).expect("complete chunked body");
    format!("{head}{}", String::from_utf8_lossy(&body))
}

/// GET the resume endpoint and read the whole response (server closes
/// the connection when the stream ends).
fn resume_get(port: u16, stream_id: &str, last_event_id: Option<u64>) -> String {
    let host_port = format!("127.0.0.1:{port}");
    let lei = last_event_id
        .map(|n| format!("Last-Event-ID: {n}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "GET /api/fn-streams/{stream_id} HTTP/1.1\r\nHost: {host_port}\r\n\
         Accept: text/event-stream\r\n{lei}Connection: close\r\n\r\n"
    );
    let mut stream = TcpStream::connect(&host_port).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    stream.write_all(request.as_bytes()).expect("write");
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response);
    decode_response(&response)
}

fn stream_id_of(response: &str) -> String {
    response
        .lines()
        .find_map(|l| l.strip_prefix("X-Pylon-Stream-Id: "))
        .map(|s| s.trim().to_string())
        .expect("X-Pylon-Stream-Id header on the SSE response")
}

#[test]
fn disconnect_then_resume_catches_up_and_gets_result() {
    let port = start_stub_server();

    // Connect, read the first chunk, then hang up mid-stream.
    let (head, conn) = sse_post_until(port, "slowFn", "data: alpha");
    let stream_id = stream_id_of(&head);
    assert!(
        !head.contains("event: stream"),
        "no in-band announcement frame (old clients would yield it as data): {head}"
    );
    assert!(head.contains("id: 1"), "seq on first chunk: {head}");
    drop(conn); // disconnect — the handler keeps running

    // Resume from seq 1. The handler is still streaming (or just
    // finished); either way the resume must deliver beta + the
    // multi-line chunk + the terminal result, never alpha again.
    let resumed = resume_get(port, &stream_id, Some(1));
    assert!(
        resumed.starts_with("HTTP/1.1 200"),
        "resume must be 200: {resumed}"
    );
    assert!(
        !resumed.contains("data: alpha"),
        "no replay below cursor: {resumed}"
    );
    assert!(
        resumed.contains("id: 2\ndata: beta"),
        "next chunk: {resumed}"
    );
    // Multi-line payloads are SSE-framed as consecutive data: lines.
    assert!(
        resumed.contains("data: line1\ndata: line2"),
        "newline-safe framing: {resumed}"
    );
    assert!(
        resumed.contains("event: result"),
        "terminal result: {resumed}"
    );
    assert!(
        resumed.contains("\"done\":true") || resumed.contains("\"done\": true"),
        "result payload: {resumed}"
    );
}

#[test]
fn resume_after_completion_replays_everything() {
    let port = start_stub_server();
    let (head, mut conn) = sse_post_until(port, "eventFn", "event: result");
    let stream_id = stream_id_of(&head);
    // Drain to EOF so the call is fully finished before the resume.
    let mut rest = Vec::new();
    let _ = conn.read_to_end(&mut rest);
    drop(conn);

    let resumed = resume_get(port, &stream_id, None);
    assert!(resumed.starts_with("HTTP/1.1 200"), "{resumed}");
    // writeEvent's event type survives to the wire (it was silently
    // dropped before the callback was widened).
    assert!(
        resumed.contains("event: tick\ndata: {\"n\":1}"),
        "typed frame: {resumed}"
    );
    assert!(resumed.contains("data: plain"), "{resumed}");
    assert!(resumed.contains("event: result"), "{resumed}");
}

/// For a stream an anonymous caller started, the id alone reads it, so the
/// request log names the route, not the id. Each streamed response logs the
/// bytes it sent.
#[test]
fn the_request_log_hides_stream_ids_and_counts_streamed_bytes() {
    let port = start_stub_server();
    let (head, mut conn) = sse_post_until(port, "eventFn", "event: result");
    let stream_id = stream_id_of(&head);
    let mut rest = Vec::new();
    let _ = conn.read_to_end(&mut rest);
    drop(conn);
    let resumed = resume_get(port, &stream_id, None);
    let body_len = resumed
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.len())
        .expect("a response body");
    assert!(body_len > 0, "{resumed}");

    let ring = pylon_runtime::log_ring::log_ring().expect("the server starts the request log");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let rows = ring.tail_since(None);
        assert!(
            rows.iter().all(|r| !r.path.contains(&stream_id)),
            "a request log row names the stream id"
        );
        let resume_logged = rows.iter().any(|r| {
            r.method == "GET" && r.path == "/api/fn-streams/:id" && r.bytes_out as usize == body_len
        });
        let post_logged = rows
            .iter()
            .any(|r| r.method == "POST" && r.path == "/api/fn/eventFn" && r.bytes_out > 0);
        if resume_logged && post_logged {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "resume logged with {body_len} bytes: {resume_logged}, POST logged with bytes: {post_logged}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn unknown_stream_id_is_404() {
    let port = start_stub_server();
    let resp = resume_get(port, "st_deadbeef", None);
    assert!(resp.starts_with("HTTP/1.1 404"), "{resp}");
    assert!(resp.contains("STREAM_NOT_FOUND"), "{resp}");
}

/// POST an SSE call and read the whole response.
fn sse_post_to_end(port: u16, fn_name: &str) -> String {
    let host_port = format!("127.0.0.1:{port}");
    let body = "{}";
    let mut stream = TcpStream::connect(&host_port).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    stream
        .write_all(
            format!(
                "POST /api/fn/{fn_name} HTTP/1.1\r\nHost: {host_port}\r\n\
                 Accept: text/event-stream\r\n\
                 Content-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .expect("write");
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response);
    decode_response(&response)
}

/// A call that returns before its first write is answered as plain JSON,
/// but the handler already had `ctx.stream.id` and may have stored it.
/// A resume on that id must replay the outcome, not 404.
#[test]
fn a_call_that_returns_without_writing_stays_resumable() {
    let port = start_stub_server();
    let response = sse_post_to_end(port, "quietFn");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        response.contains("Content-Type: application/json"),
        "plain JSON answer: {response}"
    );
    assert!(response.contains("\"quiet\":true"), "{response}");

    let resumed = resume_get(port, &recorded_stream_id("quietFn"), None);
    assert!(resumed.starts_with("HTTP/1.1 200"), "{resumed}");
    assert!(resumed.contains("event: result"), "{resumed}");
    assert!(resumed.contains("\"quiet\":true"), "{resumed}");
}

/// A call that ends without a write and without reading `ctx.stream.id`
/// leaves no stream behind: no client can know the id, and a retained
/// entry would hold one of the hub's stream slots until it is evicted.
#[test]
fn a_call_that_never_read_its_stream_id_keeps_no_stream() {
    let port = start_stub_server();
    let response = sse_post_to_end(port, "unreadFn");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("\"unread\":true"), "{response}");
    assert!(
        !response.contains("X-Pylon-Stream-Id"),
        "a JSON answer does not name the stream: {response}"
    );

    let resumed = resume_get(port, &recorded_stream_id("unreadFn"), None);
    assert!(resumed.starts_with("HTTP/1.1 404"), "{resumed}");
    assert!(resumed.contains("STREAM_NOT_FOUND"), "{resumed}");
}

#[test]
fn a_call_that_fails_before_writing_stays_resumable() {
    let port = start_stub_server();
    let response = sse_post_to_end(port, "quietErrFn");
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    assert!(response.contains("NO_PROVIDER"), "{response}");

    let resumed = resume_get(port, &recorded_stream_id("quietErrFn"), None);
    assert!(resumed.starts_with("HTTP/1.1 200"), "{resumed}");
    assert!(resumed.contains("event: error"), "{resumed}");
    assert!(resumed.contains("NO_PROVIDER"), "{resumed}");
}

#[test]
fn a_call_that_times_out_before_writing_stays_resumable() {
    let port = start_stub_server();
    let response = sse_post_to_end(port, "quietTimeoutFn");
    assert!(response.contains("FN_TIMEOUT"), "{response}");

    let resumed = resume_get(port, &recorded_stream_id("quietTimeoutFn"), None);
    assert!(resumed.starts_with("HTTP/1.1 200"), "{resumed}");
    assert!(resumed.contains("event: error"), "{resumed}");
    assert!(resumed.contains("FN_TIMEOUT"), "{resumed}");
}

/// The client hangs up before the handler writes anything (a closed tab,
/// a cancelled request). The handler still finishes, and its stored id
/// must resume to the result.
#[test]
fn a_call_whose_client_left_before_the_first_write_stays_resumable() {
    let port = start_stub_server();
    let host_port = format!("127.0.0.1:{port}");
    let body = "{}";
    let mut stream = TcpStream::connect(&host_port).expect("connect");
    stream
        .write_all(
            format!(
                "POST /api/fn/quietSlowFn HTTP/1.1\r\nHost: {host_port}\r\n\
                 Accept: text/event-stream\r\n\
                 Content-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .expect("write");
    let stream_id = recorded_stream_id("quietSlowFn");
    drop(stream);
    // Let the handler finish after the disconnect.
    std::thread::sleep(Duration::from_millis(800));

    let resumed = resume_get(port, &stream_id, None);
    assert!(resumed.starts_with("HTTP/1.1 200"), "{resumed}");
    assert!(resumed.contains("event: result"), "{resumed}");
    assert!(resumed.contains("\"late\":true"), "{resumed}");
}

#[test]
fn a_call_that_crashes_before_writing_resumes_to_the_crash() {
    let port = start_stub_server();
    let response = sse_post_to_end(port, "quietPanicFn");
    assert!(response.contains("FN_CRASHED"), "{response}");

    let resumed = resume_get(port, &recorded_stream_id("quietPanicFn"), None);
    assert!(resumed.starts_with("HTTP/1.1 200"), "{resumed}");
    assert!(resumed.contains("event: error"), "{resumed}");
    assert!(resumed.contains("FN_CRASHED"), "{resumed}");
}

/// Send `request` and read until the response body is complete, failing
/// if that takes longer than `budget`. Returns the raw bytes.
fn read_complete_response(stream: &mut TcpStream, budget: Duration) -> Vec<u8> {
    stream
        .set_read_timeout(Some(Duration::from_millis(100)))
        .ok();
    let start = Instant::now();
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let text = String::from_utf8_lossy(&raw).into_owned();
        if let Some(split) = text.find("\r\n\r\n") {
            if text[..split].contains("Transfer-Encoding: chunked")
                && dechunk(&raw[split + 4..]).is_some()
            {
                return raw;
            }
        }
        assert!(
            start.elapsed() < budget,
            "the response did not end within {budget:?}; got so far: {text}"
        );
        match stream.read(&mut buf) {
            Ok(0) => return raw, // closed: the body ends at close
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(_) => {} // read timeout, poll again
        }
    }
}

/// A browser keeps its HTTP/1.1 connections alive. The SSE response was
/// delimited by connection close, but tiny_http kept the connection open
/// for a next request, so the response never ended: the browser held the
/// connection ~50 s after the terminal `result` frame and ran out of its
/// six connections after about five streamed calls. The response must
/// end right after the terminal frame, and the connection must then
/// serve the next request.
#[test]
fn keep_alive_stream_ends_right_after_the_result_frame() {
    let port = start_stub_server();
    let host_port = format!("127.0.0.1:{port}");
    let body = "{}";
    let mut stream = TcpStream::connect(&host_port).expect("connect");
    stream
        .write_all(
            format!(
                "POST /api/fn/eventFn HTTP/1.1\r\nHost: {host_port}\r\n\
                 Accept: text/event-stream\r\n\
                 Content-Type: application/json\r\n\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .expect("write");
    let raw = read_complete_response(&mut stream, Duration::from_secs(3));
    let response = decode_response(&raw);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("event: result"), "{response}");
    let stream_id = stream_id_of(&response);

    // The same connection serves the next request.
    stream
        .write_all(
            format!(
                "GET /api/fn-streams/{stream_id} HTTP/1.1\r\nHost: {host_port}\r\n\
                 Accept: text/event-stream\r\n\r\n"
            )
            .as_bytes(),
        )
        .expect("write second request");
    let raw = read_complete_response(&mut stream, Duration::from_secs(3));
    let resumed = decode_response(&raw);
    assert!(resumed.starts_with("HTTP/1.1 200"), "{resumed}");
    assert!(resumed.contains("data: plain"), "{resumed}");
    assert!(resumed.contains("event: result"), "{resumed}");
}

/// HTTP/1.0 has no chunked encoding: the body ends when the server closes
/// the connection, right after the terminal frame.
#[test]
fn http_1_0_stream_closes_right_after_the_result_frame() {
    let port = start_stub_server();
    let host_port = format!("127.0.0.1:{port}");
    let body = "{}";
    let mut stream = TcpStream::connect(&host_port).expect("connect");
    stream
        .write_all(
            format!(
                "POST /api/fn/eventFn HTTP/1.0\r\nHost: {host_port}\r\n\
                 Accept: text/event-stream\r\n\
                 Content-Type: application/json\r\n\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .expect("write");
    let raw = read_complete_response(&mut stream, Duration::from_secs(3));
    let response = String::from_utf8_lossy(&raw);
    assert!(!response.contains("Transfer-Encoding"), "{response}");
    assert!(response.contains("event: result"), "{response}");
}

/// Review P3: an HTTP/1.0 request with `Connection: keep-alive` got a
/// close-delimited body on a connection tiny_http kept open, so the
/// response never ended. The body now ends by closing the connection.
#[test]
fn http_1_0_keep_alive_stream_closes_right_after_the_result_frame() {
    let port = start_stub_server();
    let host_port = format!("127.0.0.1:{port}");
    let body = "{}";
    let mut stream = TcpStream::connect(&host_port).expect("connect");
    stream
        .write_all(
            format!(
                "POST /api/fn/eventFn HTTP/1.0\r\nHost: {host_port}\r\n\
                 Connection: keep-alive\r\n\
                 Accept: text/event-stream\r\n\
                 Content-Type: application/json\r\n\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .expect("write");
    let raw = read_complete_response(&mut stream, Duration::from_secs(3));
    let response = String::from_utf8_lossy(&raw);
    assert!(response.contains("Connection: close"), "{response}");
    assert!(response.contains("event: result"), "{response}");
}
