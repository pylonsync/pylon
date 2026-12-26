//! Limits of one WebSocket connection: how much may wait in its outbound
//! queue, and how much work its control messages may ask for.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use crate::ws::OutboundMessage;

/// Payload bytes one client's outbound queue may hold. A single larger
/// frame still goes into an empty queue.
pub(crate) const MAX_QUEUED_BYTES: usize = 32 * 1024 * 1024;

/// Payload bytes that may wait before the server prepares another snapshot
/// this client asked for. A client on a slow link gets its snapshots at the
/// speed it reads them.
pub(crate) const SNAPSHOT_QUEUE_BYTES: usize = 8 * 1024 * 1024;

/// The most a snapshot request waits for the client to read what is queued.
pub(crate) const SNAPSHOT_QUEUE_WAIT: Duration = Duration::from_secs(60);

/// How often a wait tells the client that the connection is alive.
pub(crate) const WAIT_KEEPALIVE: Duration = Duration::from_secs(3);

/// Rows of CRDT entities one connection may subscribe to.
pub(crate) const MAX_CRDT_ROWS_PER_CLIENT: usize = 2_000;

/// `crdt-subscribe` and `room-subscribe` messages of one identity: a page
/// that opens a thousand documents gets them at once, and then 50 a second.
const SUBSCRIBES_PER_SEC: f64 = 50.0;
const SUBSCRIBE_BURST: f64 = 1_000.0;

/// Snapshot bytes that cost as much as one subscribe message.
const SUBSCRIBE_UNIT_BYTES: f64 = 64.0 * 1024.0;

/// `presence` and `topic` frames of one connection. Enough for two streams
/// at 60 frames a second.
const RELAY_PER_SEC: f64 = 120.0;
const RELAY_BURST: f64 = 240.0;

/// The same for all connections of one identity.
const RELAY_IDENTITY_PER_SEC: f64 = 480.0;
const RELAY_IDENTITY_BURST: f64 = 960.0;

/// Relayed bytes that cost as much as one frame.
const RELAY_UNIT_BYTES: f64 = 4.0 * 1024.0;

// ---------------------------------------------------------------------------
// Outbound queue
// ---------------------------------------------------------------------------

/// What waits in one client's queue.
#[derive(Debug, Default)]
struct Queued {
    frames: AtomicUsize,
    bytes: AtomicUsize,
}

/// The sending half of a client's outbound queue. It is bounded by frames
/// and by payload bytes, and never blocks.
#[derive(Debug)]
pub struct OutboundSender {
    tx: mpsc::SyncSender<OutboundMessage>,
    queued: Arc<Queued>,
    max_frames: usize,
}

/// The receiving half, owned by the connection's writer.
#[derive(Debug)]
pub struct OutboundReceiver {
    rx: mpsc::Receiver<OutboundMessage>,
    queued: Arc<Queued>,
}

/// A queue of at most `max_frames` frames and [`MAX_QUEUED_BYTES`].
pub fn outbound_queue(max_frames: usize) -> (OutboundSender, OutboundReceiver) {
    let (tx, rx) = mpsc::sync_channel(max_frames);
    let queued = Arc::new(Queued::default());
    (
        OutboundSender {
            tx,
            queued: Arc::clone(&queued),
            max_frames,
        },
        OutboundReceiver { rx, queued },
    )
}

impl OutboundSender {
    /// Queue a frame. `Full` when the queue holds its frames or its bytes.
    pub fn try_send(
        &self,
        msg: OutboundMessage,
    ) -> Result<(), mpsc::TrySendError<OutboundMessage>> {
        self.send_within(msg, self.max_frames, MAX_QUEUED_BYTES)
    }

    /// Queue a frame another client caused (presence, a room event, a topic
    /// message). These may fill half of the queue: the other half stays
    /// free for the client's own changes, so peers cannot push a client
    /// into a resync.
    pub fn try_send_peer(
        &self,
        msg: OutboundMessage,
    ) -> Result<(), mpsc::TrySendError<OutboundMessage>> {
        self.send_within(msg, self.max_frames / 2, MAX_QUEUED_BYTES / 2)
    }

