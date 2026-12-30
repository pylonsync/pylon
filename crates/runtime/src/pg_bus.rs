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
//!   table and sequence privileges so ambient database roles cannot read or
//!   forge payloads; deployments using custom `ALTER DEFAULT PRIVILEGES` should
//!   scope grants exclusively to authorized Pylon bus roles.
//! - **Integrity & Replay Protection (CWE-345 / CWE-294)**: Subscribers never
//!   dispatch raw `NOTIFY` JSON; every pointer is resolved against
//!   `_pylon_cluster_outbox` matching `(id, channel, namespace)` inside the
//!   2-minute retention window (`OUTBOX_TTL`). At boot, `LISTEN` is activated
//!   FIRST, then commit-visible rows are snapshotted, and any notifications
//!   already delivered during `LISTEN → snapshot` are excluded from the
//!   pre-subscription cutoff — closing the replay gap without dropping
//!   in-flight lower-ID commits. Delivered IDs are retained for the full
//!   `SEEN_RETENTION` window (strictly exceeding `OUTBOX_TTL`) and expired only
//!   by time (never prematurely by count), eliminating capture-replay while
//!   never rejecting out-of-order first deliveries.
//! - **Ordering, Backpressure & Callback Isolation**:
//!   - Both small and large (> 8 KB) envelopes travel through the same ordered
//!     outbox queue so sequence order is strictly preserved.
//!   - The `tokio-postgres` connection driver uses non-blocking `try_send` so
//!     burst notifications never block SQL query replies; on buffer overflow
//!     (either in the driver queue or before startup handlers attach), the
//!     subscriber recovers all unread rows directly from `_pylon_cluster_outbox`
//!     in `ORDER BY id ASC` without dropping pointers.
//!   - Subscriber callbacks execute on a dedicated non-Tokio OS thread
//!     (`pylon-pg-bus-dispatch`) in FIFO order, so sync database calls inside
//!     handlers (e.g. `session-changed` → `lift_admin`) never panic by nesting a
//!     sync runtime inside Tokio.
//! - **Cancellable Setup & Off-Runtime TLS Loading**:
//!   - TLS roots/PEM files are loaded ONCE off the bus runtime under a bounded
//!     deadline and reused in memory across all reconnects.
//!   - Connect, auth, session timeouts, bootstrap DDL, `LISTEN`, and pending
//!     outbox drains all honor `shutdown_notify` and drop the connection driver
//!     immediately on timeout or shutdown.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::poll_fn;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use pylon_cluster::{ClusterBus, Envelope, SubscriberHandler};
use pylon_storage::postgres::live::pg_connect_config_with_keepalives;
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc as tokio_mpsc, oneshot, Notify};
use tokio::task::JoinHandle;
use tokio_postgres::{AsyncMessage, Client, Config, NoTls};
use tokio_postgres_rustls::MakeRustlsConnect;
use tracing::{debug, error, info, warn};

/// Default Postgres `LISTEN`/`NOTIFY` channel name.
pub const DEFAULT_PG_CHANNEL: &str = "pylon_cluster_bus";

/// Postgres identifier maximum length (NAMEDATALEN - 1).
const MAX_PG_IDENT_BYTES: usize = 63;

/// Hard cancellable wall-clock deadline for establishing a bus connection
/// and completing session setup (`PG_SESSION_TIMEOUTS_SQL`, boot DDL, `LISTEN`).
const CONNECT_SETUP_TIMEOUT: Duration = Duration::from_secs(10);

/// Hard per-query timeout on established bus connections.
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);

/// Bounded buffer for `publish` handoff to the async publisher task.
const PUBLISH_QUEUE_CAP: usize = 512;

/// Hard caller-side deadline for `ClusterBus::publish` so a stalled DB socket
/// cannot indefinitely block request threads (e.g. `WsSseNotifier::notify`).
const PUBLISH_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Presence frames that wait for the publisher. They never hold up a caller.
const PRESENCE_QUEUE_CAP: usize = 512;

/// The largest envelope the outbox takes. A larger change goes as a notice
/// (see [`Envelope::notice`]).
const MAX_ENVELOPE_BYTES: usize = 8 * 1024 * 1024;

/// The payload bytes a recovery scan reads in one query.
const SCAN_GROUP_BYTES: i64 = 4 * 1024 * 1024;

/// A row that times out this often in a recovery scan is left out. The change
/// log still has its change.
const MAX_ROW_TIMEOUTS: u32 = 3;

/// Bounded buffer for `try_publish` (at-most-once traffic).
const BEST_EFFORT_QUEUE_CAP: usize = 256;

/// Cap on in-memory notification pointers buffered before spilling over to
/// durable outbox catch-up recovery (`ORDER BY id ASC`).
const MAX_PENDING_OUTBOX: usize = 512;

/// Bounded capacity of decoded envelopes handed off to `pylon-pg-bus-dispatch`.
/// When full, subscriber draining pauses via backpressure without blocking the
/// `tokio-postgres` connection driver or marking envelopes delivered early.
const DISPATCH_QUEUE_CAP: usize = 256;

/// Rows listed in one step of a recovery scan. The payloads come in groups of
/// [`SCAN_GROUP_BYTES`].
const OUTBOX_SCAN_PAGE_SIZE: i64 = 128;

/// Retention window for `_pylon_cluster_outbox` rows (matched in SQL).
const OUTBOX_TTL: Duration = Duration::from_secs(120);

/// Seen-ID retention strictly exceeds `OUTBOX_TTL` so no delivered row can be
/// evicted from replay protection while still eligible in the SQL window.
const SEEN_RETENTION: Duration = Duration::from_secs(180);

/// TCP keepalive settings on established bus connections (dead peer detected
/// in `10s + 3 * 2s = 16s` max instead of the OS default 2-hour timer).
const PG_KEEPALIVE_IDLE: Duration = Duration::from_secs(10);
const PG_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(2);
const PG_KEEPALIVE_RETRIES: u32 = 3;

/// Session-level timeouts applied to every established bus connection.
const PG_SESSION_TIMEOUTS_SQL: &str = "SET statement_timeout = '5000'; SET lock_timeout = '3000';";

/// Heartbeat interval on an otherwise-quiet subscriber connection.
#[cfg(not(test))]
const SUBSCRIBER_HEARTBEAT: Duration = Duration::from_secs(15);
#[cfg(test)]
const SUBSCRIBER_HEARTBEAT: Duration = Duration::from_secs(2);

/// Time-based cleanup cadence for expired `_pylon_cluster_outbox` rows
/// (also triggered once at boot, independent of per-process publish count).
const OUTBOX_PRUNE_INTERVAL: Duration = Duration::from_secs(60);

/// Maximum age of `_pylon_cluster_outbox` rows before cleanup (matches `OUTBOX_TTL`).
const OUTBOX_TTL_SQL: &str =
    "DELETE FROM _pylon_cluster_outbox WHERE created_at < NOW() - INTERVAL '2 minutes'";

/// Transaction-serialized bootstrap DDL for `_pylon_cluster_outbox`.
///
/// Uses a raw multiline string so every SQL newline and token separator inside
/// the `DO $$ ... END $$;` block is preserved verbatim. `pg_advisory_xact_lock`
/// serializes concurrent first boots on a fresh database, and `REVOKE ALL ...
/// FROM PUBLIC` ensures unprivileged DB logins cannot read or forge bus rows.
const CREATE_OUTBOX_TABLE_SQL: &str = r#"
SELECT pg_advisory_xact_lock(hashtext('_pylon_cluster_outbox'));
CREATE TABLE IF NOT EXISTS _pylon_cluster_outbox (
    id BIGSERIAL PRIMARY KEY,
    publish_id TEXT,
    channel TEXT NOT NULL,
    namespace TEXT NOT NULL DEFAULT '',
    instance_id TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
ALTER TABLE _pylon_cluster_outbox ADD COLUMN IF NOT EXISTS publish_id TEXT;
ALTER TABLE _pylon_cluster_outbox ADD COLUMN IF NOT EXISTS namespace TEXT NOT NULL DEFAULT '';
CREATE UNIQUE INDEX IF NOT EXISTS idx_pylon_cluster_outbox_publish_id
    ON _pylon_cluster_outbox (publish_id) WHERE publish_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_pylon_cluster_outbox_created_at
    ON _pylon_cluster_outbox (created_at);
DO $$
BEGIN
    REVOKE ALL ON TABLE _pylon_cluster_outbox FROM PUBLIC;
    REVOKE ALL ON SEQUENCE _pylon_cluster_outbox_id_seq FROM PUBLIC;
EXCEPTION WHEN insufficient_privilege THEN
    NULL;
END $$;
"#;

/// Pre-parsed connection config + optional rustls connector loaded ONCE off the
/// bus runtime so reconnects never block on filesystem PEM or OS cert reads.
#[derive(Clone)]
struct PgConnectTemplate {
    config: Config,
    tls: Option<MakeRustlsConnect>,
    redacted_target: String,
}

impl PgConnectTemplate {
    /// Load and parse the Postgres URL + TLS trust store on a bounded helper
    /// thread off the Tokio runtime so a stalled `sslrootcert` mount cannot
    /// block startup indefinitely or freeze bus tasks.
    fn load_bounded(url: &str) -> Result<Self, String> {
        let url_owned = url.to_string();
        let redacted_target = redact_url_credentials(url);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        thread::Builder::new()
            .name("pylon-pg-tls-init".into())
            .spawn(move || {
                let res = pg_connect_config_with_keepalives(
                    &url_owned,
                    PG_KEEPALIVE_IDLE,
                    PG_KEEPALIVE_INTERVAL,
                    PG_KEEPALIVE_RETRIES,
                );
                let _ = tx.send(res);
            })
            .map_err(|e| format!("spawn pg TLS config loader: {e}"))?;

        let (config, tls) = match rx.recv_timeout(CONNECT_SETUP_TIMEOUT) {
            Ok(Ok(pair)) => pair,
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                return Err(format!(
                    "pg_bus TLS/config load timed out after {}s",
                    CONNECT_SETUP_TIMEOUT.as_secs()
                ));
            }
        };
        Ok(Self {
            config,
            tls,
            redacted_target,
        })
    }
}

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

