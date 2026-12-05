//! Postgres `LISTEN` / `NOTIFY` transport for [`pylon_cluster::ClusterBus`].
//!
//! Enables zero-extra-infrastructure horizontal scaling on Postgres: replicas
//! share real-time change events, presence relays, CRDT frames, and session
//! updates directly through the Postgres database Pylon already connects to —
//! no Redis or external relay required.
//!
//! ## Session-Affine Endpoint Requirement
//!
//! Postgres `LISTEN` subscriptions and session-level `SET` statements require
//! a **session-affine** PostgreSQL connection (a direct Postgres endpoint or
//! PgBouncer in *session* pooling mode). Transaction-mode poolers (such as
//! PgBouncer in transaction pooling mode) do not preserve `LISTEN` across
//! transactions and can silently drop fanout even when `NOTIFY` succeeds.
//! When `DATABASE_URL` points at a transaction pooler, do **not** use the
//! `PYLON_CLUSTER_BUS=postgres` shorthand — instead set
//! `PYLON_CLUSTER_BUS=postgres://...` to a direct or session-pooled URL.
//!
//! ## Wire & Outbox Design
//!
//! Every published [`Envelope`] is stored in `_pylon_cluster_outbox` and
//! signaled via a compact opaque pointer on `NOTIFY`:
//! `{"__outbox_id": <id>, "instance_id": "<sender>"}` inside a single
//! transaction:
//! - **Confidentiality (CWE-200)**: Postgres `NOTIFY` payloads are visible to
//!   any role connected to the same database, so raw row/session payloads are
//!   never placed on `pg_notify`. `_pylon_cluster_outbox` revokes `PUBLIC`
//!   privileges so only authorized bus roles can insert or read payloads.
//! - **Integrity & Replay Protection (CWE-345)**: Subscribers never dispatch
//!   raw `NOTIFY` JSON; every pointer is resolved against `_pylon_cluster_outbox`
//!   matching `(id, channel, namespace)`, filtered by a pre-`LISTEN` high-water
//!   cutoff and bounded seen-ID tracker (`BoundedOutboxSeen`) so non-peer DB
//!   logins cannot forge or replay cluster events.
//! - **Ordering & Idempotency**: Both small and large (> 8 KB) envelopes travel
//!   through the same ordered outbox queue so sequence order is strictly
//!   preserved. Each publish allocates a random 128-bit `publish_id` once
//!   (`ON CONFLICT (publish_id) DO NOTHING`), preventing duplicate peer delivery
//!   when a connection drops after commit before the client reads the reply.
//! - **Cleanup**: Expired outbox rows are pruned on boot and on a time-based
//!   cadence on every healthy subscriber iteration.
//!
//! ## Connections & Timeouts
//!
//! All established connections configure both TCP keepalives (finite dead-peer
//! detection on blackholed sockets) and Postgres `statement_timeout` /
//! `lock_timeout`, and connection setup itself is bounded by a client-enforced
//! wall-clock deadline (`CONNECT_SETUP_TIMEOUT`) so a silent TCP peer cannot
//! stall boot or reconnect indefinitely.

use std::collections::{HashSet, VecDeque};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use postgres::fallible_iterator::FallibleIterator;
use pylon_cluster::{ClusterBus, Envelope, SubscriberHandler};
use pylon_storage::postgres::live::connect_pg_with_keepalives;
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use tracing::{debug, error, info, warn};

/// Default Postgres `LISTEN`/`NOTIFY` channel name.
pub const DEFAULT_PG_CHANNEL: &str = "pylon_cluster_bus";

/// Postgres identifier maximum length (NAMEDATALEN - 1).
const MAX_PG_IDENT_BYTES: usize = 63;

/// Hard client-enforced wall-clock deadline for establishing a bus connection
/// and completing session setup (`PG_SESSION_TIMEOUTS_SQL`, boot DDL, `LISTEN`).
const CONNECT_SETUP_TIMEOUT: Duration = Duration::from_secs(10);

/// Bounded buffer for `publish` handoff to `pylon-pg-bus-pub`.
const PUBLISH_QUEUE_CAP: usize = 512;

/// Hard caller-side deadline for `ClusterBus::publish` so a stalled DB socket
/// cannot indefinitely block request threads (e.g. `WsSseNotifier::notify`).
const PUBLISH_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Bounded buffer for `try_publish` (at-most-once traffic).
const BEST_EFFORT_QUEUE_CAP: usize = 256;

/// Cap on pending outbox pointers retained across subscriber reconnects.
const MAX_PENDING_OUTBOX: usize = 512;

/// Bounded capacity of seen outbox IDs tracked for replay/duplicate defense.
const SEEN_OUTBOX_CAP: usize = 8_192;

/// TCP keepalive settings on established bus connections (dead peer detected
/// in `10s + 3 * 2s = 16s` max instead of the OS default 2-hour timer).
const PG_KEEPALIVE_IDLE: Duration = Duration::from_secs(10);
const PG_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(2);
const PG_KEEPALIVE_RETRIES: u32 = 3;

/// Session-level timeouts applied to every established bus connection.
const PG_SESSION_TIMEOUTS_SQL: &str = "SET statement_timeout = '5000'; SET lock_timeout = '3000';";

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