    /// Queue the close frame, whatever the queued bytes.
    pub(crate) fn try_send_close(
        &self,
        msg: OutboundMessage,
    ) -> Result<(), mpsc::TrySendError<OutboundMessage>> {
        self.send_within(msg, self.max_frames, usize::MAX)
    }

    fn send_within(
        &self,
        msg: OutboundMessage,
        max_frames: usize,
        max_bytes: usize,
    ) -> Result<(), mpsc::TrySendError<OutboundMessage>> {
        let bytes = msg.payload_bytes();
        // Count first, so two senders cannot both take the last place.
        let frames_before = self.queued.frames.fetch_add(1, Ordering::AcqRel);
        let bytes_before = self.queued.bytes.fetch_add(bytes, Ordering::AcqRel);
        let fits = frames_before < max_frames
            && (bytes_before == 0 || bytes_before.saturating_add(bytes) <= max_bytes);
        let result = if fits {
            self.tx.try_send(msg)
        } else {
            Err(mpsc::TrySendError::Full(msg))
        };
        if result.is_err() {
            self.queued.release(bytes);
        }
        result
    }

    /// Payload bytes the client has not read yet.
    pub(crate) fn queued_bytes(&self) -> usize {
        self.queued.bytes.load(Ordering::Acquire)
    }
}

impl Queued {
    fn release(&self, bytes: usize) {
        self.frames.fetch_sub(1, Ordering::AcqRel);
        self.bytes.fetch_sub(bytes, Ordering::AcqRel);
    }
}

impl OutboundReceiver {
    pub fn recv(&self) -> Result<OutboundMessage, mpsc::RecvError> {
        self.rx.recv().map(|msg| self.taken(msg))
    }

    pub fn try_recv(&self) -> Result<OutboundMessage, mpsc::TryRecvError> {
        self.rx.try_recv().map(|msg| self.taken(msg))
    }

    fn taken(&self, msg: OutboundMessage) -> OutboundMessage {
        self.queued.release(msg.payload_bytes());
        msg
    }
}

// ---------------------------------------------------------------------------
// Rates
// ---------------------------------------------------------------------------

/// A token bucket whose balance may go below zero: work whose cost is known
/// only afterwards is charged then, and the next request waits.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Bucket {
    tokens: f64,
    at: Instant,
}

/// The rate and the size of a bucket.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Rate {
    per_sec: f64,
    burst: f64,
}

impl Rate {
    fn full(self, now: Instant) -> Bucket {
        Bucket {
            tokens: self.burst,
            at: now,
        }
    }

    fn refill(self, bucket: &mut Bucket, now: Instant) {
        let elapsed = now.saturating_duration_since(bucket.at).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.per_sec).min(self.burst);
        bucket.at = now;
    }

    /// Take `cost`, or nothing when the balance does not hold it.
    fn try_take(self, bucket: &mut Bucket, cost: f64, now: Instant) -> bool {
        self.refill(bucket, now);
        let enough = bucket.tokens >= cost;
        if enough {
            bucket.tokens -= cost;
        }
        enough
    }

    /// Take `cost` and return how long the balance needs to get back to
    /// zero.
    fn take(self, bucket: &mut Bucket, cost: f64, now: Instant) -> Duration {
        self.refill(bucket, now);
        bucket.tokens -= cost;
        Duration::from_secs_f64((-bucket.tokens / self.per_sec).max(0.0))
    }
}

const SUBSCRIBE_RATE: Rate = Rate {
    per_sec: SUBSCRIBES_PER_SEC,
    burst: SUBSCRIBE_BURST,
};
const RELAY_RATE: Rate = Rate {
    per_sec: RELAY_PER_SEC,
    burst: RELAY_BURST,
};
const RELAY_IDENTITY_RATE: Rate = Rate {
    per_sec: RELAY_IDENTITY_PER_SEC,
    burst: RELAY_IDENTITY_BURST,
};