/// RAII handle owning a `tokio-postgres` connection driver task. Dropping the
/// handle immediately aborts the driver task and closes its TCP/TLS socket,
/// guaranteeing zero leaked sockets on setup timeout, reconnect, or shutdown.
struct ActiveClient {
    client: Client,
    driver: JoinHandle<()>,
}

impl Drop for ActiveClient {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

/// Active subscriber connection with a non-blocking notification channel and
/// overflow recovery signal fed by the connection driver task.
struct ActiveSubscriber {
    client: Client,
    notif_rx: tokio_mpsc::Receiver<String>,
    overflowed: Arc<AtomicBool>,
    overflow_notify: Arc<Notify>,
    driver: JoinHandle<()>,
}

impl Drop for ActiveSubscriber {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

/// Connect to Postgres and configure session timeouts inside a cancellable
/// `tokio::time::timeout` raced against `shutdown_notify`. Uses the pre-loaded
/// [`PgConnectTemplate`] so no blocking disk/TLS setup occurs on the bus thread.
async fn connect_bus_client(
    template: &PgConnectTemplate,
    shutdown: &AtomicBool,
    shutdown_notify: &Notify,
) -> Result<ActiveClient, String> {
    if shutdown.load(Ordering::Acquire) {
        return Err("pg_bus shutting down".into());
    }
    let config = template.config.clone();
    let tls_opt = template.tls.clone();

    let connect_fut = async move {
        let active = if let Some(tls) = tls_opt {
            let (client, connection) = config
                .connect(tls)
                .await
                .map_err(|e| format!("PG connect (TLS): {e}"))?;
            let driver = tokio::spawn(async move {
                if let Err(e) = connection.await {
                    debug!("[pg-bus] connection driver ended: {e}");
                }
            });
            ActiveClient { client, driver }
        } else {
            let (client, connection) = config
                .connect(NoTls)
                .await
                .map_err(|e| format!("PG connect: {e}"))?;
            let driver = tokio::spawn(async move {
                if let Err(e) = connection.await {
                    debug!("[pg-bus] connection driver ended: {e}");
                }
            });
            ActiveClient { client, driver }
        };
        active
            .client
            .batch_execute(PG_SESSION_TIMEOUTS_SQL)
            .await
            .map_err(|e| format!("configure pg_bus session timeouts: {e}"))?;
        Ok(active)
    };

    tokio::select! {
        biased;
        _ = shutdown_notify.notified() => Err("pg_bus shutting down".into()),
        res = tokio::time::timeout(CONNECT_SETUP_TIMEOUT, connect_fut) => match res {
            Ok(inner) => inner,
            Err(_) => Err(format!(
                "pg_bus connection setup timed out after {}s",
                CONNECT_SETUP_TIMEOUT.as_secs()
            )),
        },
    }
}

fn spawn_subscriber_driver<S, T>(
    mut connection: tokio_postgres::Connection<S, T>,
    ch_filter: String,
    notif_tx: tokio_mpsc::Sender<String>,
    overflowed: Arc<AtomicBool>,
    overflow_notify: Arc<Notify>,
    boot_arrived_ids: Arc<Mutex<Option<HashSet<i64>>>>,
) -> JoinHandle<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        while let Some(msg) = poll_fn(|cx| connection.poll_message(cx)).await {
            match msg {
                Ok(AsyncMessage::Notification(n)) => {
                    if n.channel() != ch_filter {
                        continue;
                    }
                    let payload = n.payload().to_string();
                    // During the brief boot `LISTEN → snapshot` window, record
                    // every arrived outbox ID unconditionally (independent of
                    // the 512-slot `notif_tx` buffer) so a startup burst cannot
                    // drop a pointer and misclassify a live commit as pre-boot.
                    if let Ok(mut guard) = boot_arrived_ids.lock() {
                        if let Some(set) = guard.as_mut() {
                            if let Ok(ptr) = decode_notification(&payload) {
                                set.insert(ptr.outbox_id);
                            }
                        }
                    }
                    // CRITICAL: Never `.await` on `notif_tx.send(...)` here!
                    // Suspending the connection driver stalls SQL query replies
                    // on the same connection. Use non-blocking `try_send`, and
                    // on `Full` signal durable outbox catch-up recovery instead.
                    match notif_tx.try_send(payload) {
                        Ok(()) => {}
                        Err(tokio_mpsc::error::TrySendError::Full(_)) => {
                            overflowed.store(true, Ordering::Release);
                            overflow_notify.notify_one();
                        }
                        Err(tokio_mpsc::error::TrySendError::Closed(_)) => break,
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    debug!("[pg-bus] subscriber connection driver ended: {e}");
                    break;
                }
            }
        }
    })
}

/// Connect a subscriber client, execute `LISTEN`, and (on boot) capture the
/// exact pre-activation commit-visibility set without a replay gap:
/// 1. Execute `LISTEN` FIRST so every commit after activation emits a `NOTIFY`.
/// 2. Query commit-visible rows within `OUTBOX_TTL`.
/// 3. Exclude every ID recorded in `boot_arrived_ids` (unconditionally
///    populated by the driver independent of the 512-slot queue) from
///    `boot_visible_ids` so startup bursts never misclassify live commits as
///    pre-subscription rows while genuinely pre-boot rows stay excluded.
async fn connect_subscriber_client(
    template: &PgConnectTemplate,
    channel: &str,
    namespace: &str,
    capture_boot_visible: bool,
    shutdown: &AtomicBool,
    shutdown_notify: &Notify,
) -> Result<(ActiveSubscriber, Vec<i64>, Vec<String>), String> {
    if shutdown.load(Ordering::Acquire) {
        return Err("pg_bus shutting down".into());
    }
    let config = template.config.clone();
    let tls_opt = template.tls.clone();
    let channel_owned = channel.to_string();
    let ns_owned = namespace.to_string();

    let setup_fut = async move {
        let (notif_tx, notif_rx) = tokio_mpsc::channel::<String>(MAX_PENDING_OUTBOX);
        let overflowed = Arc::new(AtomicBool::new(false));
        let overflow_notify = Arc::new(Notify::new());
        let boot_arrived_ids: Arc<Mutex<Option<HashSet<i64>>>> =
            Arc::new(Mutex::new(capture_boot_visible.then(HashSet::new)));
        let active_client;
        let driver = if let Some(tls) = tls_opt {
            let (client, connection) = config
                .connect(tls)
                .await
                .map_err(|e| format!("PG subscriber connect (TLS): {e}"))?;
            active_client = client;
            spawn_subscriber_driver(
                connection,
                channel_owned.clone(),
                notif_tx,
                Arc::clone(&overflowed),
                Arc::clone(&overflow_notify),
                Arc::clone(&boot_arrived_ids),
            )
        } else {
            let (client, connection) = config
                .connect(NoTls)
                .await
                .map_err(|e| format!("PG subscriber connect: {e}"))?;
            active_client = client;
            spawn_subscriber_driver(
                connection,
                channel_owned.clone(),
                notif_tx,
                Arc::clone(&overflowed),
                Arc::clone(&overflow_notify),
                Arc::clone(&boot_arrived_ids),
            )
        };

        let mut active = ActiveSubscriber {
            client: active_client,
            notif_rx,
            overflowed,
            overflow_notify,
            driver,
        };

        active
            .client
            .batch_execute(PG_SESSION_TIMEOUTS_SQL)
            .await
            .map_err(|e| format!("configure pg_bus subscriber session timeouts: {e}"))?;

        // Step 1: Activate `LISTEN` FIRST so any commit from this moment onward
        // emits a notification on this session.
        listen_channel(&active.client, &channel_owned).await?;

        // Step 2 & 3: Snapshot commit-visible rows within the retention window,
        // then remove any IDs that arrived via `NOTIFY` after `LISTEN` activated
        // (tracked unconditionally in `boot_arrived_ids` even on queue overflow).
        let mut boot_visible_ids = Vec::new();
        let mut initial_notifs = Vec::new();
        if capture_boot_visible {
            let rows = active
                .client
                .query(
                    "SELECT id FROM _pylon_cluster_outbox \
                     WHERE channel = $1 AND namespace = $2 \
                       AND created_at >= NOW() - INTERVAL '2 minutes'",
                    &[&channel_owned, &ns_owned],
                )
                .await
                .map_err(|e| format!("snapshot post-LISTEN outbox visibility: {e}"))?;
            let mut arrived_ids = boot_arrived_ids
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .unwrap_or_default();
            while let Ok(raw) = active.notif_rx.try_recv() {
                if let Ok(ptr) = decode_notification(&raw) {
                    arrived_ids.insert(ptr.outbox_id);
                }
                initial_notifs.push(raw);
            }
            boot_visible_ids.reserve(rows.len());
            for row in rows {
                let id: i64 = row.get(0);
                if !arrived_ids.contains(&id) {
                    boot_visible_ids.push(id);
                }
            }
        }

        Ok((active, boot_visible_ids, initial_notifs))
    };

    tokio::select! {
        biased;
        _ = shutdown_notify.notified() => Err("pg_bus shutting down".into()),
        res = tokio::time::timeout(CONNECT_SETUP_TIMEOUT, setup_fut) => match res {
            Ok(inner) => inner,
            Err(_) => Err(format!(
                "pg_bus subscriber setup timed out after {}s",
                CONNECT_SETUP_TIMEOUT.as_secs()
            )),
        },
    }
}

