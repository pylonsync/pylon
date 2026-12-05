//! Postgres `LISTEN` / `NOTIFY` transport for [`pylon_cluster::ClusterBus`].
//!
//! Enables zero-extra-infrastructure horizontal scaling on Postgres: replicas
//! share real-time change events, presence relays, CRDT frames, and session
//! updates directly through the Postgres database Pylon already connects to —
//! no Redis or external relay required.
//!
//! ## Wire & Outbox Design
//!
//! Postgres `NOTIFY` has a hard 8,000-byte UTF-8 payload limit:
//! - Payloads `<= 7,500` bytes are shipped inline via `SELECT pg_notify($1, $2)`
//!   (single round-trip, zero table writes).
//! - Larger payloads (wide rows, CRDT snapshots) are inserted into
//!   `_pylon_cluster_outbox` and notified via a compact pointer
//!   `{"__outbox_id": <id>, "instance_id": "<sender>"}` inside a single
//!   transaction. Because Postgres delivers `NOTIFY` only on `COMMIT`, the
//!   outbox row is guaranteed visible before any peer receives the notification.
//! - Self-originated notifications are skipped BEFORE any outbox lookup by
//!   comparing `instance_id` against [`PgBus::instance_id`].
//!
//! ## Connections
//!
//! - **publish**: one dedicated connection behind a mutex with single-retry
//!   auto-reconnect on transient disconnects.
//! - **subscribe**: one dedicated background thread (`pylon-pg-bus-sub`) in
//!   `LISTEN` mode with periodic `SELECT 1` heartbeats and exponential-backoff
//!   reconnect. Never shares the query pool because `LISTEN` is session-scoped.
//! - **best-effort (`try_publish`)**: bounded non-blocking channel (256)
//!   serviced by a lazy background thread that opens a PG connection only on
//!   first `try_publish`, preventing at-most-once shard traffic from stalling
//!   committed change fanout.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use postgres::fallible_iterator::FallibleIterator;
use pylon_cluster::{ClusterBus, Envelope, SubscriberHandler};
use pylon_storage::postgres::live::connect_pg;
use sha2::{Digest, Sha256};
use tracing::{debug, error, info, warn};

/// Default Postgres `LISTEN`/`NOTIFY` channel name.
pub const DEFAULT_PG_CHANNEL: &str = "pylon_cluster_bus";

/// Maximum UTF-8 byte length shipped inline via `pg_notify` (leaves headroom
/// under Postgres's 8,000-byte `NOTIFY` payload limit).
pub const INLINE_NOTIFY_MAX_BYTES: usize = 7_500;

/// Postgres identifier maximum length (NAMEDATALEN - 1).
const MAX_PG_IDENT_BYTES: usize = 63;

/// Bounded buffer for `try_publish` (at-most-once traffic).
const BEST_EFFORT_QUEUE_CAP: usize = 256;

/// Poll slice inside the subscriber loop so shutdown is responsive.
#[cfg(not(test))]
const SUBSCRIBER_POLL_SLICE: Duration = Duration::from_millis(500);
#[cfg(test)]
const SUBSCRIBER_POLL_SLICE: Duration = Duration::from_millis(100);

/// Heartbeat interval on an otherwise-quiet subscriber connection.
#[cfg(not(test))]
const SUBSCRIBER_HEARTBEAT: Duration = Duration::from_secs(15);
#[cfg(test)]
const SUBSCRIBER_HEARTBEAT: Duration = Duration::from_secs(2);

/// Prune expired `_pylon_cluster_outbox` rows every N spillover inserts.
const OUTBOX_PRUNE_EVERY: u64 = 64;

/// Maximum age of `_pylon_cluster_outbox` rows before cleanup.
const OUTBOX_TTL_SQL: &str =
    "DELETE FROM _pylon_cluster_outbox WHERE created_at < NOW() - INTERVAL '10 minutes'";

