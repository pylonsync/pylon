//! Sync-relay core — the platform-independent half of the `PylonSync`
//! Durable Object (https://docs.pylonsync.com/operations/sync-relay).
//!
//! Ungated so it compiles + tests on the host: the DO class in
//! `sync_do.rs` is thin wasm plumbing around this module.
//!
//! ## Filter parity contract
//!
//! [`RelayFilter::wire_json_for`] MUST match the machine's own WS
//! fan-out — `Shard::broadcast_change` + `WsHub::broadcast` in
//! `crates/runtime/src/ws.rs` — decision for decision:
//!
//! 0. `sync: false` entities are never sent (`is_replicated_entity`).
//! 1. Unscoped admin (`is_unscoped_admin`) bypasses policy.
//! 2. Otherwise `check_entity_read(entity, auth, RAW data)` — the raw
//!    row, so policies referencing `serverOnly` fields still evaluate.
//! 3. Post-state denied + Update + pre-state allowed → a synthesized
//!    Delete tombstone at the same seq (visibility flip).
//! 4. What ships is PROJECTED (`project_row_for_replication_opt`:
//!    User allowlist + `serverOnly` strip + `syncOmit` strip) and
//!    `prev_data` is ALWAYS stripped from the wire.
//!
//! Like the WS hub, this checks the read policy only — NOT
//! `sync_scope` (the HTTP pull path checks both; the live fan-out
//! deliberately doesn't, and the relay must not diverge from the
//! surface it replaces or the dual-write diff never converges).
//!
//! An app whose replicated entities have read rules the relay cannot
//! evaluate as the machine does (`exists(...)`, which needs a database;
//! encrypted fields, which arrive sealed; sync scopes, which the relay
//! does not check) is refused: [`pylon_router::relay_limits`] runs on the
//! machine before it starts the sink and here on each manifest payload.

use pylon_auth::AuthContext;
use pylon_cluster::{Envelope, RelayFrame};
use pylon_kernel::{AppManifest, ManifestAuthUserConfig};
use pylon_policy::{PolicyEngine, PolicyResult};
use pylon_sync::{ChangeEvent, ChangeKind};

/// How many events the DO retains for catch-up. A reconnect whose
/// cursor is older than the ring's tail must fall back to the
/// machine's `/api/sync/pull` (deep history stays on the machine).
pub const RING_CAPACITY: usize = 1024;

/// How long a missing number holds back the events above it before the
/// relay ends every client connection (milliseconds). The server ships a
/// batch at least every 250 ms; one second covers ordinary reordering
/// between servers.
pub const GAP_GRACE_MS: u64 = 1_000;

/// The most events held behind a missing number. One more ends every
/// client connection, as an expired gap does.
pub const PENDING_CAPACITY: usize = 2_048;

/// Origin-to-origin cluster envelopes are small and short-lived. Keep enough
/// history to cover a normal relay reconnect without turning the DO into the
/// source of truth.
pub const CLUSTER_RING_CAPACITY: usize = 4096;

// ---------------------------------------------------------------------------
// Filter
// ---------------------------------------------------------------------------

pub struct RelayFilter {
    manifest: AppManifest,
    auth_user: ManifestAuthUserConfig,
    engine: PolicyEngine,
}

impl RelayFilter {
    /// Build from the machine's boot-time manifest push:
    /// `{"manifest": AppManifest, "auth_user": ManifestAuthUserConfig}`.
    pub fn from_manifest_payload(payload: &str) -> Result<Self, String> {
        #[derive(serde::Deserialize)]
        struct Payload {
            manifest: AppManifest,
            #[serde(default)]
            auth_user: Option<ManifestAuthUserConfig>,
        }
        let parsed: Payload =
            serde_json::from_str(payload).map_err(|e| format!("manifest payload: {e}"))?;
        let engine = PolicyEngine::from_manifest(&parsed.manifest);
        // The origin refuses to start a relay for such an app; a payload
        // that gets here anyway is refused too.
        let limits = pylon_router::relay_limits(&parsed.manifest, &engine);
        if !limits.is_empty() {
            return Err(format!(
                "the relay cannot filter this app's changes: {}",
                limits.join("; ")
            ));
        }
        let auth_user = parsed
            .auth_user
            .unwrap_or_else(|| parsed.manifest.auth.user.clone());
        Ok(Self {
            manifest: parsed.manifest,
            auth_user,
            engine,
        })
    }

    fn project(&self, entity: &str, row: Option<serde_json::Value>) -> Option<serde_json::Value> {
        pylon_router::project_row_for_replication_opt(&self.manifest, &self.auth_user, entity, row)
    }

    fn projected_wire(&self, event: &ChangeEvent) -> Option<String> {
        let wire = ChangeEvent {
            data: self.project(&event.entity, event.data.clone()),
            prev_data: None,
            ..event.clone()
        };
        serde_json::to_string(&wire).ok()
    }

    fn tombstone_wire(&self, event: &ChangeEvent) -> Option<String> {
        let wire = ChangeEvent {
            seq: event.seq,
            entity: event.entity.clone(),
            row_id: event.row_id.clone(),
            kind: ChangeKind::Delete,
            data: self.project(&event.entity, event.prev_data.clone()),
            prev_data: None,
            timestamp: event.timestamp.clone(),
        };
        serde_json::to_string(&wire).ok()
    }

    /// The frame `auth` should receive for `event`, or `None` when the
    /// event is invisible to them. The input event carries RAW
    /// `data`/`prev_data` (as pushed by the machine's sink); the output
    /// JSON is projected and `prev_data`-stripped.
    pub fn wire_json_for(&self, auth: &AuthContext, event: &ChangeEvent) -> Option<String> {
        if !pylon_router::is_replicated_entity(&self.manifest, &event.entity) {
            return None;
        }
        if auth.is_unscoped_admin() {
            return self.projected_wire(event);
        }
        let post_allowed = matches!(
            self.engine
                .check_entity_read(&event.entity, auth, event.data.as_ref()),
            PolicyResult::Allowed
        );
        if post_allowed {
            return self.projected_wire(event);
        }
        if matches!(event.kind, ChangeKind::Update) && event.prev_data.is_some() {
            let pre_allowed = matches!(
                self.engine
                    .check_entity_read(&event.entity, auth, event.prev_data.as_ref()),
                PolicyResult::Allowed
            );
            if pre_allowed {
                return self.tombstone_wire(event);
            }
        }
        None
    }
}