async fn ensure_outbox_table(client: &Client) -> Result<(), String> {
    tokio::time::timeout(QUERY_TIMEOUT, client.batch_execute(CREATE_OUTBOX_TABLE_SQL))
        .await
        .map_err(|_| "create _pylon_cluster_outbox timed out".to_string())?
        .map_err(|e| format!("create _pylon_cluster_outbox: {e}"))
}

async fn listen_channel(client: &Client, channel: &str) -> Result<(), String> {
    // `derive_channel` guarantees `[a-z0-9_]+` <= 63 bytes; double-quoting adds
    // defense-in-depth against any reserved word or future caller change.
    let quoted = format!("\"{}\"", channel.replace('"', "\"\""));
    client
        .batch_execute(&format!("LISTEN {quoted}"))
        .await
        .map_err(|e| format!("LISTEN {channel}: {e}"))
}

async fn publish_on_client(
    client: &mut Client,
    channel: &str,
    namespace: &str,
    message: &Outbound,
) -> Result<(), String> {
    // Store EVERY envelope in `_pylon_cluster_outbox` and emit ONLY an opaque
    // pointer via `pg_notify` inside ONE transaction so:
    //  1. Raw row/session data is never exposed over DB-wide Postgres NOTIFY.
    //  2. Outbox row visibility is atomic with NOTIFY delivery on COMMIT.
    //  3. `ON CONFLICT (publish_id) DO NOTHING` makes connection-drop retries
    //     idempotent when the first attempt already committed before reply.
    let op = async {
        let tx = client
            .transaction()
            .await
            .map_err(|e| format!("pg_bus outbox begin tx: {e}"))?;
        let maybe_row = tx
            .query_opt(
                "INSERT INTO _pylon_cluster_outbox (publish_id, channel, namespace, instance_id, payload) \
                 VALUES ($1, $2, $3, $4, $5) \
                 ON CONFLICT (publish_id) WHERE publish_id IS NOT NULL DO NOTHING \
                 RETURNING id",
                &[
                    &message.publish_id,
                    &channel,
                    &namespace,
                    &message.instance_id,
                    &message.json,
                ],
            )
            .await
            .map_err(|e| format!("pg_bus outbox insert: {e}"))?;
        if let Some(row) = maybe_row {
            let outbox_id: i64 = row.get(0);
            let pointer = serde_json::to_string(&OutboxPointer {
                outbox_id,
                instance_id: message.instance_id.clone(),
            })
            .map_err(|e| format!("serialize outbox pointer: {e}"))?;
            tx.execute("SELECT pg_notify($1, $2)", &[&channel, &pointer])
                .await
                .map_err(|e| format!("pg_notify outbox pointer: {e}"))?;
        }
        tx.commit()
            .await
            .map_err(|e| format!("pg_bus outbox commit: {e}"))?;
        Ok(())
    };

    tokio::time::timeout(QUERY_TIMEOUT, op)
        .await
        .map_err(|_| "pg_bus publish query timed out".to_string())?
}

/// Time-bounded replay & duplicate defense tied strictly to SQL eligibility.
///
/// Entries are expired ONLY once older than `SEEN_RETENTION` (strictly longer
/// than Postgres's 2-minute `OUTBOX_TTL` query window), so:
/// - No delivered row can EVER be replayed while still eligible in SQL (CWE-294).
/// - No numeric ID floor exists, so out-of-order lower-ID first deliveries
///   ALWAYS succeed.
/// - `boot_visible_ids` blocks replay of rows already committed before `LISTEN`,
///   and clears automatically once past `SEEN_RETENTION`.
struct OutboxSeenTracker {
    boot_visible_ids: HashSet<i64>,
    boot_at: Instant,
    seen_ids: HashSet<i64>,
    id_order: VecDeque<(i64, Instant)>,
    seen_publish_ids: HashSet<String>,
    publish_order: VecDeque<(String, Instant)>,
    retention: Duration,
}

impl OutboxSeenTracker {
    fn new(boot_visible_ids: impl IntoIterator<Item = i64>) -> Self {
        Self::with_retention(boot_visible_ids, SEEN_RETENTION)
    }

    fn with_retention(
        boot_visible_ids: impl IntoIterator<Item = i64>,
        retention: Duration,
    ) -> Self {
        Self {
            boot_visible_ids: boot_visible_ids.into_iter().collect(),
            boot_at: Instant::now(),
            seen_ids: HashSet::new(),
            id_order: VecDeque::new(),
            seen_publish_ids: HashSet::new(),
            publish_order: VecDeque::new(),
            retention,
        }
    }

    fn prune_expired(&mut self, now: Instant) {
        if !self.boot_visible_ids.is_empty()
            && now.saturating_duration_since(self.boot_at) >= self.retention
        {
            // All pre-boot rows are now older than the SQL 2-minute TTL window.
            self.boot_visible_ids.clear();
        }
        while let Some((_, ts)) = self.id_order.front() {
            if now.saturating_duration_since(*ts) >= self.retention {
                if let Some((evicted, _)) = self.id_order.pop_front() {
                    self.seen_ids.remove(&evicted);
                }
            } else {
                break;
            }
        }
        while let Some((_, ts)) = self.publish_order.front() {
            if now.saturating_duration_since(*ts) >= self.retention {
                if let Some((evicted, _)) = self.publish_order.pop_front() {
                    self.seen_publish_ids.remove(&evicted);
                }
            } else {
                break;
            }
        }
    }

    /// Cheap pre-lookup filter: returns `false` if this outbox ID was already
    /// commit-visible at boot or already delivered. Never rejects an unseen
    /// lower ID that committed out of order.
    fn should_fetch(&self, outbox_id: i64) -> bool {
        !self.boot_visible_ids.contains(&outbox_id) && !self.seen_ids.contains(&outbox_id)
    }

    /// Mark an outbox ID (and optional `publish_id`) as delivered. Returns
    /// `false` if pre-boot or already seen (caller must skip dispatch).
    fn record_delivered(&mut self, outbox_id: i64, publish_id: Option<&str>) -> bool {
        let now = Instant::now();
        self.prune_expired(now);
        if self.boot_visible_ids.contains(&outbox_id) || !self.seen_ids.insert(outbox_id) {
            return false;
        }
        self.id_order.push_back((outbox_id, now));
        if let Some(pid) = publish_id.filter(|s| !s.is_empty()) {
            if !self.seen_publish_ids.insert(pid.to_string()) {
                return false;
            }
            self.publish_order.push_back((pid.to_string(), now));
        }
        true
    }
}

/// Classify a `tokio_postgres::Error` during outbox lookup as transient (retain
/// pointer and reconnect) vs non-retryable (log error and discard pointer so
/// permanent permission/schema errors cannot wedge delivery forever).
fn is_transient_lookup_error(err: &tokio_postgres::Error) -> bool {
    if err.is_closed() {
        return true;
    }
    let Some(db_err) = err.as_db_error() else {
        // I/O, TLS, socket EOF, timeout without a SQLSTATE → transient.
        return true;
    };
    let code = db_err.code().code();
    code.starts_with("08")
        || code.starts_with("40")
        || code.starts_with("53")
        || code.starts_with("57")
        || code == "55P03"
}

/// An encoded envelope for the outbox.
struct Outbound {
    publish_id: String,
    instance_id: String,
    json: String,
}

impl Outbound {
    /// `None`, with a log line, when the envelope cannot go out.
    fn new(envelope: &Envelope) -> Option<Self> {
        Self::within(envelope, MAX_ENVELOPE_BYTES)
    }

    fn within(envelope: &Envelope, max_bytes: usize) -> Option<Self> {
        let encode = |envelope: &Envelope| match serde_json::to_string(envelope) {
            Ok(json) => Some(json),
            Err(e) => {
                error!(kind = %envelope.kind, error = %e, "[pg-bus] envelope not sent");
                None
            }
        };
        let mut json = encode(envelope)?;
        if json.len() > max_bytes {
            let Some(notice) = envelope.notice() else {
                error!(
                    kind = %envelope.kind,
                    bytes = json.len(),
                    max_bytes,
                    "[pg-bus] envelope not sent: it is too large"
                );
                return None;
            };
            json = encode(&notice)?;
        }
        Some(Self {
            publish_id: random_hex_id(),
            instance_id: envelope.instance_id.clone(),
            json,
        })
    }
}

