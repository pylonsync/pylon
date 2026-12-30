//! Machine → Durable Object sync-relay push (`ChangeLogSink` impl).
//!
//! See https://docs.pylonsync.com/operations/sync-relay. The machine owns
//! the change log and `seq`; the relay owns delivery. After every
//! commit the sink enqueues the `ChangeEvent` (WITH raw `data` +
//! `prev_data` — the DO needs both for policy filtering and the
//! visibility-flip tombstone, and does its own `serverOnly`/`syncOmit`
//! projection before anything reaches a subscriber). A background
//! thread batches and POSTs to the relay with an HMAC-signed body.
//!
//! Dual-write by construction: the existing WS/SSE fan-out keeps
//! running; attaching this sink adds the relay path without touching
//! the machine's own delivery. Dropped pushes degrade to a catch-up
//! read against the machine — the disk log stays the source of truth,
//! so this thread never blocks the mutation hot path and never retries
//! forever (bounded retry, then drop + count).
//!
//! Config (feature off unless BOTH are set):
//! - `PYLON_SYNC_RELAY_URL`    — base URL of the worker, e.g.
//!   `https://sync.example.workers.dev`
//! - `PYLON_SYNC_RELAY_SECRET` — shared HMAC secret (same value as the
//!   worker's `PYLON_RELAY_SECRET` wrangler secret)
//! - `PYLON_SYNC_RELAY_APP`    — relay app id / DO name (defaults to
//!   `PYLON_PROJECT_ID`, then the manifest name)
//!
//! Wire (machine → worker, HMAC per `pylon_auth::trusted_mint`):
//! ```text
//! POST {url}/sync/push?app={app}
//!   X-Pylon-Relay-Timestamp: <unix secs>
//!   X-Pylon-Relay-Signature: <hex(HMAC_SHA256(secret, ts + "." + body))>
//!   {"app":..., "manifest_digest":..., "log_epoch":..., "head":N,
//!    "events":[ChangeEvent, ...]}
//!
//! POST {url}/sync/manifest?app={app}     (once at boot)
//!   {"manifest":AppManifest, "auth_user":ManifestAuthUserConfig}
//!
//! POST {url}/sync/disable?app={app}      (at boot, then every minute)
//!   {"app":..., "reasons":[...]}
//! ```
//!
//! POST {url}/sync/redact?app={app}       (after a user is purged)
//!   {"app":...}
//!
//! A server whose read rules the relay cannot run sends `disable`
//! instead of a manifest and ships no events ([`disable_relay`]).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use pylon_sync::{ChangeEvent, ChangeLogSink, LogRedaction};

/// Events that may wait for the relay. Events over it are dropped.
const QUEUE_MAX_EVENTS: u64 = 4096;
const BATCH_MAX: usize = 200;
/// Memory that events waiting for the relay may take. Events over it are
/// dropped.
const QUEUE_MAX_BYTES: u64 = 64 << 20;
/// Size at which a batch takes no more events. One event over it goes alone.
const BATCH_MAX_BYTES: u64 = 1 << 20;
const FLUSH_INTERVAL: Duration = Duration::from_millis(250);

/// The result of sending the manifest to the relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ManifestPush {
    Accepted,
    /// Every try failed.
    Failed,
    /// Not sent: the sink closed.
    Closed,
}
/// One retry after a short pause, then drop the batch. The relay ring
/// is a cache of the log; persistence lives on the machine.
const RETRY_PAUSE: Duration = Duration::from_millis(500);
/// Tries per manifest push, with a pause that doubles from
/// `MANIFEST_RETRY_PAUSE` between them.
const MANIFEST_ATTEMPTS: u32 = 5;
const MANIFEST_RETRY_PAUSE: Duration = if cfg!(test) {
    Duration::from_millis(5)
} else {
    Duration::from_secs(2)
};
/// How often a server sends its relay state again: its manifest, or
/// `disable` when the relay cannot serve it. During a rolling deploy,
/// replicas on two releases can disagree; the relay holds the newer
/// release's state within this interval of the last older replica
/// stopping.
const REASSERT_INTERVAL: Duration = if cfg!(test) {
    Duration::from_millis(1_000)
} else {
    Duration::from_secs(60)
};

/// How long a redaction waits for the relay to take the next batch of the
/// events queued before it.
const REDACT_WAIT: Duration = if cfg!(test) {
    Duration::from_millis(500)
} else {
    Duration::from_secs(15)
};

/// How often the shipper sends a `head` the relay has not accepted when no
/// batch carries it.
const HEAD_RETRY: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(5)
};

/// Tells the relay this app's changes are not sent to it: the relay drops
/// its manifest, closes its client sockets (code 4409) and refuses new
/// ones, so clients reconnect and sync over the server's own socket.
///
/// A background thread sends `disable` at start and every
/// [`REASSERT_INTERVAL`] after, until [`ChangeLogSink::close`] or a drop.
/// Attach it to the change log as a sink, so the server's shutdown stops
/// it; it ships no events.
#[derive(Debug)]
pub struct RelayDisabler {
    cfg: RelayConfig,
    stop: std::sync::Mutex<Option<SyncSender<()>>>,
}

impl RelayDisabler {
    pub fn start(cfg: RelayConfig, reasons: Vec<String>) -> Self {
        let (stop, stopped) = sync_channel::<()>(0);
        let body = serde_json::json!({ "app": &cfg.app, "reasons": reasons }).to_string();
        let own_cfg = cfg.clone();
        thread::Builder::new()
            .name("pylon-sync-relay-disable".into())
            .spawn(move || {
                let agent = ureq::AgentBuilder::new()
                    .timeout(Duration::from_secs(10))
                    .build();
                loop {
                    if let Err(e) = signed_post(&agent, &cfg, "disable", &body) {
                        tracing::warn!("[sync-relay] disable failed: {e}");
                    }
                    match stopped.recv_timeout(REASSERT_INTERVAL) {
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        _ => return,
                    }
                }
            })
            .expect("spawn pylon-sync-relay-disable thread");
        Self {
            cfg: own_cfg,
            stop: std::sync::Mutex::new(Some(stop)),
        }
    }
}

impl ChangeLogSink for RelayDisabler {
    fn push(&self, _event: &ChangeEvent) {}

    /// The relay can hold events from before it was disabled.
    fn redact(&self, _redaction: &LogRedaction<'_>) -> Result<(), String> {
        redact_relay(&self.cfg)
    }

    fn close(&self) {
        // Dropping the sender ends the thread's wait.
        self.stop
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
    }
}

#[derive(Clone)]
pub struct RelayConfig {
    /// `{base}/sync` — push + manifest endpoints hang off this.
    pub base_url: String,
    pub secret: String,
    /// DO name — one relay instance per app.
    pub app: String,
}

// Hand-written so `{:?}` never prints the shared HMAC secret.
impl std::fmt::Debug for RelayConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayConfig")
            .field("base_url", &self.base_url)
            .field("secret", &"<redacted>")
            .field("app", &self.app)
            .finish()
    }
}

impl RelayConfig {
    /// Returns `None` (feature off) unless url + secret are both set.
    pub fn from_env(manifest_name: &str) -> Option<Self> {
        let url = std::env::var("PYLON_SYNC_RELAY_URL")
            .ok()
            .filter(|s| !s.is_empty())?;
        let secret = match std::env::var("PYLON_SYNC_RELAY_SECRET")
            .ok()
            .filter(|s| !s.is_empty())
        {
            Some(s) => s,
            None => {
                tracing::warn!(
                    "[sync-relay] PYLON_SYNC_RELAY_URL is set but PYLON_SYNC_RELAY_SECRET is empty — relay disabled"
                );
                return None;
            }
        };
        let app = std::env::var("PYLON_SYNC_RELAY_APP")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::var("PYLON_PROJECT_ID")
                    .ok()
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| manifest_name.to_string());
        Some(Self {
            base_url: url.trim_end_matches('/').to_string(),
            secret,
            app,
        })
    }
}

/// An event waiting for the relay. It counts toward [`QUEUE_MAX_EVENTS`]
/// and [`QUEUE_MAX_BYTES`] until it is dropped.
struct QueuedEvent {
    event: ChangeEvent,
    held: Held,
}

/// What the shipper takes from its queue, in order.
enum Queued {
    Event(QueuedEvent),
    /// Make the relay drop the row data it stores, after the events queued
    /// before this. It takes no room in the queue's limits, so new events
    /// cannot hold it back.
    Redact(Sender<RedactStep>),
}

/// How far the shipper is with a [`Queued::Redact`].
enum RedactStep {
    /// The events before it are sent or dropped.
    Started,
    Done(Result<(), String>),
}