// ---------------------------------------------------------------------------
// Ended access
// ---------------------------------------------------------------------------

/// How long the relay keeps the moment a user's access ended. Longer than
/// the lifetime of any blob issued before it.
pub const ENDED_RETENTION_MS: u64 = 60 * 60 * 1000;

/// Storage key prefix of a user's end moment.
pub const ENDED_KEY_PREFIX: &str = "end:";

pub fn ended_key(user: &str) -> String {
    format!("{ENDED_KEY_PREFIX}{user}")
}

/// When the access of each user last changed (`POST /sync/end`). A blob
/// issued at or before that moment is refused. The DO stores each entry
/// under [`ended_key`].
#[derive(Default)]
pub struct EndedAccess {
    at_ms: std::collections::HashMap<String, u64>,
}

impl EndedAccess {
    pub fn hydrate(entries: Vec<(String, u64)>) -> Self {
        Self {
            at_ms: entries.into_iter().collect(),
        }
    }

    /// Record an end. Returns the users whose moment moved, which the
    /// caller stores. A moment in the future (a server clock that runs
    /// ahead) counts as `now_ms`, or the user could not connect until then.
    pub fn record(&mut self, users: &[String], at_ms: u64, now_ms: u64) -> Vec<(String, u64)> {
        let at_ms = at_ms.min(now_ms);
        let mut moved = Vec::new();
        for user in users {
            let known = self.at_ms.get(user).copied();
            if known.is_none_or(|known| known < at_ms) {
                self.at_ms.insert(user.clone(), at_ms);
                moved.push((user.clone(), at_ms));
            }
        }
        moved
    }

    /// Drop the moments older than [`ENDED_RETENTION_MS`]. Returns their
    /// users, whose stored entries the caller deletes.
    pub fn prune(&mut self, now_ms: u64) -> Vec<String> {
        let oldest = now_ms.saturating_sub(ENDED_RETENTION_MS);
        let old: Vec<String> = self
            .at_ms
            .iter()
            .filter(|(_, at)| **at < oldest)
            .map(|(user, _)| user.clone())
            .collect();
        for user in &old {
            self.at_ms.remove(user);
        }
        old
    }

    /// Whether the access `claims` stand for has ended since they were
    /// issued.
    pub fn refuses(&self, claims: &pylon_auth::relay_blob::RelayAuthClaims) -> bool {
        claims
            .user_id
            .as_ref()
            .and_then(|user| self.at_ms.get(user))
            .is_some_and(|at| claims.issued_ms() <= *at)
    }
}

// ---------------------------------------------------------------------------
// Ring
// ---------------------------------------------------------------------------

/// Bounded, seq-ordered recent-event buffer. The DO half persists each
/// accepted event to DO storage under `e:{seq:020}` and prunes in step
/// with [`EventRing::push`]'s eviction.
#[derive(Default)]
pub struct EventRing {
    events: std::collections::VecDeque<ChangeEvent>,
    /// Events at or below this seq may have been dropped by
    /// [`EventRing::clear`]: a cursor below it cannot be served from the
    /// ring. Events below it are still accepted and delivered live; a
    /// replica can deliver an older seq after a newer one.
    floor: u64,
}

impl EventRing {
    /// Restore stored events. Returns the ring and the seqs past
    /// [`RING_CAPACITY`] it left out (a restart cut off their eviction): the
    /// caller deletes them from storage.
    pub fn hydrate(events: Vec<ChangeEvent>, floor: u64) -> (Self, Vec<u64>) {
        let mut events = events;
        events.sort_by_key(|e| e.seq);
        let mut ring = Self {
            events: events.into(),
            floor,
        };
        let mut trimmed = Vec::new();
        while ring.events.len() > RING_CAPACITY {
            if let Some(old) = ring.events.pop_front() {
                trimmed.push(old.seq);
            }
        }
        (ring, trimmed)
    }

    pub fn latest_seq(&self) -> u64 {
        self.events.back().map(|e| e.seq).unwrap_or(0)
    }