/// Time-based cleanup cadence for expired `_pylon_cluster_outbox` rows
/// (also triggered once at boot, independent of per-process publish count).
const OUTBOX_PRUNE_INTERVAL: Duration = Duration::from_secs(300);

/// Maximum age of `_pylon_cluster_outbox` rows before cleanup.
const OUTBOX_TTL_SQL: &str =
    "DELETE FROM _pylon_cluster_outbox WHERE created_at < NOW() - INTERVAL '10 minutes'";

/// Transaction-serialized bootstrap DDL for `_pylon_cluster_outbox`.
///
/// Uses `pg_advisory_xact_lock` so concurrent first boots on a fresh database
/// never race on `CREATE TABLE IF NOT EXISTS` catalog entries, and revokes
/// `PUBLIC` access so unprivileged DB logins cannot read or forge bus rows.
const CREATE_OUTBOX_TABLE_SQL: &str = "\
SELECT pg_advisory_xact_lock(hashtext('_pylon_cluster_outbox'));\
CREATE TABLE IF NOT EXISTS _pylon_cluster_outbox (\
    id BIGSERIAL PRIMARY KEY,\
    publish_id TEXT,\
    channel TEXT NOT NULL,\
    namespace TEXT NOT NULL DEFAULT '',\
    instance_id TEXT NOT NULL,\
    payload TEXT NOT NULL,\
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()\
);\
ALTER TABLE _pylon_cluster_outbox ADD COLUMN IF NOT EXISTS publish_id TEXT;\
ALTER TABLE _pylon_cluster_outbox ADD COLUMN IF NOT EXISTS namespace TEXT NOT NULL DEFAULT '';\
CREATE UNIQUE INDEX IF NOT EXISTS idx_pylon_cluster_outbox_publish_id \
    ON _pylon_cluster_outbox (publish_id) WHERE publish_id IS NOT NULL;\
CREATE INDEX IF NOT EXISTS idx_pylon_cluster_outbox_created_at \
    ON _pylon_cluster_outbox (created_at);\
DO $$\
BEGIN\
    REVOKE ALL ON TABLE _pylon_cluster_outbox FROM PUBLIC;\
    REVOKE ALL ON SEQUENCE _pylon_cluster_outbox_id_seq FROM PUBLIC;\
EXCEPTION WHEN insufficient_privilege THEN\
    NULL;\
END $$;";

/// Compact opaque `NOTIFY` pointer emitted for every published envelope.
/// Carries no row or session payload.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct OutboxPointer {
    #[serde(rename = "__outbox_id")]
    outbox_id: i64,
    instance_id: String,
}

fn decode_notification(raw: &str) -> Result<OutboxPointer, String> {
    let ptr: OutboxPointer =
        serde_json::from_str(raw).map_err(|e| format!("bad outbox pointer JSON: {e}"))?;
    if ptr.outbox_id <= 0 || ptr.instance_id.is_empty() {
        return Err("invalid outbox pointer fields".into());
    }
    Ok(ptr)
}

/// Cryptographically random 128-bit hex identifier, safe across concurrent
/// replicas even when two processes boot on the exact same clock tick.
fn random_hex_id() -> String {
    let mut buf = [0u8; 16];
    OsRng.fill_bytes(&mut buf);
    let mut out = String::with_capacity(32);
    for b in buf {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Normalize an optional namespace for exact storage/matching in
/// `_pylon_cluster_outbox`.
fn normalized_namespace(namespace: Option<&str>) -> String {
    namespace
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string()
}

/// Derive a safe, collision-resistant Postgres `LISTEN`/`NOTIFY` identifier
/// from an optional `PYLON_CLUSTER_NAMESPACE`.
///
/// Guarantees:
/// - Contains only `[a-z0-9_]` and starts with an ASCII letter (`p`).
/// - Length is strictly `<= 63` bytes (Postgres `NAMEDATALEN - 1`).
/// - Every non-empty namespace carries a deterministic 24-hex (96-bit) SHA-256
///   suffix of the raw namespace, and `_pylon_cluster_outbox` additionally
///   stores and verifies the exact full namespace on every read.
pub fn derive_channel(namespace: Option<&str>) -> String {
    let Some(raw) = namespace.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEFAULT_PG_CHANNEL.to_string();
    };
    let mut sanitized = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' {
            sanitized.push(ch);
        } else if ch.is_ascii_uppercase() {
            sanitized.push(ch.to_ascii_lowercase());
        } else {
            sanitized.push('_');
        }
    }

    let hash = Sha256::digest(raw.as_bytes());
    let mut suffix = String::with_capacity(25);
    suffix.push('_');
    for b in &hash[..12] {
        use std::fmt::Write;
        let _ = write!(&mut suffix, "{b:02x}");
    }
    let max_prefix = MAX_PG_IDENT_BYTES - suffix.len();
    let mut prefix = format!("pylon_cluster_{sanitized}");
    if prefix.len() > max_prefix {
        prefix.truncate(max_prefix);
    }
    let ident = format!("{prefix}{suffix}");
    debug_assert!(ident.len() <= MAX_PG_IDENT_BYTES);
    ident
}

