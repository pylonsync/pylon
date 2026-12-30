//! End-to-end streaming, framing, and abort tests for `crate::http_transport`
//! on the `hyper` 1.x + Tokio backend.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use pylon_runtime::http_transport::{Header, Response, Server, StatusCode};

#[test]
fn http_1_0_streaming_closes_and_delivers_to_right_client_under_concurrency() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();

    let mut first = TcpStream::connect(addr).unwrap();
    first
        .write_all(b"GET /first HTTP/1.0\r\nHost: x\r\nConnection: keep-alive\r\n\r\n")
        .unwrap();
    let request = server.recv().unwrap();
    assert_eq!(request.url(), "/first");

    // Open concurrent peer connections before writing the response to ensure
    // each hyper connection task stays strictly isolated.
    let mut others: Vec<TcpStream> = (0..4)
        .map(|_| {
            let s = TcpStream::connect(addr).unwrap();
            s.set_read_timeout(Some(Duration::from_millis(200)))
                .unwrap();
            s
        })
        .collect();
    std::thread::sleep(Duration::from_millis(50));

    let mut stream = request
        .into_streaming_response(
            StatusCode(200),
            vec![Header::from_bytes("Content-Type", "text/event-stream").unwrap()],
            None,
            false,
        )
        .unwrap();
    stream.send(b"for-first").unwrap();
    stream.finish().unwrap();

    first
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut got = Vec::new();
    first
        .read_to_end(&mut got)
        .expect("HTTP/1.0 streaming response must close cleanly with EOF");
    let text = String::from_utf8_lossy(&got);
    assert!(
        text.contains("for-first"),
        "first client did not receive its body: {text:?}"
    );
    assert!(
        !text.contains("Transfer-Encoding"),
        "HTTP/1.0 response must not be chunked: {text:?}"
    );
    assert!(
        text.contains("Connection: close"),
        "HTTP/1.0 streaming response must declare Connection: close: {text:?}"
    );
    for other in &mut others {
        let mut buf = [0u8; 256];
        if let Ok(n) = other.read(&mut buf) {
            assert!(
                !String::from_utf8_lossy(&buf[..n]).contains("for-first"),
                "another client received the first client's response"
            );
        }
    }
}

#[test]
fn http_1_1_streaming_finishes_with_terminal_chunk_and_reuses_keep_alive() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();

    let worker = std::thread::spawn(move || {
        let first = server.recv().unwrap();
        assert_eq!(first.url(), "/stream");
        let mut stream = first
            .into_streaming_response(
                StatusCode(200),
                vec![Header::from_bytes("Content-Type", "text/event-stream").unwrap()],
                None,
                false,
            )
            .unwrap();
        stream.send(b"data: one\n\n").unwrap();
        stream.finish().unwrap();

        let second = server.recv().unwrap();
        assert_eq!(second.url(), "/next");
        second.respond(Response::from_string("second-ok")).unwrap();
    });

    let mut conn = TcpStream::connect(addr).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    conn.write_all(b"GET /stream HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();

    let mut raw = Vec::new();
    let mut buf = [0u8; 1024];
    while !raw.windows(5).any(|w| w == b"0\r\n\r\n") {
        let n = conn.read(&mut buf).unwrap();
        assert!(n > 0, "unexpected EOF before terminal chunk");
        raw.extend_from_slice(&buf[..n]);
    }
    let first_text = String::from_utf8_lossy(&raw);
    assert!(first_text.starts_with("HTTP/1.1 200"), "{first_text:?}");
    assert!(first_text.contains("data: one\n\n"), "{first_text:?}");

    // Send a second request on the SAME keep-alive connection.
    conn.write_all(b"GET /next HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut second_raw = Vec::new();
    conn.read_to_end(&mut second_raw).unwrap();
    let second_text = String::from_utf8_lossy(&second_raw);
    assert!(second_text.starts_with("HTTP/1.1 200"), "{second_text:?}");
    assert!(second_text.contains("second-ok"), "{second_text:?}");

    worker.join().unwrap();
}

#[test]
fn aborted_stream_omits_terminal_chunk_so_client_sees_truncation() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();

    let worker = std::thread::spawn(move || {
        let req = server.recv().unwrap();
        let mut stream = req
            .into_streaming_response(
                StatusCode(200),
                vec![Header::from_bytes("Content-Type", "text/event-stream").unwrap()],
                None,
                true,
            )
            .unwrap();
        stream.send(b"data: partial\n\n").unwrap();
        stream.abort();
    });

    let mut conn = TcpStream::connect(addr).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    conn.write_all(b"GET /cut HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();

    let mut raw = Vec::new();
    match conn.read_to_end(&mut raw) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
        Err(e) => panic!("aborted stream must close or reset promptly, got: {e}"),
    }
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("expected HTTP response headers and body, got: {text:?}"));
    assert!(head.starts_with("HTTP/1.1 200"), "{head:?}");
    assert!(
        head.to_ascii_lowercase()
            .contains("transfer-encoding: chunked"),
        "aborted HTTP/1.1 stream must use chunked transfer encoding: {head:?}"
    );
    assert!(body.contains("data: partial\n\n"), "{body:?}");
    assert!(
        !body.contains("0\r\n\r\n"),
        "aborted stream must NOT emit a clean terminal chunk: {body:?}"
    );

    worker.join().unwrap();
}

#[test]
fn short_eager_response_reader_fails_instead_of_sending_truncated_206() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();

    let worker = std::thread::spawn(move || {
        let req = server.recv().unwrap();
        let short_body = std::io::Cursor::new(b"12345".to_vec());
        let resp = Response::new(
            StatusCode(206),
            vec![Header::from_bytes("Content-Range", "bytes 0-9/100").unwrap()],
            short_body,
            Some(10),
            None,
        );
        let err = req
            .respond(resp)
            .expect_err("short reader must fail instead of publishing truncated 206");
        assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
    });

    let mut conn = TcpStream::connect(addr).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    conn.write_all(b"GET /range HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut raw = Vec::new();
    conn.read_to_end(&mut raw)
        .expect("server must close cleanly after 500 fallback");
    let text = String::from_utf8_lossy(&raw);
    assert!(
        text.starts_with("HTTP/1.1 500"),
        "truncated 206 must not be published as 206; got: {text:?}"
    );
    worker.join().unwrap();
}

#[test]
fn a_streaming_response_learns_that_its_client_left_with_nothing_to_send() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();
    let mut client = TcpStream::connect(addr).unwrap();
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
        .unwrap();
    let mut stream = server
        .recv()
        .unwrap()
        .into_streaming_response(StatusCode(200), vec![], None, false)
        .unwrap();
    let (gone_tx, gone) = std::sync::mpsc::channel();
    stream.when_done(move || gone_tx.send(()).unwrap());
    stream.send(b"hello").unwrap();
    client.read_exact(&mut [0u8; 12]).unwrap();
    assert!(gone.recv_timeout(Duration::from_millis(100)).is_err());
    assert!(!stream.is_closed());

    drop(client);
    gone.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(stream.is_closed());
}
