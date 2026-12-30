//! Limits of one WebSocket connection: how much may wait in its outbound
//! queue, and how much work its control messages may ask for.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::ws::OutboundMessage;

/// Payload bytes a signed-in client's outbound queue may hold. A single
/// larger frame still goes into a queue that is at most a quarter full.
pub(crate) const MAX_QUEUED_BYTES: usize = 32 * 1024 * 1024;

/// The same for a client with no user.
pub(crate) const MAX_QUEUED_BYTES_ANONYMOUS: usize = 4 * 1024 * 1024;

/// Messages one connection may send: enough for two presence streams at 60
/// frames a second and a page that opens a thousand documents. A connection
/// over the rate waits.
const INBOUND_PER_SEC: f64 = 250.0;
const INBOUND_BURST: f64 = 1_500.0;

/// Message bytes that cost as much as one message.
const INBOUND_UNIT_BYTES: f64 = 4.0 * 1024.0;

/// The largest message a client may send. `PYLON_WS_MAX_MESSAGE` changes it.
const MAX_INBOUND_MESSAGE: usize = 256 * 1024;

/// The longest room name, and the longest subscription id, function name and
/// row id, in a control message.
pub(crate) const MAX_ROOM_NAME_BYTES: usize = 512;
pub(crate) const MAX_CONTROL_NAME_BYTES: usize = 256;

/// The largest message a client may send, in bytes.
pub(crate) fn max_inbound_message() -> usize {
    std::env::var("PYLON_WS_MAX_MESSAGE")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or(MAX_INBOUND_MESSAGE)
}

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

/// Payload bytes that all queues of one server may hold: 1/8 of the memory,
/// at least 32 MiB.
fn queue_budget_bytes() -> usize {
    ((crate::memory::limit_bytes() / 8) as usize).max(MAX_QUEUED_BYTES)
}

/// The bytes that wait in all queues of one hub. Above `max`, the hub ends
/// the connection with the most queued bytes.
#[derive(Debug)]
pub(crate) struct QueueBudget {
    used: AtomicUsize,
    max: usize,
    wake: mpsc::SyncSender<()>,
}

impl QueueBudget {
    /// The budget, and a receiver that gets a message when it is exceeded.
    pub(crate) fn new() -> (Arc<Self>, mpsc::Receiver<()>) {
        Self::with_max(queue_budget_bytes())
    }

    fn with_max(max: usize) -> (Arc<Self>, mpsc::Receiver<()>) {
        let (wake, woken) = mpsc::sync_channel(1);
        let budget = Arc::new(Self {
            used: AtomicUsize::new(0),
            max,
            wake,
        });
        (budget, woken)
    }

    pub(crate) fn exceeded(&self) -> bool {
        self.used.load(Ordering::Acquire) > self.max
    }

    fn charge(&self, bytes: usize) {
        if self.used.fetch_add(bytes, Ordering::AcqRel) + bytes > self.max {
            let _ = self.wake.try_send(());
        }
    }

    fn release(&self, bytes: usize) {
        self.used.fetch_sub(bytes, Ordering::AcqRel);
    }
}

/// One waiting frame and its share of the [`QueueBudget`].
#[derive(Debug)]
struct Waiting {
    msg: OutboundMessage,
    charged: usize,
}

#[derive(Debug, Default)]
struct Frames {
    waiting: VecDeque<Waiting>,
    bytes: usize,
    charged: usize,
    sender_gone: bool,
    receiver_gone: bool,
    /// When the client was last heard from.
    heard: Option<Instant>,
    ping: Ping,
    on_room: Option<OnRoom>,
}

/// Runs once when the queue has room (see [`OutboundSender::when_room`]).
struct OnRoom(Box<dyn FnOnce() + Send>);

impl std::fmt::Debug for OnRoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OnRoom")
    }
}

/// The server's ping to a silent client.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Ping {
    #[default]
    None,
    Queued,
    /// The writer took it at this time. Everything queued before it is out.
    Sent(Instant),
}

#[derive(Debug)]
struct Queue {
    frames: Mutex<Frames>,
    ready: Condvar,
    max_frames: usize,
    max_bytes: usize,
    budget: Arc<QueueBudget>,
}

