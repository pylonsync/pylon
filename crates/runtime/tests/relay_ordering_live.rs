//! Live delivery order through a running sync relay worker.
//!
//! Skipped unless `PYLON_TEST_RELAY_URL` and `PYLON_TEST_RELAY_SECRET` are
//! set. Run it against a local worker:
//!
//! ```sh
//! cd crates/workers && worker-build --release -- --features workers
//! printf 'PYLON_RELAY_SECRET=relay-test-secret\nPYLON_RELAY_DERIVE_APP_SECRETS=false\n' > .dev.vars
//! npx wrangler dev --config wrangler.relay.toml --local --port 8799
//! PYLON_TEST_RELAY_URL=http://127.0.0.1:8799 PYLON_TEST_RELAY_SECRET=relay-test-secret \
//!   cargo test -p pylon-runtime --test relay_ordering_live -- --nocapture
//! ```
//!
//! Each run uses a new app id, so it starts with a new Durable Object.

use std::net::TcpStream;
use std::time::{Duration, Instant};

use pylon_auth::AuthContext;
use pylon_kernel::{AppManifest, ManifestEntity, ManifestField, ManifestPolicy};
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

struct Relay {
    url: String,
    secret: String,
    app: String,
}

fn relay() -> Option<Relay> {
    let url = std::env::var("PYLON_TEST_RELAY_URL").ok()?;
    let secret = std::env::var("PYLON_TEST_RELAY_SECRET").ok()?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    // The clock can repeat across parallel tests: the counter keeps each
    // test on its own DO.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(Relay {
        url: url.trim_end_matches('/').to_string(),
        secret,
        app: format!("order-test-{nanos:x}-{n}"),
    })
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn field(name: &str) -> ManifestField {
    ManifestField {
        name: name.into(),
        field_type: "string".into(),
        ..Default::default()
    }
}

