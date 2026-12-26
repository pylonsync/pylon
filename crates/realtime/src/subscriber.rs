//! Subscribers — clients connected to a shard that receive snapshots.

use std::sync::{Arc, Mutex};

use crate::outbound::{OutboundQueue, PushOutcome};
use crate::snapshot::{encode_snapshot, EncodeSnapshot, SnapshotFormat};
use crate::wire::InputRejection;

// ---------------------------------------------------------------------------
// SubscriberId
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SubscriberId(String);

impl SubscriberId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SubscriberId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for SubscriberId {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

impl From<String> for SubscriberId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

// ---------------------------------------------------------------------------
// SnapshotSink — transport-agnostic delivery of encoded snapshots
// ---------------------------------------------------------------------------

/// Delivers encoded snapshot bytes to a connected client.
///
/// `tick` is the shard's tick number; `bytes` is the encoded snapshot.
///
/// The shard calls a sink on its tick thread (after it releases the state
/// lock), once per subscriber per tick. A sink must not block: a network
/// transport that can stall uses an [`OutboundQueue`] instead (see
/// [`Subscriber::with_queue`]). Sinks suit in-process consumers and
/// transports whose send never blocks, such as a Durable Object WebSocket.
pub type SnapshotSink = Box<dyn Fn(u64, &[u8]) + Send + Sync>;

enum Delivery {
    Sink(SnapshotSink),
    Queue(Arc<OutboundQueue>),
}

// ---------------------------------------------------------------------------
// Subscriber
// ---------------------------------------------------------------------------

pub struct Subscriber<T> {
    id: SubscriberId,
    /// Unique per subscription in this process: two connections with one
    /// subscriber id get different values.
    instance: u64,
    delivery: Delivery,
    /// The caller this connection was authorized as. None for one added
    /// without the authorization hook.
    auth: Option<crate::ShardAuth>,
    /// When `delta_mode` is on, the previous encoded snapshot bytes are kept
    /// here; subsequent `send()` calls emit only the JSON patch from the
    /// previous to current snapshot.
    last_snapshot: Mutex<Option<Vec<u8>>>,
    delta_mode: bool,
    /// Frame bytes queued (or given to a sink) since `take_tick_counts`.
    sent_bytes: std::sync::atomic::AtomicU64,
    /// The queue's dropped-frame count at the last `take_tick_counts`.
    seen_dropped: std::sync::atomic::AtomicU64,
    /// The subscriber never holds a `T`, only encodes one passed to `send`,
    /// so it stays Send + Sync whatever the snapshot type is.
    _phantom: std::marker::PhantomData<fn(&T)>,
}

impl<T: EncodeSnapshot> Subscriber<T> {
    /// A subscriber that receives frames through a direct sink.
    pub fn new(id: SubscriberId, sink: SnapshotSink) -> Self {
        Self::build(id, Delivery::Sink(sink))
    }

    /// A subscriber that receives frames through an outbound queue. The
    /// transport drains the queue from its own thread or task.
    pub fn with_queue(id: SubscriberId, queue: Arc<OutboundQueue>) -> Self {
        Self::build(id, Delivery::Queue(queue))
    }