/// Format only allowlisted, non-secret connection target fields (`host`, `port`,
/// `dbname`) using the real `postgres::Config` parser so passwords containing
/// literal `/`, `@`, or query-string secrets can never leak into logs (CWE-532).
pub fn redact_url_credentials(url: &str) -> String {
    let Ok(cfg) = postgres::Config::from_str(url) else {
        return "<redacted>".to_string();
    };
    let hosts: Vec<String> = cfg
        .get_hosts()
        .iter()
        .enumerate()
        .map(|(idx, h)| {
            let host_str = match h {
                postgres::config::Host::Tcp(s) => s.clone(),
                #[cfg(unix)]
                postgres::config::Host::Unix(p) => p.display().to_string(),
            };
            match cfg.get_ports().get(idx).or_else(|| cfg.get_ports().first()) {
                Some(port) => format!("{host_str}:{port}"),
                None => host_str,
            }
        })
        .collect();
    let host_part = if hosts.is_empty() {
        "localhost".to_string()
    } else {
        hosts.join(",")
    };
    match cfg.get_dbname() {
        Some(db) if !db.is_empty() => format!("postgres://{host_part}/{db}"),
        _ => format!("postgres://{host_part}"),
    }
}

/// Run a blocking Postgres connect/setup closure on a short-lived helper thread
/// under a hard client-enforced wall-clock deadline (`CONNECT_SETUP_TIMEOUT`).
/// Ensures a peer that accepts TCP and then stops responding to SQL statements
/// (before `PG_SESSION_TIMEOUTS_SQL` takes effect) cannot hang boot or reconnect.
fn run_with_setup_deadline<T, F>(label: &'static str, op: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    let (tx, rx) = mpsc::sync_channel::<Result<T, String>>(1);
    thread::Builder::new()
        .name(format!("pylon-pg-setup-{label}"))
        .spawn(move || {
            let _ = tx.send(op());
        })
        .map_err(|e| format!("spawn {label} setup thread: {e}"))?;

    match rx.recv_timeout(CONNECT_SETUP_TIMEOUT) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => Err(format!(
            "{label} connection setup timed out after {}s",
            CONNECT_SETUP_TIMEOUT.as_secs()
        )),
        Err(RecvTimeoutError::Disconnected) => {
            Err(format!("{label} connection setup thread terminated"))
        }
    }
}

fn connect_bus_client_blocking(url: &str) -> Result<postgres::Client, String> {
    let mut client = connect_pg_with_keepalives(
        url,
        PG_KEEPALIVE_IDLE,
        PG_KEEPALIVE_INTERVAL,
        PG_KEEPALIVE_RETRIES,
    )?;
    client
        .batch_execute(PG_SESSION_TIMEOUTS_SQL)
        .map_err(|e| format!("configure pg_bus session timeouts: {e}"))?;
    Ok(client)
}

fn connect_bus_client(url: &str) -> Result<postgres::Client, String> {
    let url_owned = url.to_string();
    run_with_setup_deadline("client", move || connect_bus_client_blocking(&url_owned))
}

fn ensure_outbox_table(client: &mut postgres::Client) -> Result<(), String> {
    client
        .batch_execute(CREATE_OUTBOX_TABLE_SQL)
        .map_err(|e| format!("create _pylon_cluster_outbox: {e}"))
}

fn current_max_outbox_id(
    client: &mut postgres::Client,
    channel: &str,
    namespace: &str,
) -> Result<i64, String> {
    let row = client
        .query_one(
            "SELECT COALESCE(MAX(id), 0) FROM _pylon_cluster_outbox \
             WHERE channel = $1 AND namespace = $2",
            &[&channel, &namespace],
        )
        .map_err(|e| format!("query outbox high-water mark: {e}"))?;
    Ok(row.get(0))
}

fn publish_on_client(
    client: &mut postgres::Client,
    channel: &str,
    namespace: &str,
    publish_id: &str,
    envelope: &Envelope,
) -> Result<(), String> {
    let json =
        serde_json::to_string(envelope).map_err(|e| format!("serialize cluster envelope: {e}"))?;

    // Store EVERY envelope in `_pylon_cluster_outbox` and emit ONLY an opaque
    // pointer via `pg_notify` inside ONE transaction so:
    //  1. Raw row/session data is never exposed over DB-wide Postgres NOTIFY.
    //  2. Outbox row visibility is atomic with NOTIFY delivery on COMMIT.
    //  3. `ON CONFLICT (publish_id) DO NOTHING` makes connection-drop retries
    //     idempotent when the first attempt already committed before reply.
    let mut tx = client
        .transaction()
        .map_err(|e| format!("pg_bus outbox begin tx: {e}"))?;
    let maybe_row = tx
        .query_opt(
            "INSERT INTO _pylon_cluster_outbox (publish_id, channel, namespace, instance_id, payload) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (publish_id) WHERE publish_id IS NOT NULL DO NOTHING \
             RETURNING id",
            &[&publish_id, &channel, &namespace, &envelope.instance_id, &json],
        )
        .map_err(|e| format!("pg_bus outbox insert: {e}"))?;
    if let Some(row) = maybe_row {
        let outbox_id: i64 = row.get(0);
        let pointer = serde_json::to_string(&OutboxPointer {
            outbox_id,
            instance_id: envelope.instance_id.clone(),
        })
        .map_err(|e| format!("serialize outbox pointer: {e}"))?;
        tx.execute("SELECT pg_notify($1, $2)", &[&channel, &pointer])
            .map_err(|e| format!("pg_notify outbox pointer: {e}"))?;
    }
    tx.commit()
        .map_err(|e| format!("pg_bus outbox commit: {e}"))?;
    Ok(())
}