/// A manifest the relay can filter. `version` changes its digest.
fn manifest(app: &str, version: &str) -> String {
    let manifest = AppManifest {
        manifest_version: 1,
        name: "ordertest".into(),
        version: version.into(),
        entities: vec![ManifestEntity {
            name: "Note".into(),
            fields: vec![field("title"), field("ownerId")],
            ..Default::default()
        }],
        policies: vec![ManifestPolicy {
            name: "own-notes".into(),
            entity: Some("Note".into()),
            allow_read: Some("auth.userId != null && data.ownerId == auth.userId".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    serde_json::json!({ "app": app, "manifest": manifest }).to_string()
}

impl Relay {
    fn post(&self, path: &str, body: &str) -> u16 {
        let ts = now_secs();
        let sig = pylon_auth::trusted_mint::sign(&self.secret, ts, body.as_bytes());
        let result = ureq::post(&format!("{}/sync/{path}?app={}", self.url, self.app))
            .set("Content-Type", "application/json")
            .set("X-Pylon-Relay-Timestamp", &ts.to_string())
            .set("X-Pylon-Relay-Signature", &sig)
            .send_string(body);
        match result {
            Ok(resp) => resp.status(),
            Err(ureq::Error::Status(code, _)) => code,
            Err(e) => panic!("relay {path}: {e}"),
        }
    }

    fn send_manifest(&self, version: &str) -> String {
        let body = manifest(&self.app, version);
        assert_eq!(self.post("manifest", &body), 200);
        pylon_auth::relay_blob::manifest_digest(&body)
    }

    fn push(&self, digest: &str, seqs: &[u64]) -> u16 {
        self.push_from(digest, seqs, 0, None)
    }

    /// A push from a server that dropped every number up to `head`, with
    /// change-log epoch `epoch`.
    fn push_from(&self, digest: &str, seqs: &[u64], head: u64, epoch: Option<&str>) -> u16 {
        self.push_run(digest, seqs, head, epoch, None)
    }

    /// Take a run number for `epoch`.
    fn claim_run(&self, epoch: &str) -> u64 {
        let body = serde_json::json!({ "app": self.app, "log_epoch": epoch }).to_string();
        let ts = now_secs();
        let sig = pylon_auth::trusted_mint::sign(&self.secret, ts, body.as_bytes());
        let resp = ureq::post(&format!("{}/sync/run?app={}", self.url, self.app))
            .set("Content-Type", "application/json")
            .set("X-Pylon-Relay-Timestamp", &ts.to_string())
            .set("X-Pylon-Relay-Signature", &sig)
            .send_string(&body)
            .expect("run number");
        let value: serde_json::Value = serde_json::from_str(&resp.into_string().unwrap()).unwrap();
        value["run"].as_u64().expect("a run number")
    }

    fn push_run(
        &self,
        digest: &str,
        seqs: &[u64],
        head: u64,
        epoch: Option<&str>,
        run: Option<u64>,
    ) -> u16 {
        let events: Vec<_> = seqs
            .iter()
            .map(|seq| {
                serde_json::json!({
                    "seq": seq, "entity": "Note", "row_id": format!("n{seq}"),
                    "kind": "insert",
                    "data": { "id": format!("n{seq}"), "title": "t", "ownerId": "u1" },
                    "timestamp": "2026-01-01T00:00:00Z",
                })
            })
            .collect();
        let body = serde_json::json!({
            "app": self.app, "manifest_digest": digest, "events": events,
            "head": head, "log_epoch": epoch, "run": run,
        })
        .to_string();
        self.post("push", &body)
    }

    fn connect(&self) -> Client {
        self.connect_since(None)
    }

    /// Connect with a cursor: the relay replays its ring after it.
    fn connect_since(&self, since: Option<u64>) -> Client {
        self.dial("u1", now_ms(), since).expect("relay socket")
    }

    /// Connect with a blob of `user` issued at `issued_ms`. `Err` is the
    /// status the relay refused the socket with.
    fn dial(&self, user: &str, issued_ms: u64, since: Option<u64>) -> Result<Client, u16> {
        let blob = pylon_auth::relay_blob::mint(
            &self.secret,
            &self.app,
            &AuthContext::authenticated(user.into()),
            issued_ms,
            now_secs() + 600,
        )
        .unwrap();
        let mut ws_url = format!(
            "{}/sync/ws?app={}",
            self.url.replacen("http", "ws", 1),
            self.app
        );
        if let Some(since) = since {
            ws_url.push_str(&format!("&since={since}"));
        }
        let mut request = ws_url.into_client_request().unwrap();
        request.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            format!("bearer.{blob}").parse().unwrap(),
        );
        let (ws, _) = match tungstenite::connect(request) {
            Ok(connected) => connected,
            Err(tungstenite::Error::Http(resp)) => return Err(resp.status().as_u16()),
            Err(e) => panic!("relay socket: {e}"),
        };
        if let MaybeTlsStream::Plain(stream) = ws.get_ref() {
            stream
                .set_read_timeout(Some(Duration::from_millis(100)))
                .unwrap();
        }
        Ok(Client { ws })
    }
}

struct Client {
    ws: WebSocket<MaybeTlsStream<TcpStream>>,
}

/// What a client read in a window.
#[derive(Debug, Default)]
struct Read {
    ready: Vec<serde_json::Value>,
    seqs: Vec<u64>,
    close: Option<u16>,
}

impl Client {
    /// Read until the `sync-ready` frame (at most 5 seconds).
    fn ready(&mut self) -> Read {
        let end = Instant::now() + Duration::from_secs(5);
        let mut read = Read::default();
        while Instant::now() < end && read.ready.is_empty() && read.close.is_none() {
            let more = self.read_until(end, true);
            read.ready.extend(more.ready);
            read.seqs.extend(more.seqs);
            read.close = more.close;
        }
        read
    }

    /// Read for `window`, or until the socket closes.
    fn read_for(&mut self, window: Duration) -> Read {
        self.read_until(Instant::now() + window, false)
    }

    /// Read frames until `end`, or until the socket closes. `one`: stop
    /// after the first text frame.
    fn read_until(&mut self, end: Instant, one: bool) -> Read {
        let mut read = Read::default();
        while Instant::now() < end {
            match self.ws.read() {
                Ok(Message::Text(text)) => {
                    let v: serde_json::Value = serde_json::from_str(text.as_str()).unwrap();
                    if v.get("type").and_then(|t| t.as_str()) == Some("sync-ready") {
                        read.ready.push(v);
                    } else if let Some(seq) = v.get("seq").and_then(|s| s.as_u64()) {
                        read.seqs.push(seq);
                    }
                    if one {
                        return read;
                    }
                }
                Ok(Message::Close(frame)) => {
                    read.close = Some(frame.map(|f| u16::from(f.code)).unwrap_or(0));
                    return read;
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    read.close.get_or_insert(0);
                    return read;
                }
                Err(e) => panic!("relay socket: {e}"),
            }
        }
        read
    }
}

fn ordered(read: &Read) -> bool {
    read.ready
        .first()
        .and_then(|r| r.get("ordered"))
        .and_then(|o| o.as_u64())
        == Some(1)
}

const SHORT: Duration = Duration::from_millis(400);
/// Past the relay's one-second grace.
const PAST_GRACE: Duration = Duration::from_millis(2_500);
const RESYNC: u16 = 4410;
/// How long to wait for a close the relay sends at once. A read ends at
/// the close.
const CLOSE_WAIT: Duration = Duration::from_millis(2_000);
/// How long to read a new connection's replay.
const REPLAY_WAIT: Duration = Duration::from_millis(1_500);

#[test]
fn the_relay_delivers_in_number_order_and_ends_connections_on_a_lost_number() {
    let Some(relay) = relay() else {
        eprintln!("PYLON_TEST_RELAY_URL / PYLON_TEST_RELAY_SECRET not set; skipping");
        return;
    };
    let digest = relay.send_manifest("1");

    // A new relay keeps no order yet; the first batch starts it and ends
    // the connections opened before it.
    let mut early = relay.connect();
    let r = early.ready();
    assert!(!ordered(&r), "{r:?}");
    assert_eq!(relay.push(&digest, &[1]), 200);
    let r = early.read_for(CLOSE_WAIT);
    assert_eq!(r.close, Some(RESYNC), "{r:?}");

    // Two servers interleaved: 3 before 2.
    let mut client = relay.connect();
    let r = client.ready();
    assert!(ordered(&r), "{r:?}");
    assert_eq!(relay.push(&digest, &[3]), 200);
    assert_eq!(
        client.read_for(SHORT).seqs,
        Vec::<u64>::new(),
        "3 waits for 2"
    );
    assert_eq!(relay.push(&digest, &[2]), 200);
    assert_eq!(relay.push(&digest, &[4]), 200);
    assert_eq!(client.read_for(SHORT).seqs, vec![2, 3, 4]);

    // 5 never arrives: 6 is not delivered, and the connection ends once
    // the grace is over, with no further push.
    assert_eq!(relay.push(&digest, &[6]), 200);
    let r = client.read_for(PAST_GRACE);
    assert!(r.seqs.is_empty(), "{r:?}");
    assert_eq!(r.close, Some(RESYNC), "{r:?}");

    // The next connection gets what comes after the dropped numbers; the
    // late 5 is not delivered.
    let mut client = relay.connect();
    assert!(ordered(&client.ready()));
    assert_eq!(relay.push(&digest, &[5]), 200);
    assert_eq!(relay.push(&digest, &[7]), 200);
    assert_eq!(client.read_for(SHORT).seqs, vec![7]);

    // New read rules with 9 held behind a missing 8: the connection ends,
    // and 9, sent under the old rules, never reaches a client.
    assert_eq!(relay.push(&digest, &[9]), 200);
    let new_digest = relay.send_manifest("2");
    let r = client.read_for(CLOSE_WAIT);
    assert!(r.seqs.is_empty(), "{r:?}");
    assert_eq!(r.close, Some(RESYNC), "{r:?}");
    assert_eq!(relay.push(&digest, &[8]), 409, "the old rules are refused");
    let mut client = relay.connect();
    let r = client.ready();
    assert!(!ordered(&r), "the order restarts with the next batch");
    assert_eq!(relay.push(&new_digest, &[10]), 200);
    let r = client.read_for(CLOSE_WAIT);
    assert_eq!(r.close, Some(RESYNC), "{r:?}");
    let mut client = relay.connect();
    assert!(ordered(&client.ready()));
    assert_eq!(relay.push(&new_digest, &[11]), 200);
    assert_eq!(client.read_for(SHORT).seqs, vec![11]);
}

/// A server reports numbers it dropped, with no later change to show the
/// gap: the connection ends after the grace. Numbers that arrive within
/// the grace are delivered.
#[test]
fn the_relay_ends_connections_on_numbers_a_server_reports_dropped() {
    let Some(relay) = relay() else {
        eprintln!("PYLON_TEST_RELAY_URL / PYLON_TEST_RELAY_SECRET not set; skipping");
        return;
    };
    let digest = relay.send_manifest("1");
    assert_eq!(relay.push(&digest, &[1]), 200);
    let mut client = relay.connect();
    assert!(ordered(&client.ready()));

    // 2 and 3 were dropped on the server.
    assert_eq!(relay.push_from(&digest, &[], 3, None), 200);
    let r = client.read_for(PAST_GRACE);
    assert!(r.seqs.is_empty(), "{r:?}");
    assert_eq!(r.close, Some(RESYNC), "{r:?}");

    // Reported, then sent within the grace: delivered, the connection stays.
    let mut client = relay.connect();
    assert!(ordered(&client.ready()));
    assert_eq!(relay.push_from(&digest, &[], 5, None), 200);
    assert_eq!(relay.push(&digest, &[4, 5]), 200);
    let r = client.read_for(PAST_GRACE);
    assert_eq!(r.seqs, vec![4, 5], "{r:?}");
    assert_eq!(r.close, None, "{r:?}");
}

/// A server whose change log restarted its numbers (an in-memory log):
/// the relay ends the connections and delivers the new numbers.
#[test]
fn the_relay_restarts_the_order_when_the_change_log_restarts() {
    let Some(relay) = relay() else {
        eprintln!("PYLON_TEST_RELAY_URL / PYLON_TEST_RELAY_SECRET not set; skipping");
        return;
    };
    let digest = relay.send_manifest("1");
    assert_eq!(relay.push_from(&digest, &[1, 2, 3], 0, Some("boot-a")), 200);
    let mut client = relay.connect();
    assert!(ordered(&client.ready()));
    assert_eq!(relay.push_from(&digest, &[4], 0, Some("boot-a")), 200);
    assert_eq!(client.read_for(SHORT).seqs, vec![4]);

    assert_eq!(relay.push_from(&digest, &[1], 0, Some("boot-b")), 200);
    let r = client.read_for(CLOSE_WAIT);
    assert_eq!(r.close, Some(RESYNC), "{r:?}");
    let mut client = relay.connect();
    assert!(ordered(&client.ready()));
    assert_eq!(relay.push_from(&digest, &[2], 0, Some("boot-b")), 200);
    assert_eq!(client.read_for(SHORT).seqs, vec![2]);
}

/// A stopped server's last batch arrives after the new run started: it is
/// refused, and the new run's order stays.
#[test]
fn the_relay_refuses_a_replaced_change_log_epoch() {
    let Some(relay) = relay() else {
        eprintln!("PYLON_TEST_RELAY_URL / PYLON_TEST_RELAY_SECRET not set; skipping");
        return;
    };
    let digest = relay.send_manifest("1");
    assert_eq!(relay.push_from(&digest, &[1, 2], 0, Some("boot-a")), 200);
    assert_eq!(relay.push_from(&digest, &[1], 0, Some("boot-b")), 200);
    let mut client = relay.connect();
    assert!(ordered(&client.ready()));
    assert_eq!(relay.push_from(&digest, &[3], 0, Some("boot-a")), 410);
    assert_eq!(relay.push_from(&digest, &[2], 0, Some("boot-b")), 200);
    let r = client.read_for(SHORT);
    assert_eq!(r.seqs, vec![2], "{r:?}");
    assert_eq!(r.close, None, "{r:?}");
}

/// A new run that has written nothing yet still clears the old run's
/// events: a client from 0 is not sent them.
#[test]
fn a_new_epoch_with_no_changes_clears_the_old_events() {
    let Some(relay) = relay() else {
        eprintln!("PYLON_TEST_RELAY_URL / PYLON_TEST_RELAY_SECRET not set; skipping");
        return;
    };
    let digest = relay.send_manifest("1");
    assert_eq!(relay.push_from(&digest, &[1, 2, 3], 0, Some("boot-a")), 200);
    // Without the new run, a client from 0 gets the old events.
    let mut client = relay.connect_since(Some(0));
    assert_eq!(client.read_for(REPLAY_WAIT).seqs, vec![1, 2, 3]);
    assert_eq!(relay.push_from(&digest, &[], 0, Some("boot-b")), 200);
    let mut client = relay.connect_since(Some(0));
    let r = client.read_for(REPLAY_WAIT);
    assert!(r.seqs.is_empty(), "{r:?}");
}

/// A clock moved back at boot gives the new run an epoch that sorts
/// before the old one. The new run is still accepted.
#[test]
fn a_new_run_with_an_earlier_boot_time_is_accepted() {
    let Some(relay) = relay() else {
        eprintln!("PYLON_TEST_RELAY_URL / PYLON_TEST_RELAY_SECRET not set; skipping");
        return;
    };
    let digest = relay.send_manifest("1");
    assert_eq!(
        relay.push_from(&digest, &[1], 0, Some("ep_0000000000000200_1")),
        200
    );
    assert_eq!(
        relay.push_from(&digest, &[1], 0, Some("ep_0000000000000100_1")),
        200
    );
    let mut client = relay.connect();
    assert!(ordered(&client.ready()));
    assert_eq!(
        relay.push_from(&digest, &[2], 0, Some("ep_0000000000000100_1")),
        200
    );
    assert_eq!(client.read_for(SHORT).seqs, vec![2]);
}

/// A retired run with an old manifest gets 410, not the 409 that would
/// make its server send its manifest again.
#[test]
fn a_retired_run_is_refused_before_the_manifest_check() {
    let Some(relay) = relay() else {
        eprintln!("PYLON_TEST_RELAY_URL / PYLON_TEST_RELAY_SECRET not set; skipping");
        return;
    };
    let old_digest = relay.send_manifest("1");
    assert_eq!(relay.push_from(&old_digest, &[1], 0, Some("boot-a")), 200);
    let digest = relay.send_manifest("2");
    assert_eq!(relay.push_from(&digest, &[1], 0, Some("boot-b")), 200);
    assert_eq!(relay.push_from(&old_digest, &[2], 0, Some("boot-a")), 410);
}

/// A restart: run A's first push is delayed past run B's start. The DO
/// refuses it, and B keeps delivering.
#[test]
fn a_late_push_from_the_previous_run_is_refused() {
    let Some(relay) = relay() else {
        eprintln!("PYLON_TEST_RELAY_URL / PYLON_TEST_RELAY_SECRET not set; skipping");
        return;
    };
    let digest = relay.send_manifest("1");
    let a = relay.claim_run("boot-a");
    let b = relay.claim_run("boot-b");
    assert!(b > a, "run numbers increase: {a} then {b}");
    assert_eq!(
        relay.push_run(&digest, &[1], 0, Some("boot-b"), Some(b)),
        200
    );
    assert_eq!(
        relay.push_run(&digest, &[1], 0, Some("boot-a"), Some(a)),
        410
    );
    let mut client = relay.connect();
    assert!(ordered(&client.ready()));
    assert_eq!(
        relay.push_run(&digest, &[2], 0, Some("boot-b"), Some(b)),
        200
    );
    assert_eq!(client.read_for(SHORT).seqs, vec![2]);
}

/// Run A's late push lands before run B's first push: A is accepted, then
/// B's push replaces it and A is refused from then on.
#[test]
fn the_next_run_replaces_a_late_push_from_the_previous_one() {
    let Some(relay) = relay() else {
        eprintln!("PYLON_TEST_RELAY_URL / PYLON_TEST_RELAY_SECRET not set; skipping");
        return;
    };
    let digest = relay.send_manifest("1");
    let a = relay.claim_run("boot-a");
    let b = relay.claim_run("boot-b");
    assert_eq!(
        relay.push_run(&digest, &[1], 0, Some("boot-a"), Some(a)),
        200
    );
    assert_eq!(
        relay.push_run(&digest, &[1], 0, Some("boot-b"), Some(b)),
        200
    );
    assert_eq!(
        relay.push_run(&digest, &[2], 0, Some("boot-a"), Some(a)),
        410
    );
}

/// A run number taken by a server that never pushes blocks no one.
#[test]
fn a_run_number_that_never_pushes_blocks_no_one() {
    let Some(relay) = relay() else {
        eprintln!("PYLON_TEST_RELAY_URL / PYLON_TEST_RELAY_SECRET not set; skipping");
        return;
    };
    let digest = relay.send_manifest("1");
    let b = relay.claim_run("boot-b");
    let _late = relay.claim_run("boot-a");
    assert_eq!(
        relay.push_run(&digest, &[1], 0, Some("boot-b"), Some(b)),
        200
    );
    assert_eq!(
        relay.push_run(&digest, &[2], 0, Some("boot-b"), Some(b)),
        200
    );
}

/// When a user's access ends, the relay closes that user's sockets, refuses
/// the blobs issued before, and accepts a new one.
#[test]
fn an_access_end_closes_the_users_sockets_and_refuses_old_blobs() {
    let Some(relay) = relay() else {
        eprintln!("PYLON_TEST_RELAY_URL / PYLON_TEST_RELAY_SECRET not set; skipping");
        return;
    };
    relay.send_manifest("1");
    let before = now_ms();
    let mut one = relay.dial("u1", before, None).ok().unwrap();
    let mut two = relay.dial("u2", before, None).ok().unwrap();
    std::thread::sleep(Duration::from_millis(5));
    let body = serde_json::to_string(&pylon_auth::relay_blob::AccessEnd {
        app: relay.app.clone(),
        users: vec!["u1".into()],
        at_ms: now_ms(),
    })
    .unwrap();
    assert_eq!(relay.post("end", &body), 200);
    assert_eq!(one.read_for(Duration::from_secs(1)).close, Some(4401));
    assert_eq!(two.read_for(Duration::from_millis(500)).close, None);
    assert_eq!(relay.dial("u1", before, None).err(), Some(401));
    assert!(relay.dial("u2", before, None).is_ok());
    std::thread::sleep(Duration::from_millis(5));
    assert!(relay.dial("u1", now_ms(), None).is_ok());
}