struct PublishReq {
    message: Outbound,
    ack: oneshot::Sender<()>,
}

/// Room traffic for the other servers. When it is full, the oldest presence
/// update goes first: the next one replaces it.
#[derive(Default)]
struct PresenceQueue {
    waiting: Mutex<VecDeque<(bool, Outbound)>>,
    added: Notify,
    dropped: AtomicU64,
}

impl PresenceQueue {
    fn push(&self, envelope: &Envelope) {
        let replaceable = envelope.payload.get("type").and_then(|v| v.as_str()) == Some("presence");
        let Some(message) = Outbound::new(envelope) else {
            return;
        };
        let full = {
            let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
            let full = waiting.len() >= PRESENCE_QUEUE_CAP;
            if full {
                let oldest = waiting.iter().position(|(r, _)| *r).unwrap_or(0);
                waiting.remove(oldest);
            }
            waiting.push_back((replaceable, message));
            full
        };
        if full {
            let dropped = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
            if dropped.is_power_of_two() {
                warn!(
                    dropped,
                    "[pg-bus] room events arrive faster than Postgres takes them; dropped the oldest"
                );
            }
        }
        self.added.notify_one();
    }

    async fn next(&self) -> Outbound {
        loop {
            let first = self
                .waiting
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front();
            if let Some((_, message)) = first {
                return message;
            }
            self.added.notified().await;
        }
    }
}

/// Postgres `LISTEN`/`NOTIFY`-backed [`ClusterBus`].
pub struct PgBus {
    channel: String,
    instance_id: String,
    publish_tx: Mutex<Option<tokio_mpsc::Sender<PublishReq>>>,
    presence: Arc<PresenceQueue>,
    best_effort_tx: Mutex<Option<tokio_mpsc::Sender<Outbound>>>,
    handlers: Arc<Mutex<Vec<SubscriberHandler>>>,
    deferred_drain: bool,
    drain_ready: Arc<AtomicBool>,
    drain_notify: Arc<Notify>,
    shutdown: Arc<AtomicBool>,
    shutdown_notify: Arc<Notify>,
}

impl PgBus {
    /// Connect to Postgres and start the background publish & `LISTEN` tasks.
    /// The subscriber drain gate opens as soon as the first handler is
    /// registered via [`ClusterBus::subscribe`].
    ///
    /// Requires a **session-affine** Postgres endpoint (direct Postgres or
    /// session-mode pooler — not a transaction-mode pooler). Boot-time
    /// failures (including cancellable setup timeouts) return `Err` so the
    /// caller fails fast instead of silently degrading to single-machine mode.
    pub fn connect(url: &str, namespace: Option<&str>) -> Result<Self, String> {
        Self::connect_with_mode(url, namespace, false)
    }

    /// Connect to Postgres with a deferred startup drain gate: incoming peer
    /// pointers are buffered (with durable outbox overflow catch-up) until the
    /// caller invokes [`PgBus::start_draining`] after ALL startup subscribers
    /// (e.g. both shard host and datastore fanout) have registered.
    pub fn connect_deferred(url: &str, namespace: Option<&str>) -> Result<Self, String> {
        Self::connect_with_mode(url, namespace, true)
    }

    /// Release any startup notifications buffered while handlers were wiring up.
    pub fn start_draining(&self) {
        self.drain_ready.store(true, Ordering::Release);
        self.drain_notify.notify_waiters();
    }

    fn connect_with_mode(
        url: &str,
        namespace: Option<&str>,
        deferred_drain: bool,
    ) -> Result<Self, String> {
        let channel = derive_channel(namespace);
        let ns_exact = normalized_namespace(namespace);
        let instance_id = random_hex_id();

        // Load Postgres config + TLS trust anchors ONCE off the bus runtime
        // under a bounded deadline; reconnects reuse this in-memory template.
        let template = PgConnectTemplate::load_bounded(url)?;

        let handlers: Arc<Mutex<Vec<SubscriberHandler>>> = Arc::new(Mutex::new(Vec::new()));
        let drain_ready = Arc::new(AtomicBool::new(false));
        let drain_notify = Arc::new(Notify::new());
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_notify = Arc::new(Notify::new());

        let (pub_tx, pub_rx) = tokio_mpsc::channel::<PublishReq>(PUBLISH_QUEUE_CAP);
        let (be_tx, be_rx) = tokio_mpsc::channel::<Outbound>(BEST_EFFORT_QUEUE_CAP);
        let presence = Arc::new(PresenceQueue::default());
        let (boot_tx, boot_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);

        // Dedicated non-Tokio OS thread with a BOUNDED handoff channel for
        // subscriber callback execution:
        // - Runs outside Tokio so synchronous Postgres calls inside handlers
        //   (e.g. `session-changed` -> `lift_admin`) never panic.
        // - Bounded (`DISPATCH_QUEUE_CAP`) so slow callbacks apply backpressure
        //   to subscriber draining without blocking the PG connection driver.
        let (dispatch_tx, mut dispatch_rx) = tokio_mpsc::channel::<Envelope>(DISPATCH_QUEUE_CAP);
        {
            let handlers_ref = Arc::clone(&handlers);
            let shutdown_ref = Arc::clone(&shutdown);
            thread::Builder::new()
                .name("pylon-pg-bus-dispatch".into())
                .spawn(move || {
                    while let Some(env) = dispatch_rx.blocking_recv() {
                        if shutdown_ref.load(Ordering::Acquire) {
                            break;
                        }
                        dispatch_envelope(&handlers_ref, env);
                    }
                })
                .map_err(|e| format!("spawn pylon-pg-bus-dispatch: {e}"))?;
        }

        {
            let template_owned = template.clone();
            let channel_owned = channel.clone();
            let ns_owned = ns_exact.clone();
            let instance_owned = instance_id.clone();
            let drain_ready_ref = Arc::clone(&drain_ready);
            let drain_notify_ref = Arc::clone(&drain_notify);
            let presence_ref = Arc::clone(&presence);
            let shutdown_ref = Arc::clone(&shutdown);
            let shutdown_notify_ref = Arc::clone(&shutdown_notify);

            thread::Builder::new()
                .name("pylon-pg-bus".into())
                .spawn(move || {
                    let rt = match tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        Ok(r) => r,
                        Err(e) => {
                            let _ = boot_tx.send(Err(format!("build pg-bus runtime: {e}")));
                            return;
                        }
                    };
                    rt.block_on(async move {
                        let pub_active = match connect_bus_client(
                            &template_owned,
                            &shutdown_ref,
                            &shutdown_notify_ref,
                        )
                        .await
                        {
                            Ok(c) => c,
                            Err(e) => {
                                let _ = boot_tx.send(Err(e));
                                return;
                            }
                        };
                        if let Err(e) = ensure_outbox_table(&pub_active.client).await {
                            let _ = boot_tx.send(Err(e));
                            return;
                        }
                        match tokio::time::timeout(
                            QUERY_TIMEOUT,
                            pub_active.client.execute(OUTBOX_TTL_SQL, &[]),
                        )
                        .await
                        {
                            Ok(Ok(_)) => {}
                            Ok(Err(e)) => {
                                debug!("[pg-bus] initial outbox prune failed: {e}");
                            }
                            Err(e) => {
                                debug!("[pg-bus] initial outbox prune timed out: {e}");
                            }
                        }

                        let (sub_active, boot_visible_ids, initial_notifs) =
                            match connect_subscriber_client(
                                &template_owned,
                                &channel_owned,
                                &ns_owned,
                                true,
                                &shutdown_ref,
                                &shutdown_notify_ref,
                            )
                            .await
                            {
                                Ok(v) => v,
                                Err(e) => {
                                    let _ = boot_tx.send(Err(e));
                                    return;
                                }
                            };

                        let _ = boot_tx.send(Ok(()));

                        let pub_task = tokio::spawn(publish_loop(
                            template_owned.clone(),
                            channel_owned.clone(),
                            ns_owned.clone(),
                            Some(pub_active),
                            pub_rx,
                            presence_ref,
                            Arc::clone(&shutdown_ref),
                            Arc::clone(&shutdown_notify_ref),
                        ));
                        let sub_task = tokio::spawn(subscriber_loop(
                            template_owned.clone(),
                            channel_owned.clone(),
                            ns_owned.clone(),
                            instance_owned,
                            Some(sub_active),
                            boot_visible_ids,
                            initial_notifs,
                            dispatch_tx,
                            drain_ready_ref,
                            drain_notify_ref,
                            Arc::clone(&shutdown_ref),
                            Arc::clone(&shutdown_notify_ref),
                        ));
                        let be_task = tokio::spawn(best_effort_loop(
                            template_owned,
                            channel_owned,
                            ns_owned,
                            be_rx,
                            Arc::clone(&shutdown_ref),
                            Arc::clone(&shutdown_notify_ref),
                        ));

                        let _ = tokio::join!(pub_task, sub_task, be_task);
                    });
                })
                .map_err(|e| format!("spawn pylon-pg-bus: {e}"))?;
        }

