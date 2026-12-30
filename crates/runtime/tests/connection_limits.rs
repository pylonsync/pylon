//! The caps on live connections, end to end: the main port, the dedicated
//! WebSocket port and the event stream port, behind a proxy.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use pylon_kernel::AppManifest;
use pylon_runtime::Runtime;
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket};

/// The main port of the server. It also listens on the three ports after it.
fn main_port() -> u16 {
    static PORT: OnceLock<u16> = OnceLock::new();
    *PORT.get_or_init(|| {
        (0..200)
            .map(|_| 30_000 + rand::random::<u16>() % 8_000)
            .find(|base| (0..4).all(|o| pylon_runtime::listen::port_is_free(base + o)))
            .expect("a free port block")
    })
}

/// One server: two connections for each client address, five in all.
fn server() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        // SAFETY: set before the server starts a thread.
        unsafe {
            std::env::set_var("PYLON_DEV_MODE", "1");
            std::env::set_var("PYLON_TRUST_PROXY_HOPS", "1");
            std::env::set_var("PYLON_WS_MAX_CONNECTIONS", "5");
            std::env::set_var("PYLON_WS_MAX_PER_IP", "2");
        }
        let rt = Arc::new(Runtime::in_memory(AppManifest::default()).unwrap());
        let port = main_port();
        std::thread::spawn(move || pylon_runtime::server::start(rt, port));
        for port in [port, port + 1, port + 2] {
            let deadline = Instant::now() + Duration::from_secs(15);
            while TcpStream::connect(("127.0.0.1", port)).is_err() {
                assert!(Instant::now() < deadline, "port {port} never opened");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    });
}

type Socket = WebSocket<TcpStream>;

fn open(
    port: u16,
    client: &str,
    token: Option<&str>,
) -> Result<Socket, tungstenite::http::Response<Option<Vec<u8>>>> {
    let tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let path = if port == main_port() {
        "/api/sync/ws"
    } else {
        "/"
    };
    let mut request = format!("ws://127.0.0.1:{port}{path}")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("X-Forwarded-For", client.parse().unwrap());
    if let Some(token) = token {
        request
            .headers_mut()
            .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    }
    match tungstenite::client(request, tcp) {
        Ok((ws, _)) => Ok(ws),
        Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(response))) => {
            Err(response)
        }
        Err(other) => panic!("handshake: {other:?}"),
    }
}

/// Open a connection, waiting for the places of closed ones.
fn open_soon(port: u16, client: &str) -> Socket {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match open(port, client, None) {
            Ok(ws) => return ws,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Err(response) => panic!("{response:?}"),
        }
    }
}

fn next_text(ws: &mut Socket) -> String {
    loop {
        match ws.read().unwrap() {
            Message::Text(text) if text.contains("ready") => {}
            Message::Text(text) => return text,
            other => panic!("{other:?}"),
        }
    }
}

fn stream_status(client: &str) -> (TcpStream, String) {
    let mut tcp = TcpStream::connect(("127.0.0.1", main_port() + 2)).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(
        tcp,
        "GET /events HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: {client}\r\n\r\n"
    )
    .unwrap();
    let mut head = [0u8; 12];
    tcp.read_exact(&mut head).unwrap();
    (tcp, String::from_utf8_lossy(&head).into_owned())
}

#[test]
fn live_connections_are_capped_for_each_client_and_in_all() {
    server();

    // Both WebSocket ports count together, by the client's own address.
    let first = open(main_port(), "203.0.113.1", None).unwrap();
    let _second = open(main_port() + 1, "203.0.113.1", None).unwrap();
    for port in [main_port(), main_port() + 1] {
        let refused = open(port, "203.0.113.1", None).err().unwrap();
        assert_eq!(refused.status(), 429, "port {port}");
        assert!(refused.headers().contains_key("Retry-After"));
        let body = refused.into_body().unwrap_or_default();
        let body = String::from_utf8_lossy(&body);
        assert!(body.contains("PYLON_WS_MAX_PER_IP"), "{body}");
    }
    let mut others: Vec<Socket> = ["203.0.113.2", "203.0.113.2", "203.0.113.3"]
        .iter()
        .map(|client| open(main_port(), client, None).unwrap())
        .collect();
    assert_eq!(
        open(main_port(), "203.0.113.4", None)
            .err()
            .unwrap()
            .status(),
        503
    );
    // A closed connection gives its place back.
    drop(first);
    let mut late = open_soon(main_port(), "203.0.113.4");

    // The end of a connection is not announced to every client.
    drop(others.pop());
    std::thread::sleep(Duration::from_millis(300));
    late.send(Message::Text(r#"{"type":"ping"}"#.into()))
        .unwrap();
    assert_eq!(next_text(&mut late), r#"{"type":"pong"}"#);

    // A name over the limit gets an answer that does not repeat it.
    let long = "x".repeat(5_000);
    for message in [
        serde_json::json!({ "type": "room-subscribe", "room": long }),
        serde_json::json!({ "type": "reactive-subscribe", "sub_id": long, "fn_name": "list" }),
        serde_json::json!({ "type": "reactive-subscribe", "sub_id": "a", "fn_name": long }),
    ] {
        late.send(Message::Text(message.to_string())).unwrap();
        let answer = next_text(&mut late);
        assert!(answer.contains("TOO_LONG"), "{answer}");
        assert!(answer.len() < 200);
    }

    // A message over the limit ends the connection.
    let big = serde_json::json!({ "type": "topic", "data": "x".repeat(300 * 1024) });
    let _ = late.send(Message::Text(big.to_string()));
    match late.read() {
        Ok(Message::Close(Some(frame))) => assert_eq!(u16::from(frame.code), 1009),
        // The server closes with unread bytes, which can reset the socket.
        Err(_) => {}
        other => panic!("{other:?}"),
    }
    drop(others);

    // Event streams count apart, by the client's own address too.
    let (_a, status) = stream_status("203.0.113.1");
    assert!(status.ends_with("200"), "{status}");
    let (_b, status) = stream_status("203.0.113.1");
    assert!(status.ends_with("200"), "{status}");
    let (_, status) = stream_status("203.0.113.1");
    assert!(status.ends_with("429"), "{status}");
    let (_c, status) = stream_status("203.0.113.2");
    assert!(status.ends_with("200"), "{status}");

    // A client that does not answer the server's close frees its place.
    let guest = http("POST", "/api/auth/guest", None);
    let token = guest.split("\"token\":\"").nth(1).unwrap();
    let token = token.split('"').next().unwrap().to_string();
    let _held: Vec<Socket> = (0..2)
        .map(|_| open(main_port(), "203.0.113.9", Some(&token)).unwrap())
        .collect();
    assert_eq!(
        open(main_port(), "203.0.113.9", None)
            .err()
            .unwrap()
            .status(),
        429
    );
    http("DELETE", "/api/auth/session", Some(&token));
    open_soon(main_port(), "203.0.113.9");
}

fn http(method: &str, path: &str, token: Option<&str>) -> String {
    let mut tcp = TcpStream::connect(("127.0.0.1", main_port())).unwrap();
    let auth = token.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
    write!(
        tcp,
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost\r\n{auth}Content-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut answer = String::new();
    tcp.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 2"), "{answer}");
    answer
}