const CREATE_OUTBOX_TABLE_SQL: &str = "\
CREATE TABLE IF NOT EXISTS _pylon_cluster_outbox (\
    id BIGSERIAL PRIMARY KEY,\
    channel TEXT NOT NULL,\
    instance_id TEXT NOT NULL,\
    payload TEXT NOT NULL,\
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()\
);\
CREATE INDEX IF NOT EXISTS idx_pylon_cluster_outbox_created_at \
    ON _pylon_cluster_outbox (created_at);";

/// Compact `NOTIFY` payload emitted when the serialized [`Envelope`] exceeds
/// [`INLINE_NOTIFY_MAX_BYTES`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct OutboxPointer {
    #[serde(rename = "__outbox_id")]
    outbox_id: i64,
    instance_id: String,
}

/// Decoded inbound `NOTIFY` payload before any outbox lookup.
#[derive(Debug)]
enum DecodedNotification {
    Inline(Envelope),
    Outbox(OutboxPointer),
}

fn decode_notification(raw: &str) -> Result<DecodedNotification, String> {
    if let Ok(ptr) = serde_json::from_str::<OutboxPointer>(raw) {
        if ptr.outbox_id > 0 && !ptr.instance_id.is_empty() {
            return Ok(DecodedNotification::Outbox(ptr));
        }
    }
    let env: Envelope = serde_json::from_str(raw).map_err(|e| format!("bad envelope JSON: {e}"))?;
    Ok(DecodedNotification::Inline(env))
}

/// Derive a safe, deterministic Postgres `LISTEN`/`NOTIFY` identifier from an
/// optional `PYLON_CLUSTER_NAMESPACE`.
///
/// Guarantees:
/// - Contains only `[a-z0-9_]` and starts with an ASCII letter (`p`).
/// - Length is strictly `<= 63` bytes (Postgres `NAMEDATALEN - 1`).
/// - If any character was normalized or truncated (e.g. `app-a` vs `app_a`),
///   appends a deterministic 8-hex SHA-256 suffix of the raw namespace so
///   distinct namespaces never collide onto the same channel.
pub fn derive_channel(namespace: Option<&str>) -> String {
    let Some(raw) = namespace.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEFAULT_PG_CHANNEL.to_string();
    };
    let mut sanitized = String::with_capacity(raw.len());
    let mut modified = false;
    for ch in raw.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' {
            sanitized.push(ch);
        } else if ch.is_ascii_uppercase() {
            sanitized.push(ch.to_ascii_lowercase());
            modified = true;
        } else {
            sanitized.push('_');
            modified = true;
        }
    }

    let base = format!("pylon_cluster_{sanitized}");
    if !modified && base.len() <= MAX_PG_IDENT_BYTES {
        return base;
    }

    let hash = Sha256::digest(raw.as_bytes());
    let suffix = format!(
        "_{:02x}{:02x}{:02x}{:02x}",
        hash[0], hash[1], hash[2], hash[3]
    );
    let max_prefix = MAX_PG_IDENT_BYTES - suffix.len();
    let mut prefix = base;
    if prefix.len() > max_prefix {
        prefix.truncate(max_prefix);
    }
    format!("{prefix}{suffix}")
}