        // Wait for boot verification (bounded inside the runtime by
        // `CONNECT_SETUP_TIMEOUT` per connection, with an outer safety margin).
        match boot_rx.recv_timeout(CONNECT_SETUP_TIMEOUT * 3) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                shutdown.store(true, Ordering::Release);
                shutdown_notify.notify_waiters();
                return Err(e);
            }
            Err(_) => {
                shutdown.store(true, Ordering::Release);
                shutdown_notify.notify_waiters();
                return Err("pg_bus boot timed out".into());
            }
        }

        info!(
            channel = %channel,
            instance_id = %instance_id,
            target = %template.redacted_target,
            ttl_secs = OUTBOX_TTL.as_secs(),
            "[pg-bus] Postgres LISTEN/NOTIFY cluster bus connected"
        );

        Ok(Self {
            channel,
            instance_id,
            publish_tx: Mutex::new(Some(pub_tx)),
            presence,
            best_effort_tx: Mutex::new(Some(be_tx)),
            handlers,
            deferred_drain,
            drain_ready,
            drain_notify,
            shutdown,
            shutdown_notify,
        })
    }

    pub fn channel(&self) -> &str {
        &self.channel
    }
}

impl Drop for PgBus {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.shutdown_notify.notify_waiters();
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
        if envelope.kind == "presence" {
            return self.presence.push(envelope);
        }
        let Some(message) = Outbound::new(envelope) else {
            return;
        };
        let tx = {
            let guard = self.publish_tx.lock().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let Some(tx) = tx else {
            return;
        };
        let (ack_tx, mut ack_rx) = oneshot::channel::<()>();
        let req = PublishReq {
            message,
            ack: ack_tx,
        };
        // Bounded synchronous enqueue + ack wait so transient queue bursts
        // backpressure up to `PUBLISH_WAIT_TIMEOUT` instead of dropping
        // reliable envelopes immediately, while never hanging callers past
        // the deadline.
        let deadline = Instant::now() + PUBLISH_WAIT_TIMEOUT;
        let mut pending_req = req;
        loop {
            match tx.try_send(pending_req) {
                Ok(()) => break,
                Err(tokio_mpsc::error::TrySendError::Closed(_)) => {
                    warn!(
                        channel = %self.channel,
                        "[pg-bus] publish channel closed; dropping envelope"
                    );
                    return;
                }
                Err(tokio_mpsc::error::TrySendError::Full(returned)) => {
                    if Instant::now() >= deadline {
                        warn!(
                            channel = %self.channel,
                            timeout_ms = PUBLISH_WAIT_TIMEOUT.as_millis() as u64,
                            "[pg-bus] publish queue remained full past wait deadline; dropping envelope"
                        );
                        return;
                    }
                    pending_req = returned;
                    thread::sleep(Duration::from_millis(1));
                }
            }
        }
        loop {
            match ack_rx.try_recv() {
                Ok(()) | Err(oneshot::error::TryRecvError::Closed) => break,
                Err(oneshot::error::TryRecvError::Empty) => {
                    if Instant::now() >= deadline {
                        warn!(
                            channel = %self.channel,
                            timeout_ms = PUBLISH_WAIT_TIMEOUT.as_millis() as u64,
                            "[pg-bus] publish wait deadline exceeded; returning to caller"
                        );
                        break;
                    }
                    thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    fn try_publish(&self, envelope: &Envelope) -> bool {
        let Some(message) = Outbound::new(envelope) else {
            return false;
        };
        let guard = match self.best_effort_tx.try_lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        let Some(tx) = guard.as_ref() else {
            return false;
        };
        tx.try_send(message).is_ok()
    }

    fn subscribe(&self, handler: SubscriberHandler) {
        self.handlers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(handler);
        if !self.deferred_drain {
            self.drain_ready.store(true, Ordering::Release);
            self.drain_notify.notify_waiters();
        }
    }

    fn instance_id(&self) -> &str {
        &self.instance_id
    }
}

async fn publish_loop(
    template: PgConnectTemplate,
    channel: String,
    namespace: String,
    mut active: Option<ActiveClient>,
    mut rx: tokio_mpsc::Receiver<PublishReq>,
    presence: Arc<PresenceQueue>,
    shutdown: Arc<AtomicBool>,
    shutdown_notify: Arc<Notify>,
) {
    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        // In this order: changes and session events go before room traffic.
        let (message, ack) = tokio::select! {
            biased;
            _ = shutdown_notify.notified() => break,
            maybe = rx.recv() => match maybe {
                Some(r) => (r.message, Some(r.ack)),
                None => break,
            },
            message = presence.next() => (message, None),
        };

        let mut published = false;
        if let Some(a) = active.as_mut() {
            if publish_on_client(&mut a.client, &channel, &namespace, &message)
                .await
                .is_ok()
            {
                published = true;
            } else {
                active = None;
            }
        }
        if !published && !shutdown.load(Ordering::Acquire) {
            match connect_bus_client(&template, &shutdown, &shutdown_notify).await {
                Ok(mut fresh) => {
                    if let Err(e) = ensure_outbox_table(&fresh.client).await {
                        warn!("[pg-bus] reconnect outbox check failed: {e}");
                    }
                    // Same `publish_id`: if the previous attempt committed
                    // before its response was lost, `ON CONFLICT DO NOTHING`
                    // avoids inserting or notifying a second time.
                    if let Err(e) =
                        publish_on_client(&mut fresh.client, &channel, &namespace, &message).await
                    {
                        warn!("[pg-bus] publish failed after reconnect: {e}");
                    } else {
                        active = Some(fresh);
                    }
                }
                Err(e) => {
                    warn!(
                        target = %template.redacted_target,
                        error = %e,
                        "[pg-bus] publish reconnect failed; dropping envelope"
                    );
                }
            }
        }
        if let Some(ack) = ack {
            let _ = ack.send(());
        }
    }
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
/// When the in-memory queue reaches `MAX_PENDING_OUTBOX`, marks a fresh
/// durable catch-up scan (`need_outbox_scan = true`, `scan_after_id = 0`) so
/// unread rows are replayed in `ORDER BY id ASC` without losing lower-ID rows
/// committed during the overflow gap.
fn enqueue_notifications(
    raw_batch: Vec<String>,
    instance_id: &str,
    seen: &OutboxSeenTracker,
    pending_outbox: &mut VecDeque<OutboxPointer>,
    need_outbox_scan: &mut bool,
    scan_after_id: &mut i64,
    scan_retry_at: &mut Option<Instant>,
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
                    *need_outbox_scan = true;
                    *scan_after_id = 0;
                    *scan_retry_at = None;
                } else {
                    pending_outbox.push_back(ptr);
                }
            }
            Err(e) => {
                warn!(error = %e, "[pg-bus] skipping malformed or non-pointer notification payload");
            }
        }
    }
}

enum ScanPageOutcome {
    /// Page had fewer than `OUTBOX_SCAN_PAGE_SIZE` rows; full window covered.
    Complete,
    /// Page was full; caller should continue scanning from updated `scan_after_id`.
    MorePages,
    /// Transient transport/timeout error; reconnect and resume from `scan_after_id`.
    TransientError,
    /// Non-transient SQL/permission error; keep recovery pending and retry after
    /// backoff without blocking ordinary notification delivery.
    RetryLater,
    /// Bus shutting down or dispatch channel closed.
    Shutdown,
}

/// Reserve a bounded dispatch slot before marking an envelope delivered.
async fn reserve_dispatch_permit<'a>(
    dispatch_tx: &'a tokio_mpsc::Sender<Envelope>,
    shutdown: &AtomicBool,
    shutdown_notify: &Notify,
) -> Option<tokio_mpsc::Permit<'a, Envelope>> {
    let notified = shutdown_notify.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if shutdown.load(Ordering::Acquire) {
        return None;
    }
    tokio::select! {
        biased;
        _ = &mut notified => None,
        res = dispatch_tx.reserve() => res.ok(),
    }
}

/// What a recovery scan keeps across reconnects.
struct ScanLimits {
    /// Payload bytes to ask for in one query. Halved after each timeout.
    group_bytes: i64,
    /// The row that was read alone and timed out, and how often.
    slow_row: Option<(i64, u32)>,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            group_bytes: SCAN_GROUP_BYTES,
            slow_row: None,
        }
    }
}

impl ScanLimits {
    /// How many of `sizes` fit one query. Always the first.
    fn group_len(&self, sizes: impl Iterator<Item = i64>) -> usize {
        let mut total = 0i64;
        sizes
            .take_while(|size| {
                let first = total == 0;
                total = total.saturating_add((*size).max(1));
                first || total <= self.group_bytes
            })
            .count()
    }

    /// A read of `ids` timed out. True when its only row must be left out.
    fn timed_out(&mut self, ids: &[i64]) -> bool {
        if let [id] = ids {
            let times = match self.slow_row {
                Some((slow, times)) if slow == *id => times + 1,
                _ => 1,
            };
            self.slow_row = Some((*id, times));
            return times >= MAX_ROW_TIMEOUTS;
        }
        self.group_bytes = (self.group_bytes / 2).max(1);
        false
    }
}

enum ScanQueryError {
    Shutdown,
    TimedOut,
    Failed(tokio_postgres::Error),
}