    fn build(id: SubscriberId, delivery: Delivery) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            id,
            instance: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            delivery,
            auth: None,
            last_snapshot: Mutex::new(None),
            delta_mode: false,
            sent_bytes: std::sync::atomic::AtomicU64::new(0),
            seen_dropped: std::sync::atomic::AtomicU64::new(0),
            _phantom: std::marker::PhantomData,
        }
    }

    /// Enable delta mode: after the first (full) snapshot, emit JSON patches
    /// (RFC 6902) containing only the fields that changed since the previous
    /// tick. Reduces bandwidth for sims with large but slowly-changing state.
    pub fn with_delta_mode(mut self, enabled: bool) -> Self {
        self.delta_mode = enabled;
        self
    }

    pub fn id(&self) -> &SubscriberId {
        &self.id
    }

    /// The caller this connection was authorized as.
    pub fn auth(&self) -> Option<&crate::ShardAuth> {
        self.auth.as_ref()
    }

    pub(crate) fn set_auth(&mut self, auth: crate::ShardAuth) {
        self.auth = Some(auth);
    }

    /// This subscription's process-unique number.
    pub fn instance(&self) -> u64 {
        self.instance
    }

    /// The outbound queue, for a queued subscriber.
    pub fn queue(&self) -> Option<&Arc<OutboundQueue>> {
        match &self.delivery {
            Delivery::Queue(q) => Some(q),
            Delivery::Sink(_) => None,
        }
    }

    /// True when the subscriber's queue has closed (the client fell too far
    /// behind or disconnected). The shard drops closed subscribers.
    pub fn is_closed(&self) -> bool {
        self.queue().is_some_and(|q| q.is_closed())
    }

    /// Frame bytes sent and frames the queue dropped since the last call.
    /// The shard calls it once per tick, for its numbers.
    pub fn take_tick_counts(&self) -> (u64, u64) {
        use std::sync::atomic::Ordering::Relaxed;
        let bytes = self.sent_bytes.swap(0, Relaxed);
        let dropped = self.queue().map_or(0, |q| {
            let now = q.dropped_snapshots();
            now.saturating_sub(self.seen_dropped.swap(now, Relaxed))
        });
        (bytes, dropped)
    }

    /// Count a frame the transport took. Frames a closed queue discarded,
    /// and replication deltas it refused, were not sent.
    fn count_pushed(&self, len: usize, outcome: PushOutcome) {
        if matches!(outcome, PushOutcome::Queued | PushOutcome::Coalesced) {
            self.sent_bytes
                .fetch_add(len as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn deliver(&self, tick: u64, ack: u64, frame: Arc<[u8]>) {
        match &self.delivery {
            Delivery::Sink(sink) => {
                self.count_pushed(frame.len(), PushOutcome::Queued);
                sink(tick, &frame)
            }
            Delivery::Queue(q) => {
                let len = frame.len();
                let outcome = q.push_snapshot(tick, ack, frame);
                self.count_pushed(len, outcome);
            }
        }
    }

    pub fn is_delta_mode(&self) -> bool {
        self.delta_mode
    }

    /// Send an entity replication frame built for this subscription.
    /// `delta_of` as in `OutboundQueue::push_replication`. Returns the
    /// queue's answer; `NeedsBaseline` means send a full frame instead.
    pub fn send_replication(
        &self,
        tick: u64,
        frame: Arc<[u8]>,
        ack: u64,
        delta_of: Option<u64>,
    ) -> PushOutcome {
        match &self.delivery {
            Delivery::Sink(sink) => {
                self.count_pushed(frame.len(), PushOutcome::Queued);
                sink(tick, &frame);
                PushOutcome::Queued
            }
            Delivery::Queue(q) => {
                let len = frame.len();
                let outcome = q.push_replication(tick, ack, frame, delta_of);
                self.count_pushed(len, outcome);
                outcome
            }
        }
    }

    /// Send a replication datagram (see `OutboundQueue::push_datagram`). A
    /// subscriber without a queue has no datagram transport; it gets none.
    pub fn send_datagram(&self, tick: u64, datagram: Arc<[u8]>) {
        if let Delivery::Queue(q) = &self.delivery {
            let len = datagram.len();
            if q.push_datagram(tick, datagram) == PushOutcome::Queued {
                self.count_pushed(len, PushOutcome::Queued);
            }
        }
    }

    /// Send a snapshot encoded elsewhere (one encoding shared by several
    /// subscribers). A delta-mode subscriber diffs it like `send` does.
    pub fn send_encoded(&self, tick: u64, encoded: Arc<[u8]>, ack: u64) {
        if self.delta_mode {
            self.send_delta(tick, encoded.to_vec(), ack);
        } else {
            self.deliver(tick, ack, encoded);
        }
    }

    /// Tell a queued subscriber that one of its inputs did not take effect.
    /// A sink subscriber gets nothing: a sink only carries snapshots.
    pub fn reject(&self, tick: u64, ack: u64, rejection: &InputRejection, format: SnapshotFormat) {
        let Some(q) = self.queue() else { return };
        match encode_snapshot(rejection, format) {
            Ok(bytes) => {
                let len = bytes.len();
                let outcome = q.push_rejection(tick, ack, Arc::from(bytes));
                self.count_pushed(len, outcome);
            }
            Err(e) => tracing::warn!("[realtime] rejection encode failed for {}: {}", self.id, e),
        }
    }

    /// Encode a snapshot in the shard's configured format and send it.
    /// `ack` is the highest `client_seq` the shard has processed for this
    /// subscriber (0 = none); queued transports put it in the frame header.
    ///
    /// In delta mode, sends a full snapshot on the first tick, then only
    /// the diff on subsequent ticks. When the queue is full the push drops
    /// the queued frames, so the frame that replaces them is a full one.
    pub fn send(&self, tick: u64, snapshot: &T, format: SnapshotFormat, ack: u64) {
        let encoded = match snapshot.encode_as(format) {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::warn!("[realtime] snapshot encode failed for {}: {}", self.id, e);
                return;
            }
        };

        if !self.delta_mode {
            self.deliver(tick, ack, Arc::from(encoded));
            return;
        }
        self.send_delta(tick, encoded, ack);
    }

    fn send_delta(&self, tick: u64, encoded: Vec<u8>, ack: u64) {
        // Delta mode: compute field-level diff against the previous snapshot.
        let mut last = self.last_snapshot.lock().unwrap();
        let resync = self.queue().is_some_and(|q| q.is_full());
        let frame = match &*last {
            Some(prev) if !resync => {
                // Emit a small JSON envelope: {"delta": {...changed fields...}}
                // Falls back to full snapshot if either side isn't JSON-parsable.
                match (
                    serde_json::from_slice(prev),
                    serde_json::from_slice(&encoded),
                ) {
                    (Ok(a), Ok(b)) => {
                        let patch = json_diff(&a, &b);
                        if patch.as_object().map(|o| o.is_empty()).unwrap_or(false) {
                            // Nothing changed — skip send entirely.
                            *last = Some(encoded);
                            return;
                        }
                        let wrapped = serde_json::json!({ "delta": patch, "tick": tick });
                        serde_json::to_vec(&wrapped).unwrap_or_else(|_| encoded.clone())
                    }
                    _ => encoded.clone(),
                }
            }
            // First tick, or a resync after dropped frames: send it whole.
            _ => encoded.clone(),
        };

        *last = Some(encoded);
        drop(last);
        self.deliver(tick, ack, Arc::from(frame));
    }
}

/// Shallow field-level diff between two JSON values. Returns a JSON object
/// containing only the keys whose values changed in `b` relative to `a`.
///
/// - Deleted keys are emitted as `null`.
/// - Nested objects recurse.
/// - Arrays / primitives are replaced wholesale.
fn json_diff(a: &serde_json::Value, b: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value::*;
    match (a, b) {
        (Object(ao), Object(bo)) => {
            let mut out = serde_json::Map::new();
            for (k, bv) in bo {
                match ao.get(k) {
                    Some(av) if av == bv => {} // unchanged
                    Some(av) => {
                        let sub = json_diff(av, bv);
                        if sub.as_object().map(|o| o.is_empty()).unwrap_or(false) {
                            // Changed but diff is empty (nested object equality).
                            // This shouldn't happen given the equality check above,
                            // but guard for safety.
                        } else {
                            out.insert(k.clone(), sub);
                        }
                    }
                    None => {
                        out.insert(k.clone(), bv.clone());
                    }
                }
            }
            for k in ao.keys() {
                if !bo.contains_key(k) {
                    out.insert(k.clone(), Null);
                }
            }
            Object(out)
        }
        // Any other type: emit the new value as-is.
        _ => b.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_empty_when_equal() {
        let a = serde_json::json!({"a": 1, "b": 2});
        let b = serde_json::json!({"a": 1, "b": 2});
        let d = json_diff(&a, &b);
        assert!(d.as_object().unwrap().is_empty());
    }

    #[test]
    fn diff_includes_changed_field() {
        let a = serde_json::json!({"a": 1, "b": 2});
        let b = serde_json::json!({"a": 1, "b": 3});
        let d = json_diff(&a, &b);
        assert_eq!(d, serde_json::json!({"b": 3}));
    }

    #[test]
    fn diff_includes_new_field() {
        let a = serde_json::json!({"a": 1});
        let b = serde_json::json!({"a": 1, "c": 5});
        let d = json_diff(&a, &b);
        assert_eq!(d, serde_json::json!({"c": 5}));
    }

    #[test]
    fn diff_marks_deleted_as_null() {
        let a = serde_json::json!({"a": 1, "b": 2});
        let b = serde_json::json!({"a": 1});
        let d = json_diff(&a, &b);
        assert_eq!(d, serde_json::json!({"b": null}));
    }
}