/// Redact `user:password@` credentials from a Postgres URL before logging.
pub fn redact_url_credentials(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let after_scheme = scheme_end + 3;
    let rest = &url[after_scheme..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let Some(at_pos) = authority.rfind('@') else {
        return url.to_string();
    };
    let host_and_tail = &rest[at_pos + 1..];
    format!("{}***@{}", &url[..after_scheme], host_and_tail)
}

fn ensure_outbox_table(client: &mut postgres::Client) -> Result<(), String> {
    client
        .batch_execute(CREATE_OUTBOX_TABLE_SQL)
        .map_err(|e| format!("create _pylon_cluster_outbox: {e}"))
}

fn publish_on_client(
    client: &mut postgres::Client,
    channel: &str,
    envelope: &Envelope,
    spillover_count: &AtomicU64,
) -> Result<(), String> {
    let json =
        serde_json::to_string(envelope).map_err(|e| format!("serialize cluster envelope: {e}"))?;
    if json.len() <= INLINE_NOTIFY_MAX_BYTES {
        client
            .execute("SELECT pg_notify($1, $2)", &[&channel, &json])
            .map_err(|e| format!("pg_notify inline: {e}"))?;
        return Ok(());
    }

    // Spillover path: insert into `_pylon_cluster_outbox` + notify pointer in
    // ONE transaction so the row is committed and visible the instant peers
    // receive the `NOTIFY`.
    let mut tx = client
        .transaction()
        .map_err(|e| format!("pg_bus outbox begin tx: {e}"))?;
    let row = tx
        .query_one(
            "INSERT INTO _pylon_cluster_outbox (channel, instance_id, payload) \
             VALUES ($1, $2, $3) RETURNING id",
            &[&channel, &envelope.instance_id, &json],
        )
        .map_err(|e| format!("pg_bus outbox insert: {e}"))?;
    let outbox_id: i64 = row.get(0);
    let pointer = serde_json::to_string(&OutboxPointer {
        outbox_id,
        instance_id: envelope.instance_id.clone(),
    })
    .map_err(|e| format!("serialize outbox pointer: {e}"))?;
    tx.execute("SELECT pg_notify($1, $2)", &[&channel, &pointer])
        .map_err(|e| format!("pg_notify outbox pointer: {e}"))?;
    tx.commit()
        .map_err(|e| format!("pg_bus outbox commit: {e}"))?;

    let count = spillover_count.fetch_add(1, Ordering::Relaxed) + 1;
    if count.is_multiple_of(OUTBOX_PRUNE_EVERY) {
        if let Err(e) = client.execute(OUTBOX_TTL_SQL, &[]) {
            debug!("[pg-bus] best-effort outbox prune skipped: {e}");
        }
    }
    Ok(())
}

/// Postgres `LISTEN`/`NOTIFY`-backed [`ClusterBus`].
pub struct PgBus {
    url: String,
    channel: String,
    instance_id: String,
    publish_conn: Mutex<Option<postgres::Client>>,
    spillover_count: Arc<AtomicU64>,
    best_effort_tx: Mutex<Option<SyncSender<Envelope>>>,
    handlers: Arc<Mutex<Vec<SubscriberHandler>>>,
    shutdown: Arc<AtomicBool>,
}

impl PgBus {
    /// Connect to Postgres and start the background `LISTEN` subscriber thread.
    ///
    /// Boot-time failures return `Err` so the caller can fail fast instead of
    /// silently degrading to single-machine mode.
    pub fn connect(url: &str, namespace: Option<&str>) -> Result<Self, String> {
        let channel = derive_channel(namespace);
        let instance_id = pylon_storage::postgres::generate_id();

        // Open and verify the publish connection + ensure `_pylon_cluster_outbox`.
        let mut pub_client = connect_pg(url)?;
        ensure_outbox_table(&mut pub_client)?;

        // Open and verify the initial subscriber connection + `LISTEN` at boot
        // so misconfigured URLs or missing permissions fail fast.
        let mut sub_client = connect_pg(url)?;
        listen_channel(&mut sub_client, &channel)?;

        let handlers: Arc<Mutex<Vec<SubscriberHandler>>> = Arc::new(Mutex::new(Vec::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let spillover_count = Arc::new(AtomicU64::new(0));

        // Spawn subscriber loop.
        {
            let url_owned = url.to_string();
            let channel_owned = channel.clone();
            let instance_owned = instance_id.clone();
            let handlers_ref = Arc::clone(&handlers);
            let shutdown_ref = Arc::clone(&shutdown);
            thread::Builder::new()
                .name("pylon-pg-bus-sub".into())
                .spawn(move || {
                    subscriber_loop(
                        url_owned,
                        channel_owned,
                        instance_owned,
                        Some(sub_client),
                        handlers_ref,
                        shutdown_ref,
                    );
                })
                .map_err(|e| format!("spawn pylon-pg-bus-sub: {e}"))?;
        }

        // Spawn lazy best-effort publisher thread for `try_publish`.
        let (be_tx, be_rx) = mpsc::sync_channel::<Envelope>(BEST_EFFORT_QUEUE_CAP);
        {
            let url_owned = url.to_string();
            let channel_owned = channel.clone();
            let spillover_ref = Arc::clone(&spillover_count);
            let shutdown_ref = Arc::clone(&shutdown);
            thread::Builder::new()
                .name("pylon-pg-bus-be".into())
                .spawn(move || {
                    best_effort_loop(url_owned, channel_owned, be_rx, spillover_ref, shutdown_ref);
                })
                .map_err(|e| format!("spawn pylon-pg-bus-be: {e}"))?;
        }

        info!(
            channel = %channel,
            instance_id = %instance_id,
            url = %redact_url_credentials(url),
            "[pg-bus] Postgres LISTEN/NOTIFY cluster bus connected"
        );

        Ok(Self {
            url: url.to_string(),
            channel,
            instance_id,
            publish_conn: Mutex::new(Some(pub_client)),
            spillover_count,
            best_effort_tx: Mutex::new(Some(be_tx)),
            handlers,
            shutdown,
        })
    }

    pub fn channel(&self) -> &str {
        &self.channel
    }
}

impl Drop for PgBus {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Ok(mut tx) = self.best_effort_tx.lock() {
            *tx = None;
        }
    }
}

impl ClusterBus for PgBus {
    fn publish(&self, envelope: &Envelope) {
        let mut guard = self.publish_conn.lock().unwrap_or_else(|e| e.into_inner());

        if let Some(client) = guard.as_mut() {
            if publish_on_client(client, &self.channel, envelope, &self.spillover_count).is_ok() {
                return;
            }
            // Connection dropped or timed out — discard and retry once on a fresh client.
            *guard = None;
        }

        match connect_pg(&self.url) {
            Ok(mut fresh) => {
                if let Err(e) = ensure_outbox_table(&mut fresh) {
                    warn!("[pg-bus] reconnect outbox check failed: {e}");
                }
                if let Err(e) =
                    publish_on_client(&mut fresh, &self.channel, envelope, &self.spillover_count)
                {
                    warn!("[pg-bus] publish failed after reconnect: {e}");
                } else {
                    *guard = Some(fresh);
                }
            }
            Err(e) => {
                warn!(
                    url = %redact_url_credentials(&self.url),
                    error = %e,
                    "[pg-bus] publish reconnect failed; dropping envelope"
                );
            }
        }
    }

    fn try_publish(&self, envelope: &Envelope) -> bool {
        let guard = match self.best_effort_tx.try_lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        let Some(tx) = guard.as_ref() else {
            return false;
        };
        match tx.try_send(envelope.clone()) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => false,
        }
    }

    fn subscribe(&self, handler: SubscriberHandler) {
        self.handlers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(handler);
    }

    fn instance_id(&self) -> &str {
        &self.instance_id
    }
}

fn listen_channel(client: &mut postgres::Client, channel: &str) -> Result<(), String> {
    // `derive_channel` guarantees `[a-z0-9_]+` <= 63 bytes; double-quoting adds
    // defense-in-depth against any reserved word or future caller change.
    let quoted = format!("\"{}\"", channel.replace('"', "\"\""));
    client
        .batch_execute(&format!("LISTEN {quoted}"))
        .map_err(|e| format!("LISTEN {channel}: {e}"))
}

fn dispatch_envelope(handlers: &Arc<Mutex<Vec<SubscriberHandler>>>, env: Envelope) {
    let snapshot: Vec<SubscriberHandler> =
        handlers.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for handler in snapshot {
        if let Err(panic_err) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handler(env.clone());
        })) {
            error!("[pg-bus] subscriber handler panicked: {panic_err:?}");
        }
    }
}

