//! Open connections end with the session they were opened with, and a JWT
//! stops working with its session.
//!
//! One server with one shard. A client opens every kind of long-lived
//! connection, then signs out.

use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use pylon_kernel::AppManifest;
use pylon_realtime::{DynShardRegistry, Shard, ShardConfig, ShardRegistry, SimState, SubscriberId};
use pylon_runtime::Runtime;
use tungstenite::client::IntoClientRequest;

struct Zone;

impl SimState for Zone {
    type Input = i64;
    type Snapshot = String;
    type Error = String;

    fn apply_input(&mut self, _: &SubscriberId, _: i64, _: Instant) -> Result<(), String> {
        Ok(())
    }
    fn tick(&mut self, _dt: Duration) {}
    fn snapshot(&self) -> String {
        "state".into()
    }
}

const TIMEOUT: Duration = Duration::from_secs(10);
/// How long one read of an open connection waits.
const POLL: Duration = Duration::from_millis(100);

/// The port of the one server these tests share.
fn server() -> u16 {
    static PORT: OnceLock<u16> = OnceLock::new();
    *PORT.get_or_init(|| {
        unsafe {
            std::env::set_var("PYLON_DEV_MODE", "1");
            std::env::set_var("PYLON_JWT_SECRET", "a-test-secret-with-enough-bytes-in-it");
            std::env::set_var("PYLON_JWT_ISSUER", "session-end-test");
        }
        let port = (23_000..24_000)
            .step_by(4)
            .find(|base| (0..4).all(|off| pylon_runtime::listen::port_is_free(base + off)))
            .expect("no free 4-port block");
        let registry: Arc<ShardRegistry<Zone>> = Arc::new(ShardRegistry::new());
        registry.insert(Shard::new(
            "zone",
            Zone,
            ShardConfig {
                tick_rate_hz: 20,
                idle_ticks_before_shutdown: 0,
                ..Default::default()
            },
        ));
        let runtime = Runtime::in_memory(AppManifest {
            manifest_version: 1,
            name: "session-end".into(),
            version: "0".into(),
            ..Default::default()
        });
        let runtime = Arc::new(runtime.unwrap());
        let registry: Arc<dyn DynShardRegistry> = registry;
        std::thread::spawn(move || {
            let _ = pylon_runtime::server::start_with_shards(runtime, port, None, registry);
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        for off in 0..4 {
            while TcpStream::connect(("127.0.0.1", port + off)).is_err() {
                assert!(Instant::now() < deadline, "port {off} never opened");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        port
    })
}

fn http(method: &str, path: &str, token: &str, body: &str) -> (u16, serde_json::Value) {
    let port = server();
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(TIMEOUT)).unwrap();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let status = out.split(' ').nth(1).unwrap().parse().unwrap();
    let body = out.split_once("\r\n\r\n").unwrap().1;
    (status, serde_json::from_str(body).unwrap_or_default())
}

/// A session of `user`, minted by the dev-mode route.
fn sign_in(user: &str) -> String {
    let body = serde_json::json!({ "user_id": user }).to_string();
    let (status, session) = http("POST", "/api/auth/session", "", &body);
    assert_eq!(status, 201, "{session}");
    session["token"].as_str().unwrap().to_string()
}

/// A connection that is receiving, and can say whether it was ended.
enum Stream {
    Events(&'static str, TcpStream),
    Socket(&'static str, Box<tungstenite::WebSocket<TcpStream>>),
}

impl Stream {
    fn events(name: &'static str, port: u16, path: &str, token: &str) -> Self {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        s.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut head = [0u8; 12];
        s.read_exact(&mut head).unwrap();
        assert_eq!(&head, b"HTTP/1.1 200", "{name}");
        s.set_read_timeout(Some(POLL)).unwrap();
        Self::Events(name, s)
    }

    fn socket(name: &'static str, port: u16, path: &str, token: &str) -> Self {
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut req = format!("ws://127.0.0.1:{port}{path}")
            .into_client_request()
            .unwrap();
        req.headers_mut()
            .insert("Authorization", format!("Bearer {token}").parse().unwrap());
        let (ws, _) = tungstenite::client(req, stream).unwrap_or_else(|e| panic!("{name}: {e}"));
        ws.get_ref().set_read_timeout(Some(POLL)).unwrap();
        Self::Socket(name, Box::new(ws))
    }

    /// Read for `wait`; true when the server ended the connection.
    fn ends_within(&mut self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            let read = match self {
                Self::Events(_, s) => s.read(&mut [0u8; 4096]).map(|n| n == 0),
                Self::Socket(_, ws) => match ws.read() {
                    Ok(message) => Ok(message.is_close()),
                    Err(tungstenite::Error::Io(e)) => Err(e),
                    Err(_) => Ok(true),
                },
            };
            match read {
                Ok(false) => {}
                Ok(true) => return true,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(_) => return true,
            }
        }
        false
    }

    /// Block until a shard socket has received a snapshot: the server has then
    /// resolved its token.
    fn wait_for_data(&mut self) {
        let Self::Socket(_, socket) = self else {
            panic!("only for sockets");
        };
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if matches!(socket.read(), Ok(m) if m.is_text() || m.is_binary()) {
                return;
            }
        }
        panic!("the shard sent nothing");
    }

    fn name(&self) -> &str {
        match self {
            Self::Events(name, _) | Self::Socket(name, _) => name,
        }
    }
}

fn open_all(user: &str, token: &str) -> Vec<Stream> {
    let port = server();
    let shard = format!("/api/shards/zone/connect?sid={user}");
    vec![
        Stream::socket("sync socket", port + 1, "/", token),
        Stream::events("events port", port + 2, "/", token),
        Stream::events("shard events", port, &shard, token),
        Stream::socket(
            "shard socket",
            port + 3,
            &format!("/?shard=zone&sid={user}"),
            token,
        ),
    ]
}

#[test]
fn signing_out_ends_every_connection_of_the_session() {
    let (alice, bob) = (sign_in("alice"), sign_in("bob"));
    let mut alices = open_all("alice", &alice);
    let mut bobs = open_all("bob", &bob);
    for stream in alices.iter_mut().chain(&mut bobs) {
        assert!(
            !stream.ends_within(Duration::from_millis(300)),
            "{} ended early",
            stream.name()
        );
    }
    let (status, _) = http("DELETE", "/api/auth/session", &alice, "");
    assert_eq!(status, 200);
    for stream in &mut alices {
        assert!(stream.ends_within(TIMEOUT), "{} stayed open", stream.name());
    }
    for stream in &mut bobs {
        assert!(
            !stream.ends_within(Duration::from_millis(300)),
            "{} of another user ended",
            stream.name()
        );
    }
}

/// A game must not drop its player because the app refreshed the session.
#[test]
fn a_shard_connection_follows_a_refreshed_session() {
    let old = sign_in("carol");
    let mut shard = open_all("carol", &old).pop().unwrap();
    shard.wait_for_data();
    let (status, session) = http("POST", "/api/auth/refresh", &old, "");
    assert_eq!(status, 200, "{session}");
    assert!(!shard.ends_within(Duration::from_secs(1)));
    let new = session["token"].as_str().unwrap();
    assert_eq!(http("DELETE", "/api/auth/session", new, "").0, 200);
    assert!(shard.ends_within(TIMEOUT));
}

#[test]
fn a_jwt_ends_with_its_session_and_gets_no_other_credential() {
    let session = sign_in("dave");
    let (status, minted) = http("POST", "/api/auth/jwt", &session, "");
    assert_eq!(status, 200, "{minted}");
    let jwt = minted["token"].as_str().unwrap();
    let (status, me) = http("GET", "/api/auth/me", jwt, "");
    assert_eq!((status, &me["user_id"]), (200, &"dave".into()), "{me}");
    for path in ["/api/auth/jwt", "/api/auth/native-session"] {
        let (status, body) = http("POST", path, jwt, "");
        assert_eq!(status, 403, "{path}: {body}");
        assert_eq!(body["error"]["code"], "JWT_AUTH_FORBIDDEN");
    }
    assert_eq!(http("DELETE", "/api/auth/session", &session, "").0, 200);
    let (status, body) = http("GET", "/api/auth/me", jwt, "");
    assert_eq!(status, 401);
    assert_eq!(body["error"]["code"], "INVALID_JWT");
}