    pub fn oldest_seq(&self) -> u64 {
        self.events.front().map(|e| e.seq).unwrap_or(0)
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn floor(&self) -> u64 {
        self.floor
    }

    /// Accept an event; returns evicted seqs the caller must delete
    /// from storage, or `None` when the event is a duplicate or has
    /// already fallen below the ring floor.
    ///
    /// Inserts in seq order rather than assuming append order. In
    /// cluster mode seqs come from a shared Postgres SEQUENCE allocated
    /// interleaved across machines, and each machine's sink pushes only
    /// its own events — so machine B's seq 6 can arrive before machine
    /// A's seq 4. A `seq <= latest` reject rule would silently drop
    /// those. Dedup is by membership (already present, or below the
    /// evicted floor), not by comparison to the tail.
    pub fn push(&mut self, event: ChangeEvent) -> Option<Vec<u64>> {
        // Below the floor: the client that needs this seq is already
        // being sent to /api/sync/pull, so re-admitting it would just
        // churn storage. Only reject once the ring is full — before
        // that oldest_seq() is 0 and everything is in-window.
        if self.events.len() >= RING_CAPACITY && event.seq < self.oldest_seq() {
            return None;
        }

        // Duplicate (machine retry re-push, or a peer echo).
        if self.events.iter().any(|e| e.seq == event.seq) {
            return None;
        }
        // Insert in seq order. Newest-at-back is the common case
        // (append), so scan from the back.
        let pos = self
            .events
            .iter()
            .rposition(|e| e.seq < event.seq)
            .map(|i| i + 1)
            .unwrap_or(0);
        self.events.insert(pos, event);
        let mut evicted = Vec::new();
        while self.events.len() > RING_CAPACITY {
            if let Some(old) = self.events.pop_front() {
                evicted.push(old.seq);
            }
        }
        Some(evicted)
    }

    /// Drop every event and set the floor to `floor`: the ring serves a
    /// cursor at or above it from the events pushed after this. Returns the
    /// dropped seqs for the caller to delete from storage.
    pub fn reset(&mut self, floor: u64) -> Vec<u64> {
        self.floor = floor;
        self.events.drain(..).map(|e| e.seq).collect()
    }

    /// Drop every event and raise the floor to the newest one, so a cursor
    /// before it is sent to the server's pull. Returns the dropped seqs for
    /// the caller to delete from storage.
    pub fn clear(&mut self) -> Vec<u64> {
        self.floor = self.floor.max(self.latest_seq());
        self.events.drain(..).map(|e| e.seq).collect()
    }

    /// Events strictly after `since`, oldest first. `None` when the
    /// cursor pre-dates the ring (caller must direct the client to the
    /// machine's `/api/sync/pull` instead — deep history is not ours).
    pub fn since(&self, since: u64) -> Option<Vec<&ChangeEvent>> {
        if since < self.floor {
            return None;
        }
        // Coverage starts at the oldest event above the floor: an event
        // below it arrived late and says nothing about the seqs after it.
        let Some(first) = self
            .events
            .iter()
            .map(|e| e.seq)
            .find(|&seq| seq > self.floor)
        else {
            return Some(Vec::new());
        };
        // A cursor older than (first - 1) has a gap the ring can't cover.
        // first-1 is fine: the client already has `first-1`.
        if since + 1 < first {
            return None;
        }
        Some(self.events.iter().filter(|e| e.seq > since).collect())
    }
}

// ---------------------------------------------------------------------------
// Delivery order
// ---------------------------------------------------------------------------

/// Puts the relay's live delivery in number order. Servers push their own
/// events, so one server's 12 can arrive before another's 11; an event
/// above the next number waits here until the number before it arrives.
///
/// The server numbers changes in commit order (the head row stays locked
/// until COMMIT), so when an event arrives, every lower number is
/// committed. That makes it safe to start from the first batch: the relay
/// ends every client connection, and a client that connects after it
/// reads everything up to then from the server's pull.
#[derive(Default)]
pub struct DeliveryOrder {
    /// Every number up to this one is delivered or was dropped with the
    /// connections that needed it. `None`: no batch has arrived since the
    /// relay started or its read rules changed; events go out as they
    /// arrive.
    through: Option<u64>,
    pending: std::collections::BTreeMap<u64, ChangeEvent>,
    /// A server reported that every number up to this one exists, though
    /// some of them did not reach the relay (see [`DeliveryOrder::expect`]).
    expected: u64,
    /// When the missing number below the lowest pending event, or below
    /// `expected`, stops holding delivery (milliseconds since the epoch).
    deadline: Option<u64>,
}

/// What [`DeliveryOrder::admit`] did with an event.
#[derive(Debug, PartialEq, Eq)]
pub enum Admitted {
    /// No order yet: deliver the event now.
    Unordered,
    /// Held until [`DeliveryOrder::release`]. Store it.
    Held,
    /// Already delivered, already held, or at or below a number dropped
    /// with the connections that needed it.
    Ignored,
}

/// The output of [`DeliveryOrder::release`].
#[derive(Debug, Default)]
pub struct Released {
    /// The next events in number order. Deliver them, then store
    /// [`DeliveryOrder::through`].
    pub events: Vec<ChangeEvent>,
    /// The missing number did not arrive within [`GAP_GRACE_MS`], or more
    /// than [`PENDING_CAPACITY`] events waited: these held numbers were
    /// dropped, and every client connection must end, after `events`.
    pub dropped: Option<Vec<u64>>,
}

impl DeliveryOrder {
    /// Restore stored state. A held event at or below `through` was
    /// delivered before the relay stopped, and is discarded.
    pub fn hydrate(
        through: Option<u64>,
        pending: Vec<ChangeEvent>,
        expected: u64,
        deadline: Option<u64>,
    ) -> Self {
        let Some(through) = through else {
            return Self::default();
        };
        Self {
            through: Some(through),
            pending: pending
                .into_iter()
                .filter(|e| e.seq > through)
                .map(|e| (e.seq, e))
                .collect(),
            expected,
            deadline,
        }
    }

    pub fn through(&self) -> Option<u64> {
        self.through
    }

    pub fn is_ordered(&self) -> bool {
        self.through.is_some()
    }

    pub fn deadline(&self) -> Option<u64> {
        self.deadline
    }

    pub fn expected(&self) -> u64 {
        self.expected
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Start ordered delivery just before `first`, the lowest number of
    /// the first batch. The caller ends every client connection.
    pub fn start(&mut self, first: u64) {
        if self.through.is_none() {
            self.through = Some(first.saturating_sub(1));
        }
    }

    /// Back to unordered delivery (the read rules changed or the relay was
    /// disabled). Returns the held numbers, now dropped.
    pub fn stop(&mut self) -> Vec<u64> {
        self.through = None;
        self.expected = 0;
        self.deadline = None;
        std::mem::take(&mut self.pending).into_keys().collect()
    }

    /// A server reports that every number up to `head` exists: it dropped
    /// some of them before they reached the relay (a full queue, or a
    /// batch that failed). The numbers above `through` that do not arrive
    /// within the grace end every client connection. Returns true when
    /// [`DeliveryOrder::expected`] rose: store it.
    pub fn expect(&mut self, head: u64) -> bool {
        if self.through.is_none() || head <= self.expected {
            return false;
        }
        self.expected = head;
        true
    }

    /// Drop the held events and move `through` past them and past
    /// `expected`. Returns the dropped numbers. The caller ends every client
    /// connection when there are any.
    pub fn drop_held(&mut self) -> Vec<u64> {
        let held: Vec<u64> = std::mem::take(&mut self.pending).into_keys().collect();
        if let Some(through) = self.through.as_mut() {
            *through = held
                .iter()
                .copied()
                .fold((*through).max(self.expected), u64::max);
        }
        self.deadline = None;
        held
    }

    pub fn admit(&mut self, event: ChangeEvent) -> Admitted {
        let Some(through) = self.through else {
            return Admitted::Unordered;
        };
        if event.seq <= through || self.pending.contains_key(&event.seq) {
            return Admitted::Ignored;
        }
        self.pending.insert(event.seq, event);
        Admitted::Held
    }

    /// Take the held events that follow `through` without a gap. A gap
    /// gets [`GAP_GRACE_MS`] from when it became the first one; after
    /// that, or past [`PENDING_CAPACITY`], the held events are dropped
    /// and `through` moves past them and past `expected`. A missing event
    /// that arrives after the grace but before this call is delivered.
    pub fn release(&mut self, now_ms: u64) -> Released {
        let Some(mut through) = self.through else {
            return Released::default();
        };
        let mut events = Vec::new();
        while let Some(entry) = self.pending.first_entry() {
            if *entry.key() != through + 1 {
                break;
            }
            events.push(entry.remove());
            through += 1;
        }
        let mut dropped = None;
        if self.pending.is_empty() && self.expected <= through {
            self.deadline = None;
        } else {
            // A gap that just became the first one gets a full grace.
            if !events.is_empty() || self.deadline.is_none() {
                self.deadline = Some(now_ms + GAP_GRACE_MS);
            }
            let expired = self.deadline.is_some_and(|d| now_ms >= d);
            if expired || self.pending.len() > PENDING_CAPACITY {
                let held = std::mem::take(&mut self.pending);
                let last_held = held.keys().next_back().copied().unwrap_or(0);
                through = last_held.max(self.expected);
                dropped = Some(held.into_keys().collect());
                self.deadline = None;
            }
        }
        self.through = Some(through);
        Released { events, dropped }
    }
}

/// Whether a push from run `pushed` comes from a server that a later one
/// replaced: the DO accepted a push from a higher run (`current`). A push
/// without a run (from a server that takes none) is never refused here.
pub fn run_is_replaced(pushed: Option<u64>, current: Option<u64>) -> bool {
    matches!((pushed, current), (Some(pushed), Some(current)) if pushed < current)
}

/// Storage key for an event held behind a missing number.
pub fn pending_key(seq: u64) -> String {
    format!("p:{seq:020}")
}

pub fn parse_pending_key(key: &str) -> Option<u64> {
    key.strip_prefix("p:")?.parse().ok()
}

/// Storage key for a ring event — zero-padded so lexicographic order
/// equals numeric order for prefix listing.
pub fn event_key(seq: u64) -> String {
    format!("e:{seq:020}")
}

pub fn parse_event_key(key: &str) -> Option<u64> {
    key.strip_prefix("e:")?.parse().ok()
}

// ---------------------------------------------------------------------------
// Origin cluster ring
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct ClusterRing {
    frames: std::collections::VecDeque<RelayFrame>,
}

impl ClusterRing {
    pub fn hydrate(frames: Vec<RelayFrame>) -> Self {
        let mut frames = frames;
        frames.sort_by_key(|f| f.relay_seq);
        let mut ring = Self {
            frames: frames.into(),
        };
        while ring.frames.len() > CLUSTER_RING_CAPACITY {
            ring.frames.pop_front();
        }
        ring
    }