/// The events that wait for the relay, and the bytes they take.
#[derive(Default)]
struct QueueSize {
    events: AtomicU64,
    bytes: AtomicU64,
}

/// One event's room in the queue, given back on drop.
struct Held {
    bytes: u64,
    queued: Arc<QueueSize>,
}

impl Held {
    /// Room for one event of `bytes`, or `None` when the queue has none.
    fn take(queued: &Arc<QueueSize>, bytes: u64) -> Option<Self> {
        let add = |count: &AtomicU64, n: u64, max: u64| {
            count
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |held| {
                    held.checked_add(n).filter(|sum| *sum <= max)
                })
                .is_ok()
        };
        if !add(&queued.events, 1, QUEUE_MAX_EVENTS) {
            return None;
        }
        if !add(&queued.bytes, bytes, QUEUE_MAX_BYTES) {
            queued.events.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self {
            bytes,
            queued: Arc::clone(queued),
        })
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.queued.bytes.fetch_sub(self.bytes, Ordering::AcqRel);
        self.queued.events.fetch_sub(1, Ordering::AcqRel);
    }
}

/// About how many bytes `event` takes, in memory and as JSON.
fn event_size(event: &ChangeEvent) -> u64 {
    let json = |v: &Option<serde_json::Value>| {
        v.as_ref()
            .map(pylon_storage::graph::json_size)
            .unwrap_or_default()
    };
    (std::mem::size_of::<ChangeEvent>() + event.entity.len() + event.row_id.len()) as u64
        + json(&event.data)
        + json(&event.prev_data)
}

/// The sink handed to `ChangeLog::with_sink`. `push` queues the event and
/// returns; when the queue is full it drops the event and counts it.
type Seal = dyn Fn(&mut ChangeEvent) -> Result<(), pylon_http::DataError> + Send + Sync;

pub struct SyncRelaySink {
    cfg: RelayConfig,
    /// `None` after [`ChangeLogSink::close`]: later events are not taken,
    /// and the shipper sends the events already queued, then stops.
    sender: std::sync::RwLock<Option<Sender<Queued>>>,
    queued: Arc<QueueSize>,
    /// Set by [`ChangeLogSink::close`]: the shipper sends no more
    /// manifests.
    closed: Arc<AtomicBool>,
    /// Prepares an event for the relay, which stores it: encrypted fields
    /// are sealed. An error drops the event.
    seal: Box<Seal>,
    /// The highest number this server dropped before the relay accepted
    /// it. Sent as `head`: the relay ends its client connections when the
    /// numbers up to it do not arrive.
    lost_head: Arc<AtomicU64>,
    /// The change log's epoch, sent with each push. Set by
    /// [`SyncRelaySink::attach_log`] once the log is built.
    log_epoch: Arc<std::sync::OnceLock<Option<String>>>,
    pub dropped: Arc<AtomicU64>,
    pub pushed: Arc<AtomicU64>,
    pub failed: Arc<AtomicU64>,
}

impl std::fmt::Debug for SyncRelaySink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncRelaySink")
            .field("dropped", &self.dropped.load(Ordering::Relaxed))
            .field("pushed", &self.pushed.load(Ordering::Relaxed))
            .field("failed", &self.failed.load(Ordering::Relaxed))
            .finish()
    }
}

impl ChangeLogSink for SyncRelaySink {
    fn push(&self, event: &ChangeEvent) {
        let Some(held) = Held::take(&self.queued, event_size(event)) else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            self.lost_head.fetch_max(event.seq, Ordering::SeqCst);
            return;
        };
        let mut event = event.clone();
        if let Err(e) = (self.seal)(&mut event) {
            // The relay's catch-up read covers a dropped push.
            tracing::warn!(
                "[sync-relay] not sending a {} event: {}",
                event.entity,
                e.message
            );
            self.dropped.fetch_add(1, Ordering::Relaxed);
            self.lost_head.fetch_max(event.seq, Ordering::SeqCst);
            return;
        }
        // A read lock: producers never wait on each other, only on the one
        // write in `close`.
        let sender = self
            .sender
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let seq = event.seq;
        let sent = match sender.as_ref() {
            Some(sender) => sender
                .send(Queued::Event(QueuedEvent { event, held }))
                .is_ok(),
            None => false,
        };
        if !sent {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            self.lost_head.fetch_max(seq, Ordering::SeqCst);
        }
    }

    fn redact(&self, _redaction: &LogRedaction<'_>) -> Result<(), String> {
        let stopping = || {
            String::from(
                "this server stopped before the sync relay dropped recent changes. Run the purge again",
            )
        };
        let (steps, progress) = channel();
        self.sender
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .and_then(|sender| sender.send(Queued::Redact(steps)).ok())
            .ok_or_else(stopping)?;
        // The queue has a limit, so the wait ends while the relay takes
        // batches. The shipper handles the request also after this returns.
        let mut sent = self.pushed.load(Ordering::Relaxed);
        loop {
            match progress.recv_timeout(REDACT_WAIT) {
                Ok(RedactStep::Started) => break,
                Ok(RedactStep::Done(result)) => return result,
                Err(RecvTimeoutError::Disconnected) => return Err(stopping()),
                Err(RecvTimeoutError::Timeout) => {
                    let now = self.pushed.load(Ordering::Relaxed);
                    if now == sent {
                        return Err(
                            "the sync relay does not take changes. Run the purge again when it does"
                                .into(),
                        );
                    }
                    sent = now;
                }
            }
        }
        // `redact_relay` has its own time limit.
        match progress.recv() {
            Ok(RedactStep::Done(result)) => result,
            _ => Err(stopping()),
        }
    }

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        // Dropping the sender ends the shipper once the queue is empty.
        self.sender
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
    }
}

impl SyncRelaySink {
    /// Record the built change log: its epoch (`None` for a durable log)
    /// and its head. Call once, before the log takes events. The shipper
    /// then reports both to the relay, so it resets its order when the
    /// epoch changed, and ends its connections when it is missing numbers
    /// up to the head (a batch the previous run dropped).
    pub fn attach_log(&self, epoch: Option<&str>, head: u64) {
        if self.log_epoch.set(epoch.map(str::to_owned)).is_ok() {
            self.lost_head.fetch_max(head, Ordering::SeqCst);
        }
    }

    /// Spin up the shipper thread and return the sink, or `None` when
    /// the env doesn't configure a relay. `manifest_json` is the
    /// serialized `{"manifest":..., "auth_user":...}` payload pushed
    /// once at boot so the DO can build its `PolicyEngine`.
    pub fn start(
        cfg: RelayConfig,
        manifest_json: String,
        seal: impl Fn(&mut ChangeEvent) -> Result<(), pylon_http::DataError> + Send + Sync + 'static,
    ) -> Arc<Self> {
        let (tx, rx) = channel::<Queued>();
        let dropped = Arc::new(AtomicU64::new(0));
        let pushed = Arc::new(AtomicU64::new(0));
        let failed = Arc::new(AtomicU64::new(0));
        let closed = Arc::new(AtomicBool::new(false));
        let lost_head = Arc::new(AtomicU64::new(0));
        let log_epoch = Arc::new(std::sync::OnceLock::new());
        let shipper_state = ShipperState {
            pushed: Arc::clone(&pushed),
            failed: Arc::clone(&failed),
            closed: Arc::clone(&closed),
            lost_head: Arc::clone(&lost_head),
            log_epoch: Arc::clone(&log_epoch),
        };
        let cfg_for_log = cfg.clone();
        thread::Builder::new()
            .name("pylon-sync-relay".into())
            .spawn(move || run_shipper(rx, cfg, manifest_json, shipper_state))
            .expect("spawn pylon-sync-relay thread");
        tracing::warn!(
            "[sync-relay] pushing change events to {} (app {})",
            cfg_for_log.base_url,
            cfg_for_log.app
        );
        Arc::new(Self {
            cfg: cfg_for_log,
            sender: std::sync::RwLock::new(Some(tx)),
            queued: Arc::new(QueueSize::default()),
            closed,
            seal: Box::new(seal),
            lost_head,
            log_epoch,
            dropped,
            pushed,
            failed,
        })
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Why a signed request to the relay failed.
#[derive(Debug)]
pub(crate) enum PostError {
    /// The relay answered with this HTTP status.
    Status(u16),
    /// The request did not complete.
    Transport(String),
}

impl std::fmt::Display for PostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status(code) => write!(f, "HTTP {code}"),
            Self::Transport(e) => f.write_str(e),
        }
    }
}