impl Queue {
    fn frames(&self) -> MutexGuard<'_, Frames> {
        self.frames.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn take(&self, frames: &mut Frames) -> Option<OutboundMessage> {
        let Waiting { msg, charged } = frames.waiting.pop_front()?;
        frames.bytes -= msg.payload_bytes();
        frames.charged -= charged;
        self.budget.release(charged);
        if frames.ping == Ping::Queued
            && matches!(
                &msg,
                OutboundMessage::Control(tungstenite::Message::Ping(_))
            )
        {
            frames.ping = Ping::Sent(Instant::now());
        }
        Some(msg)
    }

    /// Whether the next frame fits, whatever its size.
    fn has_room(&self, frames: &Frames) -> bool {
        frames.waiting.len() <= self.max_frames / 2 && frames.bytes <= self.max_bytes / 4
    }

    /// Call after a frame was taken.
    fn tell_room(&self, mut frames: MutexGuard<'_, Frames>) {
        if frames.on_room.is_some() && self.has_room(&frames) {
            let on_room = frames.on_room.take();
            drop(frames);
            if let Some(OnRoom(run)) = on_room {
                run();
            }
        }
    }

    fn clear(&self, frames: &mut Frames) {
        frames.waiting.clear();
        frames.on_room = None;
        frames.bytes = 0;
        self.budget.release(std::mem::take(&mut frames.charged));
    }
}

/// The sending half of a client's outbound queue. It is bounded by frames
/// and by payload bytes, and never blocks.
#[derive(Debug)]
pub struct OutboundSender(Arc<Queue>);

/// The receiving half, owned by the connection's writer.
#[derive(Debug)]
pub struct OutboundReceiver(Arc<Queue>);

/// What a silent client needs now (see [`OutboundSender::check_silence`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Silence {
    Fine,
    /// The client did not answer the ping.
    Gone,
}

/// A queue of at most `max_frames` frames and `max_bytes`.
pub(crate) fn outbound_queue(
    max_frames: usize,
    max_bytes: usize,
    budget: Arc<QueueBudget>,
) -> (OutboundSender, OutboundReceiver) {
    let queue = Arc::new(Queue {
        frames: Mutex::new(Frames {
            heard: Some(Instant::now()),
            ..Default::default()
        }),
        ready: Condvar::new(),
        max_frames,
        max_bytes,
        budget,
    });
    (OutboundSender(Arc::clone(&queue)), OutboundReceiver(queue))
}

impl OutboundSender {
    /// Queue a frame. `Full` when the queue holds its frames or its bytes.
    pub fn try_send(
        &self,
        msg: OutboundMessage,
    ) -> Result<(), mpsc::TrySendError<OutboundMessage>> {
        self.send_within(msg, self.0.max_frames, self.0.max_bytes)
    }

    /// Call `run` once when the next frame fits, whatever its size: now, or
    /// on the writer's thread. It replaces a call that still waits.
    pub(crate) fn when_room(&self, run: impl FnOnce() + Send + 'static) {
        let mut frames = self.0.frames();
        if frames.receiver_gone {
            return;
        }
        if self.0.has_room(&frames) {
            drop(frames);
            run();
        } else {
            frames.on_room = Some(OnRoom(Box::new(run)));
        }
    }

    /// Queue a frame another client caused (presence, a room event, a topic
    /// message). These may fill half of the queue: the other half stays
    /// free for the client's own changes, so peers cannot push a client
    /// into a resync.
    pub fn try_send_peer(
        &self,
        msg: OutboundMessage,
    ) -> Result<(), mpsc::TrySendError<OutboundMessage>> {
        self.send_within(msg, self.0.max_frames / 2, self.0.max_bytes / 2)
    }

    /// Queue the close frame, whatever the queued bytes.
    pub(crate) fn try_send_close(
        &self,
        msg: OutboundMessage,
    ) -> Result<(), mpsc::TrySendError<OutboundMessage>> {
        self.send_within(msg, self.0.max_frames, usize::MAX)
    }

