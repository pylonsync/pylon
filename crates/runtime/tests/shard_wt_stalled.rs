//! A WebTransport client that stops reading its stream loses its session.
//! QUIC keep-alives still flow, so the idle timeout does not end it.
//!
//! Its own test binary: one WebTransport server per process.

use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_auth::SessionStore;
use pylon_realtime::{DynShardRegistry, Shard, ShardConfig, ShardRegistry, SimState, SubscriberId};
use pylon_runtime::shard_wt::{self, WebTransportConfig};
use wtransport::tls::Sha256Digest;
use wtransport::{ClientConfig, Endpoint};

struct Zone;

impl SimState for Zone {
    type Input = i64;
    type Snapshot = String;
    type Error = String;

    fn apply_input(&mut self, _: &SubscriberId, _: i64, _: Instant) -> Result<(), String> {
        Ok(())
    }
    fn tick(&mut self, _: Duration) {}
    fn snapshot(&self) -> String {
        "x".repeat(400 * 1024)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_stops_reading_is_closed() {
    let registry: Arc<ShardRegistry<Zone>> = Arc::new(ShardRegistry::new());
    registry.insert(Shard::new(
        "zone",
        Zone,
        ShardConfig {
            tick_rate_hz: 20,
            slow_subscriber_timeout: Duration::from_secs(1),
            outbound_queue_frames: 8,
            idle_ticks_before_shutdown: 0,
            ..Default::default()
        },
    ));
    let sessions = Arc::new(SessionStore::new());
    let port = std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("https://127.0.0.1:{port}/shard");
    let dyn_registry: Arc<dyn DynShardRegistry> = registry.clone();
    shard_wt::start(
        WebTransportConfig {
            port,
            bind: Some("127.0.0.1".into()),
            url: url.clone(),
        },
        dyn_registry,
        pylon_runtime::request_auth::AuthResolver::from_sessions(Arc::clone(&sessions)),
    )
    .expect("WebTransport starts");
    let (_, hashes) = shard_wt::endpoint_info().unwrap();
    let config = ClientConfig::builder()
        .with_bind_default()
        .with_server_certificate_hashes(hashes.iter().map(|h| Sha256Digest::new(*h)))
        .build();
    let conn = Endpoint::client(config)
        .unwrap()
        .connect(&url)
        .await
        .expect("a WebTransport session");
    let token = sessions.create("slow".to_string()).token;
    // The receiving half stays open and unread.
    let (mut send, _recv) = conn.open_bi().await.unwrap().await.unwrap();
    let hello = serde_json::json!({ "shard": "zone", "sid": "slow", "token": token }).to_string();
    send.write_all(&(hello.len() as u32).to_be_bytes())
        .await
        .unwrap();
    send.write_all(hello.as_bytes()).await.unwrap();

    tokio::time::timeout(Duration::from_secs(10), conn.closed())
        .await
        .expect("the server closes a session whose client stopped reading");
}