/// Bounded replay & duplicate defense for subscriber outbox IDs.
///
/// Tracks:
/// - `min_allowed_id`: initialized to the pre-`LISTEN` max outbox ID so stale
///   pre-boot rows cannot be replayed by a non-peer DB login, and monotonically
///   bumped whenever the oldest entry is evicted from the bounded set.
/// - `seen_ids` / `seen_publish_ids`: exact duplicate rejection within the
///   active window.
struct BoundedOutboxSeen {
    min_allowed_id: i64,
    seen_ids: HashSet<i64>,
    id_order: VecDeque<i64>,
    seen_publish_ids: HashSet<String>,
    publish_order: VecDeque<String>,
    cap: usize,
}

impl BoundedOutboxSeen {
    fn new(min_allowed_id: i64, cap: usize) -> Self {
        Self {
            min_allowed_id,
            seen_ids: HashSet::new(),
            id_order: VecDeque::new(),
            seen_publish_ids: HashSet::new(),
            publish_order: VecDeque::new(),
            cap: cap.max(1),
        }
    }

    /// Cheap pre-lookup filter: returns `false` if this outbox ID predates
    /// subscription start or was already delivered.
    fn should_fetch(&self, outbox_id: i64) -> bool {
        outbox_id > self.min_allowed_id && !self.seen_ids.contains(&outbox_id)
    }

    /// Mark an outbox ID (and optional `publish_id`) as delivered. Returns
    /// `false` if already seen (caller must skip dispatch).
    fn record_delivered(&mut self, outbox_id: i64, publish_id: Option<&str>) -> bool {
        if outbox_id <= self.min_allowed_id || !self.seen_ids.insert(outbox_id) {
            return false;
        }
        self.id_order.push_back(outbox_id);
        while self.id_order.len() > self.cap {
            if let Some(evicted) = self.id_order.pop_front() {
                self.seen_ids.remove(&evicted);
                if evicted > self.min_allowed_id {
                    self.min_allowed_id = evicted;
                }
            }
        }
        if let Some(pid) = publish_id.filter(|s| !s.is_empty()) {
            if !self.seen_publish_ids.insert(pid.to_string()) {
                return false;
            }
            self.publish_order.push_back(pid.to_string());
            while self.publish_order.len() > self.cap {
                if let Some(evicted) = self.publish_order.pop_front() {
                    self.seen_publish_ids.remove(&evicted);
                }
            }
        }
        true
    }
}

/// Classify a `postgres::Error` during outbox lookup as transient (retain
/// pointer and reconnect) vs non-retryable (log error and discard pointer so
/// permanent permission/schema errors cannot wedge delivery forever).
fn is_transient_lookup_error(err: &postgres::Error) -> bool {
    if err.is_closed() {
        return true;
    }
    let Some(db_err) = err.as_db_error() else {
        // I/O, TLS, socket EOF, timeout without a SQLSTATE → transient.
        return true;
    };
    let code = db_err.code().code();
    // Class 08: connection exception
    // Class 40: transaction rollback (serialization/deadlock)
    // Class 53: insufficient resources
    // Class 57: operator intervention (admin shutdown, query_canceled / statement_timeout)
    // 55P03: lock_not_available
    code.starts_with("08")
        || code.starts_with("40")
        || code.starts_with("53")
        || code.starts_with("57")
        || code == "55P03"
}

struct PublishReq {
    publish_id: String,
    envelope: Envelope,
    ack: SyncSender<()>,
}

/// Postgres `LISTEN`/`NOTIFY`-backed [`ClusterBus`].
pub struct PgBus {
    channel: String,
    instance_id: String,
    publish_tx: Mutex<Option<SyncSender<PublishReq>>>,
    best_effort_tx: Mutex<Option<SyncSender<(String, Envelope)>>>,
    handlers: Arc<Mutex<Vec<SubscriberHandler>>>,
    shutdown: Arc<AtomicBool>,
}