/// One bucket per identity (the user id, else the client address).
#[derive(Debug)]
struct IdentityBuckets {
    rate: Rate,
    buckets: Mutex<HashMap<String, Bucket>>,
}

/// Above this, buckets that are full again go: a new one is the same.
const IDENTITY_BUCKETS_PRUNE: usize = 10_000;

impl IdentityBuckets {
    fn new(rate: Rate) -> Self {
        Self {
            rate,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    fn with<R>(&self, identity: &str, now: Instant, f: impl FnOnce(Rate, &mut Bucket) -> R) -> R {
        let mut buckets = self.buckets.lock().unwrap_or_else(|p| p.into_inner());
        if buckets.len() >= IDENTITY_BUCKETS_PRUNE && !buckets.contains_key(identity) {
            buckets.retain(|_, bucket| {
                self.rate.refill(bucket, now);
                bucket.tokens < self.rate.burst
            });
        }
        let bucket = buckets
            .entry(identity.to_string())
            .or_insert_with(|| self.rate.full(now));
        f(self.rate, bucket)
    }
}

/// The per-identity rates of a hub's control messages.
#[derive(Debug)]
pub(crate) struct ControlRates {
    subscribes: IdentityBuckets,
    relays: IdentityBuckets,
}

impl Default for ControlRates {
    fn default() -> Self {
        Self {
            subscribes: IdentityBuckets::new(SUBSCRIBE_RATE),
            relays: IdentityBuckets::new(RELAY_IDENTITY_RATE),
        }
    }
}

impl ControlRates {
    /// Count one subscribe message; returns how long the connection waits
    /// before the server handles it. A delayed subscribe is not lost: the
    /// protocol has no answer that tells a client to send it again.
    pub(crate) fn subscribe(&self, identity: &str, now: Instant) -> Duration {
        self.subscribes
            .with(identity, now, |rate, bucket| rate.take(bucket, 1.0, now))
    }

    /// Charge the snapshot a subscribe sent; the identity's next subscribe
    /// waits for it.
    pub(crate) fn charge_snapshot(&self, identity: &str, bytes: usize, now: Instant) {
        self.subscribes.with(identity, now, |rate, bucket| {
            rate.take(bucket, bytes as f64 / SUBSCRIBE_UNIT_BYTES, now)
        });
    }

    /// Whether a relayed frame of `bytes` is within the rate of its
    /// connection and of its identity.
    pub(crate) fn relay(
        &self,
        connection: &mut RelayRate,
        identity: &str,
        bytes: usize,
        now: Instant,
    ) -> bool {
        let cost = 1.0 + bytes as f64 / RELAY_UNIT_BYTES;
        RELAY_RATE.try_take(&mut connection.bucket, cost, now)
            && self.relays.with(identity, now, |rate, bucket| {
                rate.try_take(bucket, cost, now)
            })
    }
}

/// One connection's relay rate.
#[derive(Debug)]
pub(crate) struct RelayRate {
    bucket: Bucket,
    /// When the client was last told why its frames are dropped, by error
    /// code.
    told: Vec<(&'static str, Instant)>,
}

impl RelayRate {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            bucket: RELAY_RATE.full(now),
            told: Vec::new(),
        }
    }

    /// Whether to send the client the error `code` now: at most once a
    /// second.
    pub(crate) fn tell(&mut self, code: &'static str, now: Instant) -> bool {
        match self.told.iter_mut().find(|(told, _)| *told == code) {
            Some((_, at)) if now.saturating_duration_since(*at) < Duration::from_secs(1) => false,
            Some((_, at)) => {
                *at = now;
                true
            }
            None => {
                self.told.push((code, now));
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binary(bytes: usize) -> OutboundMessage {
        OutboundMessage::Binary(Arc::from(vec![0u8; bytes]))
    }

    #[test]
    fn the_queue_is_bounded_by_bytes() {
        let (tx, rx) = outbound_queue(100);
        let quarter = MAX_QUEUED_BYTES / 4;
        for _ in 0..4 {
            tx.try_send(binary(quarter)).unwrap();
        }
        assert!(matches!(
            tx.try_send(binary(1)),
            Err(mpsc::TrySendError::Full(_))
        ));
        assert_eq!(tx.queued_bytes(), MAX_QUEUED_BYTES);
        rx.recv().unwrap();
        tx.try_send(binary(1)).unwrap();
        assert_eq!(tx.queued_bytes(), 3 * quarter + 1);
    }

    #[test]
    fn a_frame_over_the_budget_goes_into_an_empty_queue() {
        let (tx, rx) = outbound_queue(100);
        tx.try_send(binary(MAX_QUEUED_BYTES + 1)).unwrap();
        assert!(tx.try_send(binary(1)).is_err());
        rx.recv().unwrap();
        assert_eq!(tx.queued_bytes(), 0);
        tx.try_send(binary(1)).unwrap();
    }

    #[test]
    fn peer_frames_leave_half_of_the_queue_free() {
        let (tx, _rx) = outbound_queue(10);
        for _ in 0..5 {
            tx.try_send_peer(binary(1)).unwrap();
        }
        assert!(tx.try_send_peer(binary(1)).is_err());
        for _ in 0..5 {
            tx.try_send(binary(1)).unwrap();
        }
        assert!(tx.try_send(binary(1)).is_err());
    }

    #[test]
    fn subscribes_over_the_burst_wait_and_snapshots_count() {
        let rates = ControlRates::default();
        let now = Instant::now();
        for _ in 0..SUBSCRIBE_BURST as usize {
            assert_eq!(rates.subscribe("u1", now), Duration::ZERO);
        }
        let wait = rates.subscribe("u1", now).as_secs_f64();
        assert!((wait - 1.0 / SUBSCRIBES_PER_SEC).abs() < 1e-6, "{wait}");
        // Another identity has its own allowance.
        assert_eq!(rates.subscribe("u2", now), Duration::ZERO);
        rates.charge_snapshot("u2", 100 * 1024 * 1024, now);
        assert!(rates.subscribe("u2", now) > Duration::from_secs(10));
        // The allowance comes back.
        let later = now + Duration::from_secs(60);
        assert_eq!(rates.subscribe("u1", later), Duration::ZERO);
    }

    #[test]
    fn relayed_frames_are_limited_per_connection_and_per_identity() {
        let rates = ControlRates::default();
        let now = Instant::now();
        let relayed = |connection: &mut RelayRate, identity: &str, bytes: usize| {
            (0..10_000)
                .take_while(|_| rates.relay(connection, identity, bytes, now))
                .count()
        };
        assert_eq!(
            relayed(&mut RelayRate::new(now), "u1", 0),
            RELAY_BURST as usize
        );
        // Large frames cost more.
        assert!(relayed(&mut RelayRate::new(now), "u2", 64 * 1024) <= 14);
        // More connections of one identity share its allowance.
        let total: usize = (0..20)
            .map(|_| relayed(&mut RelayRate::new(now), "u3", 0))
            .sum();
        assert_eq!(total, RELAY_IDENTITY_BURST as usize);
    }

    #[test]
    fn full_identity_buckets_are_pruned() {
        let buckets = IdentityBuckets::new(SUBSCRIBE_RATE);
        let now = Instant::now();
        for i in 0..IDENTITY_BUCKETS_PRUNE {
            buckets.with(&i.to_string(), now, |rate, bucket| {
                rate.take(bucket, 1.0, now)
            });
        }
        let later = now + Duration::from_secs(1);
        buckets.with("new", later, |rate, bucket| rate.take(bucket, 1.0, later));
        assert_eq!(buckets.buckets.lock().unwrap().len(), 1);
    }
}