    pub fn push(&mut self, envelope: Envelope, message_id: String) -> (RelayFrame, bool, Vec<u64>) {
        if !message_id.is_empty() {
            if let Some(existing) = self
                .frames
                .iter()
                .find(|frame| frame.message_id == message_id)
            {
                return (existing.clone(), false, Vec::new());
            }
        }
        let relay_seq = self.latest_seq().saturating_add(1);
        let frame = RelayFrame {
            relay_seq,
            message_id,
            envelope,
        };
        self.frames.push_back(frame.clone());
        let mut evicted = Vec::new();
        while self.frames.len() > CLUSTER_RING_CAPACITY {
            if let Some(old) = self.frames.pop_front() {
                evicted.push(old.relay_seq);
            }
        }
        (frame, true, evicted)
    }

    /// Replace each frame that carries row data with one that names the row,
    /// and return the changed frames. A server reads the row from the shared
    /// database.
    pub fn drop_row_data(&mut self) -> Vec<RelayFrame> {
        let mut changed = Vec::new();
        for frame in &mut self.frames {
            if !matches!(frame.envelope.kind.as_str(), "change" | "crdt") {
                continue;
            }
            if let Some(notice) = frame.envelope.notice() {
                frame.envelope = notice;
                changed.push(frame.clone());
            }
        }
        changed
    }

    pub fn latest_seq(&self) -> u64 {
        self.frames.back().map(|f| f.relay_seq).unwrap_or(0)
    }

    pub fn oldest_seq(&self) -> u64 {
        self.frames.front().map(|f| f.relay_seq).unwrap_or(0)
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn since(&self, since: u64) -> Option<Vec<&RelayFrame>> {
        if self.frames.is_empty() {
            return Some(Vec::new());
        }
        if since.saturating_add(1) < self.oldest_seq() {
            return None;
        }
        Some(
            self.frames
                .iter()
                .filter(|frame| frame.relay_seq > since)
                .collect(),
        )
    }
}

pub fn cluster_event_key(seq: u64) -> String {
    format!("ce:{seq:020}")
}

pub fn parse_cluster_event_key(key: &str) -> Option<u64> {
    key.strip_prefix("ce:")?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims(user: Option<&str>, iat_ms: u64) -> pylon_auth::relay_blob::RelayAuthClaims {
        let auth = user.map_or_else(AuthContext::anonymous, |u| {
            AuthContext::authenticated(u.into())
        });
        pylon_auth::relay_blob::RelayAuthClaims::from_auth("app", &auth, iat_ms, u64::MAX)
    }

    #[test]
    fn ended_access_refuses_older_blobs_of_that_user_only() {
        let mut ended = EndedAccess::default();
        let users = vec!["u1".to_string()];
        assert_eq!(
            ended.record(&users, 5_000, 6_000),
            vec![("u1".to_string(), 5_000)]
        );
        assert!(ended.refuses(&claims(Some("u1"), 4_999)));
        assert!(ended.refuses(&claims(Some("u1"), 5_000)));
        assert!(!ended.refuses(&claims(Some("u1"), 5_001)));
        assert!(!ended.refuses(&claims(Some("u2"), 1)));
        assert!(!ended.refuses(&claims(None, 1)));
        // A message that arrives late does not move the moment back.
        assert!(ended.record(&users, 4_000, 7_000).is_empty());
        assert!(ended.refuses(&claims(Some("u1"), 4_500)));
        // The state survives a restart.
        let ended = EndedAccess::hydrate(vec![("u1".into(), 5_000)]);
        assert!(ended.refuses(&claims(Some("u1"), 5_000)));
    }

    #[test]
    fn held_events_are_dropped_with_their_numbers() {
        let event = |seq| ChangeEvent {
            seq,
            entity: "Todo".into(),
            row_id: "t1".into(),
            kind: ChangeKind::Insert,
            data: Some(serde_json::json!({ "id": "t1" })),
            prev_data: None,
            timestamp: String::new(),
        };
        let mut order = DeliveryOrder::default();
        assert!(order.drop_held().is_empty());
        assert_eq!(order.through(), None);
        order.start(5);
        order.admit(event(7));
        order.release(0);
        assert_eq!(order.drop_held(), vec![7]);
        assert_eq!((order.through(), order.deadline()), (Some(7), None));
        assert_eq!(order.admit(event(6)), Admitted::Ignored);
        assert_eq!(order.admit(event(8)), Admitted::Held);
    }

    #[test]
    fn cluster_frames_lose_their_row_data_and_keep_their_place() {
        let change = ChangeEvent {
            seq: 9,
            entity: "Todo".into(),
            row_id: "t1".into(),
            kind: ChangeKind::Insert,
            data: Some(serde_json::json!({ "title": "private" })),
            prev_data: None,
            timestamp: String::new(),
        };
        let mut ring = ClusterRing::default();
        ring.push(Envelope::change("a", &change), "m1".into());
        ring.push(Envelope::crdt("a", "Todo", "t1", b"private"), "m2".into());
        ring.push(Envelope::session_changed("a", "u1", None), "m3".into());
        assert_eq!(ring.drop_row_data().len(), 2);
        assert!(ring.drop_row_data().is_empty());
        let frames = ring.since(0).unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0].envelope.as_change_notice().unwrap().seq, 9);
        assert!(frames[1].envelope.as_crdt_notice().is_some());
    }