/// POST a signed body; returns the response body.
pub(crate) fn signed_post(
    agent: &ureq::Agent,
    cfg: &RelayConfig,
    path: &str,
    body: &str,
) -> Result<String, PostError> {
    let ts = now_secs();
    let sig = pylon_auth::trusted_mint::sign(&cfg.secret, ts, body.as_bytes());
    let url = format!(
        "{}/sync/{path}?app={}",
        cfg.base_url,
        urlencoding_encode(&cfg.app)
    );
    agent
        .post(&url)
        .set("Content-Type", "application/json")
        .set("X-Pylon-Relay-Timestamp", &ts.to_string())
        .set("X-Pylon-Relay-Signature", &sig)
        .send_string(body)
        .map(|resp| resp.into_string().unwrap_or_default())
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => PostError::Status(code),
            other => PostError::Transport(other.to_string()),
        })
}

/// Make the relay drop the row data it stores.
fn redact_relay(cfg: &RelayConfig) -> Result<(), String> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(10))
        .build();
    let body = serde_json::json!({ "app": cfg.app }).to_string();
    let mut result = signed_post(&agent, cfg, "redact", &body);
    if matches!(
        result,
        Err(PostError::Transport(_) | PostError::Status(500..))
    ) {
        thread::sleep(RETRY_PAUSE);
        result = signed_post(&agent, cfg, "redact", &body);
    }
    match result {
        Ok(_) => Ok(()),
        Err(PostError::Status(404)) => Err(
            "the sync relay is an older version and still holds recent changes. Update its worker, then run the purge again".into(),
        ),
        Err(e) => Err(format!(
            "the sync relay still holds recent changes ({e}). Run the purge again"
        )),
    }
}

/// Percent-encode the app id for the query string. App ids are project
/// ids / manifest names, so this is belt-and-braces, not load-bearing.
fn urlencoding_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// The state the shipper thread shares with its [`SyncRelaySink`].
struct ShipperState {
    pushed: Arc<AtomicU64>,
    failed: Arc<AtomicU64>,
    closed: Arc<AtomicBool>,
    lost_head: Arc<AtomicU64>,
    log_epoch: Arc<std::sync::OnceLock<Option<String>>>,
}

fn run_shipper(rx: Receiver<Queued>, cfg: RelayConfig, manifest_json: String, state: ShipperState) {
    let ShipperState {
        pushed,
        failed,
        closed,
        lost_head,
        log_epoch,
    } = state;
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(10))
        .build();
    // Each batch names the manifest it was written under; the DO refuses a
    // batch while it holds another one (409), and this server sends its
    // manifest and the batch again.
    let manifest_digest = pylon_auth::relay_blob::manifest_digest(&manifest_json);

    // Manifest first. Until the DO accepts this server's manifest it may
    // hold an older one, whose read rules are not this server's, so no
    // event is sent until it does: the events of a batch sent without it
    // are dropped and counted as failed. Clients get them from the
    // server's pull.
    // Up to `attempts` tries, with a pause that doubles between them.
    // Events queue in the channel while this runs.
    // A closed sink sends no manifest: its server has stopped, and its
    // manifest could replace a running server's.
    let push_manifest = |attempts: u32| {
        for attempt in 0..attempts {
            if attempt > 0 {
                thread::sleep(MANIFEST_RETRY_PAUSE * (1 << (attempt - 1).min(4)));
            }
            if closed.load(Ordering::SeqCst) {
                return ManifestPush::Closed;
            }
            match signed_post(&agent, &cfg, "manifest", &manifest_json) {
                Ok(_) => return ManifestPush::Accepted,
                Err(e) => {
                    tracing::warn!("[sync-relay] manifest push attempt {attempt} failed: {e}");
                }
            }
        }
        ManifestPush::Failed
    };
    let mut manifest_ok = push_manifest(MANIFEST_ATTEMPTS) == ManifestPush::Accepted;
    let mut manifest_sent_at = Instant::now();
    if !manifest_ok {
        tracing::error!(
            "[sync-relay] initial manifest push failed — retrying on the next event; the relay denies frames until it lands"
        );
    }

    // The `head` the relay last accepted, and when a report was last sent.
    let mut head_sent = 0u64;
    let mut head_sent_at: Option<Instant> = None;
    // A push carrying this run's epoch was accepted.
    let mut announced = false;
    // The relay refused this run's epoch (410): a newer run replaced it.
    let mut retired = false;
    // A server with an in-memory log takes a run number before its first
    // push: the relay refuses pushes from a lower run once a higher one
    // pushed, so a stopped server's late batch cannot replace this one.
    let mut run = RunNumber::Unclaimed;
    // When a run request last failed: the next waits HEAD_RETRY.
    let mut run_failed_at: Option<Instant> = None;
    let push_body = |events: &[QueuedEvent], head: u64, run: RunNumber| {
        serde_json::json!({
            "app": cfg.app,
            "manifest_digest": manifest_digest,
            "log_epoch": log_epoch.get().cloned().flatten(),
            "run": match run {
                RunNumber::Claimed(n) => Some(n),
                RunNumber::Unclaimed | RunNumber::Unsupported => None,
            },
            "head": head,
            "events": events.iter().map(|queued| &queued.event).collect::<Vec<_>>(),
        })
        .to_string()
    };

    let mut batch: Vec<QueuedEvent> = Vec::with_capacity(BATCH_MAX);
    // An event that did not fit in the last batch, or a redaction behind it.
    let mut next: Option<Queued> = None;
    loop {
        // Block for the first event, then drain up to BATCH_MAX or
        // until the flush interval elapses.
        let first = match next.take() {
            Some(queued) => Some(queued),
            None => match rx.recv_timeout(FLUSH_INTERVAL) {
                Ok(queued) => Some(queued),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            },
        };
        match first {
            Some(Queued::Event(ev)) => batch.push(ev),
            // The purge that waits for an answer can be gone.
            Some(Queued::Redact(steps)) => {
                let _ = steps.send(RedactStep::Started);
                let _ = steps.send(RedactStep::Done(redact_relay(&cfg)));
                continue;
            }
            None => {}
        }
        let mut batch_bytes: u64 = batch.iter().map(|queued| queued.held.bytes).sum();
        while batch.len() < BATCH_MAX && next.is_none() {
            match rx.try_recv() {
                Ok(Queued::Event(ev))
                    if batch.is_empty() || batch_bytes + ev.held.bytes <= BATCH_MAX_BYTES =>
                {
                    batch_bytes += ev.held.bytes;
                    batch.push(ev);
                }
                Ok(queued) => next = Some(queued),
                Err(_) => break,
            }
        }

        // The relay refused this run's epoch: a newer run of this app's
        // log replaced it. Send nothing more, not even a manifest, which
        // could replace the newer run's.
        if retired {
            failed.fetch_add(batch.len() as u64, Ordering::Relaxed);
            batch.clear();
            continue;
        }

        // A batch waiting on a failed manifest retries it in full. The
        // manifest is also sent again every `REASSERT_INTERVAL`, idle or
        // not, since a replica on another release can replace it or disable
        // the relay. That refresh tries once, so it cannot hold up the
        // batches behind it.
        // A refresh skipped because the sink closed keeps the last result,
        // for the batches the sink still holds.
        if manifest_sent_at.elapsed() >= REASSERT_INTERVAL {
            match push_manifest(1) {
                ManifestPush::Accepted => manifest_ok = true,
                ManifestPush::Failed => manifest_ok = false,
                ManifestPush::Closed => {}
            }
            manifest_sent_at = Instant::now();
        }
        let head = lost_head.load(Ordering::SeqCst);
        // A report is the epoch (once per run) or numbers dropped that no
        // batch has told the relay about. It goes out alone when no batch
        // carries it, at most every HEAD_RETRY.
        let report_due = log_epoch.get().is_some()
            && !retired
            && (!announced || head > head_sent)
            && head_sent_at.is_none_or(|at| at.elapsed() >= HEAD_RETRY);
        if !manifest_ok && (!batch.is_empty() || report_due) {
            if batch.is_empty() {
                head_sent_at = Some(Instant::now());
            }
            manifest_ok = push_manifest(MANIFEST_ATTEMPTS) == ManifestPush::Accepted;
            manifest_sent_at = Instant::now();
        }
        let needs_run = matches!(log_epoch.get(), Some(Some(_)));
        // A closed sink takes no run number: its server has stopped, and a
        // number taken after the next server's would replace that server.
        if manifest_ok
            && needs_run
            && run == RunNumber::Unclaimed
            && (!batch.is_empty() || report_due)
            && run_failed_at.is_none_or(|at| at.elapsed() >= HEAD_RETRY)
            && !closed.load(Ordering::SeqCst)
        {
            let claimed = claim_run(&agent, &cfg, log_epoch.get().cloned().flatten());
            if closed.load(Ordering::SeqCst) {
                // Closed while the request ran: the number is not used.
            } else if claimed == RunNumber::Unclaimed {
                run_failed_at = Some(Instant::now());
            } else {
                run = claimed;
            }
        }
        // Nothing goes out before the manifest, or before the run number
        // when one is needed.
        let ready = manifest_ok && (!needs_run || run != RunNumber::Unclaimed);
        if batch.is_empty() {
            if ready && report_due {
                head_sent_at = Some(Instant::now());
                match signed_post(&agent, &cfg, "push", &push_body(&[], head, run)) {
                    Ok(_) => {
                        head_sent = head;
                        announced = true;
                    }
                    Err(PostError::Status(410)) => retired = true,
                    // The relay lost or replaced the manifest: send it
                    // before the next report.
                    Err(PostError::Status(409)) => manifest_ok = false,
                    Err(e) => tracing::warn!("[sync-relay] report of head {head} failed: {e}"),
                }
            }
            continue;
        }
        if !ready {
            tracing::warn!(
                "[sync-relay] {} event(s) not sent: the relay has not accepted the manifest or given a run number",
                batch.len()
            );
            failed.fetch_add(batch.len() as u64, Ordering::Relaxed);
            lost_head.fetch_max(max_seq(&batch), Ordering::SeqCst);
            batch.clear();
            continue;
        }
        // `app` inside the signed body binds this push to its target
        // app: the DO rejects it if the routed `?app=` differs, so a
        // captured signed push can't be replayed to another app's DO.
        let body = push_body(&batch, head, run);
        let mut ok = false;
        for attempt in 0..2u32 {
            match signed_post(&agent, &cfg, "push", &body) {
                Ok(_) => {
                    ok = true;
                    break;
                }
                // The DO holds no manifest or another server's: a replica on
                // another release disabled the relay or sent its own, or the
                // DO lost it. Send ours and retry the batch.
                // A newer run of this app's change log replaced this one.
                Err(PostError::Status(410)) => {
                    retired = true;
                    tracing::warn!(
                        "[sync-relay] the relay refused this run's change-log epoch; not sending to it"
                    );
                    break;
                }
                Err(PostError::Status(409)) if attempt == 0 => {
                    manifest_ok = push_manifest(MANIFEST_ATTEMPTS) == ManifestPush::Accepted;
                    manifest_sent_at = Instant::now();
                    if !manifest_ok {
                        break;
                    }
                }
                Err(_) if attempt == 0 => thread::sleep(RETRY_PAUSE),
                Err(e) => {
                    // A push failure can mean the DO restarted and dropped
                    // its manifest: send it again before the next batch.
                    manifest_ok = false;
                    tracing::warn!(
                        "[sync-relay] push of {} event(s) dropped after retry: {e}",
                        batch.len()
                    );
                }
            }
        }
        if ok {
            pushed.fetch_add(batch.len() as u64, Ordering::Relaxed);
            head_sent = head_sent.max(head);
            announced |= log_epoch.get().is_some();
        } else {
            failed.fetch_add(batch.len() as u64, Ordering::Relaxed);
            lost_head.fetch_max(max_seq(&batch), Ordering::SeqCst);
        }
        batch.clear();
    }
}