impl PgBus {
    /// Connect to Postgres and start the background publish & `LISTEN` threads.
    ///
    /// Requires a **session-affine** Postgres endpoint (direct Postgres or
    /// session-mode pooler — not a transaction-mode pooler). Boot-time
    /// failures (including setup timeouts) return `Err` so the caller fails
    /// fast instead of silently degrading to single-machine mode.
    pub fn connect(url: &str, namespace: Option<&str>) -> Result<Self, String> {
        let channel = derive_channel(namespace);
        let ns_exact = normalized_namespace(namespace);
        let instance_id = random_hex_id();

        // Open and verify the publish connection + ensure `_pylon_cluster_outbox`
        // + run an initial best-effort TTL prune under a client-enforced
        // wall-clock deadline so a silent peer never hangs startup.
        let url_pub = url.to_string();
        let pub_client = run_with_setup_deadline("pub-boot", move || {
            let mut c = connect_bus_client_blocking(&url_pub)?;
            ensure_outbox_table(&mut c)?;
            if let Err(e) = c.execute(OUTBOX_TTL_SQL, &[]) {
                debug!("[pg-bus] initial outbox prune skipped: {e}");
            }
            Ok(c)
        })?;

        // Open and verify the initial subscriber connection, capture the
        // pre-LISTEN outbox high-water mark (blocking replays of pre-boot
        // rows), and run `LISTEN` under the same setup deadline.
        let url_sub = url.to_string();
        let ch_sub = channel.clone();
        let ns_sub = ns_exact.clone();
        let (sub_client, boot_cutoff_id) = run_with_setup_deadline("sub-boot", move || {
            let mut c = connect_bus_client_blocking(&url_sub)?;
            let cutoff = current_max_outbox_id(&mut c, &ch_sub, &ns_sub)?;
            listen_channel(&mut c, &ch_sub)?;
            Ok((c, cutoff))
        })?;

        let handlers: Arc<Mutex<Vec<SubscriberHandler>>> = Arc::new(Mutex::new(Vec::new()));
        let shutdown = Arc::new(AtomicBool::new(false));

        // Spawn dedicated publisher thread so `publish()` enforces a hard
        // caller wait deadline even if a PG socket stalls mid-query.
        let (pub_tx, pub_rx) = mpsc::sync_channel::<PublishReq>(PUBLISH_QUEUE_CAP);
        {
            let url_owned = url.to_string();
            let channel_owned = channel.clone();
            let ns_owned = ns_exact.clone();
            let shutdown_ref = Arc::clone(&shutdown);
            thread::Builder::new()
                .name("pylon-pg-bus-pub".into())
                .spawn(move || {
                    publish_loop(
                        url_owned,
                        channel_owned,
                        ns_owned,
                        Some(pub_client),
                        pub_rx,
                        shutdown_ref,
                    );
                })
                .map_err(|e| format!("spawn pylon-pg-bus-pub: {e}"))?;
        }

        // Spawn subscriber loop (ordered outbox resolution + periodic pruning).
        {
            let url_owned = url.to_string();
            let channel_owned = channel.clone();
            let ns_owned = ns_exact.clone();
            let instance_owned = instance_id.clone();
            let handlers_ref = Arc::clone(&handlers);
            let shutdown_ref = Arc::clone(&shutdown);
            thread::Builder::new()
                .name("pylon-pg-bus-sub".into())
                .spawn(move || {
                    subscriber_loop(
                        url_owned,
                        channel_owned,
                        ns_owned,
                        instance_owned,
                        Some(sub_client),
                        boot_cutoff_id,
                        handlers_ref,
                        shutdown_ref,
                    );
                })
                .map_err(|e| format!("spawn pylon-pg-bus-sub: {e}"))?;
        }

        // Spawn lazy best-effort publisher thread for `try_publish`.
        let (be_tx, be_rx) = mpsc::sync_channel::<(String, Envelope)>(BEST_EFFORT_QUEUE_CAP);
        {
            let url_owned = url.to_string();
            let channel_owned = channel.clone();
            let ns_owned = ns_exact;
            let shutdown_ref = Arc::clone(&shutdown);
            thread::Builder::new()
                .name("pylon-pg-bus-be".into())
                .spawn(move || {
                    best_effort_loop(url_owned, channel_owned, ns_owned, be_rx, shutdown_ref);
                })
                .map_err(|e| format!("spawn pylon-pg-bus-be: {e}"))?;
        }

        info!(
            channel = %channel,
            instance_id = %instance_id,
            target = %redact_url_credentials(url),
            "[pg-bus] Postgres LISTEN/NOTIFY cluster bus connected"
        );

        Ok(Self {
            channel,
            instance_id,
            publish_tx: Mutex::new(Some(pub_tx)),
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
        if let Ok(mut tx) = self.publish_tx.lock() {
            *tx = None;
        }
        if let Ok(mut tx) = self.best_effort_tx.lock() {
            *tx = None;
        }
    }
}

impl ClusterBus for PgBus {
    fn publish(&self, envelope: &Envelope) {
        let tx = {
            let guard = self.publish_tx.lock().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let Some(tx) = tx else {
            return;
        };
        let (ack_tx, ack_rx) = mpsc::sync_channel::<()>(1);
        let req = PublishReq {
            publish_id: random_hex_id(),
            envelope: envelope.clone(),
            ack: ack_tx,
        };
        if let Err(err) = tx.try_send(req) {
            warn!(
                channel = %self.channel,
                error = ?err,
                "[pg-bus] publish queue saturated or closed; dropping envelope"
            );
            return;
        }
        match ack_rx.recv_timeout(PUBLISH_WAIT_TIMEOUT) {
            Ok(()) => {}
            Err(RecvTimeoutError::Timeout) => {
                warn!(
                    channel = %self.channel,
                    timeout_ms = PUBLISH_WAIT_TIMEOUT.as_millis() as u64,
                    "[pg-bus] publish wait deadline exceeded; returning to caller"
                );
            }
            Err(RecvTimeoutError::Disconnected) => {}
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
        match tx.try_send((random_hex_id(), envelope.clone())) {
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

fn publish_loop(
    url: String,
    channel: String,
    namespace: String,
    mut client: Option<postgres::Client>,
    rx: mpsc::Receiver<PublishReq>,
    shutdown: Arc<AtomicBool>,
) {
    while !shutdown.load(Ordering::Acquire) {
        let Ok(req) = rx.recv() else {
            break;
        };
        if shutdown.load(Ordering::Acquire) {
            let _ = req.ack.try_send(());
            break;
        }
        let mut published = false;
        if let Some(c) = client.as_mut() {
            if publish_on_client(c, &channel, &namespace, &req.publish_id, &req.envelope).is_ok() {
                published = true;
            } else {
                client = None;
            }
        }
        if !published {
            match connect_bus_client(&url) {
                Ok(mut fresh) => {
                    if let Err(e) = ensure_outbox_table(&mut fresh) {
                        warn!("[pg-bus] reconnect outbox check failed: {e}");
                    }
                    // Same `req.publish_id`: if the previous attempt committed
                    // before its response was lost, `ON CONFLICT DO NOTHING`
                    // avoids inserting or notifying a second time.
                    if let Err(e) = publish_on_client(
                        &mut fresh,
                        &channel,
                        &namespace,
                        &req.publish_id,
                        &req.envelope,
                    ) {
                        warn!("[pg-bus] publish failed after reconnect: {e}");
                    } else {
                        client = Some(fresh);
                    }
                }
                Err(e) => {
                    warn!(
                        target = %redact_url_credentials(&url),
                        error = %e,
                        "[pg-bus] publish reconnect failed; dropping envelope"
                    );
                }
            }
        }
        let _ = req.ack.try_send(());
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

/// Enqueue inbound `NOTIFY` outbox pointers in exact arrival order while
/// skipping self-originated, malformed, pre-boot, or already-seen pointers.
fn enqueue_notifications(
    raw_batch: Vec<String>,
    instance_id: &str,
    seen: &BoundedOutboxSeen,
    pending_outbox: &mut VecDeque<OutboxPointer>,
) {
    for raw in raw_batch {
        match decode_notification(&raw) {
            Ok(ptr) => {
                // Skip self-originated and already-seen/pre-boot pointers BEFORE
                // querying `_pylon_cluster_outbox`.
                if ptr.instance_id == instance_id || !seen.should_fetch(ptr.outbox_id) {
                    continue;
                }
                if pending_outbox.len() >= MAX_PENDING_OUTBOX {
                    pending_outbox.pop_front();
                }
                pending_outbox.push_back(ptr);
            }
            Err(e) => {
                warn!(error = %e, "[pg-bus] skipping malformed or non-pointer notification payload");
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn subscriber_loop(
    url: String,
    channel: String,
    namespace: String,
    instance_id: String,
    mut client: Option<postgres::Client>,
    boot_cutoff_id: i64,
    handlers: Arc<Mutex<Vec<SubscriberHandler>>>,
    shutdown: Arc<AtomicBool>,
) {
    let mut backoff = Duration::from_millis(200);
    let max_backoff = Duration::from_secs(5);
    let mut last_heartbeat = Instant::now();
    let mut last_prune = Instant::now();
    // Preserves already-received outbox pointers in strict FIFO arrival order
    // across transient connection drops.
    let mut pending_outbox: VecDeque<OutboxPointer> = VecDeque::new();
    let mut seen = BoundedOutboxSeen::new(boot_cutoff_id, SEEN_OUTBOX_CAP);

    while !shutdown.load(Ordering::Acquire) {
        let active = match client.as_mut() {
            Some(c) => c,
            None => {
                let url_reconn = url.clone();
                let ch_reconn = channel.clone();
                match run_with_setup_deadline("sub-reconn", move || {
                    let mut c = connect_bus_client_blocking(&url_reconn)?;
                    listen_channel(&mut c, &ch_reconn)?;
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
                            target = %redact_url_credentials(&url),
                            error = %e,
                            retry_ms = backoff.as_millis() as u64,
                            "[pg-bus] subscriber reconnect failed"
                        );
                        sleep_interruptible(backoff, &shutdown);
                        backoff = (backoff * 2).min(max_backoff);
                        continue;
                    }
                }
            }
        };

        // Drain pending outbox pointers in strict arrival order before waiting
        // for new notifications.
        let mut outbox_err = false;
        while let Some(ptr) = pending_outbox.front().cloned() {
            if !seen.should_fetch(ptr.outbox_id) {
                pending_outbox.pop_front();
                continue;
            }
            match active.query_opt(
                "SELECT publish_id, instance_id, payload \
                 FROM _pylon_cluster_outbox \
                 WHERE id = $1 AND channel = $2 AND namespace = $3 \
                   AND created_at >= NOW() - INTERVAL '10 minutes'",
                &[&ptr.outbox_id, &channel, &namespace],
            ) {
                Ok(Some(row)) => {
                    pending_outbox.pop_front();
                    let publish_id: Option<String> = row.get(0);
                    let row_instance_id: String = row.get(1);
                    let payload: String = row.get(2);
                    if row_instance_id == instance_id {
                        continue;
                    }
                    match serde_json::from_str::<Envelope>(&payload) {
                        Ok(env) => {
                            if env.instance_id != row_instance_id {
                                warn!(
                                    outbox_id = ptr.outbox_id,
                                    "[pg-bus] outbox envelope instance_id mismatch; skipping"
                                );
                                continue;
                            }
                            if seen.record_delivered(ptr.outbox_id, publish_id.as_deref()) {
                                dispatch_envelope(&handlers, env);
                            }
                        }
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
                    pending_outbox.pop_front();
                    debug!(
                        outbox_id = ptr.outbox_id,
                        "[pg-bus] outbox row missing, expired, or namespace-mismatched"
                    );
                }
                Err(e) => {
                    if is_transient_lookup_error(&e) {
                        warn!(
                            outbox_id = ptr.outbox_id,
                            error = %e,
                            "[pg-bus] transient outbox lookup failure; reconnecting and retrying"
                        );
                        outbox_err = true;
                        break;
                    } else {
                        error!(
                            outbox_id = ptr.outbox_id,
                            error = %e,
                            "[pg-bus] permanent outbox lookup error; discarding pointer"
                        );
                        pending_outbox.pop_front();
                    }
                }
            }
        }
        if outbox_err {
            client = None;
            continue;
        }

        // Periodic time-based outbox pruning runs on EVERY healthy iteration
        // (even when every batch carries outbox pointers).
        if last_prune.elapsed() >= OUTBOX_PRUNE_INTERVAL {
            if let Err(e) = active.execute(OUTBOX_TTL_SQL, &[]) {
                debug!("[pg-bus] periodic outbox prune skipped: {e}");
            }
            last_prune = Instant::now();
        }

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
                            warn!(channel = %channel, error = %e, "[pg-bus] subscriber drain error; preserving received batch and reconnecting");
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

        // Always preserve received outbox pointers EVEN IF `conn_broken`
        // tripped partway through draining.
        if !received.is_empty() {
            last_heartbeat = Instant::now();
            enqueue_notifications(received, &instance_id, &seen, &mut pending_outbox);
        }

        if conn_broken {
            client = None;
            continue;
        }

        // Immediately resolve newly-enqueued outbox pointers on the active
        // connection before sleeping again.
        if !pending_outbox.is_empty() {
            continue;
        }

        if last_heartbeat.elapsed() >= SUBSCRIBER_HEARTBEAT {
            // Bounded by `statement_timeout = 5000ms` + TCP keepalives (<= 16s).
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
    namespace: String,
    rx: mpsc::Receiver<(String, Envelope)>,
    shutdown: Arc<AtomicBool>,
) {
    let mut client: Option<postgres::Client> = None;
    while !shutdown.load(Ordering::Acquire) {
        let Ok((publish_id, env)) = rx.recv() else {
            break;
        };
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        if client.is_none() {
            match connect_bus_client(&url) {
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
            if let Err(e) = publish_on_client(c, &channel, &namespace, &publish_id, &env) {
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
    fn derive_channel_uses_96_bit_digest_and_respects_63_byte_limit() {
        assert_eq!(derive_channel(None), DEFAULT_PG_CHANNEL);
        assert_eq!(derive_channel(Some("")), DEFAULT_PG_CHANNEL);
        assert_eq!(derive_channel(Some("   ")), DEFAULT_PG_CHANNEL);

        let dash = derive_channel(Some("app-a"));
        let under = derive_channel(Some("app_a"));
        let lookalike_suffix = dash.strip_prefix("pylon_cluster_").unwrap();
        let lookalike = derive_channel(Some(lookalike_suffix));
        assert_ne!(dash, under);
        assert_ne!(dash, lookalike);
        assert!(dash.len() <= MAX_PG_IDENT_BYTES);
        assert!(lookalike.len() <= MAX_PG_IDENT_BYTES);
        assert!(dash
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'));
        assert_eq!(dash, derive_channel(Some("app-a")));

        // Former 32-bit prefix collision pair must produce distinct channels.
        let long_a = format!("tenant_{}23802", "x".repeat(80));
        let long_b = format!("tenant_{}216006", "x".repeat(80));
        let ch_a = derive_channel(Some(&long_a));
        let ch_b = derive_channel(Some(&long_b));
        assert!(ch_a.len() <= MAX_PG_IDENT_BYTES);
        assert!(ch_b.len() <= MAX_PG_IDENT_BYTES);
        assert_ne!(ch_a, ch_b);
    }

    #[test]
    fn redact_url_credentials_never_exposes_passwords_including_literal_slashes() {
        assert_eq!(
            redact_url_credentials("postgres://admin:s3cr3t@db.internal:5432/app?sslmode=require"),
            "postgres://db.internal:5432/app"
        );
        assert_eq!(
            redact_url_credentials("postgres://svc@db/app?password=example&sslmode=require"),
            "postgres://db:5432/app"
        );
        // URLs with unsupported options or unencoded `@` fail closed to `<redacted>`.
        let unknown_opt =
            redact_url_credentials("postgresql://user:p@ss@host/db?sslpassword=secret");
        assert!(!unknown_opt.contains("p@ss"));
        assert!(!unknown_opt.contains("secret"));
        assert_eq!(unknown_opt, "<redacted>");
        // Password containing a literal `/` (accepted by tokio-postgres URL parser).
        let slash_pwd = redact_url_credentials("postgres://user:sec/ret@db.internal:5432/app");
        assert!(
            !slash_pwd.contains("sec"),
            "must not leak password: {slash_pwd}"
        );
        assert!(
            !slash_pwd.contains("ret"),
            "must not leak password: {slash_pwd}"
        );
        assert_eq!(slash_pwd, "postgres://db.internal:5432/app");

        // Unparseable / non-Postgres URL falls back to `<redacted>`.
        let bad = redact_url_credentials("sqlite://secret/pass@local.db");
        assert!(!bad.contains("secret"));
        assert!(!bad.contains("pass"));
        assert_eq!(bad, "<redacted>");
    }

    #[test]
    fn decode_notification_accepts_only_valid_outbox_pointers() {
        let ptr = serde_json::to_string(&OutboxPointer {
            outbox_id: 42,
            instance_id: "inst-2".into(),
        })
        .unwrap();
        let decoded = decode_notification(&ptr).unwrap();
        assert_eq!(decoded.outbox_id, 42);
        assert_eq!(decoded.instance_id, "inst-2");

        // Raw inline envelopes are rejected so unauthenticated DB logins cannot
        // inject arbitrary events over NOTIFY.
        let raw_env = serde_json::to_string(&Envelope::presence(
            "inst-1",
            serde_json::json!({"user": "u1"}),
        ))
        .unwrap();
        assert!(decode_notification(&raw_env).is_err());
        assert!(decode_notification("not json").is_err());
    }

    #[test]
    fn enqueue_notifications_preserves_order_and_blocks_self_or_replayed_ids() {
        let mut seen = BoundedOutboxSeen::new(10, 4);
        let mut pending = VecDeque::new();

        let pre_boot = serde_json::to_string(&OutboxPointer {
            outbox_id: 10,
            instance_id: "peer-1".into(),
        })
        .unwrap();
        let peer_1 = serde_json::to_string(&OutboxPointer {
            outbox_id: 11,
            instance_id: "peer-1".into(),
        })
        .unwrap();
        let self_2 = serde_json::to_string(&OutboxPointer {
            outbox_id: 12,
            instance_id: "self-1".into(),
        })
        .unwrap();
        let peer_3 = serde_json::to_string(&OutboxPointer {
            outbox_id: 13,
            instance_id: "peer-1".into(),
        })
        .unwrap();

        enqueue_notifications(
            vec![pre_boot, peer_1, self_2, peer_3],
            "self-1",
            &seen,
            &mut pending,
        );
        let ids: Vec<i64> = pending.iter().map(|p| p.outbox_id).collect();
        assert_eq!(ids, vec![11, 13]);

        // Once delivered, duplicate outbox_id or duplicate publish_id is rejected.
        assert!(seen.record_delivered(11, Some("pub-a")));
        assert!(!seen.should_fetch(11));
        assert!(!seen.record_delivered(11, Some("pub-a")));
        assert!(!seen.record_delivered(14, Some("pub-a")));

        // Eviction advances min_allowed_id so evicted IDs cannot be replayed either.
        assert!(seen.record_delivered(15, Some("pub-b")));
        assert!(seen.record_delivered(16, Some("pub-c")));
        assert!(seen.record_delivered(17, Some("pub-d")));
        assert!(seen.record_delivered(18, Some("pub-e")));
        assert!(!seen.should_fetch(11));
    }

    #[test]
    fn random_hex_id_generates_unique_128_bit_ids() {
        let a = random_hex_id();
        let b = random_hex_id();
        assert_eq!(a.len(), 32);
        assert_eq!(b.len(), 32);
        assert_ne!(a, b);
    }

    /// Live Postgres integration test covering large-before-small ordering,
    /// outbox delivery, and deterministic self-event filtering using a peer
    /// marker on the same ordered receive path.
    /// Run with `PYLON_TEST_PG_URL=postgres://... cargo test -p pylon-runtime pg_bus -- --ignored`.
    #[test]
    #[ignore]
    fn live_pg_bus_preserves_order_and_skips_self() {
        let url = std::env::var("PYLON_TEST_PG_URL")
            .expect("set PYLON_TEST_PG_URL to run live pg_bus test");
        let ns = format!("test_{}", random_hex_id());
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

        // 1. Publish a LARGE (> 8 KB) envelope followed immediately by a SMALL
        //    envelope from bus_a: bus_b must receive them in strict order.
        let big_body = "x".repeat(9_500);
        let large = Envelope::presence(bus_a.instance_id(), serde_json::json!({"blob": big_body}));
        let small = Envelope::presence(bus_a.instance_id(), serde_json::json!({"msg": "hi"}));
        bus_a.publish(&large);
        bus_a.publish(&small);

        // 2. Publish a distinct peer marker from bus_b so we can wait until
        //    bus_a's subscriber has advanced past bus_a's own notifications.
        let marker = Envelope::presence(bus_b.instance_id(), serde_json::json!({"marker": true}));
        bus_b.publish(&marker);

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if received_b.lock().unwrap().len() >= 2 && !received_a.lock().unwrap().is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }

        let got_b = received_b.lock().unwrap();
        assert_eq!(
            got_b.len(),
            2,
            "bus_b must receive both large and small envelopes"
        );
        assert_eq!(got_b[0].payload["blob"], big_body);
        assert_eq!(got_b[1].payload["msg"], "hi");

        let got_a = received_a.lock().unwrap();
        assert_eq!(
            got_a.len(),
            1,
            "bus_a must receive only bus_b's marker, never its own notifications"
        );
        assert_eq!(got_a[0].payload["marker"], true);
    }
}