    fn send_within(
        &self,
        msg: OutboundMessage,
        max_frames: usize,
        max_bytes: usize,
    ) -> Result<(), mpsc::TrySendError<OutboundMessage>> {
        let bytes = msg.payload_bytes();
        // A broadcast shares one allocation between its receivers.
        let charged = bytes / msg.shared_by();
        let mut frames = self.0.frames();
        if frames.receiver_gone {
            return Err(mpsc::TrySendError::Disconnected(msg));
        }
        let fits = frames.waiting.len() < max_frames
            && (frames.bytes <= max_bytes / 4 || frames.bytes.saturating_add(bytes) <= max_bytes);
        if !fits {
            return Err(mpsc::TrySendError::Full(msg));
        }
        frames.waiting.push_back(Waiting { msg, charged });
        frames.bytes += bytes;
        frames.charged += charged;
        self.0.budget.charge(charged);
        drop(frames);
        self.0.ready.notify_one();
        Ok(())
    }

    /// Payload bytes the client has not read yet.
    pub(crate) fn queued_bytes(&self) -> usize {
        self.0.frames().bytes
    }

    /// The queue's part of the [`QueueBudget`].
    pub(crate) fn charged_bytes(&self) -> usize {
        self.0.frames().charged
    }

    /// Payload bytes that may wait before the server prepares another
    /// snapshot. The next snapshot of any size then fits.
    pub(crate) fn snapshot_threshold(&self) -> usize {
        self.0.max_bytes / 4
    }

    /// Drop the frames that wait.
    pub(crate) fn discard(&self) {
        self.0.clear(&mut self.0.frames());
    }

    /// The client sent something.
    pub(crate) fn heard(&self) {
        let mut frames = self.0.frames();
        frames.heard = Some(Instant::now());
        frames.ping = Ping::None;
    }

    /// Ping a client that sent nothing for `quiet`, and report one that did
    /// not answer for `quiet` after the ping went out. A client on a slow
    /// link that still reads what is queued before the ping is not silent.
    pub(crate) fn check_silence(&self, now: Instant, quiet: Duration) -> Silence {
        let mut frames = self.0.frames();
        match frames.ping {
            Ping::Queued => Silence::Fine,
            Ping::Sent(at) if now.saturating_duration_since(at) >= quiet => Silence::Gone,
            Ping::Sent(_) => Silence::Fine,
            Ping::None => {
                let silent = frames
                    .heard
                    .is_some_and(|at| now.saturating_duration_since(at) >= quiet);
                if silent {
                    frames.ping = Ping::Queued;
                    drop(frames);
                    let ping = OutboundMessage::Control(tungstenite::Message::Ping(Vec::new()));
                    if self.try_send(ping).is_err() {
                        self.0.frames().ping = Ping::None;
                    }
                }
                Silence::Fine
            }
        }
    }
}

impl Drop for OutboundSender {
    fn drop(&mut self) {
        self.0.frames().sender_gone = true;
        self.0.ready.notify_one();
    }
}

impl OutboundReceiver {
    pub fn recv(&self) -> Result<OutboundMessage, mpsc::RecvError> {
        let mut frames = self.0.frames();
        loop {
            if let Some(msg) = self.0.take(&mut frames) {
                self.0.tell_room(frames);
                return Ok(msg);
            }
            if frames.sender_gone {
                return Err(mpsc::RecvError);
            }
            frames = self.0.ready.wait(frames).unwrap_or_else(|p| p.into_inner());
        }
    }

    pub fn try_recv(&self) -> Result<OutboundMessage, mpsc::TryRecvError> {
        let mut frames = self.0.frames();
        match self.0.take(&mut frames) {
            Some(msg) => {
                self.0.tell_room(frames);
                Ok(msg)
            }
            None if frames.sender_gone => Err(mpsc::TryRecvError::Disconnected),
            None => Err(mpsc::TryRecvError::Empty),
        }
    }
}