async fn scan_query(
    client: &Client,
    sql: &str,
    params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    shutdown_notify: &Notify,
) -> Result<Vec<tokio_postgres::Row>, ScanQueryError> {
    tokio::select! {
        biased;
        _ = shutdown_notify.notified() => Err(ScanQueryError::Shutdown),
        res = tokio::time::timeout(QUERY_TIMEOUT, client.query(sql, params)) => match res {
            Ok(Ok(rows)) => Ok(rows),
            // The server's statement_timeout.
            Ok(Err(e)) if e.code() == Some(&tokio_postgres::error::SqlState::QUERY_CANCELED) => {
                Err(ScanQueryError::TimedOut)
            }
            Ok(Err(e)) => Err(ScanQueryError::Failed(e)),
            Err(_) => Err(ScanQueryError::TimedOut),
        },
    }
}

fn scan_failure(error: ScanQueryError, after_id: i64) -> ScanPageOutcome {
    match error {
        ScanQueryError::Shutdown => ScanPageOutcome::Shutdown,
        ScanQueryError::TimedOut => {
            warn!(
                after_id,
                "[pg-bus] outbox recovery read timed out; reconnecting"
            );
            ScanPageOutcome::TransientError
        }
        ScanQueryError::Failed(e) if is_transient_lookup_error(&e) => {
            warn!(error = %e, after_id, "[pg-bus] transient outbox recovery error; reconnecting");
            ScanPageOutcome::TransientError
        }
        ScanQueryError::Failed(e) => {
            error!(error = %e, after_id, "[pg-bus] outbox recovery error; scheduling backed-off retry");
            ScanPageOutcome::RetryLater
        }
    }
}

/// Recover one bounded page (`OUTBOX_SCAN_PAGE_SIZE`) of unread peer rows from
/// `_pylon_cluster_outbox` in ascending ID order after an in-memory notification
/// overflow or reconnect, preserving `scan_after_id` progress across retries.
///
/// The page lists the rows with their sizes. Only the payloads of rows not yet
/// delivered are read, a few megabytes at a time.
#[allow(clippy::too_many_arguments)]
async fn recover_outbox_scan_page(
    client: &Client,
    channel: &str,
    namespace: &str,
    instance_id: &str,
    scan_after_id: &mut i64,
    limits: &mut ScanLimits,
    seen: &mut OutboxSeenTracker,
    dispatch_tx: &tokio_mpsc::Sender<Envelope>,
    shutdown: &AtomicBool,
    shutdown_notify: &Notify,
) -> ScanPageOutcome {
    if shutdown.load(Ordering::Acquire) {
        return ScanPageOutcome::Shutdown;
    }
    let after_id = *scan_after_id;
    let rows = match scan_query(
        client,
        "SELECT id, publish_id, instance_id, octet_length(payload)::bigint \
         FROM _pylon_cluster_outbox \
         WHERE channel = $1 AND namespace = $2 \
           AND id > $3 AND instance_id <> $4 \
           AND created_at >= NOW() - INTERVAL '2 minutes' \
         ORDER BY id ASC \
         LIMIT $5",
        &[
            &channel,
            &namespace,
            &after_id,
            &instance_id,
            &OUTBOX_SCAN_PAGE_SIZE,
        ],
        shutdown_notify,
    )
    .await
    {
        Ok(rows) => rows,
        Err(e) => return scan_failure(e, after_id),
    };
    let full_page = rows.len() as i64 >= OUTBOX_SCAN_PAGE_SIZE;
    let last_row_id = rows.last().map(|r| r.get::<_, i64>(0));
    // Exclude already-seen rows BEFORE awaiting any dispatch slot so an
    // earlier row's `record_delivered` cannot prune an already-delivered ID
    // out of `seen` while a later row of the same page is still waiting.
    let mut candidates: VecDeque<(i64, Option<String>, String, i64)> = rows
        .into_iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
        .filter(|(id, ..)| seen.should_fetch(*id))
        .collect();
    while !candidates.is_empty() {
        if shutdown.load(Ordering::Acquire) {
            return ScanPageOutcome::Shutdown;
        }
        let n = limits.group_len(candidates.iter().map(|(.., size)| *size));
        let ids: Vec<i64> = candidates.iter().take(n).map(|(id, ..)| *id).collect();
        let mut payloads: HashMap<i64, String> = match scan_query(
            client,
            "SELECT id, payload FROM _pylon_cluster_outbox WHERE id = ANY($1)",
            &[&ids],
            shutdown_notify,
        )
        .await
        {
            Ok(rows) => rows.into_iter().map(|r| (r.get(0), r.get(1))).collect(),
            Err(e) => {
                if matches!(e, ScanQueryError::TimedOut) && limits.timed_out(&ids) {
                    error!(
                        outbox_id = ids[0],
                        "[pg-bus] outbox row left out: every read of it timed out"
                    );
                    seen.record_delivered(ids[0], None);
                }
                return scan_failure(e, *scan_after_id);
            }
        };
        for (id, publish_id, row_instance_id, _) in candidates.drain(..n) {
            if shutdown.load(Ordering::Acquire) {
                return ScanPageOutcome::Shutdown;
            }
            // A row that is gone expired between the two reads. The second
            // check of `seen` is for a duplicate ID within the page.
            let payload = payloads.remove(&id);
            if let Some(payload) = payload.filter(|_| seen.should_fetch(id)) {
                match serde_json::from_str::<Envelope>(&payload) {
                    Ok(env) if env.instance_id == row_instance_id => {
                        let Some(permit) =
                            reserve_dispatch_permit(dispatch_tx, shutdown, shutdown_notify).await
                        else {
                            return ScanPageOutcome::Shutdown;
                        };
                        if seen.should_fetch(id) && seen.record_delivered(id, publish_id.as_deref())
                        {
                            permit.send(env);
                        }
                    }
                    Ok(_) => warn!(
                        outbox_id = id,
                        "[pg-bus] outbox envelope instance_id mismatch; skipping"
                    ),
                    Err(e) => {
                        warn!(outbox_id = id, error = %e, "[pg-bus] malformed outbox envelope JSON")
                    }
                }
            }
            *scan_after_id = (*scan_after_id).max(id);
        }
    }
    if let Some(last_id) = last_row_id {
        *scan_after_id = (*scan_after_id).max(last_id);
    }
    if full_page {
        ScanPageOutcome::MorePages
    } else {
        ScanPageOutcome::Complete
    }
}