fn subscriber_loop(
    url: String,
    channel: String,
    instance_id: String,
    mut client: Option<postgres::Client>,
    handlers: Arc<Mutex<Vec<SubscriberHandler>>>,
    shutdown: Arc<AtomicBool>,
) {
    let mut backoff = Duration::from_millis(200);
    let max_backoff = Duration::from_secs(5);
    let mut last_heartbeat = Instant::now();

    while !shutdown.load(Ordering::Acquire) {
        let active = match client.as_mut() {
            Some(c) => c,
            None => match connect_pg(&url).and_then(|mut c| {
                listen_channel(&mut c, &channel)?;
                Ok(c)
            }) {
                Ok(c) => {
                    info!(channel = %channel, "[pg-bus] subscriber reconnected");
                    backoff = Duration::from_millis(200);
                    last_heartbeat = Instant::now();
                    client = Some(c);
                    client.as_mut().unwrap()
                }
                Err(e) => {
                    warn!(
                        channel = %channel,
                        url = %redact_url_credentials(&url),
                        error = %e,
                        retry_ms = backoff.as_millis() as u64,
                        "[pg-bus] subscriber reconnect failed"
                    );
                    sleep_interruptible(backoff, &shutdown);
                    backoff = (backoff * 2).min(max_backoff);
                    continue;
                }
            },
        };

        // Wait up to `SUBSCRIBER_POLL_SLICE` for the first notification, then
        // non-blockingly drain any additional buffered notifications (up to
        // 128) so single events are dispatched immediately without waiting a
        // second poll slice.
        let mut received: Vec<String> = Vec::new();
        let mut conn_broken = false;
        let first_poll = {
            let mut notifs = active.notifications();
            let res = notifs.timeout_iter(SUBSCRIBER_POLL_SLICE).next();
            res
        };
        match first_poll {
            Ok(Some(first)) => {
                if first.channel() == channel {
                    received.push(first.payload().to_string());
                }
                let mut notifs = active.notifications();
                let mut buffered = notifs.iter();
                while received.len() < 128 {
                    match buffered.next() {
                        Ok(Some(notif)) => {
                            if notif.channel() == channel {
                                received.push(notif.payload().to_string());
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            warn!(channel = %channel, error = %e, "[pg-bus] subscriber drain error; reconnecting");
                            conn_broken = true;
                            break;
                        }
                    }
                }
            }
            Ok(None) => {} // poll slice timed out cleanly
            Err(e) => {
                warn!(channel = %channel, error = %e, "[pg-bus] subscriber read error; reconnecting");
                conn_broken = true;
            }
        }

        if conn_broken {
            client = None;
            continue;
        }

        if !received.is_empty() {
            last_heartbeat = Instant::now();
            for raw in received {
                match decode_notification(&raw) {
                    Ok(DecodedNotification::Inline(env)) => {
                        if env.instance_id == instance_id {
                            continue;
                        }
                        dispatch_envelope(&handlers, env);
                    }
                    Ok(DecodedNotification::Outbox(ptr)) => {
                        // Self-event skip BEFORE querying `_pylon_cluster_outbox`.
                        if ptr.instance_id == instance_id {
                            continue;
                        }
                        match active.query_opt(
                            "SELECT payload FROM _pylon_cluster_outbox WHERE id = $1 AND channel = $2",
                            &[&ptr.outbox_id, &channel],
                        ) {
                            Ok(Some(row)) => {
                                let payload: String = row.get(0);
                                match serde_json::from_str::<Envelope>(&payload) {
                                    Ok(env) if env.instance_id != instance_id => {
                                        dispatch_envelope(&handlers, env);
                                    }
                                    Ok(_) => {}
                                    Err(e) => {
                                        warn!(
                                            outbox_id = ptr.outbox_id,
                                            error = %e,
                                            "[pg-bus] malformed outbox envelope JSON"
                                        );
                                    }
                                }
                            }
                            Ok(None) => {
                                debug!(
                                    outbox_id = ptr.outbox_id,
                                    "[pg-bus] outbox row already pruned before delivery"
                                );
                            }
                            Err(e) => {
                                warn!(
                                    outbox_id = ptr.outbox_id,
                                    error = %e,
                                    "[pg-bus] failed to load outbox payload; reconnecting"
                                );
                                client = None;
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        warn!(error = %e, "[pg-bus] skipping malformed notification payload");
                    }
                }
            }
        } else if last_heartbeat.elapsed() >= SUBSCRIBER_HEARTBEAT {
            if let Err(e) = active.simple_query("SELECT 1") {
                warn!(channel = %channel, error = %e, "[pg-bus] subscriber heartbeat failed; reconnecting");
                client = None;
            } else {
                last_heartbeat = Instant::now();
            }
        }
    }
}

fn best_effort_loop(
    url: String,
    channel: String,
    rx: mpsc::Receiver<Envelope>,
    spillover_count: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
) {
    let mut client: Option<postgres::Client> = None;
    while !shutdown.load(Ordering::Acquire) {
        let Ok(env) = rx.recv() else {
            break;
        };
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        if client.is_none() {
            match connect_pg(&url) {
                Ok(mut c) => {
                    let _ = ensure_outbox_table(&mut c);
                    client = Some(c);
                }
                Err(e) => {
                    debug!("[pg-bus] best-effort connect failed; dropping envelope: {e}");
                    continue;
                }
            }
        }
        if let Some(c) = client.as_mut() {
            if let Err(e) = publish_on_client(c, &channel, &env, &spillover_count) {
                debug!("[pg-bus] best-effort publish failed; resetting conn: {e}");
                client = None;
            }
        }
    }
}

fn sleep_interruptible(total: Duration, shutdown: &AtomicBool) {
    let deadline = Instant::now() + total;
    while Instant::now() < deadline && !shutdown.load(Ordering::Acquire) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_channel_handles_default_valid_sanitized_and_long_namespaces() {
        assert_eq!(derive_channel(None), DEFAULT_PG_CHANNEL);
        assert_eq!(derive_channel(Some("")), DEFAULT_PG_CHANNEL);
        assert_eq!(derive_channel(Some("   ")), DEFAULT_PG_CHANNEL);

        // Clean lowercase identifier passes through cleanly.
        assert_eq!(derive_channel(Some("prod_us")), "pylon_cluster_prod_us");

        // Normalized names get a deterministic hash suffix so distinct
        // namespaces (`app-a` vs `app_a`) never collide.
        let dash = derive_channel(Some("app-a"));
        let under = derive_channel(Some("app_a"));
        assert_ne!(dash, under);
        assert!(dash.len() <= MAX_PG_IDENT_BYTES);
        assert!(dash
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'));
        // Deterministic across calls.
        assert_eq!(dash, derive_channel(Some("app-a")));

        // Very long namespace is truncated within Postgres's 63-byte limit and
        // preserves uniqueness via hash suffix.
        let long_a = format!("tenant_{}_a", "x".repeat(80));
        let long_b = format!("tenant_{}_b", "x".repeat(80));
        let ch_a = derive_channel(Some(&long_a));
        let ch_b = derive_channel(Some(&long_b));
        assert!(ch_a.len() <= MAX_PG_IDENT_BYTES);
        assert!(ch_b.len() <= MAX_PG_IDENT_BYTES);
        assert_ne!(ch_a, ch_b);
    }

    #[test]
    fn redact_url_credentials_masks_userinfo_and_preserves_host_and_db() {
        assert_eq!(
            redact_url_credentials("postgres://admin:s3cr3t@db.internal:5432/app?sslmode=require"),
            "postgres://***@db.internal:5432/app?sslmode=require"
        );
        assert_eq!(
            redact_url_credentials("postgresql://user:p@ss@host/db"),
            "postgresql://***@host/db"
        );
        assert_eq!(
            redact_url_credentials("postgres://localhost:5432/pylon"),
            "postgres://localhost:5432/pylon"
        );
    }

    #[test]
    fn decode_notification_distinguishes_inline_envelopes_from_outbox_pointers() {
        let env = Envelope::presence("inst-1", serde_json::json!({"user": "u1"}));
        let inline_json = serde_json::to_string(&env).unwrap();
        match decode_notification(&inline_json).unwrap() {
            DecodedNotification::Inline(decoded) => {
                assert_eq!(decoded.instance_id, "inst-1");
                assert_eq!(decoded.kind, "presence");
            }
            DecodedNotification::Outbox(_) => panic!("expected inline envelope"),
        }

        let ptr = serde_json::to_string(&OutboxPointer {
            outbox_id: 42,
            instance_id: "inst-2".into(),
        })
        .unwrap();
        match decode_notification(&ptr).unwrap() {
            DecodedNotification::Outbox(decoded) => {
                assert_eq!(decoded.outbox_id, 42);
                assert_eq!(decoded.instance_id, "inst-2");
            }
            DecodedNotification::Inline(_) => panic!("expected outbox pointer"),
        }

        assert!(decode_notification("not json").is_err());
    }

    /// Live Postgres integration test covering BOTH inline `NOTIFY` and
    /// > 7,500-byte `_pylon_cluster_outbox` spillover + self-event filtering.
    /// Run with `PYLON_TEST_PG_URL=postgres://... cargo test -p pylon-runtime pg_bus -- --ignored`.
    #[test]
    #[ignore]
    fn live_pg_bus_delivers_inline_and_outbox_envelopes_and_skips_self() {
        let url = std::env::var("PYLON_TEST_PG_URL")
            .expect("set PYLON_TEST_PG_URL to run live pg_bus test");
        let ns = format!("test_{}", pylon_storage::postgres::generate_id());
        let bus_a = PgBus::connect(&url, Some(&ns)).expect("bus_a connect");
        let bus_b = PgBus::connect(&url, Some(&ns)).expect("bus_b connect");

        let received_a: Arc<Mutex<Vec<Envelope>>> = Arc::new(Mutex::new(Vec::new()));
        let received_b: Arc<Mutex<Vec<Envelope>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let ra = Arc::clone(&received_a);
            bus_a.subscribe(Arc::new(move |e| ra.lock().unwrap().push(e)));
            let rb = Arc::clone(&received_b);
            bus_b.subscribe(Arc::new(move |e| rb.lock().unwrap().push(e)));
        }

        // 1. Small inline envelope.
        let small = Envelope::presence(bus_a.instance_id(), serde_json::json!({"msg": "hi"}));
        bus_a.publish(&small);

        // 2. Large (> 7,500 bytes) spillover envelope through `_pylon_cluster_outbox`.
        let big_body = "x".repeat(INLINE_NOTIFY_MAX_BYTES + 2_000);
        let large = Envelope::presence(bus_a.instance_id(), serde_json::json!({"blob": big_body}));
        bus_a.publish(&large);

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if received_b.lock().unwrap().len() >= 2 {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }

        let got_b = received_b.lock().unwrap();
        assert_eq!(
            got_b.len(),
            2,
            "bus_b must receive both inline and outbox envelopes"
        );
        assert_eq!(got_b[0].payload["msg"], "hi");
        assert_eq!(got_b[1].payload["blob"], big_body);
        assert!(
            received_a.lock().unwrap().is_empty(),
            "bus_a must filter out its own self-originated notifications"
        );
    }
}