impl Drop for OutboundReceiver {
    fn drop(&mut self) {
        let mut frames = self.0.frames();
        frames.receiver_gone = true;
        self.0.clear(&mut frames);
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
const INBOUND_RATE: Rate = Rate {
    per_sec: INBOUND_PER_SEC,
    burst: INBOUND_BURST,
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

/// The rate of one connection's messages.
#[derive(Debug)]
pub(crate) struct InboundRate(Bucket);

impl InboundRate {
    pub(crate) fn new(now: Instant) -> Self {
        Self(INBOUND_RATE.full(now))
    }

    /// Count a message of `bytes`; returns how long the connection waits
    /// before the server handles it.
    pub(crate) fn take(&mut self, bytes: usize, now: Instant) -> Duration {
        INBOUND_RATE.take(&mut self.0, 1.0 + bytes as f64 / INBOUND_UNIT_BYTES, now)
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

    fn queue(max_frames: usize) -> (OutboundSender, OutboundReceiver) {
        outbound_queue(
            max_frames,
            MAX_QUEUED_BYTES,
            QueueBudget::with_max(usize::MAX).0,
        )
    }

    #[test]
    fn all_queues_share_a_budget_and_a_broadcast_counts_once() {
        let (budget, woken) = QueueBudget::with_max(1_000);
        let open = || outbound_queue(100, MAX_QUEUED_BYTES, Arc::clone(&budget));
        // One allocation in ten queues.
        let shared: Arc<[u8]> = Arc::from(vec![0u8; 300]);
        let queues: Vec<_> = (0..10).map(|_| open()).collect();
        for (tx, _) in &queues {
            tx.try_send(OutboundMessage::Binary(Arc::clone(&shared)))
                .unwrap();
        }
        assert!(!budget.exceeded(), "{:?}", budget.used);
        assert!(woken.try_recv().is_err());
        let (tx, rx) = open();
        tx.try_send(binary(900)).unwrap();
        assert!(budget.exceeded());
        assert!(woken.try_recv().is_ok());
        assert_eq!(tx.charged_bytes(), 900);
        tx.discard();
        assert!(!budget.exceeded());
        tx.try_send(binary(900)).unwrap();
        drop(rx);
        drop(queues);
        assert_eq!(budget.used.load(Ordering::Acquire), 0);
    }

    #[test]
    fn a_silent_client_gets_a_ping_and_then_is_gone() {
        let quiet = Duration::from_secs(45);
        let (tx, rx) = queue(100);
        let start = Instant::now();
        assert_eq!(tx.check_silence(start, quiet), Silence::Fine);
        assert!(rx.try_recv().is_err());
        tx.try_send(binary(1)).unwrap();
        let later = start + Duration::from_secs(46);
        assert_eq!(tx.check_silence(later, quiet), Silence::Fine);
        // The ping waits behind the data: the client still reads.
        let much_later = start + Duration::from_secs(4_000);
        assert_eq!(tx.check_silence(much_later, quiet), Silence::Fine);
        rx.try_recv().unwrap();
        assert!(matches!(
            rx.try_recv(),
            Ok(OutboundMessage::Control(tungstenite::Message::Ping(_)))
        ));
        assert_eq!(tx.check_silence(Instant::now(), quiet), Silence::Fine);
        assert_eq!(tx.check_silence(much_later, quiet), Silence::Gone);
        tx.heard();
        assert_eq!(tx.check_silence(Instant::now(), quiet), Silence::Fine);
    }

    #[test]
    fn a_client_that_sends_too_fast_waits() {
        let now = Instant::now();
        let mut rate = InboundRate::new(now);
        // A page that opens a thousand documents does not wait.
        for _ in 0..1_000 {
            assert_eq!(rate.take(100, now), Duration::ZERO);
        }
        for _ in 0..1_000 {
            rate.take(100, now);
        }
        assert!(rate.take(100, now) > Duration::from_secs(1));
        // Two presence streams at 60 frames a second never wait.
        let mut rate = InboundRate::new(now);
        for frame in 0..10_000u32 {
            let at = now + Duration::from_secs_f64(f64::from(frame) / 120.0);
            assert_eq!(rate.take(300, at), Duration::ZERO);
        }
    }

    #[test]
    fn the_queue_is_bounded_by_bytes() {
        let (tx, rx) = queue(100);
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
        let (tx, rx) = queue(100);
        tx.try_send(binary(MAX_QUEUED_BYTES + 1)).unwrap();
        assert!(tx.try_send(binary(1)).is_err());
        rx.recv().unwrap();
        assert_eq!(tx.queued_bytes(), 0);
        tx.try_send(binary(1)).unwrap();
    }

    #[test]
    fn peer_frames_leave_half_of_the_queue_free() {
        let (tx, _rx) = queue(10);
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