#[allow(clippy::too_many_arguments)]
async fn subscriber_loop(
    template: PgConnectTemplate,
    channel: String,
    namespace: String,
    instance_id: String,
    mut active: Option<ActiveSubscriber>,
    boot_visible_ids: Vec<i64>,
    initial_notifs: Vec<String>,
    dispatch_tx: tokio_mpsc::Sender<Envelope>,
    drain_ready: Arc<AtomicBool>,
    drain_notify: Arc<Notify>,
    shutdown: Arc<AtomicBool>,
    shutdown_notify: Arc<Notify>,
) {
    let mut backoff = Duration::from_millis(200);
    let max_backoff = Duration::from_secs(5);
    let mut pending_outbox: VecDeque<OutboxPointer> = VecDeque::new();
    let mut seen = OutboxSeenTracker::new(boot_visible_ids);
    let mut need_outbox_scan = false;
    let mut scan_after_id: i64 = 0;
    let mut scan_limits = ScanLimits::default();
    let mut scan_backoff = Duration::from_secs(1);
    let mut scan_retry_at: Option<Instant> = None;
    let mut defer_followup_scan = false;

    if !initial_notifs.is_empty() {
        enqueue_notifications(
            initial_notifs,
            &instance_id,
            &seen,
            &mut pending_outbox,
            &mut need_outbox_scan,
            &mut scan_after_id,
            &mut scan_retry_at,
        );
    }

    let mut prune_ticker = tokio::time::interval(OUTBOX_PRUNE_INTERVAL);
    prune_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    prune_ticker.tick().await; // consume immediate first tick (boot already pruned)

    let mut heartbeat_ticker = tokio::time::interval(SUBSCRIBER_HEARTBEAT);
    heartbeat_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    heartbeat_ticker.tick().await;

    while !shutdown.load(Ordering::Acquire) {
        let sub = match active.as_mut() {
            Some(s) => s,
            None => match connect_subscriber_client(
                &template,
                &channel,
                &namespace,
                false,
                &shutdown,
                &shutdown_notify,
            )
            .await
            {
                Ok((s, _, _)) => {
                    info!(channel = %channel, "[pg-bus] subscriber reconnected");
                    backoff = Duration::from_millis(200);
                    // Every reconnect introduces a new notification gap: a
                    // lower-ID peer transaction may have committed while
                    // disconnected, so restart scan coverage from 0 even if a
                    // previous scan was mid-way. `seen` prevents replays.
                    need_outbox_scan = true;
                    scan_after_id = 0;
                    scan_retry_at = None;
                    active = Some(s);
                    active.as_mut().unwrap()
                }
                Err(e) => {
                    if shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    warn!(
                        channel = %channel,
                        target = %template.redacted_target,
                        error = %e,
                        retry_ms = backoff.as_millis() as u64,
                        "[pg-bus] subscriber reconnect failed"
                    );
                    tokio::select! {
                        biased;
                        _ = shutdown_notify.notified() => break,
                        _ = tokio::time::sleep(backoff) => {}
                    }
                    backoff = (backoff * 2).min(max_backoff);
                    continue;
                }
            },
        };

        if sub.overflowed.swap(false, Ordering::AcqRel) {
            // A fresh notification-buffer overflow creates a new gap; drain
            // stale driver-queued pointers so the channel regains headroom,
            // and restart recovery coverage from 0 while relying on `seen` for
            // dedup.
            while sub.notif_rx.try_recv().is_ok() {}
            need_outbox_scan = true;
            scan_after_id = 0;
            scan_retry_at = None;
        }

        // Drain durable recovery pages and pending outbox pointers ONLY once
        // all startup subscribers are ready (`drain_ready`).
        if drain_ready.load(Ordering::Acquire) {
            let scan_due = need_outbox_scan
                && !defer_followup_scan
                && scan_retry_at.is_none_or(|when| Instant::now() >= when);
            if scan_due {
                let mut scan_transient_err = false;
                let mut scan_stopped = false;
                loop {
                    match recover_outbox_scan_page(
                        &sub.client,
                        &channel,
                        &namespace,
                        &instance_id,
                        &mut scan_after_id,
                        &mut scan_limits,
                        &mut seen,
                        &dispatch_tx,
                        &shutdown,
                        &shutdown_notify,
                    )
                    .await
                    {
                        ScanPageOutcome::Complete => {
                            scan_limits = ScanLimits::default();
                            if sub.overflowed.swap(false, Ordering::AcqRel) {
                                // Drain the driver queue so it regains headroom
                                // and yield through the main `select!` once to
                                // service queued notifications and due timers
                                // before starting the follow-up sweep from 0.
                                while sub.notif_rx.try_recv().is_ok() {}
                                scan_after_id = 0;
                                scan_backoff = Duration::from_secs(1);
                                scan_retry_at = None;
                                defer_followup_scan = true;
                                break;
                            }
                            need_outbox_scan = false;
                            scan_after_id = 0;
                            scan_backoff = Duration::from_secs(1);
                            scan_retry_at = None;
                            break;
                        }
                        ScanPageOutcome::MorePages => {
                            scan_backoff = Duration::from_secs(1);
                            continue;
                        }
                        ScanPageOutcome::TransientError => {
                            scan_transient_err = true;
                            break;
                        }
                        ScanPageOutcome::RetryLater => {
                            // Keep `need_outbox_scan = true` with preserved
                            // `scan_after_id` and retry with bounded backoff
                            // without blocking live pointer delivery.
                            scan_retry_at = Some(Instant::now() + scan_backoff);
                            scan_backoff = (scan_backoff * 2).min(Duration::from_secs(30));
                            break;
                        }
                        ScanPageOutcome::Shutdown => {
                            scan_stopped = true;
                            break;
                        }
                    }
                }
                if scan_stopped {
                    active = None;
                    break;
                }
                if scan_transient_err {
                    active = None;
                    continue;
                }
            }

            let mut outbox_err = false;
            let mut stopped = false;
            while let Some(ptr) = pending_outbox.front().cloned() {
                if shutdown.load(Ordering::Acquire) {
                    stopped = true;
                    break;
                }
                if !seen.should_fetch(ptr.outbox_id) {
                    pending_outbox.pop_front();
                    continue;
                }
                let params: [&(dyn tokio_postgres::types::ToSql + Sync); 3] =
                    [&ptr.outbox_id, &channel, &namespace];
                let lookup_fut = tokio::time::timeout(
                    QUERY_TIMEOUT,
                    sub.client.query_opt(
                        "SELECT publish_id, instance_id, payload \
                         FROM _pylon_cluster_outbox \
                         WHERE id = $1 AND channel = $2 AND namespace = $3 \
                           AND created_at >= NOW() - INTERVAL '2 minutes'",
                        &params,
                    ),
                );
                let lookup = tokio::select! {
                    biased;
                    _ = shutdown_notify.notified() => {
                        stopped = true;
                        break;
                    }
                    res = lookup_fut => res,
                };
                if shutdown.load(Ordering::Acquire) {
                    stopped = true;
                    break;
                }
                match lookup {
                    Ok(Ok(Some(row))) => {
                        let publish_id: Option<String> = row.get(0);
                        let row_instance_id: String = row.get(1);
                        let payload: String = row.get(2);
                        if row_instance_id == instance_id {
                            pending_outbox.pop_front();
                            continue;
                        }
                        match serde_json::from_str::<Envelope>(&payload) {
                            Ok(env) => {
                                if env.instance_id != row_instance_id {
                                    warn!(
                                        outbox_id = ptr.outbox_id,
                                        "[pg-bus] outbox envelope instance_id mismatch; skipping"
                                    );
                                    pending_outbox.pop_front();
                                    continue;
                                }
                                // Reserve bounded handoff slot BEFORE marking
                                // delivered or popping `pending_outbox` so slow
                                // callbacks apply backpressure without data loss.
                                let Some(permit) = reserve_dispatch_permit(
                                    &dispatch_tx,
                                    &shutdown,
                                    &shutdown_notify,
                                )
                                .await
                                else {
                                    stopped = true;
                                    break;
                                };
                                pending_outbox.pop_front();
                                if seen.record_delivered(ptr.outbox_id, publish_id.as_deref()) {
                                    permit.send(env);
                                }
                            }
                            Err(e) => {
                                warn!(
                                    outbox_id = ptr.outbox_id,
                                    error = %e,
                                    "[pg-bus] malformed outbox envelope JSON"
                                );
                                pending_outbox.pop_front();
                            }
                        }
                    }
                    Ok(Ok(None)) => {
                        pending_outbox.pop_front();
                        debug!(
                            outbox_id = ptr.outbox_id,
                            "[pg-bus] outbox row missing, expired, or namespace-mismatched"
                        );
                    }
                    Ok(Err(e)) => {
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
                    Err(_) => {
                        warn!(
                            outbox_id = ptr.outbox_id,
                            "[pg-bus] outbox lookup timed out; reconnecting and retrying"
                        );
                        outbox_err = true;
                        break;
                    }
                }
            }
            if stopped {
                active = None;
                break;
            }
            if outbox_err {
                active = None;
                continue;
            }
        }

        let overflow_notify = Arc::clone(&sub.overflow_notify);
        let waiting_for_handlers = (!pending_outbox.is_empty() || need_outbox_scan)
            && !drain_ready.load(Ordering::Acquire);
        let scan_retry_sleep = scan_retry_at
            .map(|when| tokio::time::sleep_until(tokio::time::Instant::from_std(when)));

        tokio::select! {
            biased;
            _ = shutdown_notify.notified() => {
                active = None;
                break;
            }
            _ = drain_notify.notified(), if waiting_for_handlers => {
                // Startup handlers finished attaching — loop to drain immediately.
            }
            _ = async {
                if let Some(s) = scan_retry_sleep {
                    s.await;
                }
            }, if need_outbox_scan && scan_retry_at.is_some() && drain_ready.load(Ordering::Acquire) => {
                scan_retry_at = None;
            }
            _ = overflow_notify.notified() => {
                if sub.overflowed.swap(false, Ordering::AcqRel) {
                    while sub.notif_rx.try_recv().is_ok() {}
                    need_outbox_scan = true;
                    scan_after_id = 0;
                    scan_retry_at = None;
                }
            }
            _ = prune_ticker.tick() => {
                let prune_fut = tokio::time::timeout(
                    QUERY_TIMEOUT,
                    sub.client.execute(OUTBOX_TTL_SQL, &[]),
                );
                tokio::select! {
                    biased;
                    _ = shutdown_notify.notified() => {
                        active = None;
                        break;
                    }
                    res = prune_fut => {
                        match res {
                            Ok(Ok(_)) => {}
                            Ok(Err(e)) => {
                                debug!("[pg-bus] periodic outbox prune failed: {e}");
                            }
                            Err(e) => {
                                debug!("[pg-bus] periodic outbox prune timed out: {e}");
                            }
                        }
                    }
                }
                seen.prune_expired(Instant::now());
            }
            maybe_raw = sub.notif_rx.recv() => {
                match maybe_raw {
                    Some(first) => {
                        let mut batch = vec![first];
                        while batch.len() < 128 {
                            match sub.notif_rx.try_recv() {
                                Ok(next) => batch.push(next),
                                Err(_) => break,
                            }
                        }
                        enqueue_notifications(
                            batch,
                            &instance_id,
                            &seen,
                            &mut pending_outbox,
                            &mut need_outbox_scan,
                            &mut scan_after_id,
                            &mut scan_retry_at,
                        );
                    }
                    None => {
                        warn!(channel = %channel, "[pg-bus] subscriber connection closed; reconnecting");
                        active = None;
                    }
                }
            }
            _ = heartbeat_ticker.tick() => {
                let hb_fut = tokio::time::timeout(
                    QUERY_TIMEOUT,
                    sub.client.simple_query("SELECT 1"),
                );
                let hb = tokio::select! {
                    biased;
                    _ = shutdown_notify.notified() => {
                        active = None;
                        break;
                    }
                    res = hb_fut => res,
                };
                match hb {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => {
                        warn!(channel = %channel, error = %e, "[pg-bus] subscriber heartbeat failed; reconnecting");
                        active = None;
                    }
                    Err(_) => {
                        warn!(channel = %channel, "[pg-bus] subscriber heartbeat timed out; reconnecting");
                        active = None;
                    }
                }
            }
            _ = tokio::task::yield_now(), if defer_followup_scan => {}
        }
        defer_followup_scan = false;
    }
    drop(active);
}

async fn best_effort_loop(
    template: PgConnectTemplate,
    channel: String,
    namespace: String,
    mut rx: tokio_mpsc::Receiver<Outbound>,
    shutdown: Arc<AtomicBool>,
    shutdown_notify: Arc<Notify>,
) {
    let mut active: Option<ActiveClient> = None;
    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let message = tokio::select! {
            biased;
            _ = shutdown_notify.notified() => break,
            maybe = rx.recv() => match maybe {
                Some(item) => item,
                None => break,
            },
        };

        if active.is_none() {
            match connect_bus_client(&template, &shutdown, &shutdown_notify).await {
                Ok(c) => {
                    let _ = ensure_outbox_table(&c.client).await;
                    active = Some(c);
                }
                Err(e) => {
                    debug!("[pg-bus] best-effort connect failed; dropping envelope: {e}");
                    continue;
                }
            }
        }
        if let Some(a) = active.as_mut() {
            if let Err(e) = publish_on_client(&mut a.client, &channel, &namespace, &message).await {
                debug!("[pg-bus] best-effort publish failed; resetting conn: {e}");
                active = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_outbox_table_sql_preserves_do_block_whitespace() {
        assert!(
            CREATE_OUTBOX_TABLE_SQL.contains("BEGIN\n"),
            "DO block BEGIN must remain separated from REVOKE"
        );
        assert!(
            CREATE_OUTBOX_TABLE_SQL.contains("THEN\n"),
            "EXCEPTION THEN must remain separated from NULL"
        );
        assert!(!CREATE_OUTBOX_TABLE_SQL.contains("BEGINREVOKE"));
        assert!(!CREATE_OUTBOX_TABLE_SQL.contains("THENNULL"));
        assert!(CREATE_OUTBOX_TABLE_SQL.contains("pg_advisory_xact_lock"));
        assert!(CREATE_OUTBOX_TABLE_SQL.contains("REVOKE ALL ON TABLE _pylon_cluster_outbox"));
    }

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
    fn a_scan_reads_payloads_in_groups_and_halves_them_after_a_timeout() {
        let mut limits = ScanLimits::default();
        let mib = 1024 * 1024;
        assert_eq!(limits.group_len([2 * mib, 2 * mib, 1].into_iter()), 2);
        assert_eq!(limits.group_len([8 * mib, 1].into_iter()), 1);
        assert!(!limits.timed_out(&[1, 2]));
        assert_eq!(limits.group_len([2 * mib, 2 * mib].into_iter()), 1);
        // One row that never arrives is left out in the end.
        assert!(!limits.timed_out(&[7]));
        assert!(!limits.timed_out(&[7]));
        assert!(limits.timed_out(&[7]));
        assert!(!limits.timed_out(&[8]));
    }

    #[test]
    fn a_change_that_is_too_large_goes_out_as_a_notice() {
        let change = Envelope::change(
            "a",
            &pylon_sync::ChangeEvent {
                seq: 9,
                entity: "Doc".into(),
                row_id: "d1".into(),
                kind: pylon_sync::ChangeKind::Update,
                data: Some(serde_json::json!({ "body": "x".repeat(2000) })),
                prev_data: None,
                timestamp: "t".into(),
            },
        );
        let read = |max: usize| -> Envelope {
            serde_json::from_str(&Outbound::within(&change, max).unwrap().json).unwrap()
        };
        assert!(read(10_000).as_change().is_some());
        assert_eq!(read(1000).as_change_notice().unwrap().seq, 9);
        let large = Envelope::presence("a", serde_json::json!({ "d": "x".repeat(2000) }));
        assert!(Outbound::within(&large, 1000).is_none());
    }

    #[test]
    fn a_full_presence_queue_drops_the_oldest_update_and_keeps_messages() {
        let queue = PresenceQueue::default();
        let event = |kind: &str, n: usize| {
            Envelope::presence("a", serde_json::json!({ "type": kind, "n": n }))
        };
        queue.push(&event("broadcast", 0));
        for n in 1..=PRESENCE_QUEUE_CAP {
            queue.push(&event("presence", n));
        }
        let waiting = queue.waiting.lock().unwrap();
        assert_eq!(waiting.len(), PRESENCE_QUEUE_CAP);
        assert_eq!(queue.dropped.load(Ordering::Relaxed), 1);
        assert!(waiting[0].1.json.contains("broadcast"));
        assert!(waiting[1].1.json.contains("\"n\":2"));
    }

    #[test]
    #[ignore]
    fn live_recovery_scan_reads_large_backlogs() {
        let url = std::env::var("PYLON_TEST_PG_URL")
            .expect("set PYLON_TEST_PG_URL to run live pg_bus test");
        let ns = format!("test_{}", random_hex_id());
        let a = PgBus::connect(&url, Some(&ns)).unwrap();
        // The gate stays shut, so `b` buffers its pointers and scans.
        let b = PgBus::connect_deferred(&url, Some(&ns)).unwrap();
        let got = Arc::new(Mutex::new(Vec::new()));
        {
            let got = Arc::clone(&got);
            b.subscribe(Arc::new(move |e| {
                got.lock().unwrap().push(e.payload["n"].as_u64().unwrap())
            }));
        }
        let body = "x".repeat(100_000);
        let total = MAX_PENDING_OUTBOX as u64 + 100;
        for n in 0..total {
            a.publish(&Envelope {
                instance_id: a.instance_id().to_string(),
                kind: "test".into(),
                payload: serde_json::json!({ "n": n, "body": body }),
            });
        }
        b.start_draining();
        let deadline = Instant::now() + Duration::from_secs(30);
        while got.lock().unwrap().len() < total as usize && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(25));
        }
        let mut got = got.lock().unwrap().clone();
        got.sort_unstable();
        assert_eq!(got, (0..total).collect::<Vec<_>>());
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
    fn seen_tracker_blocks_boot_visible_and_duplicates_for_full_retention_without_numeric_floor() {
        // Boot snapshot observed ID 42 already committed, while ID 41 was still
        // in-flight (NOT in boot_visible_ids).
        let mut seen = OutboxSeenTracker::new(vec![42]);
        let mut pending = VecDeque::new();
        let mut need_scan = false;

        let boot_replay = serde_json::to_string(&OutboxPointer {
            outbox_id: 42,
            instance_id: "peer-1".into(),
        })
        .unwrap();
        let late_commit_41 = serde_json::to_string(&OutboxPointer {
            outbox_id: 41,
            instance_id: "peer-1".into(),
        })
        .unwrap();
        let self_43 = serde_json::to_string(&OutboxPointer {
            outbox_id: 43,
            instance_id: "self-1".into(),
        })
        .unwrap();
        let peer_44 = serde_json::to_string(&OutboxPointer {
            outbox_id: 44,
            instance_id: "peer-1".into(),
        })
        .unwrap();

        let mut scan_after_id = 0i64;
        let mut scan_retry_at = None;
        enqueue_notifications(
            vec![boot_replay, late_commit_41, self_43, peer_44],
            "self-1",
            &seen,
            &mut pending,
            &mut need_scan,
            &mut scan_after_id,
            &mut scan_retry_at,
        );
        assert!(!need_scan);
        // 42 blocked (pre-boot), 43 blocked (self), 41 and 44 accepted in exact arrival order!
        let ids: Vec<i64> = pending.iter().map(|p| p.outbox_id).collect();
        assert_eq!(ids, vec![41, 44]);

        // Duplicate outbox_id or duplicate publish_id is rejected for the full
        // retention window (no count-based eviction while row is eligible!).
        assert!(seen.record_delivered(44, Some("pub-a")));
        assert!(!seen.should_fetch(44));
        assert!(!seen.record_delivered(44, Some("pub-a")));
        assert!(!seen.record_delivered(45, Some("pub-a")));

        // An unseen lower ID (e.g. long-running tx ID 40 committing late) MUST
        // STILL be accepted for first delivery (no numeric floor!).
        assert!(seen.should_fetch(40));
        assert!(seen.record_delivered(40, Some("pub-late")));

        // Overflowing the in-memory pending queue triggers a fresh durable outbox
        // scan from 0 (resetting any in-progress cursor and retry backoff)
        // instead of silently evicting the oldest pointer.
        let mut overflow_q = VecDeque::new();
        let mut overflow_flag = true;
        let mut overflow_after_id = 200i64;
        let mut overflow_retry_at = Some(Instant::now() + Duration::from_secs(10));
        let batch: Vec<String> = (1000..1000 + MAX_PENDING_OUTBOX as i64 + 5)
            .map(|id| {
                serde_json::to_string(&OutboxPointer {
                    outbox_id: id,
                    instance_id: "peer-1".into(),
                })
                .unwrap()
            })
            .collect();
        enqueue_notifications(
            batch,
            "self-1",
            &seen,
            &mut overflow_q,
            &mut overflow_flag,
            &mut overflow_after_id,
            &mut overflow_retry_at,
        );
        assert!(overflow_flag);
        assert_eq!(overflow_after_id, 0);
        assert!(overflow_retry_at.is_none());
        assert_eq!(overflow_q.front().unwrap().outbox_id, 1000);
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