    #[test]
    fn an_end_from_a_fast_clock_counts_as_now() {
        let mut ended = EndedAccess::default();
        ended.record(&["u1".to_string()], 90_000, 10_000);
        assert!(!ended.refuses(&claims(Some("u1"), 10_001)));
    }

    #[test]
    fn old_ends_are_pruned() {
        let mut ended = EndedAccess::default();
        ended.record(&["old".to_string()], 1_000, 1_000);
        ended.record(&["new".to_string()], 2_000, 2_000);
        assert_eq!(ended.prune(1_500 + ENDED_RETENTION_MS), vec!["old"]);
        assert!(!ended.refuses(&claims(Some("old"), 1)));
        assert!(ended.refuses(&claims(Some("new"), 1)));
    }

    fn field(name: &str) -> pylon_kernel::ManifestField {
        pylon_kernel::ManifestField {
            name: name.into(),
            field_type: "string".into(),
            ..Default::default()
        }
    }

    /// A read rule the relay cannot evaluate as the machine does is
    /// refused, so the DO delivers nothing for that app.
    #[test]
    fn a_manifest_the_relay_cannot_filter_is_refused() {
        let mut owner = field("ownerId");
        owner.server_only = true;
        owner.encrypted = true;
        let manifest = AppManifest {
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Note".into(),
                fields: vec![field("title"), owner],
                ..Default::default()
            }],
            policies: vec![pylon_kernel::ManifestPolicy {
                name: "not-mine".into(),
                entity: Some("Note".into()),
                allow_read: Some("data.ownerId != auth.userId".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let payload = serde_json::json!({ "manifest": manifest }).to_string();
        let err = RelayFilter::from_manifest_payload(&payload)
            .err()
            .expect("refused");
        assert!(err.contains("Note.ownerId"), "{err}");
    }

    fn manifest_payload() -> String {
        let mut owner = field("ownerId");
        owner.server_only = true;
        let mut blob = field("blob");
        blob.sync_omit = true;
        let manifest = AppManifest {
            manifest_version: 1,
            name: "relaytest".into(),
            version: "0".into(),
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Note".into(),
                fields: vec![field("title"), owner, blob],
                ..Default::default()
            }],
            policies: vec![pylon_kernel::ManifestPolicy {
                name: "own-notes".into(),
                entity: Some("Note".into()),
                allow_read: Some("auth.userId != null && data.ownerId == auth.userId".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        serde_json::json!({ "manifest": manifest }).to_string()
    }

    #[test]
    fn cluster_ring_assigns_sequence_and_replays() {
        let mut ring = ClusterRing::default();
        let (a, inserted, evicted) = ring.push(
            Envelope::presence("machine-a", serde_json::json!({"room":"r1"})),
            "message-a".into(),
        );
        let (b, _, _) = ring.push(
            Envelope::presence("machine-b", serde_json::json!({"room":"r1"})),
            "message-b".into(),
        );
        assert!(inserted);
        assert!(evicted.is_empty());
        assert_eq!(a.relay_seq, 1);
        assert_eq!(b.relay_seq, 2);
        let replay = ring.since(1).unwrap();
        assert_eq!(replay.len(), 1);
        assert_eq!(replay[0].envelope.instance_id, "machine-b");
        let (duplicate, inserted, _) = ring.push(
            Envelope::presence("machine-a", serde_json::json!({"room":"changed"})),
            "message-a".into(),
        );
        assert!(!inserted);
        assert_eq!(duplicate.relay_seq, a.relay_seq);
    }

    fn note_event(
        kind: ChangeKind,
        data: serde_json::Value,
        prev: Option<serde_json::Value>,
    ) -> ChangeEvent {
        ChangeEvent {
            seq: 10,
            entity: "Note".into(),
            row_id: "n1".into(),
            kind,
            data: Some(data),
            prev_data: prev,
            timestamp: "2026-01-01T00:00:00Z".into(),
        }
    }

    fn user(id: &str) -> AuthContext {
        AuthContext::authenticated(id.into())
    }

    #[test]
    fn owner_receives_projected_frame_stranger_receives_nothing() {
        let filter = RelayFilter::from_manifest_payload(&manifest_payload()).unwrap();
        let ev = note_event(
            ChangeKind::Insert,
            serde_json::json!({"title": "hi", "ownerId": "u1", "blob": "big"}),
            None,
        );
        let frame = filter
            .wire_json_for(&user("u1"), &ev)
            .expect("owner sees frame");
        let parsed: serde_json::Value = serde_json::from_str(&frame).unwrap();
        // Policy evaluated on the RAW row (ownerId is serverOnly), but
        // the wire frame is projected: serverOnly + syncOmit stripped.
        assert_eq!(parsed["data"]["title"], "hi");
        assert!(parsed["data"].get("ownerId").is_none(), "serverOnly leaked");
        assert!(parsed["data"].get("blob").is_none(), "syncOmit leaked");
        assert!(parsed.get("prev_data").is_none());

        assert!(filter.wire_json_for(&user("u2"), &ev).is_none());
        assert!(filter
            .wire_json_for(&AuthContext::anonymous(), &ev)
            .is_none());
    }

    #[test]
    fn unscoped_admin_bypasses_scoped_admin_does_not() {
        let filter = RelayFilter::from_manifest_payload(&manifest_payload()).unwrap();
        let ev = note_event(
            ChangeKind::Insert,
            serde_json::json!({"title": "hi", "ownerId": "u1"}),
            None,
        );
        let mut admin = AuthContext::anonymous();
        admin.is_admin = true;
        assert!(filter.wire_json_for(&admin, &ev).is_some());
        // Admin with an active tenant is scoped like a member on reads
        // (mirrors PolicyEngine::check_entity + is_unscoped_admin).
        admin.tenant_id = Some("org1".into());
        assert!(filter.wire_json_for(&admin, &ev).is_none());
    }

    #[test]
    fn ownership_transfer_synthesizes_projected_tombstone() {
        let filter = RelayFilter::from_manifest_payload(&manifest_payload()).unwrap();
        let ev = note_event(
            ChangeKind::Update,
            serde_json::json!({"title": "hi", "ownerId": "u2"}),
            Some(serde_json::json!({"title": "hi", "ownerId": "u1", "blob": "big"})),
        );
        // Old owner: post denied, pre allowed → Delete at same seq.
        let frame = filter.wire_json_for(&user("u1"), &ev).expect("tombstone");
        let parsed: serde_json::Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(parsed["kind"], "delete");
        assert_eq!(parsed["seq"], 10);
        assert!(
            parsed["data"].get("ownerId").is_none(),
            "tombstone leaked serverOnly"
        );
        // New owner sees the update; a stranger sees nothing.
        let update = filter.wire_json_for(&user("u2"), &ev).unwrap();
        assert!(update.contains("\"kind\":\"update\""));
        assert!(filter.wire_json_for(&user("u3"), &ev).is_none());
    }

    /// Parity with the machine's WS hub: a `sync: false` entity is never
    /// sent, not even to an unscoped admin.
    #[test]
    fn sync_false_entity_is_never_sent() {
        let manifest = AppManifest {
            manifest_version: 1,
            name: "t".into(),
            version: "0".into(),
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Catalog".into(),
                fields: vec![field("x")],
                sync: false,
                ..Default::default()
            }],
            policies: vec![pylon_kernel::ManifestPolicy {
                name: "open".into(),
                entity: Some("Catalog".into()),
                allow_read: Some("true".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let payload = serde_json::json!({ "manifest": manifest }).to_string();
        let filter = RelayFilter::from_manifest_payload(&payload).unwrap();
        let ev = ChangeEvent {
            seq: 1,
            entity: "Catalog".into(),
            row_id: "c1".into(),
            kind: ChangeKind::Insert,
            data: Some(serde_json::json!({"x": "y"})),
            prev_data: None,
            timestamp: "t".into(),
        };
        let mut admin = AuthContext::anonymous();
        admin.is_admin = true;
        assert!(filter.wire_json_for(&admin, &ev).is_none());
        assert!(filter.wire_json_for(&user("u1"), &ev).is_none());
    }

    #[test]
    fn no_policy_means_default_deny() {
        // Entity without a policy: PolicyEngine default-denies, so the
        // relay ships nothing — same as the machine's WS hub.
        let manifest = AppManifest {
            manifest_version: 1,
            name: "t".into(),
            version: "0".into(),
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Bare".into(),
                fields: vec![field("x")],
                ..Default::default()
            }],
            ..Default::default()
        };
        let payload = serde_json::json!({ "manifest": manifest }).to_string();
        let filter = RelayFilter::from_manifest_payload(&payload).unwrap();
        let ev = ChangeEvent {
            seq: 1,
            entity: "Bare".into(),
            row_id: "b1".into(),
            kind: ChangeKind::Insert,
            data: Some(serde_json::json!({"x": "y"})),
            prev_data: None,
            timestamp: "t".into(),
        };
        assert!(filter.wire_json_for(&user("u1"), &ev).is_none());
    }

    #[test]
    fn ring_dedups_evicts_and_serves_since() {
        let mut ring = EventRing::default();
        for seq in 1..=5u64 {
            let mut ev = note_event(ChangeKind::Insert, serde_json::json!({}), None);
            ev.seq = seq;
            assert!(ring.push(ev).is_some());
        }
        // Duplicate / stale seqs are rejected (machine retry re-push).
        let mut dup = note_event(ChangeKind::Insert, serde_json::json!({}), None);
        dup.seq = 5;
        assert!(ring.push(dup).is_none());
        assert_eq!(ring.latest_seq(), 5);

        let tail: Vec<u64> = ring.since(3).unwrap().iter().map(|e| e.seq).collect();
        assert_eq!(tail, vec![4, 5]);
        assert!(ring.since(5).unwrap().is_empty());
        // since=0 with oldest=1 is coverable (client has nothing, ring
        // has everything from seq 1).
        assert_eq!(ring.since(0).unwrap().len(), 5);
    }

    #[test]
    fn interleaved_cluster_seqs_are_kept_in_order() {
        // Cluster mode: machine B's batch (seq 6) can land before
        // machine A's 4,5. An old `seq <= latest` reject would drop
        // them; membership-dedup + sorted insert keeps everything.
        let mut ring = EventRing::default();
        for seq in [1u64, 2, 3, 6, 4, 5] {
            let mut ev = note_event(ChangeKind::Insert, serde_json::json!({}), None);
            ev.seq = seq;
            assert!(ring.push(ev).is_some(), "seq {seq} must be accepted");
        }
        let all: Vec<u64> = ring.since(0).unwrap().iter().map(|e| e.seq).collect();
        assert_eq!(all, vec![1, 2, 3, 4, 5, 6], "kept and re-sorted");
        // A later re-push of an already-held seq is still a dup.
        let mut dup = note_event(ChangeKind::Insert, serde_json::json!({}), None);
        dup.seq = 4;
        assert!(ring.push(dup).is_none());
        // since past the middle returns only the strictly-greater tail.
        assert_eq!(
            ring.since(4)
                .unwrap()
                .iter()
                .map(|e| e.seq)
                .collect::<Vec<_>>(),
            vec![5, 6]
        );
    }

    #[test]
    fn ring_reports_uncoverable_cursor() {
        let mut ring = EventRing::default();
        for seq in 100..=110u64 {
            let mut ev = note_event(ChangeKind::Insert, serde_json::json!({}), None);
            ev.seq = seq;
            ring.push(ev);
        }
        assert!(ring.since(50).is_none(), "gap below the ring tail");
        assert!(ring.since(99).is_some(), "client at oldest-1 is covered");
    }

    #[test]
    fn ring_capacity_evicts_and_reports_keys() {
        let mut ring = EventRing::default();
        let mut evicted_total = 0;
        for seq in 1..=(RING_CAPACITY as u64 + 10) {
            let mut ev = note_event(ChangeKind::Insert, serde_json::json!({}), None);
            ev.seq = seq;
            evicted_total += ring.push(ev).unwrap().len();
        }
        assert_eq!(ring.len(), RING_CAPACITY);
        assert_eq!(evicted_total, 10);
        assert_eq!(ring.oldest_seq(), 11);
    }

    fn numbered(seq: u64) -> ChangeEvent {
        let mut ev = note_event(ChangeKind::Insert, serde_json::json!({}), None);
        ev.seq = seq;
        ev
    }

    fn seqs(events: &[ChangeEvent]) -> Vec<u64> {
        events.iter().map(|e| e.seq).collect()
    }

    /// Admit `events`, then release at `now`.
    fn push(order: &mut DeliveryOrder, events: &[u64], now: u64) -> Released {
        for &seq in events {
            order.admit(numbered(seq));
        }
        order.release(now)
    }

    #[test]
    fn two_servers_interleaved_are_delivered_in_number_order() {
        let mut order = DeliveryOrder::default();
        order.start(1);
        assert_eq!(seqs(&push(&mut order, &[1], 0).events), vec![1]);
        let held = push(&mut order, &[3], 0);
        assert!(held.events.is_empty() && held.dropped.is_none());
        assert_eq!(seqs(&push(&mut order, &[2], 10).events), vec![2, 3]);
        assert_eq!(seqs(&push(&mut order, &[4], 20).events), vec![4]);
        assert_eq!(order.through(), Some(4));
        assert_eq!(order.deadline(), None);
    }

    #[test]
    fn without_a_start_events_go_out_as_they_arrive() {
        let mut order = DeliveryOrder::default();
        assert_eq!(order.admit(numbered(3)), Admitted::Unordered);
        assert!(order.release(0).events.is_empty());
        assert!(!order.is_ordered());
    }

    #[test]
    fn the_first_batch_starts_the_order_below_its_lowest_number() {
        let mut order = DeliveryOrder::default();
        order.start(12);
        assert_eq!(order.through(), Some(11));
        // A later start does not move it.
        order.start(40);
        assert_eq!(order.through(), Some(11));
        // An event below the start committed before it: not delivered.
        assert_eq!(order.admit(numbered(11)), Admitted::Ignored);
        assert_eq!(seqs(&push(&mut order, &[12], 0).events), vec![12]);
    }

    #[test]
    fn duplicates_and_delivered_numbers_are_ignored() {
        let mut order = DeliveryOrder::default();
        order.start(1);
        push(&mut order, &[1, 2], 0);
        assert_eq!(order.admit(numbered(2)), Admitted::Ignored);
        assert_eq!(order.admit(numbered(5)), Admitted::Held);
        assert_eq!(order.admit(numbered(5)), Admitted::Ignored);
    }

    #[test]
    fn a_missing_number_holds_later_events_until_the_grace_ends() {
        let mut order = DeliveryOrder::default();
        order.start(10);
        push(&mut order, &[10], 0);
        let held = push(&mut order, &[12], 100);
        assert!(held.events.is_empty());
        assert_eq!(order.deadline(), Some(100 + GAP_GRACE_MS));
        // Still inside the grace: nothing goes out, the deadline stays.
        let r = push(&mut order, &[13], 100 + GAP_GRACE_MS - 1);
        assert!(r.events.is_empty() && r.dropped.is_none());
        assert_eq!(order.deadline(), Some(100 + GAP_GRACE_MS));
        // Expired: 12 and 13 are never delivered; the connections end.
        let r = order.release(100 + GAP_GRACE_MS);
        assert!(r.events.is_empty());
        assert_eq!(r.dropped, Some(vec![12, 13]));
        assert_eq!(order.through(), Some(13));
        assert_eq!(order.deadline(), None);
        // The missing 11 arriving late is not delivered.
        assert_eq!(order.admit(numbered(11)), Admitted::Ignored);
        assert_eq!(seqs(&push(&mut order, &[14], 2_000).events), vec![14]);
    }

    #[test]
    fn each_new_gap_gets_a_full_grace() {
        let mut order = DeliveryOrder::default();
        order.start(1);
        push(&mut order, &[1, 3, 5], 0);
        assert_eq!(order.deadline(), Some(GAP_GRACE_MS));
        // 2 arrives just before the deadline: 3 goes out, and the gap at
        // 4 starts its own grace.
        let r = push(&mut order, &[2], GAP_GRACE_MS - 1);
        assert_eq!(seqs(&r.events), vec![2, 3]);
        assert!(r.dropped.is_none());
        assert_eq!(order.deadline(), Some(2 * GAP_GRACE_MS - 1));
    }

    #[test]
    fn too_many_held_events_end_the_connections_at_once() {
        let mut order = DeliveryOrder::default();
        order.start(1);
        let held: Vec<u64> = (3..=PENDING_CAPACITY as u64 + 2).collect();
        assert!(push(&mut order, &held, 0).dropped.is_none());
        let r = push(&mut order, &[PENDING_CAPACITY as u64 + 3], 0);
        assert_eq!(r.dropped.map(|d| d.len()), Some(PENDING_CAPACITY + 1));
        assert_eq!(order.through(), Some(PENDING_CAPACITY as u64 + 3));
    }

    #[test]
    fn stopping_drops_the_held_events_and_the_order() {
        let mut order = DeliveryOrder::default();
        order.start(1);
        push(&mut order, &[3, 4], 0);
        assert_eq!(order.stop(), vec![3, 4]);
        assert!(!order.is_ordered());
        assert_eq!(order.deadline(), None);
        assert_eq!(order.admit(numbered(2)), Admitted::Unordered);
    }

    /// Held events survive a restart; the restored order delivers them
    /// once the missing number arrives.
    #[test]
    fn held_events_survive_a_restart() {
        let mut order = DeliveryOrder::hydrate(Some(10), vec![numbered(12), numbered(9)], 0, None);
        assert_eq!(order.pending_len(), 1, "9 is at or below through");
        assert_eq!(seqs(&push(&mut order, &[11], 0).events), vec![11, 12]);
        let unordered = DeliveryOrder::hydrate(None, vec![numbered(12)], 20, Some(5));
        assert_eq!(unordered.pending_len(), 0);
        assert_eq!(unordered.expected(), 0);
        assert_eq!(unordered.deadline(), None);
    }

    /// A restart keeps the gap's deadline: the grace does not start again.
    #[test]
    fn a_restart_keeps_the_gap_deadline() {
        let mut order = DeliveryOrder::default();
        order.start(1);
        push(&mut order, &[1, 3], 100);
        let deadline = order.deadline().expect("a gap at 2");
        let mut restored = DeliveryOrder::hydrate(
            order.through(),
            vec![numbered(3)],
            order.expected(),
            Some(deadline),
        );
        let out = restored.release(deadline);
        assert_eq!(out.dropped, Some(vec![3]));
        assert_eq!(restored.through(), Some(3));
    }

    /// A server reports numbers it dropped. With no later event to show
    /// the gap, they still end the connections after the grace.
    #[test]
    fn a_reported_head_with_no_later_event_ends_the_connections() {
        let mut order = DeliveryOrder::default();
        order.start(1);
        push(&mut order, &[1, 2], 0);
        assert!(order.expect(5));
        let out = order.release(10);
        assert!(out.events.is_empty());
        assert_eq!(out.dropped, None);
        assert_eq!(order.deadline(), Some(10 + GAP_GRACE_MS));
        let out = order.release(10 + GAP_GRACE_MS);
        assert_eq!(out.dropped, Some(vec![]));
        assert_eq!(order.through(), Some(5));
        assert_eq!(order.deadline(), None);
    }

    /// The reported numbers arrive within the grace: nothing is dropped.
    #[test]
    fn reported_numbers_that_arrive_in_time_are_delivered() {
        let mut order = DeliveryOrder::default();
        order.start(1);
        push(&mut order, &[1], 0);
        assert!(order.expect(3));
        assert!(order.release(0).dropped.is_none());
        let out = push(&mut order, &[2, 3], 50);
        assert_eq!(seqs(&out.events), vec![2, 3]);
        assert_eq!(out.dropped, None);
        assert_eq!(order.deadline(), None);
        // A head at or below `through` is not a gap.
        assert!(!order.expect(2));
        assert!(order.release(60).dropped.is_none());
        assert_eq!(order.deadline(), None);
    }

    /// Without an order, a head is ignored; stopping clears it.
    #[test]
    fn a_head_needs_an_order() {
        let mut order = DeliveryOrder::default();
        assert!(!order.expect(9));
        assert_eq!(order.expected(), 0);
        order.start(1);
        push(&mut order, &[1], 0);
        assert!(order.expect(9));
        order.stop();
        assert_eq!(order.expected(), 0);
    }

    #[test]
    fn a_lower_run_is_replaced() {
        assert!(run_is_replaced(Some(1), Some(2)));
        assert!(!run_is_replaced(Some(2), Some(2)));
        assert!(!run_is_replaced(Some(3), Some(2)));
        assert!(!run_is_replaced(None, Some(2)), "a server without runs");
        assert!(!run_is_replaced(Some(1), None), "no run accepted yet");
    }

    #[test]
    fn a_ring_past_capacity_reports_what_it_left_out() {
        let events: Vec<_> = (1..=(RING_CAPACITY as u64 + 2)).map(numbered).collect();
        let (ring, trimmed) = EventRing::hydrate(events, 0);
        assert_eq!(ring.len(), RING_CAPACITY);
        assert_eq!(trimmed, vec![1, 2]);
    }

    #[test]
    fn pending_key_round_trips() {
        assert!(pending_key(2) < pending_key(10));
        assert_eq!(parse_pending_key(&pending_key(42)), Some(42));
        assert_eq!(parse_pending_key(&event_key(42)), None);
    }

    /// After a reset the ring serves cursors from its new floor, even one
    /// below the old floor.
    #[test]
    fn a_reset_ring_serves_cursors_from_the_new_floor() {
        let mut ring = EventRing::default();
        for seq in [3, 4, 5] {
            ring.push(numbered(seq));
        }
        ring.clear();
        assert_eq!(ring.reset(2), Vec::<u64>::new());
        assert_eq!(ring.floor(), 2);
        ring.push(numbered(3));
        let replayed: Vec<u64> = ring.since(2).unwrap().iter().map(|e| e.seq).collect();
        assert_eq!(replayed, vec![3]);
        assert!(ring.since(1).is_none());
    }

    #[test]
    fn event_key_orders_lexicographically() {
        assert!(event_key(2) < event_key(10));
        assert_eq!(parse_event_key(&event_key(42)), Some(42));
    }

    /// A cleared ring cannot serve a cursor older than what it dropped,
    /// and does not take those events back.
    #[test]
    fn a_cleared_ring_sends_older_cursors_to_the_server() {
        let ev = |seq: u64| {
            let mut ev = note_event(ChangeKind::Insert, serde_json::json!({}), None);
            ev.seq = seq;
            ev
        };
        let mut ring = EventRing::default();
        for seq in [3, 4, 5] {
            ring.push(ev(seq));
        }
        assert_eq!(ring.clear(), vec![3, 4, 5]);
        assert_eq!(ring.floor(), 5);
        assert!(ring.since(2).is_none(), "events 3-5 were dropped");
        assert!(ring.since(4).is_none(), "event 5 was dropped");
        assert_eq!(ring.since(5).map(|v| v.len()), Some(0));
        // A delayed event below the floor is still taken for live delivery,
        // and does not make the ring look as if it covers the seqs after it.
        assert!(ring.push(ev(8)).is_some());
        assert!(ring.since(5).is_none(), "6 and 7 are missing");
        assert!(ring.push(ev(4)).is_some());
        assert!(ring.since(5).is_none(), "a late 4 does not cover 6 and 7");
        assert!(ring.push(ev(7)).is_some());
        assert!(ring.push(ev(6)).is_some());
        assert_eq!(ring.since(5).unwrap()[0].seq, 6);

        // The floor survives a restart.
        let (ring, trimmed) = EventRing::hydrate(vec![ev(4), ev(6)], 5);
        assert!(trimmed.is_empty());
        assert!(ring.since(4).is_none());
        assert_eq!(ring.since(5).unwrap().len(), 1);
    }
}