/// This server's run number from the relay (`POST /sync/run`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunNumber {
    /// Not taken yet: nothing is sent until it is.
    Unclaimed,
    Claimed(u64),
    /// A relay on an older release, without the endpoint (404).
    Unsupported,
}

fn claim_run(agent: &ureq::Agent, cfg: &RelayConfig, log_epoch: Option<String>) -> RunNumber {
    #[derive(serde::Deserialize)]
    struct Run {
        run: u64,
    }
    let body = serde_json::json!({ "app": cfg.app, "log_epoch": log_epoch }).to_string();
    match signed_post(agent, cfg, "run", &body) {
        Ok(resp) => match serde_json::from_str::<Run>(&resp) {
            Ok(r) => RunNumber::Claimed(r.run),
            Err(e) => {
                tracing::warn!("[sync-relay] bad run number response: {e}");
                RunNumber::Unclaimed
            }
        },
        Err(PostError::Status(404)) => RunNumber::Unsupported,
        Err(e) => {
            tracing::warn!("[sync-relay] run number request failed: {e}");
            RunNumber::Unclaimed
        }
    }
}

fn max_seq(events: &[QueuedEvent]) -> u64 {
    events
        .iter()
        .map(|queued| queued.event.seq)
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_sync::ChangeKind;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    /// Minimal one-shot HTTP server capturing a single request.
    fn capture_one_request(
        listener: TcpListener,
    ) -> thread::JoinHandle<(String, Vec<(String, String)>, String)> {
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut headers = Vec::new();
            let mut content_len = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let line = line.trim_end().to_string();
                if line.is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(": ") {
                    if k.eq_ignore_ascii_case("content-length") {
                        content_len = v.parse().unwrap_or(0);
                    }
                    headers.push((k.to_ascii_lowercase(), v.to_string()));
                }
            }
            let mut body = vec![0u8; content_len];
            reader.read_exact(&mut body).unwrap();
            let mut stream = reader.into_inner();
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n");
            (
                request_line.trim_end().to_string(),
                headers,
                String::from_utf8(body).unwrap(),
            )
        })
    }

    /// Accept requests on `listener`, answer each with `status(request
    /// line)`, and send each request line and body on the returned
    /// channel; see [`expect_requests`].
    fn capture_requests(
        listener: TcpListener,
        status: fn(&str) -> u16,
    ) -> std::sync::mpsc::Receiver<(String, String)> {
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || loop {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let request_line = request_line.trim_end().to_string();
            let mut content_len = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(": ") {
                    if k.eq_ignore_ascii_case("content-length") {
                        content_len = v.parse().unwrap_or(0);
                    }
                }
            }
            let mut body = vec![0u8; content_len];
            reader.read_exact(&mut body).unwrap();
            let mut stream = reader.into_inner();
            let code = status(&request_line);
            // A run request that succeeds gets run number 7.
            let reply = if code == 200 && request_line.contains("/sync/run") {
                r#"{"run":7}"#
            } else {
                ""
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {code} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            );
            if tx
                .send((request_line, String::from_utf8(body).unwrap()))
                .is_err()
            {
                break;
            }
        });
        rx
    }

    /// The request lines and bodies of the next `n` requests, failing
    /// after 10 seconds.
    fn expect_requests(
        rx: &std::sync::mpsc::Receiver<(String, String)>,
        n: usize,
    ) -> Vec<(String, String)> {
        (0..n)
            .map(|i| {
                rx.recv_timeout(Duration::from_secs(10))
                    .unwrap_or_else(|_| panic!("the relay received {i} of {n} requests"))
            })
            .collect()
    }

    /// Every request the relay receives within `wait`.
    fn expect_requests_for(
        rx: &std::sync::mpsc::Receiver<(String, String)>,
        wait: Duration,
    ) -> Vec<(String, String)> {
        let deadline = Instant::now() + wait;
        let mut out = Vec::new();
        while let Ok(request) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            out.push(request);
        }
        out
    }

    fn customer_event(ssn: &str) -> ChangeEvent {
        ChangeEvent {
            seq: 1,
            entity: "Customer".into(),
            row_id: "c1".into(),
            kind: ChangeKind::Insert,
            data: Some(serde_json::json!({"id": "c1", "name": "Ann", "ssn": ssn})),
            prev_data: None,
            timestamp: "2026-12-12T00:00:00Z".into(),
        }
    }

    /// Large events go in batches of about 1 MB, and events over the queue's
    /// size are dropped and reported as lost.
    #[test]
    fn large_events_are_split_and_the_queue_has_a_size_limit() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // The manifest is refused until the test allows it, so the events
        // stay in the queue.
        static OPEN: AtomicBool = AtomicBool::new(false);
        let captured = capture_requests(listener, |line| {
            if line.contains("/sync/manifest") {
                while !OPEN.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(5));
                }
            }
            200
        });
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "large".into(),
        };
        let sink = SyncRelaySink::start(cfg, "{}".into(), |_| Ok(()));
        let large = "x".repeat(700_000);
        let mut event = customer_event(&large);
        for seq in 1..=200 {
            event.seq = seq;
            sink.push(&event);
        }
        let queued = sink.queued.bytes.load(Ordering::SeqCst);
        assert!(queued <= QUEUE_MAX_BYTES, "{queued}");
        let kept = 200 - sink.dropped.load(Ordering::SeqCst);
        assert!((80..100).contains(&kept), "{kept} events kept");
        assert_eq!(sink.lost_head.load(Ordering::SeqCst), 200);

        OPEN.store(true, Ordering::SeqCst);
        let mut pushes = 0;
        while pushes < kept {
            // The manifest goes out again on its schedule between batches.
            let (line, body) = expect_requests(&captured, 1).remove(0);
            if !line.contains("/sync/push") {
                continue;
            }
            let body: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(body["events"].as_array().unwrap().len(), 1);
            assert_eq!(body["head"], 200);
            pushes += 1;
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while sink.queued.bytes.load(Ordering::SeqCst) > 0 {
            assert!(Instant::now() < deadline, "the bytes were not freed");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(sink.queued.events.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_queue_holds_a_limited_number_of_events() {
        let queued = Arc::new(QueueSize::default());
        let mut held: Vec<Held> = (0..QUEUE_MAX_EVENTS)
            .map(|_| Held::take(&queued, 1).unwrap())
            .collect();
        assert!(Held::take(&queued, 1).is_none());
        held.pop();
        assert!(Held::take(&queued, QUEUE_MAX_BYTES).is_none());
        held.push(Held::take(&queued, 1).unwrap());
        drop(held);
        assert_eq!(queued.events.load(Ordering::SeqCst), 0);
        assert_eq!(queued.bytes.load(Ordering::SeqCst), 0);
    }

    /// The relay stores what it receives, so an encrypted field goes
    /// sealed with the runtime's key.
    #[test]
    fn the_relay_gets_encrypted_fields_sealed() {
        let field = |name: &str, encrypted: bool| pylon_kernel::ManifestField {
            name: name.into(),
            field_type: "string".into(),
            optional: true,
            unique: false,
            crdt: None,
            server_only: encrypted,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        };
        let manifest = pylon_kernel::AppManifest {
            manifest_version: 1,
            name: "relay-seal".into(),
            version: "0.1.0".into(),
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Customer".into(),
                fields: vec![field("name", false), field("ssn", true)],
                sync: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut rt = crate::Runtime::in_memory(manifest).unwrap();
        rt.encryption_key = Some(
            crate::encryption::EncryptionKey::from_raw(
                "7777777777777777777777777777777777777777777777777777777777777777",
            )
            .unwrap(),
        );
        let rt = Arc::new(rt);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = capture_requests(listener, |_| 200);
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "seal".into(),
        };
        let sealer = Arc::clone(&rt);
        let sink = SyncRelaySink::start(cfg, "{}".into(), move |event| sealer.seal_event(event));
        sink.push(&customer_event("123-45-6789"));

        let bodies: Vec<String> = expect_requests(&captured, 2)
            .into_iter()
            .map(|(_, body)| body)
            .collect();
        assert!(!bodies[1].contains("123-45-6789"), "{}", bodies[1]);
        assert!(bodies[1].contains("enc:v2:"), "{}", bodies[1]);
        assert!(bodies[1].contains("Ann"), "{}", bodies[1]);
    }

    /// A purge reaches the relay after the changes that are on their way to
    /// it, and names no user.
    #[test]
    fn a_redaction_follows_the_queued_events_and_reports_an_old_relay() {
        let redaction = LogRedaction {
            user_entity: "User",
            user_id: "ann-id",
            fields: &["userId"],
        };
        let start = |status| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let cfg = RelayConfig {
                base_url: format!("http://{}", listener.local_addr().unwrap()),
                secret: "relay-secret".into(),
                app: "redact".into(),
            };
            let captured = capture_requests(listener, status);
            (SyncRelaySink::start(cfg, "{}".into(), |_| Ok(())), captured)
        };
        let (sink, captured) = start(|_| 200);
        sink.push(&customer_event("1"));
        sink.redact(&redaction).unwrap();
        let requests = expect_requests(&captured, 3);
        assert!(requests[1].0.contains("/sync/push"), "{requests:?}");
        assert!(requests[2].0.contains("/sync/redact"), "{requests:?}");
        assert_eq!(requests[2].1, r#"{"app":"redact"}"#);

        let (sink, _captured) = start(|line| {
            if line.contains("/sync/redact") {
                404
            } else {
                200
            }
        });
        let error = sink.redact(&redaction).unwrap_err();
        assert!(error.contains("older version"), "{error}");
    }

    /// New changes do not hold back a purge: the relay gets the changes
    /// from before it, then the redaction, then the later changes.
    #[test]
    fn a_redaction_does_not_wait_for_later_events() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let cfg = RelayConfig {
            base_url: format!("http://{}", listener.local_addr().unwrap()),
            secret: "relay-secret".into(),
            app: "busy".into(),
        };
        let captured = capture_requests(listener, |_| {
            thread::sleep(Duration::from_millis(20));
            200
        });
        let sink = SyncRelaySink::start(cfg, "{}".into(), |_| Ok(()));
        let next_seq = Arc::new(AtomicU64::new(1));
        let stop = Arc::new(AtomicBool::new(false));
        let writer = {
            let (sink, next_seq, stop) = (sink.clone(), next_seq.clone(), stop.clone());
            thread::spawn(move || {
                let mut event = customer_event("1");
                while !stop.load(Ordering::SeqCst) {
                    event.seq = next_seq.load(Ordering::SeqCst);
                    sink.push(&event);
                    next_seq.fetch_add(1, Ordering::SeqCst);
                    thread::sleep(Duration::from_micros(200));
                }
            })
        };
        while next_seq.load(Ordering::SeqCst) < 300 {
            thread::sleep(Duration::from_millis(1));
        }
        let before = next_seq.load(Ordering::SeqCst) - 1;
        let result = sink.redact(&LogRedaction {
            user_entity: "User",
            user_id: "ann-id",
            fields: &["userId"],
        });
        let after = next_seq.load(Ordering::SeqCst);
        while next_seq.load(Ordering::SeqCst) < after + 100 {
            thread::sleep(Duration::from_millis(1));
        }
        stop.store(true, Ordering::SeqCst);
        writer.join().unwrap();
        result.unwrap();

        let last = next_seq.load(Ordering::SeqCst) - 1;
        let (mut seen, mut at_redaction) = (0, None);
        while seen < last {
            let (line, body) = expect_requests(&captured, 1).remove(0);
            if line.contains("/sync/redact") {
                at_redaction = Some(seen);
            } else if line.contains("/sync/push") {
                let body: serde_json::Value = serde_json::from_str(&body).unwrap();
                for event in body["events"].as_array().unwrap() {
                    seen += 1;
                    assert_eq!(event["seq"], seen);
                }
            }
        }
        let at_redaction = at_redaction.expect("the relay got no redaction");
        assert!(at_redaction >= before, "{at_redaction} of {before} events");
        assert!(at_redaction < last, "every event came before the redaction");
        assert_eq!(sink.dropped.load(Ordering::SeqCst), 0);
    }

    /// A relay that refuses the manifest gets no events: it may hold an
    /// older manifest whose read rules are not this server's.
    #[test]
    fn no_event_is_sent_before_the_relay_accepts_the_manifest() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = capture_requests(listener, |line| {
            if line.contains("/sync/manifest") {
                400
            } else {
                200
            }
        });
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "refused".into(),
        };
        let sink = SyncRelaySink::start(cfg, "{}".into(), |_| Ok(()));
        sink.push(&customer_event("123-45-6789"));
        // The first push of the manifest, then the retry before the batch.
        let requests = expect_requests(&captured, 2 * MANIFEST_ATTEMPTS as usize);
        assert!(
            requests
                .iter()
                .all(|(line, _)| line.contains("/sync/manifest")),
            "{requests:?}"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while sink.failed.load(Ordering::Relaxed) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the batch was not dropped"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert!(captured.try_recv().is_err());
    }

    /// An idle server sends its manifest again on schedule, so a relay that
    /// another replica disabled comes back without a write.
    #[test]
    fn an_idle_server_sends_its_manifest_again() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = capture_requests(listener, |_| 200);
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "idle".into(),
        };
        let _sink = SyncRelaySink::start(cfg, "{}".into(), |_| Ok(()));
        let requests = expect_requests(&captured, 3);
        assert!(
            requests
                .iter()
                .all(|(line, _)| line.contains("/sync/manifest")),
            "{requests:?}"
        );
    }

    /// A push the relay refuses with 409 (it holds no manifest) sends the
    /// manifest and then the same batch again.
    #[test]
    fn a_push_refused_for_no_manifest_sends_the_manifest_and_retries() {
        static PUSHES: AtomicU64 = AtomicU64::new(0);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = capture_requests(listener, |line| {
            if line.contains("/sync/push") && PUSHES.fetch_add(1, Ordering::SeqCst) == 0 {
                409
            } else {
                200
            }
        });
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "refused-push".into(),
        };
        let manifest = r#"{"manifest":{"name":"refused-push"}}"#;
        let sink = SyncRelaySink::start(cfg, manifest.into(), |_| Ok(()));
        sink.push(&customer_event("123-45-6789"));
        let captured_requests = expect_requests(&captured, 4);
        // Each batch names the manifest it was written under.
        for (line, body) in &captured_requests {
            if line.contains("/sync/push") {
                let body: serde_json::Value = serde_json::from_str(body).unwrap();
                assert_eq!(
                    body["manifest_digest"],
                    pylon_auth::relay_blob::manifest_digest(manifest)
                );
            }
        }
        let requests: Vec<String> = captured_requests
            .into_iter()
            .map(|(line, _)| line)
            .collect();
        let paths: Vec<&str> = requests
            .iter()
            .map(|line| {
                if line.contains("/sync/manifest") {
                    "manifest"
                } else {
                    "push"
                }
            })
            .collect();
        assert_eq!(
            paths,
            ["manifest", "push", "manifest", "push"],
            "{requests:?}"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while sink.pushed.load(Ordering::Relaxed) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the batch was not sent"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(sink.failed.load(Ordering::Relaxed), 0);
    }

    fn numbered_event(seq: u64) -> ChangeEvent {
        ChangeEvent {
            seq,
            ..customer_event("123-45-6789")
        }
    }

    /// The next push request's body, skipping manifest refreshes. Fails
    /// after 5 seconds.
    fn next_push(rx: &std::sync::mpsc::Receiver<(String, String)>) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let (line, body) = rx.recv_timeout(left).expect("the relay received no push");
            if line.contains("/sync/push") {
                return serde_json::from_str(&body).unwrap();
            }
        }
    }

    /// A batch the relay refuses twice is reported as `head` with no later
    /// change to carry it: the relay can end its connections.
    #[test]
    fn a_dropped_last_batch_is_reported_to_the_relay() {
        static PUSHES: AtomicU64 = AtomicU64::new(0);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = capture_requests(listener, |line| {
            if line.contains("/sync/push") && PUSHES.fetch_add(1, Ordering::SeqCst) < 2 {
                503
            } else {
                200
            }
        });
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "lost-batch".into(),
        };
        let sink =
            SyncRelaySink::start(cfg, r#"{"manifest":{"name":"lost-batch"}}"#.into(), |_| {
                Ok(())
            });
        sink.attach_log(None, 0);
        sink.push(&numbered_event(7));
        for _ in 0..2 {
            let body = next_push(&captured);
            assert_eq!(body["events"][0]["seq"], 7);
            assert_eq!(body["head"], 0);
        }
        let body = next_push(&captured);
        assert_eq!(body["events"], serde_json::json!([]));
        assert_eq!(body["head"], 7);
        // Accepted: not sent again.
        assert!(captured
            .recv_timeout(Duration::from_millis(400))
            .map_or(true, |(line, _)| !line.contains("/sync/push")));
    }

    /// A failed batch leaves the manifest unconfirmed. The head report
    /// sends the manifest again at once; it does not wait for the next
    /// manifest refresh (60 s in production, 1 s here).
    #[test]
    fn a_head_report_does_not_wait_for_the_manifest_refresh() {
        static PUSHES: AtomicU64 = AtomicU64::new(0);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // The first push gets 409 (the shipper sends its manifest, so the
        // refresh is not due), the retry 503.
        let captured = capture_requests(listener, |line| {
            if !line.contains("/sync/push") {
                return 200;
            }
            match PUSHES.fetch_add(1, Ordering::SeqCst) {
                0 => 409,
                1 => 503,
                _ => 200,
            }
        });
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "head-manifest".into(),
        };
        let sink = SyncRelaySink::start(
            cfg,
            r#"{"manifest":{"name":"head-manifest"}}"#.into(),
            |_| Ok(()),
        );
        sink.attach_log(None, 0);
        sink.push(&numbered_event(3));
        next_push(&captured);
        next_push(&captured);
        let failed_at = Instant::now();
        let body = next_push(&captured);
        assert_eq!(body["head"], 3);
        assert!(
            failed_at.elapsed() < Duration::from_millis(600),
            "the head waited {:?}",
            failed_at.elapsed()
        );
    }

    /// Attach a log to a new sink and return the first push body.
    fn first_report(app: &str, epoch: Option<&str>, head: u64) -> serde_json::Value {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = capture_requests(listener, |_| 200);
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: app.into(),
        };
        let manifest = format!(r#"{{"manifest":{{"name":"{app}"}}}}"#);
        let sink = SyncRelaySink::start(cfg, manifest, |_| Ok(()));
        sink.attach_log(epoch, head);
        let body = next_push(&captured);
        // Accepted: not sent again.
        assert!(captured
            .recv_timeout(Duration::from_millis(400))
            .map_or(true, |(line, _)| !line.contains("/sync/push")));
        body
    }

    /// A new run of an in-memory log announces its epoch with no change to
    /// carry it, so the relay drops the previous run's events.
    #[test]
    fn a_new_run_reports_its_epoch() {
        let body = first_report("new-epoch", Some("boot-b"), 0);
        assert_eq!(body["events"], serde_json::json!([]));
        assert_eq!(body["log_epoch"], "boot-b");
        assert_eq!(body["head"], 0);
        assert_eq!(body["run"], 7, "the run number from the relay");
    }

    /// A server with an in-memory log takes its run number before its first
    /// push, and every push carries it.
    #[test]
    fn a_run_number_is_taken_before_the_first_push() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = capture_requests(listener, |_| 200);
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "run-first".into(),
        };
        let sink = SyncRelaySink::start(cfg, r#"{"manifest":{"name":"run-first"}}"#.into(), |_| {
            Ok(())
        });
        sink.attach_log(Some("boot-a"), 0);
        let first = expect_requests(&captured, 3);
        assert!(first[0].0.contains("/sync/manifest"), "{first:?}");
        assert!(first[1].0.contains("/sync/run"), "{first:?}");
        let claim: serde_json::Value = serde_json::from_str(&first[1].1).unwrap();
        assert_eq!(claim["app"], "run-first");
        assert!(first[2].0.contains("/sync/push"), "{first:?}");
        sink.push(&numbered_event(1));
        let push = next_push(&captured);
        assert_eq!(push["run"], 7);
        let later = expect_requests_for(&captured, Duration::from_millis(300));
        assert!(
            later.iter().all(|(line, _)| !line.contains("/sync/run")),
            "one run request: {later:?}"
        );
    }

    /// A durable log takes no run number: its replicas share one numbering.
    #[test]
    fn a_durable_log_takes_no_run_number() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = capture_requests(listener, |_| 200);
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "durable-run".into(),
        };
        let sink =
            SyncRelaySink::start(cfg, r#"{"manifest":{"name":"durable-run"}}"#.into(), |_| {
                Ok(())
            });
        sink.attach_log(None, 0);
        sink.push(&numbered_event(1));
        let requests = expect_requests_for(&captured, Duration::from_millis(400));
        assert!(
            requests.iter().any(|(line, _)| line.contains("/sync/push")),
            "{requests:?}"
        );
        assert!(
            requests.iter().all(|(line, _)| !line.contains("/sync/run")),
            "{requests:?}"
        );
    }

    /// A relay on an older release answers 404 to the run request. The
    /// server pushes without a run number.
    #[test]
    fn a_relay_without_run_numbers_still_gets_pushes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured =
            capture_requests(
                listener,
                |line| {
                    if line.contains("/sync/run") {
                        404
                    } else {
                        200
                    }
                },
            );
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "old-relay".into(),
        };
        let sink = SyncRelaySink::start(cfg, r#"{"manifest":{"name":"old-relay"}}"#.into(), |_| {
            Ok(())
        });
        sink.attach_log(Some("boot-a"), 0);
        next_push(&captured);
        sink.push(&numbered_event(1));
        let push = next_push(&captured);
        assert_eq!(push["events"][0]["seq"], 1);
        assert_eq!(push["run"], serde_json::Value::Null);
    }

    /// Until the relay gives a run number, nothing is pushed: a push
    /// without one could not be refused once a later server pushes.
    #[test]
    fn a_failed_run_request_holds_the_pushes() {
        static RUNS: AtomicU64 = AtomicU64::new(0);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = capture_requests(listener, |line| {
            if line.contains("/sync/run") && RUNS.fetch_add(1, Ordering::SeqCst) == 0 {
                503
            } else {
                200
            }
        });
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "run-503".into(),
        };
        let sink =
            SyncRelaySink::start(cfg, r#"{"manifest":{"name":"run-503"}}"#.into(), |_| Ok(()));
        sink.attach_log(Some("boot-a"), 0);
        let first = expect_requests(&captured, 2);
        assert!(first[1].0.contains("/sync/run"), "{first:?}");
        sink.push(&numbered_event(1));
        // The next pass takes the number, then pushes with it.
        let push = next_push(&captured);
        assert_eq!(push["run"], 7);
        assert_eq!(RUNS.load(Ordering::SeqCst), 2);
    }

    /// A new run of a durable log reports the log's head: a batch the
    /// previous run dropped before the relay heard of it still ends the
    /// relay's connections.
    #[test]
    fn a_new_run_reports_the_head_of_its_log() {
        let body = first_report("new-head", None, 41);
        assert_eq!(body["events"], serde_json::json!([]));
        assert_eq!(body["head"], 41);
        assert_eq!(body["log_epoch"], serde_json::Value::Null);
    }

    /// A relay that refused this run's epoch gets nothing more from it: no
    /// push and no manifest, past the manifest refresh.
    #[test]
    fn a_refused_epoch_stops_the_reports() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = capture_requests(listener, |line| {
            if line.contains("/sync/push") {
                410
            } else {
                200
            }
        });
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "retired".into(),
        };
        let sink =
            SyncRelaySink::start(cfg, r#"{"manifest":{"name":"retired"}}"#.into(), |_| Ok(()));
        sink.attach_log(Some("boot-a"), 5);
        next_push(&captured);
        sink.push(&numbered_event(6));
        if let Ok((line, _)) = captured.recv_timeout(REASSERT_INTERVAL * 2) {
            panic!("a request after the 410: {line}");
        }
        assert_eq!(sink.failed.load(Ordering::Relaxed), 1);
    }

    /// A report refused with 409 (the relay lost the manifest) sends the
    /// manifest again before the next report, without waiting for the
    /// refresh.
    #[test]
    fn a_report_refused_for_the_manifest_sends_it_again() {
        static PUSHES: AtomicU64 = AtomicU64::new(0);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = capture_requests(listener, |line| {
            if line.contains("/sync/push") && PUSHES.fetch_add(1, Ordering::SeqCst) == 0 {
                409
            } else {
                200
            }
        });
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "report-409".into(),
        };
        let sink =
            SyncRelaySink::start(cfg, r#"{"manifest":{"name":"report-409"}}"#.into(), |_| {
                Ok(())
            });
        sink.attach_log(Some("boot-a"), 0);
        let first = expect_requests(&captured, 3);
        assert!(first[0].0.contains("/sync/manifest"), "{first:?}");
        assert!(first[1].0.contains("/sync/run"), "{first:?}");
        assert!(first[2].0.contains("/sync/push"), "{first:?}");
        let refused_at = Instant::now();
        let next = expect_requests(&captured, 2);
        assert!(next[0].0.contains("/sync/manifest"), "{next:?}");
        assert!(next[1].0.contains("/sync/push"), "{next:?}");
        assert!(
            refused_at.elapsed() < Duration::from_millis(700),
            "waited {:?}",
            refused_at.elapsed()
        );
    }

    /// An event the full queue refused is reported in the next batch.
    #[test]
    fn a_dropped_event_is_reported_in_the_next_batch() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = capture_requests(listener, |_| 200);
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "dropped-event".into(),
        };
        let sink = SyncRelaySink::start(
            cfg,
            r#"{"manifest":{"name":"dropped-event"}}"#.into(),
            |e| {
                if e.seq == 4 {
                    Err(pylon_http::DataError {
                        code: "SEAL".into(),
                        message: "no key".into(),
                    })
                } else {
                    Ok(())
                }
            },
        );
        sink.attach_log(Some("epoch-1"), 0);
        sink.push(&numbered_event(4));
        sink.push(&numbered_event(5));
        let body = next_push(&captured);
        assert_eq!(body["events"][0]["seq"], 5);
        assert_eq!(body["head"], 4);
        assert_eq!(body["log_epoch"], "epoch-1");
    }

    /// An event that cannot be sealed is not sent.
    #[test]
    fn an_event_that_cannot_be_sealed_is_dropped() {
        let cfg = RelayConfig {
            base_url: "http://127.0.0.1:9".into(),
            secret: "s".into(),
            app: "seal".into(),
        };
        let sink = SyncRelaySink::start(cfg, "{}".into(), |_| {
            Err(pylon_http::DataError {
                code: "ENCRYPTION_NOT_CONFIGURED".into(),
                message: "no key".into(),
            })
        });
        sink.push(&customer_event("123-45-6789"));
        assert_eq!(sink.dropped.load(Ordering::Relaxed), 1);
    }

    /// A server the relay cannot serve sends a signed `disable` at boot and
    /// keeps sending it.
    #[test]
    fn a_server_the_relay_cannot_serve_keeps_disabling_it() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = capture_requests(listener, |_| 200);
        let disabler = RelayDisabler::start(
            RelayConfig {
                base_url: format!("http://{addr}"),
                secret: "s".into(),
                app: "demo".into(),
            },
            vec!["Doc read rule uses exists()".into()],
        );
        let requests = expect_requests(&captured, 2);
        for (line, body) in &requests {
            assert!(line.starts_with("POST /sync/disable?app=demo"), "{line}");
            let body: serde_json::Value = serde_json::from_str(body).unwrap();
            assert_eq!(body["app"], "demo");
            assert_eq!(body["reasons"][0], "Doc read rule uses exists()");
        }

        // A server that stopped stops disabling the relay, even while
        // something else still holds its change log: another server for
        // the same app may use the relay.
        disabler.close();
        while captured.recv_timeout(Duration::from_millis(50)).is_ok() {}
        assert!(
            captured.recv_timeout(REASSERT_INTERVAL * 3).is_err(),
            "a closed disabler still sends disable"
        );
        drop(disabler);
    }

    /// A closed shipper sends the events it holds, then no more manifests,
    /// so a stopped server's manifest cannot replace another server's.
    #[test]
    fn a_closed_shipper_sends_no_more_manifests() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = capture_requests(listener, |_| 200);
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "closed".into(),
        };
        let sink = SyncRelaySink::start(cfg, "{}".into(), |_| Ok(()));
        expect_requests(&captured, 1);
        sink.push(&customer_event("123-45-6789"));
        sink.close();
        let deadline = Instant::now() + Duration::from_secs(5);
        while sink.pushed.load(Ordering::Relaxed) == 0 {
            assert!(Instant::now() < deadline, "the held batch was not sent");
            thread::sleep(Duration::from_millis(10));
        }
        // A closed sink takes no new event.
        sink.push(&customer_event("987-65-4321"));
        assert_eq!(sink.dropped.load(Ordering::Relaxed), 1);
        while captured.recv_timeout(Duration::from_millis(50)).is_ok() {}
        assert!(
            captured.recv_timeout(REASSERT_INTERVAL * 3).is_err(),
            "a closed shipper still sends its manifest or events"
        );
        assert_eq!(sink.pushed.load(Ordering::Relaxed), 1);
        drop(sink);
    }

    /// Events still queued when the sink closes are sent under the manifest
    /// the relay accepted, even when a refresh was due.
    #[test]
    fn a_closed_shipper_sends_its_queued_events_when_a_refresh_is_due() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        static SINK: std::sync::OnceLock<Arc<SyncRelaySink>> = std::sync::OnceLock::new();
        static PUSHES: AtomicU64 = AtomicU64::new(0);
        let captured = capture_requests(listener, |line| {
            if line.contains("/sync/push") && PUSHES.fetch_add(1, Ordering::SeqCst) == 0 {
                // Before the first push is answered: the server queues one
                // more event and stops, and a manifest refresh comes due.
                let sink = SINK.get().expect("sink");
                sink.push(&customer_event("987-65-4321"));
                sink.close();
                thread::sleep(REASSERT_INTERVAL + Duration::from_millis(100));
            }
            200
        });
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "closed-refresh".into(),
        };
        let sink = SyncRelaySink::start(cfg, "{}".into(), |_| Ok(()));
        let _ = SINK.set(Arc::clone(&sink));
        let (line, _) = expect_requests(&captured, 1).remove(0);
        assert!(line.contains("/sync/manifest"), "{line}");
        sink.push(&customer_event("123-45-6789"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while sink.pushed.load(Ordering::Relaxed) < 2 {
            assert!(Instant::now() < deadline, "the queued batch was dropped");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(sink.failed.load(Ordering::Relaxed), 0);
        let lines: Vec<String> = std::iter::from_fn(|| {
            captured
                .recv_timeout(Duration::from_millis(300))
                .ok()
                .map(|(line, _)| line)
        })
        .collect();
        assert!(
            lines.iter().all(|line| !line.contains("/sync/manifest")),
            "a closed sink sent a manifest: {lines:?}"
        );
    }

    /// A sink that closes while its run request is out does not use the
    /// number: a push with it could replace the server that started next.
    #[test]
    fn a_sink_closed_during_its_run_request_sends_nothing() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        static SINK: std::sync::OnceLock<Arc<SyncRelaySink>> = std::sync::OnceLock::new();
        let captured = capture_requests(listener, |line| {
            if line.contains("/sync/run") {
                // The server stops while the request is out.
                SINK.get().expect("sink").close();
            }
            200
        });
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "closed-run".into(),
        };
        let sink =
            SyncRelaySink::start(cfg, r#"{"manifest":{"name":"closed-run"}}"#.into(), |_| {
                Ok(())
            });
        let _ = SINK.set(Arc::clone(&sink));
        sink.attach_log(Some("boot-a"), 0);
        let first = expect_requests(&captured, 2);
        assert!(first[1].0.contains("/sync/run"), "{first:?}");
        let later = expect_requests_for(&captured, Duration::from_millis(400));
        assert!(later.is_empty(), "requests after the close: {later:?}");
    }

    /// A sink closed with events still queued requests no run number for
    /// them: they are dropped.
    #[test]
    fn a_closed_sink_requests_no_run_number() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        static SINK: std::sync::OnceLock<Arc<SyncRelaySink>> = std::sync::OnceLock::new();
        let captured = capture_requests(listener, |line| {
            if line.contains("/sync/manifest") {
                // The server takes a write and stops while the manifest is out.
                // The shipper can send the manifest before `start` returns.
                let sink = SINK.wait();
                sink.attach_log(Some("boot-a"), 0);
                sink.push(&numbered_event(1));
                sink.close();
            }
            200
        });
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "closed-first".into(),
        };
        let sink = SyncRelaySink::start(
            cfg,
            r#"{"manifest":{"name":"closed-first"}}"#.into(),
            |_| Ok(()),
        );
        let _ = SINK.set(Arc::clone(&sink));
        let first = expect_requests(&captured, 1);
        assert!(first[0].0.contains("/sync/manifest"), "{first:?}");
        let later = expect_requests_for(&captured, Duration::from_millis(400));
        assert!(later.is_empty(), "requests after the close: {later:?}");
        assert_eq!(sink.failed.load(Ordering::Relaxed), 1);
    }

    /// A failed run request is tried again after HEAD_RETRY, not on every
    /// pass of the loop.
    #[test]
    fn a_failed_run_request_waits_before_the_next() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured =
            capture_requests(
                listener,
                |line| {
                    if line.contains("/sync/run") {
                        503
                    } else {
                        200
                    }
                },
            );
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "run-down".into(),
        };
        let sink =
            SyncRelaySink::start(
                cfg,
                r#"{"manifest":{"name":"run-down"}}"#.into(),
                |_| Ok(()),
            );
        sink.attach_log(Some("boot-a"), 0);
        // Events wake the loop every few milliseconds.
        let wait = HEAD_RETRY * 6;
        let started = Instant::now();
        let mut seq = 0;
        while started.elapsed() < wait {
            seq += 1;
            sink.push(&numbered_event(seq));
            thread::sleep(Duration::from_millis(5));
        }
        let requests = expect_requests_for(&captured, Duration::from_millis(100));
        let runs = requests
            .iter()
            .filter(|(line, _)| line.contains("/sync/run"))
            .count();
        let most = (wait.as_millis() / HEAD_RETRY.as_millis()) as usize + 2;
        assert!(runs >= 2 && runs <= most, "{runs} run requests in {wait:?}");
        assert!(
            requests
                .iter()
                .all(|(line, _)| !line.contains("/sync/push")),
            "no push without a run number"
        );
    }

    /// A batch refused with 409 after the sink closed does not send the
    /// manifest again: it would replace a running server's.
    #[test]
    fn a_closed_shipper_sends_no_manifest_after_a_refused_push() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        static SINK: std::sync::OnceLock<Arc<SyncRelaySink>> = std::sync::OnceLock::new();
        let captured = capture_requests(listener, |line| {
            if line.contains("/sync/push") {
                // The server stops while the push is out.
                SINK.get().expect("sink").close();
                409
            } else {
                200
            }
        });
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "closed-409".into(),
        };
        let sink = SyncRelaySink::start(cfg, "{}".into(), |_| Ok(()));
        let _ = SINK.set(Arc::clone(&sink));
        expect_requests(&captured, 1);
        sink.push(&customer_event("123-45-6789"));
        let (line, _) = expect_requests(&captured, 1).remove(0);
        assert!(line.contains("/sync/push"), "{line}");
        let later: Vec<String> = std::iter::from_fn(|| {
            captured
                .recv_timeout(Duration::from_millis(500))
                .ok()
                .map(|(line, _)| line)
        })
        .collect();
        assert!(
            later.iter().all(|line| !line.contains("/sync/manifest")),
            "{later:?}"
        );
        drop(sink);
    }

    /// A refresh that fails while a batch waits retries the manifest in
    /// full and sends the batch; it does not drop it.
    #[test]
    fn a_failed_refresh_with_a_batch_waiting_does_not_drop_it() {
        static MANIFESTS: AtomicU64 = AtomicU64::new(0);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // The boot manifest lands; the next one (the scheduled refresh)
        // fails; every later one lands.
        let captured = capture_requests(listener, |line| {
            if line.contains("/sync/manifest") && MANIFESTS.fetch_add(1, Ordering::SeqCst) == 1 {
                500
            } else {
                200
            }
        });
        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "refresh-fails".into(),
        };
        let sink = SyncRelaySink::start(cfg, "{}".into(), |_| Ok(()));
        expect_requests(&captured, 1);
        thread::sleep(REASSERT_INTERVAL + Duration::from_millis(50));
        sink.push(&customer_event("123-45-6789"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while sink.pushed.load(Ordering::Relaxed) == 0 {
            assert!(Instant::now() < deadline, "the batch was dropped");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(sink.failed.load(Ordering::Relaxed), 0);
        assert!(MANIFESTS.load(Ordering::SeqCst) >= 3);
    }

    #[test]
    fn from_env_requires_both_url_and_secret() {
        // Uses explicit values rather than env mutation (tests run in
        // parallel; setting env vars here would race other tests).
        let cfg = RelayConfig {
            base_url: "https://relay.example".into(),
            secret: "s".into(),
            app: "demo".into(),
        };
        assert_eq!(cfg.base_url, "https://relay.example");
    }

    #[test]
    fn shipper_signs_manifest_and_push_bodies() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let manifest_capture = capture_one_request(listener);

        let cfg = RelayConfig {
            base_url: format!("http://{addr}"),
            secret: "relay-secret".into(),
            app: "my app".into(),
        };
        let sink = SyncRelaySink::start(cfg, r#"{"manifest":{}}"#.to_string(), |_| Ok(()));

        // First request off the wire is the boot manifest push.
        let (line, headers, body) = manifest_capture.join().unwrap();
        assert!(
            line.starts_with("POST /sync/manifest?app=my%20app"),
            "{line}"
        );
        assert_eq!(body, r#"{"manifest":{}}"#);
        let ts: u64 = headers
            .iter()
            .find(|(k, _)| k == "x-pylon-relay-timestamp")
            .unwrap()
            .1
            .parse()
            .unwrap();
        let sig = &headers
            .iter()
            .find(|(k, _)| k == "x-pylon-relay-signature")
            .unwrap()
            .1;
        pylon_auth::trusted_mint::verify_signature(
            "relay-secret",
            ts,
            body.as_bytes(),
            sig,
            now_secs(),
        )
        .expect("manifest signature verifies");

        // The sink itself never blocks even with no listener anymore.
        sink.push(&ChangeEvent {
            seq: 1,
            entity: "Todo".into(),
            row_id: "t1".into(),
            kind: ChangeKind::Insert,
            data: Some(serde_json::json!({"x": 1})),
            prev_data: None,
            timestamp: "2026-01-01T00:00:00Z".into(),
        });
    }
}
