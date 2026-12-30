use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// The first frame on every live sync connection (server WebSocket, SSE
/// stream, relay socket). It is sent once the connection is registered
/// for change fan-out, before any change: every change committed after a
/// client sees it reaches that connection, so a pull started then misses
/// nothing.
pub const SYNC_READY_FRAME: &str = r#"{"type":"sync-ready"}"#;

/// [`SYNC_READY_FRAME`] for a connection whose changes arrive in number
/// order, each before any higher number, with none skipped: a change the
/// server cannot deliver ends the connection (WebSocket close 4410, or
/// the end of an SSE stream). The server's WebSocket and SSE connections
/// send this one.
pub const SYNC_READY_ORDERED_FRAME: &str = r#"{"type":"sync-ready","ordered":1}"#;

// ---------------------------------------------------------------------------
// Change events — the append-only log entries
// ---------------------------------------------------------------------------

/// A change event in the sync log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeEvent {
    /// Monotonically increasing sequence number.
    pub seq: u64,
    /// The entity that was changed.
    pub entity: String,
    /// The row ID that was changed.
    pub row_id: String,
    /// The type of change.
    pub kind: ChangeKind,
    /// The data after the change (None for deletes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    /// Pre-update row snapshot for `Update` events whose visibility
    /// transitions across the read-policy boundary (e.g.
    /// `allowRead: "auth.userId == data.userId"` + an ownership
    /// change).
    ///
    /// Invariant: when set on an Update, the broadcast filter runs a
    /// two-stage check per subscriber — first against `data` (post),
    /// then against `prev_data` (pre) if the post check denied. A
    /// subscriber whose policy allowed them to see the row PRE-update
    /// but denies them POST-update receives a synthesized Delete at
    /// this seq instead of being silently dropped — closing the
    /// stale-row ghost where a row that "moved away" from a viewer
    /// stayed in their local replica indefinitely.
    ///
    /// Default `None` — `Insert` and `Delete` events don't need it,
    /// and `Update` events that don't change visibility don't need
    /// to ship the extra bytes either.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_data: Option<serde_json::Value>,
    /// Timestamp of the change.
    pub timestamp: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    Insert,
    Update,
    Delete,
}

impl ChangeRecord {
    /// An unnumbered event for this change, with no timestamp. The write
    /// transaction that logs it sets both (see [`ChangeLog::prepare`]).
    pub fn into_event(self, entity: &str, row_id: &str) -> ChangeEvent {
        let kind = self.kind();
        let (data, prev_data) = self.into_parts();
        ChangeEvent {
            seq: 0,
            entity: entity.to_string(),
            row_id: row_id.to_string(),
            kind,
            data,
            prev_data,
            timestamp: String::new(),
        }
    }
}

impl ChangeKind {
    /// The lowercase name stored in the change-log `kind` column.
    pub fn as_str(&self) -> &'static str {
        match self {
            ChangeKind::Insert => "insert",
            ChangeKind::Update => "update",
            ChangeKind::Delete => "delete",
        }
    }
}

/// Typed, shape-correct change record. Use `ChangeLog::record` instead
/// of `ChangeLog::append` whenever possible — the typed variants make
/// invariants checkable at the call site:
///
/// - `Insert { row }` requires the full post-insert row (not the
///   caller's partial input). The change-event broadcast filter relies
///   on per-row policy evaluation, and a partial row trips false denies.
/// - `Update { row }` requires the full post-update row. Same reason.
/// - `Delete { snapshot }` requires the pre-delete row (or explicit
///   `None` for cases where the snapshot was unrecoverable — e.g. the
///   row was already gone, or this is a tenant-scoped purge). The WS
///   broadcast filter needs the snapshot to authorize delivery to
///   subscribers whose policy depends on row data.
#[derive(Debug, Clone)]
pub enum ChangeRecord {
    Insert {
        row: serde_json::Value,
    },
    Update {
        row: serde_json::Value,
        /// Pre-update row snapshot. Drives the dual-check on the WS
        /// broadcast and pull filter — see `ChangeEvent::prev_data`.
        /// `None` is permitted but means subscribers whose visibility
        /// was revoked by this update won't get a tombstone and may
        /// keep a stale local row until the next reconcile.
        prev: Option<serde_json::Value>,
    },
    Delete {
        /// The pre-delete row snapshot. `None` is permitted but
        /// documented at every call site that uses it — without the
        /// snapshot, row-scoped read policies fall back to entity-level
        /// only and a private row's deletion may leak to clients that
        /// shouldn't have seen the row in the first place.
        snapshot: Option<serde_json::Value>,
    },
}

impl ChangeRecord {
    pub fn kind(&self) -> ChangeKind {
        match self {
            ChangeRecord::Insert { .. } => ChangeKind::Insert,
            ChangeRecord::Update { .. } => ChangeKind::Update,
            ChangeRecord::Delete { .. } => ChangeKind::Delete,
        }
    }

    pub fn data(&self) -> Option<&serde_json::Value> {
        match self {
            ChangeRecord::Insert { row } | ChangeRecord::Update { row, .. } => Some(row),
            ChangeRecord::Delete { snapshot } => snapshot.as_ref(),
        }
    }

    pub fn into_parts(self) -> (Option<serde_json::Value>, Option<serde_json::Value>) {
        match self {
            ChangeRecord::Insert { row } => (Some(row), None),
            ChangeRecord::Update { row, prev } => (Some(row), prev),
            ChangeRecord::Delete { snapshot } => (snapshot, None),
        }
    }
}

// ---------------------------------------------------------------------------
// Sync cursor — tracks client position in the log
// ---------------------------------------------------------------------------

/// A sync cursor representing a client's position in the change log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncCursor {
    /// The last sequence number the client has seen.
    pub last_seq: u64,
}

impl SyncCursor {
    pub fn beginning() -> Self {
        Self { last_seq: 0 }
    }
}

// ---------------------------------------------------------------------------
// Pull response — what the server sends to a pulling client
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullResponse {
    /// Changes since the client's cursor.
    pub changes: Vec<ChangeEvent>,
    /// The new cursor position after these changes.
    pub cursor: SyncCursor,
    /// Whether there are more changes to pull.
    pub has_more: bool,
    /// Generation identifier for non-persistent in-memory change logs. Present
    /// only when sequence numbers reset across restarts; clients echo it back
    /// as `base_epoch` so stale watermarks from a prior server lifetime are
    /// rejected even if the new counter catches up to `base_seq`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_epoch: Option<String>,
}

/// Error returned by [`ChangeLog::pull`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullError {
    /// The caller's cursor has fallen off the back of the retention window.
    /// The client should do a full re-sync from entity-list state rather than
    /// trusting the delta stream — events between `cursor.last_seq` and
    /// `oldest_seq` were evicted and cannot be replayed.
    ResyncRequired { oldest_seq: u64, cursor: SyncCursor },
    /// The durable log could not be read past the cursor. Nothing was
    /// served beyond it; the client retries the same cursor.
    Store(StoreReadError),
}

/// Why a durable change-log read failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreReadError {
    /// The store did not answer (lock, query or connection failure).
    Unavailable,
    /// The store holds an event this server cannot read: a value no
    /// configured key decrypts, or a malformed row.
    Unreadable,
}

impl StoreReadError {
    /// The error code a sync endpoint answers with.
    pub fn code(self) -> &'static str {
        match self {
            Self::Unavailable => "SYNC_LOG_UNAVAILABLE",
            Self::Unreadable => "CHANGE_LOG_UNREADABLE",
        }
    }
}

// ---------------------------------------------------------------------------
// Push request — what a client sends to push changes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushRequest {
    /// The changes the client wants to push.
    pub changes: Vec<ClientChange>,
    /// Stable identifier for this client across reconnects. Lets the server
    /// correlate retries (even without op_id) and attach per-client
    /// diagnostics / rate limits. Clients that don't supply one get a
    /// synthesized `"anon"` bucket for those features. Legacy clients
    /// without this field keep working — the router ignores it when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// The user the client made these changes for. `Some(None)` (`null` on
    /// the wire) is an anonymous client; `None` is a client that does not
    /// say. The server applies nothing when the caller is another user.
    #[serde(
        default,
        deserialize_with = "present_or_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub expected_user: Option<Option<String>>,
}

/// Keep a `null` apart from a missing field.
fn present_or_null<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientChange {
    pub entity: String,
    pub row_id: String,
    pub kind: ChangeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    /// Client-minted idempotency key. The server remembers recently-seen
    /// op_ids and short-circuits replays with the previous result instead
    /// of re-applying the change. When absent, no dedup is performed (legacy
    /// clients stay functional but lose idempotency on retry).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op_id: Option<String>,
    /// Optional optimistic-concurrency sequence watermark. When supplied on
    /// `Update` or `Delete`, the server rejects the op with `CONFLICT` if
    /// `(entity, row_id)` was modified at any `seq > base_seq` (or if the
    /// change-log history between `base_seq` and the current sequence is no
    /// longer retained). When omitted, legacy last-write-wins applies.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "baseSeq")]
    pub base_seq: Option<u64>,
    /// Optional change-log lifetime identifier echoed from `/api/sync/pull`
    /// (`log_epoch`). Distinguishes watermarks across non-persistent restarts
    /// whose sequence counter resets to 0.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "baseEpoch")]
    pub base_epoch: Option<String>,
}

/// Outcome of [`ChangeLog::check_row_conflict`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowConflictCheck {
    /// No event for `(entity, row_id)` exists after `base_seq` across the
    /// complete retained history back to `base_seq`.
    Clean,
    /// A newer event for `(entity, row_id)` exists at `server_seq > base_seq`.
    Modified { server_seq: u64 },
    /// The change log cannot verify whether `(entity, row_id)` changed since
    /// `base_seq` (confirmed retention gap, evicted log without a store,
    /// mismatched `log_epoch`, or `base_seq > current_seq`). Clients must
    /// resync before retrying.
    HistoryUnavailable { server_seq: u64 },
    /// The persisted `ChangeLogStore` encountered a transient read error
    /// while verifying evicted history. The write must be rejected retryably
    /// WITHOUT forcing a full replica resync.
    StoreUnavailable,
}

// ---------------------------------------------------------------------------
// Change log — in-memory append-only log
// ---------------------------------------------------------------------------

/// An in-memory change log with bounded retention.
///
/// Older events are evicted when the log exceeds `capacity`. The sequence
/// counter still increments monotonically; clients pulling with an old
/// cursor will see only what remains in memory (or should issue a full
/// re-sync if their cursor falls off the back).
/// `(entity, pre, post)` → whether an update keeps its pre-update row.
/// See [`ChangeLog::with_prev_data_filter`].
pub type PrevDataFilter =
    std::sync::Arc<dyn Fn(&str, &serde_json::Value, &serde_json::Value) -> bool + Send + Sync>;

/// Read access to the durable change log. Write transactions number their
/// events and insert the log rows themselves (see
/// `pylon_storage::change_log`), so the store only reads: at boot to fill
/// the in-memory ring, and in `pull` when the ring does not hold every
/// number a client needs.
///
/// The methods are sync because `pull` runs on request threads.
pub trait ChangeLogStore: Send + Sync + std::fmt::Debug {
    /// Read the most recent events from disk, oldest first: at most
    /// `limit`, and only as many of the newest as fit `max_bytes` of
    /// [`event_bytes`] (always the newest one). Used at boot to seed the
    /// in-memory ring buffer so post-restart pulls cover the same window
    /// as pre-restart pulls. Read newest first and stop at the budget
    /// ([`newest_within`]): decoding `limit` large events and then
    /// dropping most of them left the process at its peak heap.
    fn load_recent(&self, limit: usize, max_bytes: usize) -> Vec<ChangeEvent>;

    /// Read events with `seq > since` ordered by seq, up to `limit`
    /// rows. Pull falls back to this when the in-memory ring no
    /// longer covers the cursor — typically because the client was
    /// disconnected long enough for the ring to roll past their
    /// cursor.
    ///
    /// A read stops before an event the store cannot read, so the events
    /// before it are served; it is an `Unreadable` error only as the first
    /// event after `since`.
    ///
    /// An error when the read FAILED: strictly distinct from
    /// `Ok(vec![])`, which means the store was read and holds no matching
    /// events (pruned past retention). [`ChangeLog::pull`] depends on this
    /// split: a confirmed-empty gap forces a full resync (the events are
    /// unrecoverable), but a read failure must NOT, or a transient store
    /// blip turns every reconnecting client into a simultaneous
    /// full-snapshot resync, the thundering herd that ran up a 280GB
    /// egress bill. On an error the pull fails with [`PullError::Store`]
    /// and the client retries the same cursor.
    fn pull_range(&self, since: u64, limit: usize) -> Result<Vec<ChangeEvent>, StoreReadError>;

    /// [`pull_range`](Self::pull_range) without the rows' data: which row
    /// each event changed. A conflict check needs no more, and reading the
    /// data of a long history is most of its cost.
    fn pull_changed_rows(
        &self,
        since: u64,
        limit: usize,
    ) -> Result<Vec<ChangedRow>, StoreReadError> {
        Ok(self
            .pull_range(since, limit)?
            .into_iter()
            .map(|e| ChangedRow {
                seq: e.seq,
                entity: e.entity,
                row_id: e.row_id,
            })
            .collect())
    }

    /// The highest number any server has committed to the log, for a
    /// store that several servers write (Postgres). [`ChangeLog::pull`]
    /// reads it before it tells a client that no more events exist.
    fn head(&self) -> StoreHead {
        StoreHead::Unsupported
    }

    /// How many redactions the store held when [`head`](Self::head) was last
    /// read, for a store that several servers write. A higher number tells a
    /// server that another one redacted events it may hold in memory.
    fn redactions(&self) -> u64 {
        0
    }

    /// Remove the rows from the logged events that hold a user's data, and
    /// keep the events. Returns how many it changed.
    fn redact(&self, _redaction: &LogRedaction<'_>) -> Result<u64, StoreReadError> {
        Err(StoreReadError::Unavailable)
    }

    /// The key that seals the page cursors of this app, the same on every
    /// server. `None` when the store has none.
    fn cursor_key(&self) -> Result<Option<[u8; 32]>, StoreReadError> {
        Ok(None)
    }
}

/// Which logged events hold the data of a user who is being purged: an event
/// whose row, before or after the change, names the user in one of `fields`,
/// every event of the user's own row, and every event of a row that was
/// deleted while it named the user.
#[derive(Debug, Clone, Copy)]
pub struct LogRedaction<'a> {
    pub user_entity: &'a str,
    pub user_id: &'a str,
    /// Top-level row fields, plain identifiers.
    pub fields: &'a [&'a str],
}

impl LogRedaction<'_> {
    fn row_names_user(&self, row: Option<&serde_json::Value>) -> bool {
        row.is_some_and(|row| {
            self.fields
                .iter()
                .any(|field| row.get(field).and_then(|v| v.as_str()) == Some(self.user_id))
        })
    }

    /// Remove the rows from the events of `events` this names. Returns their
    /// numbers.
    pub fn apply<'e>(
        &self,
        events: impl DoubleEndedIterator<Item = &'e mut ChangeEvent>,
    ) -> Vec<u64> {
        let mut deleted = std::collections::HashSet::new();
        let mut redacted = Vec::new();
        // Newest first: a row's delete comes after its other events.
        for event in events.rev() {
            let named = self.row_names_user(event.data.as_ref());
            if named && event.kind == ChangeKind::Delete {
                deleted.insert((event.entity.clone(), event.row_id.clone()));
            }
            let own_row = event.entity == self.user_entity && event.row_id == self.user_id;
            if named
                || own_row
                || self.row_names_user(event.prev_data.as_ref())
                || deleted.contains(&(event.entity.clone(), event.row_id.clone()))
            {
                let had_row = event.data.take().is_some() | event.prev_data.take().is_some();
                if had_row {
                    redacted.push(event.seq);
                }
            }
        }
        redacted
    }
}

/// The result of [`ChangeLog::redact`].
#[derive(Debug, Default)]
pub struct Redacted {
    /// Logged events that lost their row.
    pub events: u64,
    /// What went wrong at a sink.
    pub errors: Vec<String>,
}

/// The row a logged event changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedRow {
    pub seq: u64,
    pub entity: String,
    pub row_id: String,
}

/// What the conflict checks of one push have read from the durable log. A
/// push shares it between its ops, so it reads each event at most once
/// however many ops it holds.
#[derive(Debug, Default)]
pub struct ConflictHistory {
    /// Every number in `from..=to` was read. Empty until `to > 0`.
    from: u64,
    to: u64,
    /// The numbers of the events read, by the row they changed.
    rows: std::collections::HashMap<String, std::collections::HashMap<String, Vec<u64>>>,
    /// The highest number the log does not have. History that starts at or
    /// before it cannot be checked.
    missing: u64,
    /// A read failed: the rest of the push does not try again.
    failed: bool,
    events_read: usize,
}

/// Why [`ConflictHistory::cover`] stopped.
enum Uncovered {
    /// A number is not in the log, or the allowance is used up.
    Unknown,
    /// The store could not be read.
    Failed,
}

impl ConflictHistory {
    const PAGE_SIZE: usize = 512;

    fn add(&mut self, row: ChangedRow) {
        self.rows
            .entry(row.entity)
            .or_default()
            .entry(row.row_id)
            .or_default()
            .push(row.seq);
    }

    /// The latest event for the row after `base_seq` that is not excluded.
    fn latest_change(
        &self,
        entity: &str,
        row_id: &str,
        base_seq: u64,
        excluded: &std::collections::HashSet<u64>,
    ) -> Option<u64> {
        let seqs = self.rows.get(entity)?.get(row_id)?;
        seqs.iter()
            .copied()
            .filter(|seq| *seq > base_seq && !excluded.contains(seq))
            .max()
    }

    /// Read what is not read yet of `from..=to`. `in_memory` holds the
    /// events of that range that the store may not have.
    fn cover(
        &mut self,
        store: &dyn ChangeLogStore,
        in_memory: &std::collections::HashMap<u64, ChangedRow>,
        from: u64,
        to: u64,
        allowance: usize,
    ) -> Result<(), Uncovered> {
        if self.missing >= from {
            return Err(Uncovered::Unknown);
        }
        // Nothing read yet, or `from` is past what was read: start there and
        // not at the numbers in between, which this check does not need.
        if self.to == 0 || from > self.to + 1 {
            (self.from, self.to) = (from, from - 1);
        }
        if from < self.from {
            let (first, last) = (from, self.from - 1);
            self.read(store, in_memory, first, last, allowance, |_, _| {})?;
            self.from = from;
        }
        if to > self.to {
            let first = self.to + 1;
            self.read(store, in_memory, first, to, allowance, |history, seq| {
                history.to = seq
            })?;
        }
        Ok(())
    }

    /// Read `first..=last` in order, and call `reached` with each number
    /// once everything up to it was read.
    fn read(
        &mut self,
        store: &dyn ChangeLogStore,
        in_memory: &std::collections::HashMap<u64, ChangedRow>,
        first: u64,
        last: u64,
        allowance: usize,
        reached: impl Fn(&mut Self, u64),
    ) -> Result<(), Uncovered> {
        let mut needed = first;
        let mut page = Vec::new().into_iter().peekable();
        while needed <= last {
            if let Some(row) = in_memory.get(&needed) {
                self.add(row.clone());
            } else {
                while page.next_if(|row: &ChangedRow| row.seq < needed).is_some() {}
                if page.peek().is_none() {
                    if self.failed {
                        return Err(Uncovered::Failed);
                    }
                    if self.events_read >= allowance {
                        return Err(Uncovered::Unknown);
                    }
                    let page_size = usize::try_from(last - needed + 1)
                        .map_or(Self::PAGE_SIZE, |left| left.min(Self::PAGE_SIZE));
                    let Ok(rows) = store.pull_changed_rows(needed - 1, page_size) else {
                        self.failed = true;
                        return Err(Uncovered::Failed);
                    };
                    self.events_read += rows.len();
                    page = rows.into_iter().peekable();
                }
                match page.next_if(|row| row.seq == needed) {
                    Some(row) => self.add(row),
                    None => {
                        self.missing = self.missing.max(needed);
                        return Err(Uncovered::Unknown);
                    }
                }
            }
            reached(self, needed);
            needed += 1;
        }
        Ok(())
    }
}

/// The result of [`ChangeLogStore::head`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreHead {
    /// Only this process writes the store, so the ring sees every commit.
    Unsupported,
    /// The read failed.
    Unavailable,
    /// The last committed number.
    At(u64),
}

/// One store head read shared by the pulls that wait for it. A pull uses
/// only a read that started after the pull asked, so a commit that
/// finished before the pull began is always seen.
#[derive(Default)]
struct SharedHeadRead {
    state: Mutex<HeadReadState>,
    finished: std::sync::Condvar,
}

#[derive(Default)]
struct HeadReadState {
    /// Reads started so far; a read's number is its position.
    started: u64,
    /// The number of the last read that finished, and its result.
    finished: u64,
    value: Option<StoreHead>,
    running: bool,
    /// Callers waiting for a read to finish.
    waiting: usize,
}

impl SharedHeadRead {
    fn read(&self, store: &dyn ChangeLogStore) -> StoreHead {
        let lock = || self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut state = lock();
        let wanted = state.started + 1;
        loop {
            if state.finished >= wanted {
                return state.value.unwrap_or(StoreHead::Unavailable);
            }
            if !state.running {
                state.running = true;
                state.started += 1;
                let number = state.started;
                drop(state);
                // Clears `running` and wakes the waiters even if the read
                // panics.
                struct Finish<'a> {
                    shared: &'a SharedHeadRead,
                    number: u64,
                    value: Option<StoreHead>,
                }
                impl Drop for Finish<'_> {
                    fn drop(&mut self) {
                        let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
                        state.running = false;
                        state.finished = self.number;
                        state.value = self.value;
                        self.shared.finished.notify_all();
                    }
                }
                let mut finish = Finish {
                    shared: self,
                    number,
                    value: None,
                };
                let head = store.head();
                finish.value = Some(head);
                return head;
            }
            state.waiting += 1;
            state = self.finished.wait(state).unwrap_or_else(|p| p.into_inner());
            state.waiting -= 1;
        }
    }
}

/// Default byte budget for the in-memory change log: 32 MiB of
/// approximate JSON. Override with [`ChangeLog::with_max_bytes`]; the
/// server reads `PYLON_CHANGE_LOG_MEMORY_MB`.
pub const DEFAULT_MAX_BYTES: usize = 32 * 1024 * 1024;

/// Approximate JSON size of an event: what it would take serialized. Walks
/// the row values without allocating; a fixed overhead covers the seq,
/// kind, and field names.
pub fn event_bytes(e: &ChangeEvent) -> usize {
    64 + json_string_bytes(&e.entity)
        + json_string_bytes(&e.row_id)
        + json_string_bytes(&e.timestamp)
        + e.data.as_ref().map_or(0, json_bytes)
        + e.prev_data.as_ref().map_or(0, json_bytes)
}

/// The events from `newest_first` that fit `max_bytes` of
/// [`event_bytes`], always the first one, oldest first. Stops reading at
/// the first event over the budget, so a store can pass a lazy row
/// iterator and decode no more than it keeps.
pub fn newest_within(
    newest_first: impl IntoIterator<Item = ChangeEvent>,
    max_bytes: usize,
) -> Vec<ChangeEvent> {
    let mut kept = Vec::new();
    let mut bytes = 0usize;
    for event in newest_first {
        bytes += event_bytes(&event);
        if bytes > max_bytes && !kept.is_empty() {
            break;
        }
        kept.push(event);
    }
    kept.reverse();
    kept
}

/// Exact serialized JSON byte length of `s` (including surrounding quotes and
/// RFC 8259 escape sequences) without allocating.
fn json_string_bytes(s: &str) -> usize {
    let mut extra = 0usize;
    for &b in s.as_bytes() {
        match b {
            b'"' | b'\\' | 0x08 | 0x0c | b'\n' | b'\r' | b'\t' => extra += 1,
            0x00..=0x1f => extra += 5,
            _ => {}
        }
    }
    s.len() + 2 + extra
}

/// About how many bytes `v` takes as JSON.
pub fn json_bytes(v: &serde_json::Value) -> usize {
    match v {
        serde_json::Value::Null => 4,
        serde_json::Value::Bool(_) => 5,
        serde_json::Value::Number(_) => 8,
        serde_json::Value::String(s) => json_string_bytes(s),
        serde_json::Value::Array(items) => {
            2 + items.iter().map(|i| json_bytes(i) + 1).sum::<usize>()
        }
        serde_json::Value::Object(map) => {
            2 + map
                .iter()
                .map(|(k, v)| json_string_bytes(k) + 2 + json_bytes(v))
                .sum::<usize>()
        }
    }
}

pub struct ChangeLog {
    events: Mutex<std::collections::VecDeque<ChangeEvent>>,
    seq: Mutex<u64>,
    capacity: usize,
    /// Byte budget for the events held in memory, by their approximate
    /// JSON size ([`event_bytes`]). The count limit alone let a log of
    /// large rows hold hundreds of MB: an app that rewrote a 4 KB row
    /// every few seconds held 10,000 such events, loaded at every start.
    /// The oldest events go first; a client behind the ring reads the
    /// disk store, as for count eviction.
    max_bytes: usize,
    /// Approximate JSON size of `events`. Changed only while `events` is
    /// locked.
    held_bytes: std::sync::atomic::AtomicUsize,
    /// Decides whether an update keeps its pre-update row (see
    /// [`ChangeLog::with_prev_data_filter`]). `None` keeps every one.
    prev_data_filter: Option<PrevDataFilter>,
    /// The durable change log, on SQLite or Postgres. When it is set,
    /// write transactions number every event (see [`ChangeLog::publish`]).
    store: Option<std::sync::Arc<dyn ChangeLogStore>>,
    /// The store head reads of [`ChangeLog::pull`].
    head_read: SharedHeadRead,
    /// The store's redactions the ring reflects (see
    /// [`ChangeLogStore::redactions`]). Locked while the ring is read again.
    redactions: Mutex<u64>,
    /// See [`ChangeLog::cursor_key`].
    cursor_key: std::sync::OnceLock<[u8; 32]>,
    /// Highest number assigned before numbering moved into the write
    /// transaction. Holes at or below it are allowed in a delta. See
    /// [`ChangeLog::with_gap_floor`].
    gap_floor: std::sync::atomic::AtomicU64,
    /// Live delivery skipped numbers at or below this one (see
    /// [`ChangeLog::require_resync_below`]). A pull from a cursor below
    /// it resyncs. 0: nothing skipped.
    resync_below: std::sync::atomic::AtomicU64,
    /// Op-id idempotency tracker. State + FIFO order live behind ONE
    /// mutex — splitting them across two mutexes (as a prior revision
    /// did) created a lock-order deadlock risk: `claim_op_id` held
    /// `order` then locked `state` during eviction, while
    /// `complete_op_id` held `state` then locked `order` to keep the
    /// FIFO in sync. Two threads under capacity pressure could
    /// deadlock on the cycle. One mutex → one lock order → no cycle.
    op_tracker: Mutex<OpTracker>,
    /// Post-commit fan-out sinks (e.g. the Durable Object sync relay).
    /// Fired for every LOCALLY-minted event, after the in-memory push
    /// and disk append, with the real seq + timestamp. Sinks own
    /// delivery, never truth: implementations must be non-blocking
    /// (enqueue-and-return) and may drop — the log is the source of
    /// truth and a dropped push degrades to a catch-up read.
    ///
    /// `append_peer` does NOT fire sinks: a peer event was already
    /// pushed to the relay by the machine that minted it.
    sinks: Vec<std::sync::Arc<dyn ChangeLogSink>>,
    /// Set once a write transaction's numbered events were added. In-memory
    /// numbering is then off (see [`ChangeLog::append_all`]).
    has_committed_events: std::sync::atomic::AtomicBool,
    /// Set once `append_peer` has been called; peer events can arrive slightly
    /// out of seq order, so conflict scans check the full ring instead of
    /// stopping at the first `e.seq <= base_seq`.
    has_peer_events: std::sync::atomic::AtomicBool,
    /// Striped locks serializing optimistic-concurrency `base_seq` checks with
    /// the subsequent write on `(entity, row_id)`.
    row_push_locks: [Mutex<()>; 64],
    /// Unique lifetime token for non-persistent in-memory logs (`None` once a
    /// durable `store` is attached).
    log_epoch: Option<String>,
    /// Whether this change log tracks cross-request history for optimistic
    /// concurrency (`base_seq`). False on stateless per-request backends such
    /// as Cloudflare Workers D1 where a fresh empty log is built per request.
    conflict_history_supported: bool,
    /// Called after events are added to the ring, outside its locks: the
    /// live dispatcher's wake (see [`ChangeLog::set_wake`]).
    wake: std::sync::RwLock<Option<WakeHook>>,
}

/// See [`ChangeLog::set_wake`].
pub type WakeHook = std::sync::Arc<dyn Fn() + Send + Sync>;

/// The unbroken run of ring events after a number, for the live
/// dispatcher. See [`ChangeLog::ring_run_after`].
#[derive(Debug, Default)]
pub struct RingRun {
    /// The events, each following the one before it.
    pub events: Vec<ChangeEvent>,
    /// The first number the ring holds after the run when it does not
    /// follow it: the ring is missing the numbers between.
    pub next: Option<u64>,
}

/// What the durable log holds after a number the ring does not cover.
/// See [`ChangeLog::fill_after`].
#[derive(Debug)]
pub enum Fill {
    /// The events after the number, each following the one before it.
    Run(Vec<ChangeEvent>),
    /// The log has no event after the number, or a hole after it: the
    /// events were pruned or lost. `head` is the last committed number,
    /// read before this result was returned.
    Missing { head: u64 },
    /// The log could not be read. Nothing is known past the number.
    Failed(StoreReadError),
}

/// A post-commit destination for locally-committed change events.
/// See [`ChangeLog::with_sink`]. `push` runs on the mutation hot path
/// under the change-log locks — implementations MUST NOT block
/// (bounded-channel `try_send` and drop-on-full is the expected shape).
pub trait ChangeLogSink: Send + Sync + std::fmt::Debug {
    fn push(&self, event: &ChangeEvent);

    /// Remove a purged user's data from the copies the sink keeps, and wait
    /// for the result. Called after the log itself is redacted.
    fn redact(&self, _redaction: &LogRedaction<'_>) -> Result<(), String> {
        Ok(())
    }

    /// The server is shutting down: stop background work. Events pushed
    /// before this call may still be sent. Called by
    /// [`ChangeLog::close_sinks`].
    fn close(&self) {}
}

/// Which changes of its row are not a conflict for a put-off op: see
/// [`ChangeLog::defer_op`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Deferral {
    /// There is no conflict from the op's `base_seq` up to this number.
    pub clean_to: u64,
    /// The numbers above `clean_to` of earlier ops of the same push.
    pub own_seqs: std::collections::HashSet<u64>,
}

/// Identity of the original mutation that completed an `op_id`. Used on
/// `OpClaim::Replayed` so a client reusing an `op_id` with a different target
/// or kind cannot leverage the cached seq to skip conflict history for another
/// operation in the same batch.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OpFingerprint {
    entity: String,
    row_id: String,
    kind: ChangeKind,
    base_seq: Option<u64>,
}

/// Combined idempotency state: HashMap for O(1) lookup + VecDeque for
/// insertion-order eviction. Both are mutated together; one mutex
/// covers the pair.
struct OpTracker {
    state: std::collections::HashMap<String, OpEntry>,
    fingerprints: std::collections::HashMap<String, OpFingerprint>,
    order: std::collections::VecDeque<String>,
    /// Ops that were put off before they ran, with the number up to which
    /// their row has no conflict, in `deferred_order`. As many as `capacity`.
    deferred: std::collections::HashMap<String, (OpFingerprint, Deferral)>,
    deferred_order: std::collections::VecDeque<String>,
    capacity: usize,
}

impl OpTracker {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            state: std::collections::HashMap::with_capacity(1024),
            fingerprints: std::collections::HashMap::with_capacity(1024),
            order: std::collections::VecDeque::with_capacity(1024),
            deferred: std::collections::HashMap::new(),
            deferred_order: std::collections::VecDeque::new(),
            capacity,
        }
    }

    fn claim(&mut self, op_id: &str) -> OpClaim {
        match self.state.get(op_id) {
            Some(OpEntry::Pending) => OpClaim::InFlight,
            Some(OpEntry::Applied { seq }) => OpClaim::Replayed { seq: *seq },
            None => {
                self.state.insert(op_id.to_string(), OpEntry::Pending);
                self.order.push_back(op_id.to_string());
                while self.order.len() > self.capacity {
                    if let Some(evicted) = self.order.pop_front() {
                        self.state.remove(&evicted);
                        self.fingerprints.remove(&evicted);
                    }
                }
                OpClaim::Proceed
            }
        }
    }

    fn complete(&mut self, op_id: &str, seq: u64, fingerprint: Option<OpFingerprint>) {
        if let Some(fp) = fingerprint {
            self.fingerprints.insert(op_id.to_string(), fp);
        }
        if let Some(entry) = self.state.get_mut(op_id) {
            // Normal path: claim() already inserted this ID into both
            // collections, so completion only updates the map entry.
            *entry = OpEntry::Applied { seq };
            return;
        }

        // Defensive path: a caller that completes without claiming first
        // still ends up in the right terminal state and participates in FIFO
        // capacity eviction.
        self.state
            .insert(op_id.to_string(), OpEntry::Applied { seq });
        self.order.push_back(op_id.to_string());
        while self.order.len() > self.capacity {
            if let Some(evicted) = self.order.pop_front() {
                self.state.remove(&evicted);
                self.fingerprints.remove(&evicted);
            }
        }
    }

    fn defer(&mut self, op_id: &str, op: OpFingerprint, deferral: Deferral) {
        if self
            .deferred
            .insert(op_id.to_string(), (op, deferral))
            .is_none()
        {
            self.deferred_order.push_back(op_id.to_string());
        }
        while self.deferred_order.len() > self.capacity {
            if let Some(evicted) = self.deferred_order.pop_front() {
                self.deferred.remove(&evicted);
            }
        }
    }

    fn matches_fingerprint(&self, op_id: &str, expected: &OpFingerprint) -> bool {
        self.fingerprints.get(op_id) == Some(expected)
    }

    fn forget(&mut self, op_id: &str) {
        if matches!(self.state.get(op_id), Some(OpEntry::Applied { .. })) {
            return;
        }
        self.state.remove(op_id);
        self.fingerprints.remove(op_id);
        if let Some(pos) = self.order.iter().position(|s| s == op_id) {
            self.order.remove(pos);
        }
    }

    fn applied_seq(&self, op_id: &str) -> Option<u64> {
        match self.state.get(op_id) {
            Some(OpEntry::Applied { seq }) => Some(*seq),
            _ => None,
        }
    }
}

/// State of a tracked op_id. Used by the push handler to disambiguate
/// "concurrent retry of an in-flight write" (Pending) from "retry after
/// a confirmed apply" (Applied) — flattening them into one "seen"
/// signal would let a retry that arrived during Pending fail and lose
/// the write when the first writer rolled back.
#[derive(Debug, Clone)]
pub enum OpEntry {
    /// Claim succeeded; the writer is currently mutating the store. A
    /// concurrent push carrying the same op_id should NOT re-apply (it
    /// would race the first writer) but also can't be told a seq yet
    /// because the first hasn't committed.
    Pending,
    /// First write succeeded and was assigned this seq. Subsequent
    /// pushes carrying the same op_id get the cached seq back so the
    /// client can advance its cursor correctly instead of treating the
    /// dedupe as "applied at unknown seq".
    Applied { seq: u64 },
}

/// Outcome of `ChangeLog::claim_op_id_v2`. Caller branches:
/// - `Proceed` → run the write; on success call `complete_op_id`, on
///    failure call `forget_op_id`.
/// - `InFlight` → another caller is currently writing this op_id; return
///    `status="pending"` to the client so it can retry later when the
///    first writer has committed and the entry has transitioned to
///    `Applied`.
/// - `Replayed { seq }` → previously applied. Return success with the
///    cached seq.
#[derive(Debug, Clone)]
pub enum OpClaim {
    Proceed,
    InFlight,
    Replayed { seq: u64 },
}

impl ChangeLog {
    /// Create a new change log with the default capacity of 10,000 events.
    pub fn new() -> Self {
        Self::with_capacity(10_000)
    }

    /// Create a new change log with a specific capacity.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            events: Mutex::new(std::collections::VecDeque::with_capacity(
                capacity.min(1024),
            )),
            seq: Mutex::new(0),
            capacity,
            max_bytes: DEFAULT_MAX_BYTES,
            held_bytes: std::sync::atomic::AtomicUsize::new(0),
            prev_data_filter: None,
            store: None,
            head_read: SharedHeadRead::default(),
            redactions: Mutex::new(0),
            cursor_key: std::sync::OnceLock::new(),
            gap_floor: std::sync::atomic::AtomicU64::new(0),
            resync_below: std::sync::atomic::AtomicU64::new(0),
            op_tracker: Mutex::new(OpTracker::with_capacity(10_000)),
            sinks: Vec::new(),
            has_peer_events: std::sync::atomic::AtomicBool::new(false),
            has_committed_events: std::sync::atomic::AtomicBool::new(false),
            row_push_locks: std::array::from_fn(|_| Mutex::new(())),
            log_epoch: Some(new_log_epoch()),
            conflict_history_supported: true,
            wake: std::sync::RwLock::new(None),
        }
    }

    /// Set the byte budget for events held in memory (see `max_bytes`).
    /// Call before [`ChangeLog::with_store`], which trims what it loads to
    /// the budget.
    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes.max(1);
        self
    }

    /// Mark this change log as an ephemeral per-request instance that cannot
    /// verify `base_seq` optimistic concurrency across requests (e.g. Workers
    /// D1 without a durable change-log store). Clears `log_epoch` and causes
    /// guarded pushes carrying `base_seq` to fail explicitly instead of
    /// silently passing as last-write-wins.
    pub fn without_conflict_history(mut self) -> Self {
        self.log_epoch = None;
        self.conflict_history_supported = false;
        self
    }

    /// Whether this change log can verify `base_seq` preconditions across
    /// requests.
    pub fn supports_conflict_history(&self) -> bool {
        self.conflict_history_supported
    }

    /// Keep an update's `prev_data` only when `filter(entity, pre, post)`
    /// is true. Its readers are the visibility-flip Delete (the policy
    /// engine's `update_can_change_visibility`) and the hubs' dependency
    /// hints (`SyncDependency::affected_by`, which reads every update of
    /// a source entity); the runtime's filter keeps it when either can use
    /// it. Without one every update held a second
    /// full copy of its row in memory and on disk.
    pub fn with_prev_data_filter(mut self, filter: PrevDataFilter) -> Self {
        self.prev_data_filter = Some(filter);
        self
    }

    /// Approximate JSON size of the events held in memory.
    pub fn held_bytes(&self) -> usize {
        self.held_bytes.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Drop the oldest events while the ring is over its count or byte
    /// limit. Always keeps the newest event. Call with `events` locked.
    fn evict(&self, events: &mut std::collections::VecDeque<ChangeEvent>) {
        use std::sync::atomic::Ordering;
        while events.len() > self.capacity
            || (events.len() > 1 && self.held_bytes.load(Ordering::Relaxed) > self.max_bytes)
        {
            match events.pop_front() {
                Some(evicted) => {
                    self.held_bytes
                        .fetch_sub(event_bytes(&evicted), Ordering::Relaxed);
                }
                None => break,
            }
        }
    }

    /// Attach a post-commit sink. Builder-style, composes with
    /// `with_store`. Multiple sinks fire in attach order.
    pub fn with_sink(mut self, sink: std::sync::Arc<dyn ChangeLogSink>) -> Self {
        self.sinks.push(sink);
        self
    }

    /// Attach an on-disk store and hydrate the in-memory ring buffer
    /// from it. Loads the most recent `capacity` events ordered by
    /// `seq` ascending and seeds the local seq counter to the max
    /// seen, so `current_seq()` resumes from the last persisted
    /// value instead of restarting at 0 on every process boot.
    ///
    /// Every event published after this must already be numbered by a
    /// write transaction (see [`ChangeLog::publish`]). Call it before the
    /// first write.
    pub fn with_store(mut self, store: std::sync::Arc<dyn ChangeLogStore>) -> Self {
        // Before the load, so a redaction after it is seen.
        store.head();
        self.redactions = Mutex::new(store.redactions());
        let loaded = store.load_recent(self.capacity, self.max_bytes);
        if !loaded.is_empty() {
            let max_seq = loaded.iter().map(|e| e.seq).max().unwrap_or(0);
            {
                let mut events = self.events.lock().unwrap();
                events.clear();
                self.held_bytes
                    .store(0, std::sync::atomic::Ordering::Relaxed);
                for e in loaded.into_iter() {
                    self.held_bytes
                        .fetch_add(event_bytes(&e), std::sync::atomic::Ordering::Relaxed);
                    events.push_back(e);
                }
                // Keep the newest events that fit the budgets.
                self.evict(&mut events);
            }
            {
                let mut seq = self.seq.lock().unwrap();
                if max_seq > *seq {
                    *seq = max_seq;
                }
            }
        }
        // Numbers come from the durable head and survive a restart, so a
        // client cursor stays valid without the per-boot epoch fence.
        self.log_epoch = None;
        self.store = Some(store);
        self
    }

    /// Set the key [`ChangeLog::cursor_key`] returns, for a log with no
    /// store on a platform where each request has its own log.
    pub fn with_cursor_key(self, key: [u8; 32]) -> Self {
        let _ = self.cursor_key.set(key);
        self
    }

    /// The key that seals the page cursors handed to clients. It comes from
    /// the store, so every server of the app opens the cursors of the others.
    /// Without a stored key, `make` gives one that lasts as long as this log.
    pub fn cursor_key(&self, make: impl FnOnce() -> [u8; 32]) -> Result<[u8; 32], StoreReadError> {
        if let Some(key) = self.cursor_key.get() {
            return Ok(*key);
        }
        let stored = match self.store.as_ref() {
            Some(store) => store.cursor_key()?,
            None => None,
        };
        Ok(*self.cursor_key.get_or_init(|| stored.unwrap_or_else(make)))
    }

    /// Remove a purged user's data from the log: from the store, from the
    /// events in memory, and from the copies of the sinks. The events and
    /// their numbers stay, so a client that is behind still learns which rows
    /// were deleted.
    pub fn redact(&self, redaction: &LogRedaction<'_>) -> Result<Redacted, StoreReadError> {
        let mut result = Redacted::default();
        if let Some(store) = self.store.as_ref() {
            result.events = store.redact(redaction)?;
            let count = || *self.redactions.lock().unwrap_or_else(|p| p.into_inner());
            let before = count();
            // Reloads the ring where the store counts redactions.
            self.read_head();
            if count() == before {
                self.reload_ring(store.as_ref());
            }
        } else {
            let mut events = self.events.lock().unwrap();
            result.events = redaction.apply(events.iter_mut()).len() as u64;
            self.held_bytes.store(
                events.iter().map(event_bytes).sum(),
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        for sink in &self.sinks {
            if let Err(e) = sink.redact(redaction) {
                result.errors.push(e);
            }
        }
        Ok(result)
    }

    /// Replace the events in memory with the stored ones, and keep only
    /// those committed after them.
    fn reload_ring(&self, store: &dyn ChangeLogStore) {
        let loaded = store.load_recent(self.capacity, self.max_bytes);
        let newest = loaded.last().map_or(0, |e| e.seq);
        let mut events = self.events.lock().unwrap();
        let start = events.partition_point(|e| e.seq <= newest);
        // With nothing loaded, the ring empties and pulls read the store.
        let newer = if loaded.is_empty() {
            Vec::new()
        } else {
            events.drain(start..).collect::<Vec<_>>()
        };
        *events = loaded.into_iter().chain(newer).collect();
        self.held_bytes.store(
            events.iter().map(event_bytes).sum(),
            std::sync::atomic::Ordering::Relaxed,
        );
        self.evict(&mut events);
    }

    /// Whether a durable store is attached (see [`ChangeLog::with_store`]).
    /// Its events must be numbered by write transactions.
    pub fn has_store(&self) -> bool {
        self.store.is_some()
    }

    /// Stop every sink's background work. The server calls this when it
    /// shuts down; something else can hold the log after that.
    pub fn close_sinks(&self) {
        for sink in &self.sinks {
            sink.close();
        }
    }

    /// Lifetime token for non-persistent in-memory logs (`None` when backed by
    /// a durable store).
    pub fn log_epoch(&self) -> Option<&str> {
        self.log_epoch.as_deref()
    }

    /// Seed the local seq counter — used in cluster mode after the
    /// provider is installed, so `current_seq()` returns the correct
    /// value before any `append` has fired. Idempotent (only bumps,
    /// never lowers).
    pub fn with_initial_seq(self, initial: u64) -> Self {
        {
            let mut seq = self.seq.lock().unwrap();
            if initial > *seq {
                *seq = initial;
            }
        }
        self
    }

    /// Returns true if this op_id was already applied to completion.
    /// Used by tests + observability surfaces. Push handlers should
    /// prefer `claim_op_id` which atomically transitions state.
    pub fn has_seen_op_id(&self, op_id: &str) -> bool {
        self.op_tracker.lock().unwrap().applied_seq(op_id).is_some()
    }

    /// Atomic check-and-claim. State is tristate:
    ///   - absent           → claimer wins, transitions to Pending
    ///   - present Pending  → another writer is mid-flight; return
    ///                        `InFlight` so the client knows to retry
    ///                        once that writer commits (or fails)
    ///   - present Applied  → previous write committed; return the
    ///                        cached seq so the client's optimistic
    ///                        row can adopt the canonical seq instead
    ///                        of waiting for the WS rebroadcast
    ///
    /// After `Proceed`, the caller MUST call either `complete_op_id`
    /// (on success, with the assigned seq) or `forget_op_id` (on
    /// failure). Forgetting clears the Pending entry so the client's
    /// retry has a clean state to claim.
    pub fn claim_op_id(&self, op_id: &str) -> OpClaim {
        self.op_tracker.lock().unwrap().claim(op_id)
    }

    /// Mark a previously-claimed op_id as successfully applied at
    /// `seq`. Subsequent claims for the same op_id return
    /// `OpClaim::Replayed { seq }` so the client can advance its
    /// cursor / clear its optimistic ghost with the right seq.
    pub fn complete_op_id(&self, op_id: &str, seq: u64) {
        self.op_tracker.lock().unwrap().complete(op_id, seq, None);
    }

    /// Like [`ChangeLog::complete_op_id`], additionally binding the completed
    /// `op_id` to `(entity, row_id, kind, base_seq)` so a replay can be
    /// verified before advancing same-batch conflict watermarks.
    pub fn complete_op_id_for_change(
        &self,
        op_id: &str,
        seq: u64,
        entity: &str,
        row_id: &str,
        kind: ChangeKind,
        base_seq: Option<u64>,
    ) {
        self.op_tracker.lock().unwrap().complete(
            op_id,
            seq,
            Some(OpFingerprint {
                entity: entity.to_string(),
                row_id: row_id.to_string(),
                kind,
                base_seq,
            }),
        );
    }

    /// Returns `true` iff `op_id` was completed via [`Self::complete_op_id_for_change`]
    /// for the exact same `(entity, row_id, kind, base_seq)`.
    pub fn replayed_op_matches(
        &self,
        op_id: &str,
        entity: &str,
        row_id: &str,
        kind: &ChangeKind,
        base_seq: Option<u64>,
    ) -> bool {
        let expected = OpFingerprint {
            entity: entity.to_string(),
            row_id: row_id.to_string(),
            kind: kind.clone(),
            base_seq,
        };
        self.op_tracker
            .lock()
            .unwrap()
            .matches_fingerprint(op_id, &expected)
    }

    /// Remember that `op_id` was put off (answered `pending`), and the earlier
    /// ops of the same push on its row. A client that sends the op again keeps
    /// the old `base_seq`. Kept in this server's memory only.
    pub fn defer_op(
        &self,
        op_id: &str,
        entity: &str,
        row_id: &str,
        kind: ChangeKind,
        base_seq: u64,
        deferral: Deferral,
    ) {
        let op = OpFingerprint {
            entity: entity.to_string(),
            row_id: row_id.to_string(),
            kind,
            base_seq: Some(base_seq),
        };
        self.op_tracker.lock().unwrap().defer(op_id, op, deferral);
    }

    /// The deferral of [`Self::defer_op`] for exactly this op.
    pub fn deferred_op(
        &self,
        op_id: &str,
        entity: &str,
        row_id: &str,
        kind: &ChangeKind,
        base_seq: u64,
    ) -> Option<Deferral> {
        let tracker = self.op_tracker.lock().unwrap();
        let (op, deferral) = tracker.deferred.get(op_id)?;
        (op.entity == entity
            && op.row_id == row_id
            && op.kind == *kind
            && op.base_seq == Some(base_seq))
        .then(|| deferral.clone())
    }

    /// Roll back a `claim_op_id`. Called by push handlers when the
    /// downstream write failed — without this, the client's legitimate
    /// retry would be deduped away by the still-cached claim. Only
    /// removes Pending entries; Applied entries are immutable history.
    pub fn forget_op_id(&self, op_id: &str) {
        self.op_tracker.lock().unwrap().forget(op_id);
    }

    /// Acquire a striped lock for `(entity, row_id)` to serialize
    /// optimistic-concurrency `base_seq` checks with the write that follows.
    /// Callers must never hold two row-push locks simultaneously on one thread.
    pub fn lock_row_push(&self, entity: &str, row_id: &str) -> std::sync::MutexGuard<'_, ()> {
        let idx = row_lock_stripe(entity, row_id, self.row_push_locks.len());
        self.row_push_locks[idx]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Check whether `(entity, row_id)` has any change event recorded after
    /// `base_seq`. Walks the in-memory ring newest-first and falls back to the
    /// persisted `ChangeLogStore` when `base_seq` predates the in-memory window.
    ///
    /// Returns [`RowConflictCheck::HistoryUnavailable`] (fail-closed) when
    /// `base_seq > current_seq` or when events between `base_seq` and the
    /// in-memory window were evicted without a contiguous persisted log.
    pub fn check_row_conflict(
        &self,
        entity: &str,
        row_id: &str,
        base_seq: u64,
    ) -> RowConflictCheck {
        self.check_row_conflict_with_epoch(entity, row_id, base_seq, None)
    }

    /// Like [`Self::check_row_conflict`], additionally verifying `base_epoch`
    /// against this log's lifetime epoch so a watermark from a prior
    /// non-persistent server restart is rejected even if the new sequence
    /// counter has caught up to `base_seq`.
    pub fn check_row_conflict_with_epoch(
        &self,
        entity: &str,
        row_id: &str,
        base_seq: u64,
        base_epoch: Option<&str>,
    ) -> RowConflictCheck {
        let empty = std::collections::HashSet::new();
        self.check_row_conflict_excluding(entity, row_id, base_seq, base_epoch, &empty)
    }

    /// Like [`Self::check_row_conflict_with_epoch`], ignoring events whose
    /// `seq` is in `excluded_seqs` (exact sequences already attributed to
    /// earlier ops for this same `(entity, row_id)` in the same push batch).
    ///
    /// Merges sequence coverage from both the in-memory ring and the persisted
    /// `ChangeLogStore` so out-of-order peer arrivals split across memory and
    /// disk still verify cleanly, while transient store read failures return
    /// [`RowConflictCheck::StoreUnavailable`] instead of triggering resyncs.
    pub fn check_row_conflict_excluding(
        &self,
        entity: &str,
        row_id: &str,
        base_seq: u64,
        base_epoch: Option<&str>,
        excluded_seqs: &std::collections::HashSet<u64>,
    ) -> RowConflictCheck {
        self.check_row_conflict_in(
            entity,
            row_id,
            base_seq,
            base_epoch,
            excluded_seqs,
            &mut ConflictHistory::default(),
            usize::MAX,
        )
    }

    /// [`Self::check_row_conflict_excluding`] for one op of a push. `history`
    /// is shared by the push's ops. The check stops with
    /// [`RowConflictCheck::HistoryUnavailable`] when it would read more of
    /// the durable log after the push has read `allowance` events of it.
    #[allow(clippy::too_many_arguments)]
    pub fn check_row_conflict_in(
        &self,
        entity: &str,
        row_id: &str,
        base_seq: u64,
        base_epoch: Option<&str>,
        excluded_seqs: &std::collections::HashSet<u64>,
        history: &mut ConflictHistory,
        allowance: usize,
    ) -> RowConflictCheck {
        // Another server may have committed past this log's number, and
        // its events may not have reached this ring. Read the store's head
        // first, so its numbers count as history to check.
        if self.read_head() == StoreHead::Unavailable {
            return RowConflictCheck::StoreUnavailable;
        }
        let (current_seq, in_memory, missing_until, store) = {
            let events = self.events.lock().unwrap();
            let current_seq = *self.seq.lock().unwrap();

            if let Some(client_epoch) = base_epoch {
                if self.log_epoch.as_deref() != Some(client_epoch) {
                    return RowConflictCheck::HistoryUnavailable {
                        server_seq: current_seq,
                    };
                }
            }

            if base_seq > current_seq {
                return RowConflictCheck::HistoryUnavailable {
                    server_seq: current_seq,
                };
            }
            if base_seq == current_seq {
                return RowConflictCheck::Clean;
            }

            let has_peers = self
                .has_peer_events
                .load(std::sync::atomic::Ordering::Acquire);
            let mut max_in_mem: Option<u64> = None;
            for e in events.iter().rev() {
                if !has_peers && e.seq <= base_seq {
                    break;
                }
                if e.seq > base_seq
                    && !excluded_seqs.contains(&e.seq)
                    && e.entity == entity
                    && e.row_id == row_id
                {
                    max_in_mem = Some(max_in_mem.map_or(e.seq, |m| m.max(e.seq)));
                    if !has_peers {
                        break;
                    }
                }
            }
            if let Some(server_seq) = max_in_mem {
                return RowConflictCheck::Modified { server_seq };
            }

            // The ring usually ends with an unbroken run of numbers up to
            // `current_seq`; `missing_until` is the number below that run.
            let mut missing_until = current_seq;
            if has_peers {
                let ring_seqs: std::collections::HashSet<u64> = events
                    .iter()
                    .map(|e| e.seq)
                    .filter(|&s| s > base_seq && s <= current_seq)
                    .collect();
                while missing_until > base_seq && ring_seqs.contains(&missing_until) {
                    missing_until -= 1;
                }
            } else {
                for e in events.iter().rev() {
                    if e.seq == missing_until {
                        missing_until = missing_until.saturating_sub(1);
                        if missing_until <= base_seq {
                            break;
                        }
                    } else if e.seq < missing_until {
                        break;
                    }
                }
            }
            if missing_until <= base_seq {
                return RowConflictCheck::Clean;
            }
            // Events that arrived out of order sit below the run.
            let in_memory: std::collections::HashMap<u64, ChangedRow> = events
                .iter()
                .filter(|e| e.seq > base_seq && e.seq <= missing_until)
                .map(|e| {
                    let row = ChangedRow {
                        seq: e.seq,
                        entity: e.entity.clone(),
                        row_id: e.row_id.clone(),
                    };
                    (e.seq, row)
                })
                .collect();
            (current_seq, in_memory, missing_until, self.store.clone())
        };

        let Some(store) = store else {
            return RowConflictCheck::HistoryUnavailable {
                server_seq: current_seq,
            };
        };

        // Every number in `(base_seq, missing_until]` must be on disk or in
        // memory. A change found before that fails is still a change.
        let covered = history.cover(
            store.as_ref(),
            &in_memory,
            base_seq + 1,
            missing_until,
            allowance,
        );
        match (
            history.latest_change(entity, row_id, base_seq, excluded_seqs),
            covered,
        ) {
            (Some(server_seq), _) => RowConflictCheck::Modified { server_seq },
            (None, Ok(())) => RowConflictCheck::Clean,
            (None, Err(Uncovered::Unknown)) => RowConflictCheck::HistoryUnavailable {
                server_seq: current_seq,
            },
            (None, Err(Uncovered::Failed)) => RowConflictCheck::StoreUnavailable,
        }
    }

    /// Look up the recorded `data` payload (post-row for Insert/Update, or
    /// pre-delete snapshot for Delete) for `(entity, row_id, target_seq)`.
    /// Matching entity + row_id in addition to seq prevents a duplicate peer
    /// sequence on an unrelated row from supplying the wrong authorization
    /// snapshot.
    pub fn event_data_at_seq(
        &self,
        entity: &str,
        row_id: &str,
        target_seq: u64,
    ) -> Option<serde_json::Value> {
        let store = {
            let events = self.events.lock().unwrap();
            if let Some(ev) = events
                .iter()
                .rev()
                .find(|e| e.seq == target_seq && e.entity == entity && e.row_id == row_id)
            {
                return ev.data.clone();
            }
            self.store.clone()
        };
        let store = store?;
        let since = target_seq.saturating_sub(1);
        store
            .pull_range(since, 16)
            .ok()?
            .into_iter()
            .find(|e| e.seq == target_seq && e.entity == entity && e.row_id == row_id)
            .and_then(|e| e.data)
    }

    /// Current highest assigned sequence number. Reads the seq counter
    /// without consulting the events deque, so it's correct even when
    /// the oldest events have been evicted under capacity pressure.
    /// Returns 0 when no events have been appended.
    ///
    /// Used by the action HTTP handler to bracket "events generated
    /// during this action" (capture pre_seq, run action, capture
    /// post_seq) and emit a `X-Pylon-Change-Seq` header so the SDK
    /// can pull immediately if WS broadcast hasn't caught up yet.
    pub fn current_seq(&self) -> u64 {
        *self.seq.lock().unwrap()
    }

    /// Append a typed change record. Returns the full `ChangeEvent`
    /// (seq, entity, row_id, kind, data, timestamp) so callers can
    /// hand it straight to the broadcast notifier without re-
    /// assembling the fields and accidentally diverging from the log
    /// entry's shape.
    ///
    /// Prefer this over `append`: the typed variant catches shape
    /// errors (e.g. emitting an Insert without the post-insert row) at
    /// the call site instead of producing a partial event that the
    /// per-client policy filter then rejects, leaving subscribers
    /// silently desynced.
    pub fn record(&self, entity: &str, row_id: &str, change: ChangeRecord) -> ChangeEvent {
        let kind = change.kind();
        let (data, prev_data) = change.into_parts();
        self.append_with_prev(entity, row_id, kind, data, prev_data)
    }

    /// Append a change event. Returns the assigned sequence number.
    ///
    /// Prefer `record` or `append_with_prev` for new call sites —
    /// `append` is preserved for legacy code that doesn't have
    /// `prev_data` in scope.
    pub fn append(
        &self,
        entity: &str,
        row_id: &str,
        kind: ChangeKind,
        data: Option<serde_json::Value>,
    ) -> u64 {
        self.append_with_prev(entity, row_id, kind, data, None).seq
    }

    /// Append a change event with optional `prev_data`. Returns the
    /// full `ChangeEvent` so callers can hand it straight to the
    /// broadcaster.
    ///
    /// Lock order is `events` → `seq` (matches `pull()`'s order so
    /// concurrent append + pull don't deadlock).
    ///
    /// Invariant: `prev_data` is persisted in the retained log
    /// entry. /api/sync/pull's visibility-flip filter reads it to
    /// synthesize Delete tombstones for clients whose reconnect
    /// straddled the ownership transition.
    pub fn append_with_prev(
        &self,
        entity: &str,
        row_id: &str,
        kind: ChangeKind,
        data: Option<serde_json::Value>,
        prev_data: Option<serde_json::Value>,
    ) -> ChangeEvent {
        let event = ChangeEvent {
            seq: 0,
            entity: entity.to_string(),
            row_id: row_id.to_string(),
            kind,
            data,
            prev_data,
            timestamp: String::new(),
        };
        self.append_all(vec![event])
            .pop()
            .expect("append_all returns one event per event")
    }

    /// Set each event's timestamp, and drop an update's pre-update row when
    /// no reader needs it (see [`ChangeLog::with_prev_data_filter`]). Call
    /// before the events are logged, so the log row and the broadcast carry
    /// the same event.
    pub fn prepare(&self, events: &mut [ChangeEvent]) {
        let timestamp = now_iso8601();
        for event in events.iter_mut() {
            event.timestamp = timestamp.clone();
            if let (Some(filter), Some(pre), Some(post)) =
                (&self.prev_data_filter, &event.prev_data, &event.data)
            {
                if !filter(&event.entity, pre, post) {
                    event.prev_data = None;
                }
            }
        }
    }

    /// Add the events of a committed write and fire the sinks. Returns the
    /// events as added.
    ///
    /// - Events with numbers were numbered and logged by the write
    ///   transaction. They keep their numbers ([`ChangeLog::append_committed`]).
    /// - Events with `seq == 0` come from a store without a durable log
    ///   (Workers D1, test stores). They are numbered here
    ///   ([`ChangeLog::append_all`]).
    pub fn publish(&self, events: Vec<ChangeEvent>) -> Vec<ChangeEvent> {
        match events.first() {
            None => events,
            Some(first) if first.seq > 0 => {
                debug_assert!(
                    events.iter().all(|e| e.seq > 0),
                    "a write published numbered and unnumbered events together"
                );
                self.append_committed(events.clone());
                events
            }
            Some(_) => self.append_all(events),
        }
    }

    /// Number events in memory, add them in order, and fire the sinks.
    /// Returns the events as appended.
    ///
    /// Only for a log whose writes are not numbered by a transaction: no
    /// durable store, no committed events. Mixing the two would hand out a
    /// number twice.
    ///
    /// Lock order is `events` → `seq` (matches `pull()`'s order so
    /// concurrent append + pull don't deadlock).
    pub fn append_all(&self, mut pending: Vec<ChangeEvent>) -> Vec<ChangeEvent> {
        debug_assert!(
            self.store.is_none()
                && !self
                    .has_committed_events
                    .load(std::sync::atomic::Ordering::Acquire),
            "in-memory numbering on a change log whose writes are numbered by a transaction"
        );
        if pending.is_empty() {
            return pending;
        }
        self.prepare(&mut pending);
        let mut events = self.events.lock().unwrap();
        let mut seq = self.seq.lock().unwrap();
        for event in pending.iter_mut() {
            *seq += 1;
            event.seq = *seq;
            self.held_bytes
                .fetch_add(event_bytes(event), std::sync::atomic::Ordering::Relaxed);
            events.push_back(event.clone());
        }
        self.evict(&mut events);
        drop(seq);
        drop(events);
        for event in &pending {
            for sink in &self.sinks {
                sink.push(event);
            }
        }
        self.wake();
        pending
    }

    /// Allow holes in sequence numbers at or below `floor` when serving a
    /// delta. Set it at boot to the highest number assigned before
    /// numbering moved into the write transaction: the old allocator
    /// reserved numbers it never used, and the old persister could drop
    /// events. Numbers above the floor have no holes.
    pub fn with_gap_floor(self, floor: u64) -> Self {
        self.gap_floor
            .store(floor, std::sync::atomic::Ordering::Release);
        self
    }

    /// Add events that a committed transaction already numbered and
    /// wrote to the durable log. Keeps each event's `seq` and
    /// `timestamp`, inserts in seq order, and does not write to the
    /// store. Fires the sinks.
    ///
    /// Two transactions can finish in a different order than their
    /// numbers. `pull` serves only an unbroken run of numbers, so a
    /// reader never moves past an event that is still on its way here.
    pub fn append_committed(&self, committed: Vec<ChangeEvent>) {
        if committed.is_empty() {
            return;
        }
        self.has_committed_events
            .store(true, std::sync::atomic::Ordering::Release);
        let mut events = self.events.lock().unwrap();
        let mut seq = self.seq.lock().unwrap();
        for event in &committed {
            if event.seq > *seq {
                *seq = event.seq;
            }
            self.held_bytes
                .fetch_add(event_bytes(event), std::sync::atomic::Ordering::Relaxed);
            match events.back() {
                Some(last) if event.seq < last.seq => {
                    let pos = events.partition_point(|e| e.seq <= event.seq);
                    events.insert(pos, event.clone());
                }
                _ => events.push_back(event.clone()),
            }
        }
        self.evict(&mut events);
        drop(seq);
        drop(events);
        for event in &committed {
            for sink in &self.sinks {
                sink.push(event);
            }
        }
        self.wake();
    }

    /// Append a change event RECEIVED FROM A PEER over the cluster bus,
    /// preserving its original seq. The local seq counter advances to
    /// max(local_seq, event.seq) so `current_seq()` reflects the most
    /// recent globally-observed seq across all instances.
    ///
    /// Invariant: every peer event MUST be appended to the local log
    /// (not just rebroadcast). A client connected to machine B that
    /// advances its cursor to a seq machine A assigned (say 1000)
    /// then re-pulls from B (local counter at 200) would otherwise
    /// hit `cursor.last_seq > current_seq` and resync. Mirroring
    /// peer seqs into the local log closes the gap: B's
    /// `current_seq` reflects A's 1000 once observed.
    ///
    /// This is NOT a substitute for a truly globally-monotonic seq
    /// (Postgres SERIAL or similar) — concurrent appends on A and B
    /// can still produce duplicate seqs locally on each instance. But
    /// for the common case (cluster bus delivers in order, instances
    /// only write to their own log), it converges the visible seq
    /// space across nodes.
    pub fn append_peer(&self, event: ChangeEvent) {
        let mut events = self.events.lock().unwrap();
        let mut seq = self.seq.lock().unwrap();
        self.has_peer_events
            .store(true, std::sync::atomic::Ordering::Release);
        if event.seq > *seq {
            *seq = event.seq;
        }
        let bytes = event_bytes(&event);
        // Maintain ascending `seq` order so `pull()`'s binary search
        // (`partition_point(|e| e.seq <= since)`) never skips a lower-seq peer
        // event that arrived after a higher-seq event.
        match events.back() {
            Some(last) if event.seq < last.seq => {
                let pos = events.partition_point(|e| e.seq <= event.seq);
                self.held_bytes
                    .fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
                events.insert(pos, event);
            }
            _ => {
                self.held_bytes
                    .fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
                events.push_back(event);
            }
        }
        self.evict(&mut events);
        drop(seq);
        drop(events);
        self.wake();
    }

    /// Install the hook called after events are added to the ring
    /// (`append_committed`, `append_all`, `append_peer`), after the
    /// ring's locks are released. It must not block. One hook; a second
    /// call replaces the first.
    pub fn set_wake(&self, hook: WakeHook) {
        *self.wake.write().unwrap_or_else(|p| p.into_inner()) = Some(hook);
    }

    /// A peer committed change `seq`, and its event is not coming. The live
    /// dispatcher reads it from the durable log.
    pub fn note_peer_seq(&self, seq: u64) {
        {
            let mut head = self.seq.lock().unwrap();
            *head = (*head).max(seq);
        }
        self.has_peer_events
            .store(true, std::sync::atomic::Ordering::Release);
        self.wake();
    }

    fn wake(&self) {
        let hook = self
            .wake
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(std::sync::Arc::clone);
        if let Some(hook) = hook {
            hook();
        }
    }

    /// The ring's events after `through`, up to `max`, while each follows
    /// the one before it (holes at or below the gap floor allowed). When
    /// the ring holds a later number that does not follow, `next` is it.
    /// Unlike [`ChangeLog::pull`], a `through` of 0 needs number 1.
    pub fn ring_run_after(&self, through: u64, max: usize) -> RingRun {
        let floor = self.gap_floor.load(std::sync::atomic::Ordering::Acquire);
        let events = self.events.lock().unwrap();
        let start = events.partition_point(|e| e.seq <= through);
        let mut run = RingRun::default();
        let mut prev = through;
        for event in events.range(start..) {
            if run.events.len() == max {
                break;
            }
            // A peer event can reach the ring twice.
            if event.seq <= prev {
                continue;
            }
            if !follows(prev, event.seq, floor) {
                run.next = Some(event.seq);
                break;
            }
            prev = event.seq;
            run.events.push(event.clone());
        }
        run
    }

    /// Live delivery skipped events at or below `head`: every live
    /// connection is being closed, and a pull from a cursor below `head`
    /// now resyncs. A cursor of 0 (a fresh client) is not affected.
    pub fn require_resync_below(&self, head: u64) {
        self.resync_below
            .fetch_max(head, std::sync::atomic::Ordering::AcqRel);
    }

    /// The durable log's events after `through`, up to `limit`, for a
    /// range the ring does not hold. Reads outside the ring's locks.
    /// Without a durable log, the events are missing.
    pub fn fill_after(&self, through: u64, limit: usize) -> Fill {
        let Some(store) = self.store.as_ref() else {
            return Fill::Missing {
                head: self.current_seq(),
            };
        };
        let floor = self.gap_floor.load(std::sync::atomic::Ordering::Acquire);
        let stored = match store.pull_range(through, limit) {
            Ok(stored) => stored,
            Err(e) => return Fill::Failed(e),
        };
        // Deliver no number a client could not pull from as its cursor.
        // A store with a head read (Postgres) serves cursors up to its
        // head, read after the range so it covers every event read; the
        // read also raises this log's number to it. Otherwise (SQLite)
        // the limit is this log's number, which publication raises.
        if let StoreHead::Unavailable = self.read_head() {
            return Fill::Failed(StoreReadError::Unavailable);
        }
        let head = self.current_seq();
        let mut run = Vec::new();
        let mut prev = through;
        for event in stored {
            if event.seq <= prev {
                continue;
            }
            if event.seq > head || !follows(prev, event.seq, floor) {
                break;
            }
            prev = event.seq;
            run.push(event);
        }
        if run.is_empty() {
            Fill::Missing { head }
        } else {
            Fill::Run(run)
        }
    }

    /// Pull changes since a cursor, up to a limit.
    ///
    /// Returns `Err(PullError::ResyncRequired)` when the caller's cursor has
    /// fallen off the back of the retention window — i.e. the cursor's
    /// `last_seq` is lower than the oldest seq we still remember. Previously
    /// this case was silent: `pull` would return the surviving tail and
    /// advance the cursor, so the client converged to a state that skipped
    /// the evicted events entirely. That's a permanent correctness bug;
    /// clients should instead do a full re-sync from entity list state.
    pub fn pull(&self, cursor: &SyncCursor, limit: usize) -> Result<PullResponse, PullError> {
        // Live delivery skipped events below this number: a client may
        // hold any cursor below it without having seen them.
        let resync_below = self.resync_below.load(std::sync::atomic::Ordering::Acquire);
        if cursor.last_seq > 0 && cursor.last_seq < resync_below {
            return Err(PullError::ResyncRequired {
                oldest_seq: resync_below.saturating_add(1),
                cursor: cursor.clone(),
            });
        }
        let events = self.events.lock().unwrap();
        let current_seq = *self.seq.lock().unwrap();
        let floor = self.gap_floor.load(std::sync::atomic::Ordering::Acquire);
        if limit == 0 {
            drop(events);
            let more =
                cursor.last_seq < current_seq || self.store_may_hold_after(floor, cursor.last_seq);
            return Ok(self.page(cursor, Vec::new(), more));
        }

        // A cursor ahead of every number this ring has seen is valid when
        // another server committed that number. Otherwise it comes from an
        // earlier log lifetime: force a resync. When the head cannot be
        // read, fail the pull and let the client retry the cursor.
        if cursor.last_seq > current_seq {
            drop(events);
            return match self.read_head() {
                StoreHead::At(head) if cursor.last_seq <= head => {
                    self.pull_store(cursor, limit, Vec::new(), None, head, true, 0)
                }
                StoreHead::Unavailable => Err(PullError::Store(StoreReadError::Unavailable)),
                _ => Err(PullError::ResyncRequired {
                    oldest_seq: current_seq.saturating_add(1),
                    cursor: cursor.clone(),
                }),
            };
        }

        // Serve from the ring only while each number follows the previous
        // one. A missing number is an event evicted from the ring, or one
        // committed on another server that has not reached this ring yet.
        // Advancing past it would skip it forever. A cursor of 0 belongs to
        // a fresh client, which takes whatever the ring holds.
        //
        // Below the floor (numbers from the old allocator) a jump can be a
        // hole the old allocator left. The ring evicts only from its front,
        // so when the front is at most `cursor + 1` the ring holds every
        // number after the cursor and its jumps below the floor are holes.
        // When the front is further on, numbers before it may be evicted
        // events: with a durable log, any jump reads the log, and only its
        // unbroken result may cross a hole.
        let front_seq = events.front().map(|e| e.seq).unwrap_or(0);
        let ring_covers_cursor = front_seq <= cursor.last_seq.saturating_add(1);
        let ring_floor = if self.store.is_none() || ring_covers_cursor {
            floor
        } else {
            0
        };
        let start = events.partition_point(|e| e.seq <= cursor.last_seq);
        let ring_next = events.get(start).map(|e| e.seq);
        let mut changes: Vec<ChangeEvent> = Vec::new();
        let mut gap = false;
        let mut prev = cursor.last_seq;
        for event in events.range(start..) {
            if changes.len() == limit {
                break;
            }
            let fresh_start = cursor.last_seq == 0 && changes.is_empty();
            if !fresh_start && !follows(prev, event.seq, ring_floor) {
                gap = true;
                break;
            }
            prev = event.seq;
            changes.push(event.clone());
        }
        let ring_has_more = start + changes.len() < events.len();
        drop(events);

        if gap {
            return self.pull_store(
                cursor,
                limit,
                changes,
                ring_next,
                current_seq,
                false,
                front_seq,
            );
        }
        if ring_has_more {
            return Ok(self.page(cursor, changes, true));
        }
        // The ring holds nothing past this page. Another server may have
        // committed more, and its events may not reach this ring (the
        // cluster bus can drop them), so check the store before saying so.
        // A store only this process writes has this log's number as its
        // head: a head past the ring means the ring is missing events (its
        // boot load stopped at one it could not read).
        let last_seq = changes.last().map_or(cursor.last_seq, |e| e.seq);
        let head = match self.read_head() {
            StoreHead::At(head) => Some(head),
            StoreHead::Unsupported if self.store.is_some() => Some(current_seq),
            StoreHead::Unsupported => None,
            // Whether more was committed is unknown: never report the
            // client current.
            StoreHead::Unavailable if changes.is_empty() => {
                return Err(PullError::Store(StoreReadError::Unavailable));
            }
            StoreHead::Unavailable => return Ok(self.page(cursor, changes, true)),
        };
        match head {
            Some(head) if head > floor && head > last_seq && changes.is_empty() => {
                self.pull_store(cursor, limit, changes, None, head, true, front_seq)
            }
            Some(head) if head > floor && head > last_seq => Ok(self.page(cursor, changes, true)),
            // A head at or below the floor can be a number the old
            // allocator took and never logged, or an event the ring did not
            // load because it could not read it. The log tells them apart.
            Some(head) if head > last_seq && changes.is_empty() => {
                self.pull_below_floor(cursor, limit, head)
            }
            _ => Ok(self.page(cursor, changes, false)),
        }
    }

    /// Read the log after `cursor` up to a `head` at or below the gap
    /// floor. Jumps below the floor are holes the old allocator left, so
    /// the events need not follow each other; an empty log means `head`
    /// was never logged and the client is current.
    fn pull_below_floor(
        &self,
        cursor: &SyncCursor,
        limit: usize,
        head: u64,
    ) -> Result<PullResponse, PullError> {
        let Some(store) = self.store.as_ref() else {
            return Ok(self.page(cursor, Vec::new(), false));
        };
        let stored: Vec<ChangeEvent> = store
            .pull_range(cursor.last_seq, limit)
            .map_err(PullError::Store)?
            .into_iter()
            .take_while(|e| e.seq <= head)
            .collect();
        let more = stored.last().is_some_and(|e| e.seq < head);
        Ok(self.page(cursor, stored, more))
    }

    /// Read the store's head, and raise this log's number to it, so the
    /// code that compares a client's number with [`ChangeLog::current_seq`]
    /// accepts numbers other servers committed.
    fn read_head(&self) -> StoreHead {
        let Some(store) = self.store.as_ref() else {
            return StoreHead::Unsupported;
        };
        let head = self.head_read.read(store.as_ref());
        // Another server redacted logged events: the ring may hold copies.
        let stored = store.redactions();
        let mut applied = self.redactions.lock().unwrap_or_else(|p| p.into_inner());
        if stored > *applied {
            self.reload_ring(store.as_ref());
            *applied = stored;
        }
        drop(applied);
        if let StoreHead::At(at) = head {
            let mut seq = self.seq.lock().unwrap();
            if at > *seq {
                *seq = at;
            }
        }
        head
    }

    /// Whether the store may hold events after `last`: its head is past
    /// it and above the gap floor, or the head cannot be read. A head at
    /// or below the floor can be a number the old allocator took and never
    /// logged, and every event another server commits is above the floor.
    fn store_may_hold_after(&self, floor: u64, last: u64) -> bool {
        match self.read_head() {
            StoreHead::At(head) => head > floor && head > last,
            StoreHead::Unavailable => true,
            StoreHead::Unsupported => false,
        }
    }

    /// The last committed number, from the store's head when several
    /// servers write it, else [`ChangeLog::current_seq`]. For a position a
    /// client starts from: a snapshot, a new stream.
    pub fn durable_seq(&self) -> u64 {
        self.read_head();
        self.current_seq()
    }

    fn page(&self, cursor: &SyncCursor, changes: Vec<ChangeEvent>, has_more: bool) -> PullResponse {
        let last_seq = changes.last().map_or(cursor.last_seq, |e| e.seq);
        PullResponse {
            changes,
            cursor: SyncCursor { last_seq },
            has_more,
            log_epoch: self.log_epoch.clone(),
        }
    }

    /// Serve the events after `cursor` from the durable log. `ring` is the
    /// unbroken run the ring had after the cursor (possibly empty),
    /// `ring_next` the first number the ring holds after the cursor, `tip`
    /// the highest number known to be committed (`tip_is_durable` when it
    /// is the store's head), and `front_seq` the oldest number in the ring.
    #[allow(clippy::too_many_arguments)]
    fn pull_store(
        &self,
        cursor: &SyncCursor,
        limit: usize,
        ring: Vec<ChangeEvent>,
        ring_next: Option<u64>,
        tip: u64,
        tip_is_durable: bool,
        front_seq: u64,
    ) -> Result<PullResponse, PullError> {
        let Some(store) = self.store.as_ref() else {
            // No durable log to fill the gap. An empty run that starts
            // past `cursor + 1` means the ring evicted the events.
            if ring.is_empty() && cursor.last_seq > 0 && cursor.last_seq + 1 < front_seq {
                return Err(PullError::ResyncRequired {
                    oldest_seq: front_seq,
                    cursor: cursor.clone(),
                });
            }
            // Serve the unbroken run. The cursor stops before the gap, and
            // the next pull serves the rest once the missing event arrives.
            return Ok(self.page(cursor, ring, false));
        };
        let floor = self.gap_floor.load(std::sync::atomic::Ordering::Acquire);
        match store.pull_range(cursor.last_seq, limit) {
            // The read failed. Do not force a resync: a database blip would
            // send every reconnecting client into a full snapshot at once.
            // Serve the unbroken ring run and keep the cursor before the
            // gap; with no run to serve, the pull fails and the client
            // retries the same cursor.
            Err(e) if ring.is_empty() => Err(PullError::Store(e)),
            Err(_) => Ok(self.page(cursor, ring, true)),
            Ok(stored) => {
                let unbroken = stored.first().is_some_and(|first| {
                    cursor.last_seq == 0 || follows(cursor.last_seq, first.seq, floor)
                }) && stored
                    .windows(2)
                    .all(|w| follows(w[0].seq, w[1].seq, floor));
                // A log pruned past an event the ring still holds cannot
                // stand in for the ring: its page would skip that event.
                let pruned_past_ring = matches!(
                    (stored.first(), ring_next),
                    (Some(first), Some(next)) if first.seq > next
                );
                if unbroken && !pruned_past_ring && stored.len() >= ring.len() {
                    let last = stored.last().map_or(cursor.last_seq, |e| e.seq);
                    // A page that reaches this ring's tip may not reach
                    // the store's head.
                    let more =
                        last < tip || (!tip_is_durable && self.store_may_hold_after(floor, last));
                    return Ok(self.page(cursor, stored, more));
                }
                if !ring.is_empty() {
                    // The ring run is valid and reaches further than the
                    // durable log. Serve it; the next pull reads past it.
                    return Ok(self.page(cursor, ring, true));
                }
                if stored.is_empty() && cursor.last_seq >= tip {
                    // The cursor is at the newest committed number.
                    return Ok(self.page(cursor, ring, false));
                }
                // The durable log has no event after the cursor, or has a
                // hole above the legacy floor. The events were pruned or
                // lost, so a delta cannot cover them.
                eprintln!(
                    "[change_log] no unbroken delta after cursor={}; forcing client resync",
                    cursor.last_seq
                );
                Err(PullError::ResyncRequired {
                    oldest_seq: front_seq.max(cursor.last_seq + 1),
                    cursor: cursor.clone(),
                })
            }
        }
    }

    /// Get the total number of events in the log.
    pub fn len(&self) -> usize {
        self.events.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.lock().unwrap().is_empty()
    }
}

/// Whether `next` may directly follow `prev` in a delta. Numbers at or
/// below `floor` were assigned before numbering moved into the write
/// transaction, and may have holes. Above it, every number is used.
fn follows(prev: u64, next: u64, floor: u64) -> bool {
    next == prev + 1 || (next > prev && next <= floor + 1)
}

fn now_iso8601() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("{}Z", ts)
}

#[cfg(not(target_arch = "wasm32"))]
fn new_log_epoch() -> String {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("ep_{nanos:016x}_{seq:x}")
}

/// Workers-compatible epoch generator: `SystemTime::now()` panics on
/// `wasm32-unknown-unknown`, so mix an atomic counter with `RandomState`
/// entropy instead.
#[cfg(target_arch = "wasm32")]
fn new_log_epoch() -> String {
    use std::hash::{BuildHasher, Hasher};
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(seq);
    format!("ep_{:016x}_{seq:x}", h.finish())
}

fn row_lock_stripe(entity: &str, row_id: &str, stripes: usize) -> usize {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in entity.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash ^= 0x1f;
    hash = hash.wrapping_mul(0x100000001b3);
    for b in row_id.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    (hash as usize) % stripes
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn big_event(seq: u64, bytes: usize) -> ChangeEvent {
        ChangeEvent {
            seq,
            entity: "Message".into(),
            row_id: format!("r{seq}"),
            kind: ChangeKind::Update,
            data: Some(serde_json::json!({ "content": "x".repeat(bytes) })),
            prev_data: None,
            timestamp: "2026-01-01T00:00:00Z".into(),
        }
    }

    #[test]
    fn a_put_off_op_is_known_by_all_its_parts_and_the_oldest_are_dropped() {
        let log = ChangeLog::new();
        let capacity = log.op_tracker.lock().unwrap().capacity;
        let put_off = |op: &str, clean_to| {
            let deferral = Deferral {
                clean_to,
                ..Default::default()
            };
            log.defer_op(op, "Note", "n1", ChangeKind::Update, 5, deferral);
        };
        let known = |op: &str, entity, row, kind: ChangeKind, base| {
            let deferral = log.deferred_op(op, entity, row, &kind, base);
            deferral.map(|deferral| deferral.clean_to)
        };
        put_off("a", 7);
        put_off("a", 9);
        assert_eq!(known("a", "Note", "n1", ChangeKind::Update, 5), Some(9));
        assert_eq!(known("b", "Note", "n1", ChangeKind::Update, 5), None);
        assert_eq!(known("a", "Task", "n1", ChangeKind::Update, 5), None);
        assert_eq!(known("a", "Note", "n2", ChangeKind::Update, 5), None);
        assert_eq!(known("a", "Note", "n1", ChangeKind::Delete, 5), None);
        assert_eq!(known("a", "Note", "n1", ChangeKind::Update, 4), None);
        for n in 0..capacity {
            put_off(&format!("op{n}"), 8);
        }
        assert_eq!(known("a", "Note", "n1", ChangeKind::Update, 5), None);
        assert_eq!(known("op0", "Note", "n1", ChangeKind::Update, 5), Some(8));
        assert_eq!(log.op_tracker.lock().unwrap().deferred.len(), capacity);
    }

    #[test]
    fn byte_budget_evicts_the_oldest_events() {
        let log = ChangeLog::with_capacity(1_000).with_max_bytes(10_000);
        for _ in 0..10 {
            log.append(
                "Message",
                "r",
                ChangeKind::Update,
                Some(serde_json::json!({ "content": "x".repeat(3_000) })),
            );
        }
        let held = log.events.lock().unwrap().len();
        assert!(
            held <= 3,
            "held {held} events of ~3 KB under a 10 KB budget"
        );
        assert!(held >= 1);
        assert!(log.held_bytes() <= 10_000 + event_bytes(&big_event(0, 3_000)));
        // The newest event is always kept.
        assert_eq!(
            log.events.lock().unwrap().back().unwrap().seq,
            log.current_seq()
        );
    }

    #[test]
    fn one_event_over_the_budget_is_still_kept() {
        let log = ChangeLog::with_capacity(10).with_max_bytes(100);
        log.append(
            "Message",
            "r",
            ChangeKind::Update,
            Some(serde_json::json!({ "content": "x".repeat(5_000) })),
        );
        assert_eq!(log.events.lock().unwrap().len(), 1);
    }

    #[test]
    fn held_bytes_follow_eviction_by_count() {
        let log = ChangeLog::with_capacity(2);
        for _ in 0..5 {
            log.append(
                "Message",
                "r",
                ChangeKind::Insert,
                Some(serde_json::json!({ "a": 1 })),
            );
        }
        let events = log.events.lock().unwrap();
        let sum: usize = events.iter().map(event_bytes).sum();
        assert_eq!(events.len(), 2);
        assert_eq!(log.held_bytes(), sum);
    }

    #[test]
    fn event_bytes_tracks_json_size() {
        let e = big_event(1, 1_000);
        let serialized = serde_json::to_string(&e.data).unwrap().len();
        let estimate = json_bytes(e.data.as_ref().unwrap());
        assert!(
            estimate >= serialized - 4 && estimate <= serialized + 16,
            "estimate {estimate} vs {serialized}"
        );
    }

    #[test]
    fn event_bytes_tracks_escaped_json_size() {
        let mixed = "quote\"slash\\nl\ncr\rtab\tbs\x08ff\x0cctrl\x00\x01\x1futf8é🚀";
        assert_eq!(
            json_string_bytes(mixed),
            serde_json::to_string(mixed).unwrap().len()
        );

        let control_blob: String = std::iter::repeat_n('\x01', 16 * 1024).collect();
        let val = serde_json::json!({
            "k\"\\\x01": control_blob,
            "mixed": mixed,
        });
        let serialized = serde_json::to_string(&val).unwrap().len();
        let estimate = json_bytes(&val);
        assert!(
            estimate >= serialized && estimate <= serialized + 16,
            "escaped estimate {estimate} vs serialized {serialized}"
        );
    }

    #[test]
    fn empty_log() {
        let log = ChangeLog::new();
        assert!(log.is_empty());
        assert_eq!(log.len(), 0);
    }

    #[derive(Debug, Default)]
    struct RecordingSink {
        seen: Mutex<Vec<ChangeEvent>>,
    }
    impl ChangeLogSink for RecordingSink {
        fn push(&self, event: &ChangeEvent) {
            self.seen.lock().unwrap().push(event.clone());
        }
    }

    #[test]
    fn sinks_fire_for_local_appends_with_real_seq_and_prev_data() {
        let sink = std::sync::Arc::new(RecordingSink::default());
        let log = ChangeLog::new().with_sink(sink.clone());
        log.append(
            "Todo",
            "t1",
            ChangeKind::Insert,
            Some(serde_json::json!({"a": 1})),
        );
        log.append_with_prev(
            "Todo",
            "t1",
            ChangeKind::Update,
            Some(serde_json::json!({"a": 2})),
            Some(serde_json::json!({"a": 1})),
        );
        let seen = sink.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].seq, 1);
        assert_eq!(seen[1].seq, 2);
        // prev_data reaches the sink (the relay needs it for the
        // visibility-flip tombstone check) and timestamps are real.
        assert_eq!(seen[1].prev_data, Some(serde_json::json!({"a": 1})));
        assert!(!seen[1].timestamp.is_empty());
    }

    #[test]
    fn sinks_do_not_fire_for_peer_events() {
        let sink = std::sync::Arc::new(RecordingSink::default());
        let log = ChangeLog::new().with_sink(sink.clone());
        log.append_peer(ChangeEvent {
            seq: 7,
            entity: "Todo".into(),
            row_id: "t9".into(),
            kind: ChangeKind::Insert,
            data: None,
            prev_data: None,
            timestamp: "2026-01-01T00:00:00Z".into(),
        });
        assert!(sink.seen.lock().unwrap().is_empty());
        // But the peer event is in the local log (existing invariant).
        assert_eq!(log.current_seq(), 7);
    }

    #[test]
    fn append_and_pull() {
        let log = ChangeLog::new();
        log.append(
            "User",
            "u1",
            ChangeKind::Insert,
            Some(serde_json::json!({"name": "Alice"})),
        );
        log.append(
            "User",
            "u2",
            ChangeKind::Insert,
            Some(serde_json::json!({"name": "Bob"})),
        );

        assert_eq!(log.len(), 2);

        let resp = log.pull(&SyncCursor::beginning(), 100).unwrap();
        assert_eq!(resp.changes.len(), 2);
        assert_eq!(resp.cursor.last_seq, 2);
        assert!(!resp.has_more);
    }

    #[test]
    fn pull_with_cursor() {
        let log = ChangeLog::new();
        log.append("User", "u1", ChangeKind::Insert, None);
        log.append("User", "u2", ChangeKind::Insert, None);
        log.append("User", "u3", ChangeKind::Insert, None);

        // Pull from seq 1 — should get events 2 and 3.
        let resp = log.pull(&SyncCursor { last_seq: 1 }, 100).unwrap();
        assert_eq!(resp.changes.len(), 2);
        assert_eq!(resp.changes[0].seq, 2);
        assert_eq!(resp.changes[1].seq, 3);
    }

    #[test]
    fn pull_with_limit() {
        let log = ChangeLog::new();
        log.append("User", "u1", ChangeKind::Insert, None);
        log.append("User", "u2", ChangeKind::Insert, None);
        log.append("User", "u3", ChangeKind::Insert, None);

        let resp = log.pull(&SyncCursor::beginning(), 2).unwrap();
        assert_eq!(resp.changes.len(), 2);
        assert!(resp.has_more);
        assert_eq!(resp.cursor.last_seq, 2);

        // Continue pulling.
        let resp2 = log.pull(&resp.cursor, 2).unwrap();
        assert_eq!(resp2.changes.len(), 1);
        assert!(!resp2.has_more);
    }

    #[test]
    fn caught_up_tip_pull_returns_nothing_and_no_more() {
        // The realtime steady state: a client whose cursor is AT the newest seq
        // pulls and gets an empty page with has_more=false. The binary-search
        // path must short-circuit here (start == len) instead of scanning.
        let log = ChangeLog::new();
        for i in 0..50 {
            log.append("User", &format!("u{i}"), ChangeKind::Insert, None);
        }
        let tip = log.pull(&SyncCursor::beginning(), 1000).unwrap();
        assert_eq!(tip.cursor.last_seq, 50);
        assert!(!tip.has_more);

        // Now caught up — re-pull from the tip cursor: empty, no more.
        let again = log.pull(&tip.cursor, 1000).unwrap();
        assert!(again.changes.is_empty());
        assert!(!again.has_more);
        assert_eq!(again.cursor.last_seq, 50, "cursor holds at the tip");
    }

    #[test]
    fn binary_search_pull_matches_linear_filter_at_every_cursor() {
        // Property: the partition_point + range page must equal the naive
        // `filter(seq > cursor).take(limit)` for EVERY cursor position and a
        // couple of limits, and has_more must equal "events remain past the
        // page". Guards the O(log N) rewrite against off-by-one vs the old
        // O(N) linear scan.
        let n: u64 = 200;
        let log = ChangeLog::new();
        for i in 0..n {
            log.append("E", &format!("r{i}"), ChangeKind::Insert, None);
        }
        let all: Vec<u64> = (1..=n).collect(); // seqs are 1..=n, ascending

        for &limit in &[1usize, 7, 50, 1000] {
            for cursor in 0..=n {
                let resp = log.pull(&SyncCursor { last_seq: cursor }, limit).unwrap();
                let expected: Vec<u64> = all
                    .iter()
                    .copied()
                    .filter(|&s| s > cursor)
                    .take(limit)
                    .collect();
                let got: Vec<u64> = resp.changes.iter().map(|e| e.seq).collect();
                assert_eq!(got, expected, "cursor={cursor} limit={limit}");

                let expected_more = all
                    .iter()
                    .any(|&s| s > expected.last().copied().unwrap_or(cursor));
                assert_eq!(
                    resp.has_more, expected_more,
                    "has_more cursor={cursor} limit={limit}"
                );
            }
        }
    }

    #[test]
    fn change_kinds() {
        let log = ChangeLog::new();
        log.append(
            "Todo",
            "t1",
            ChangeKind::Insert,
            Some(serde_json::json!({"title": "Test"})),
        );
        log.append(
            "Todo",
            "t1",
            ChangeKind::Update,
            Some(serde_json::json!({"title": "Updated"})),
        );
        log.append("Todo", "t1", ChangeKind::Delete, None);

        let resp = log.pull(&SyncCursor::beginning(), 100).unwrap();
        assert_eq!(resp.changes[0].kind, ChangeKind::Insert);
        assert_eq!(resp.changes[1].kind, ChangeKind::Update);
        assert_eq!(resp.changes[2].kind, ChangeKind::Delete);
        assert!(resp.changes[2].data.is_none());
    }

    #[test]
    fn sequence_numbers_are_monotonic() {
        let log = ChangeLog::new();
        let s1 = log.append("A", "1", ChangeKind::Insert, None);
        let s2 = log.append("B", "2", ChangeKind::Insert, None);
        let s3 = log.append("C", "3", ChangeKind::Insert, None);
        assert_eq!(s1, 1);
        assert_eq!(s2, 2);
        assert_eq!(s3, 3);
    }

    #[test]
    fn serialization_roundtrip() {
        let event = ChangeEvent {
            seq: 1,
            entity: "User".into(),
            row_id: "u1".into(),
            kind: ChangeKind::Insert,
            data: Some(serde_json::json!({"name": "Test"})),
            prev_data: None,
            timestamp: "2024-01-01T00:00:00Z".into(),
        };
        let json = serde_json::to_string(&event).unwrap();
        let parsed: ChangeEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(event, parsed);
    }

    // -- Edge cases --

    #[test]
    fn pull_from_future_cursor_requires_resync() {
        // A cursor whose last_seq is greater than the log's current seq
        // counter is from a previous server lifetime (the in-memory log
        // reset on restart). The server must force resync — silently
        // returning an empty tail here used to wedge clients forever.
        let log = ChangeLog::new();
        log.append("User", "u1", ChangeKind::Insert, None);
        let err = log
            .pull(&SyncCursor { last_seq: 999 }, 100)
            .expect_err("future cursors must signal resync");
        match err {
            PullError::Store(e) => panic!("unexpected store error {e:?}"),
            PullError::ResyncRequired { cursor, .. } => {
                assert_eq!(cursor.last_seq, 999);
            }
        }
    }

    #[test]
    fn pull_limit_zero_returns_empty() {
        let log = ChangeLog::new();
        log.append("User", "u1", ChangeKind::Insert, None);
        let resp = log.pull(&SyncCursor::beginning(), 0).unwrap();
        assert!(resp.changes.is_empty());
    }

    #[test]
    fn pull_with_evicted_cursor_requires_resync() {
        // Capacity 2 — we keep only the most recent 2. After seq 1..4 are
        // appended the oldest retained is seq 3.
        let log = ChangeLog::with_capacity(2);
        log.append("A", "1", ChangeKind::Insert, None);
        log.append("A", "2", ChangeKind::Insert, None);
        log.append("A", "3", ChangeKind::Insert, None);
        log.append("A", "4", ChangeKind::Insert, None);

        // Client knew up to seq 1 — seq 2 is unrecoverable, so RESYNC.
        let err = log.pull(&SyncCursor { last_seq: 1 }, 100).unwrap_err();
        match err {
            PullError::Store(e) => panic!("unexpected store error {e:?}"),
            PullError::ResyncRequired { oldest_seq, .. } => {
                assert_eq!(oldest_seq, 3);
            }
        }
    }

    #[test]
    fn fresh_cursor_zero_never_resyncs() {
        // Regression: previously cursor=0 would 410 if the seeded entity
        // replay had been evicted, and the React client handled it by
        // resetting to cursor=0 and re-pulling — infinite loop. cursor=0
        // is "I just connected, give me what you have"; never 410.
        let log = ChangeLog::with_capacity(2);
        log.append("A", "1", ChangeKind::Insert, None);
        log.append("A", "2", ChangeKind::Insert, None);
        log.append("A", "3", ChangeKind::Insert, None);
        log.append("A", "4", ChangeKind::Insert, None);
        // Front is now seq 3 (1+2 evicted). Old behavior: 410 because
        // 0+1 < 3. New: succeed and return what we have.
        let resp = log
            .pull(&SyncCursor { last_seq: 0 }, 100)
            .expect("cursor=0 must never resync — no infinite loop");
        assert_eq!(resp.changes.len(), 2);
        assert_eq!(resp.changes[0].seq, 3);
    }

    #[test]
    fn pull_with_cursor_at_eviction_boundary_is_ok() {
        // Capacity 2 retains seq 2..3 after appending 1..3.
        let log = ChangeLog::with_capacity(2);
        log.append("A", "1", ChangeKind::Insert, None);
        log.append("A", "2", ChangeKind::Insert, None);
        log.append("A", "3", ChangeKind::Insert, None);
        // Client cursor=1, next event is seq 2 — exactly what we have.
        let resp = log.pull(&SyncCursor { last_seq: 1 }, 100).unwrap();
        assert_eq!(resp.changes.len(), 2);
    }

    #[test]
    fn delete_event_has_no_data() {
        let log = ChangeLog::new();
        log.append("User", "u1", ChangeKind::Delete, None);
        let resp = log.pull(&SyncCursor::beginning(), 100).unwrap();
        assert!(resp.changes[0].data.is_none());
    }

    #[test]
    fn concurrent_appends_get_unique_seqs() {
        let log = ChangeLog::new();
        let s1 = log.append("A", "1", ChangeKind::Insert, None);
        let s2 = log.append("A", "1", ChangeKind::Update, None);
        let s3 = log.append("A", "1", ChangeKind::Delete, None);
        assert!(s1 < s2);
        assert!(s2 < s3);
    }

    #[test]
    fn push_request_serialization() {
        let req = PushRequest {
            changes: vec![ClientChange {
                entity: "User".into(),
                row_id: "u1".into(),
                kind: ChangeKind::Insert,
                data: Some(serde_json::json!({"name": "Alice"})),
                op_id: None,
                base_seq: None,
                base_epoch: None,
            }],
            client_id: Some("cl_123".into()),
            expected_user: None,
        };
        let json = serde_json::to_string(&req).unwrap();
        let parsed: PushRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.changes.len(), 1);
        assert_eq!(parsed.changes[0].entity, "User");
        assert_eq!(parsed.client_id.as_deref(), Some("cl_123"));
    }

    #[test]
    fn push_request_accepts_missing_client_id() {
        // Legacy clients that don't send client_id must still parse.
        let json = r#"{"changes":[]}"#;
        let parsed: PushRequest = serde_json::from_str(json).unwrap();
        assert!(parsed.client_id.is_none());
        assert_eq!(parsed.expected_user, None);
    }

    #[test]
    fn push_request_keeps_an_anonymous_client_apart_from_one_that_does_not_say() {
        let expected = |json: &str| {
            serde_json::from_str::<PushRequest>(json)
                .unwrap()
                .expected_user
        };
        assert_eq!(
            expected(r#"{"changes":[],"expected_user":null}"#),
            Some(None)
        );
        assert_eq!(
            expected(r#"{"changes":[],"expected_user":"ada"}"#),
            Some(Some("ada".into()))
        );
    }

    // ---- op_id state machine ----

    // ---- typed change records ----

    #[test]
    fn record_insert_carries_full_row() {
        let log = ChangeLog::new();
        let event = log.record(
            "Todo",
            "t1",
            ChangeRecord::Insert {
                row: serde_json::json!({"id": "t1", "title": "Test"}),
            },
        );
        assert_eq!(event.seq, 1);
        assert_eq!(event.kind, ChangeKind::Insert);
        assert_eq!(event.data.as_ref().unwrap()["title"], "Test");
    }

    #[test]
    fn record_delete_carries_snapshot_for_policy_authz() {
        // Regression: tenant/owner-scoped delete events must include
        // the deleted row snapshot so WS subscribers' row-level read
        // policy can authorize delivery. A bare delete with None
        // forces entity-level policy and leaks "this row was here"
        // to clients that never saw the row.
        let log = ChangeLog::new();
        let event = log.record(
            "PrivateNote",
            "n1",
            ChangeRecord::Delete {
                snapshot: Some(serde_json::json!({"ownerId": "u1", "body": "secret"})),
            },
        );
        assert_eq!(event.kind, ChangeKind::Delete);
        assert!(event.data.is_some());
        assert_eq!(event.data.as_ref().unwrap()["ownerId"], "u1");
    }

    #[test]
    fn record_update_persists_prev_data_in_log() {
        // The retained event MUST carry prev_data so /api/sync/pull
        // can run the visibility-flip dual-check on reconnect /
        // missed-event recovery. Without persistence, pull saw an
        // Update without prev_data, denied it for the previous
        // owner, and never tombstoned the row.
        let log = ChangeLog::new();
        log.record(
            "Doc",
            "d1",
            ChangeRecord::Update {
                row: serde_json::json!({"id": "d1", "ownerId": "u_new"}),
                prev: Some(serde_json::json!({"id": "d1", "ownerId": "u_old"})),
            },
        );
        let resp = log.pull(&SyncCursor::beginning(), 100).unwrap();
        assert_eq!(resp.changes.len(), 1);
        let stored = &resp.changes[0];
        assert_eq!(stored.kind, ChangeKind::Update);
        assert_eq!(
            stored.prev_data.as_ref().unwrap()["ownerId"],
            "u_old",
            "prev_data must round-trip through the retained log",
        );
    }

    #[test]
    fn the_prev_data_filter_drops_rows_that_cannot_change_visibility() {
        // Only an ownerId change can hide the row from a subscriber.
        let log = ChangeLog::new().with_prev_data_filter(std::sync::Arc::new(
            |_entity: &str, pre: &serde_json::Value, post: &serde_json::Value| {
                pre["ownerId"] != post["ownerId"]
            },
        ));
        let update = |owner: &str, title: &str| ChangeRecord::Update {
            row: serde_json::json!({"id": "d1", "ownerId": owner, "title": title}),
            prev: Some(serde_json::json!({"id": "d1", "ownerId": "u1", "title": "a"})),
        };
        let kept = log.record("Doc", "d1", update("u2", "a"));
        let dropped = log.record("Doc", "d1", update("u1", "b"));
        assert_eq!(kept.prev_data.unwrap()["ownerId"], "u1");
        assert!(dropped.prev_data.is_none());
        let resp = log.pull(&SyncCursor::beginning(), 100).unwrap();
        assert!(resp.changes[0].prev_data.is_some());
        assert!(
            resp.changes[1].prev_data.is_none(),
            "the ring holds what was appended"
        );
    }

    #[test]
    fn newest_within_keeps_the_newest_events_that_fit() {
        let event = |seq: u64, text: &str| ChangeEvent {
            seq,
            entity: "Doc".into(),
            row_id: "d1".into(),
            kind: ChangeKind::Insert,
            data: Some(serde_json::json!({"text": text})),
            prev_data: None,
            timestamp: String::new(),
        };
        let big = "x".repeat(1000);
        let newest_first = vec![event(3, &big), event(2, &big), event(1, "small")];
        let one = event_bytes(&newest_first[0]);
        // Stops at the first event over the budget, even when an older one
        // would fit, and returns oldest first.
        let kept = newest_within(newest_first.clone(), one + one / 2);
        assert_eq!(kept.iter().map(|e| e.seq).collect::<Vec<_>>(), [3]);
        let kept = newest_within(newest_first.clone(), usize::MAX);
        assert_eq!(kept.iter().map(|e| e.seq).collect::<Vec<_>>(), [1, 2, 3]);
        // The newest event is kept even when it alone is over the budget.
        let kept = newest_within(newest_first, 1);
        assert_eq!(kept.iter().map(|e| e.seq).collect::<Vec<_>>(), [3]);
    }

    #[test]
    fn record_delete_with_none_snapshot_is_explicit() {
        // Permitted shape: a delete whose pre-snapshot was unrecoverable
        // (row was already gone, tenant purge, etc.). Compiles without
        // friction so call sites that genuinely can't supply a snapshot
        // can express that intent — and reviewers can flag any
        // gratuitous `snapshot: None` that should have captured the row.
        let log = ChangeLog::new();
        let event = log.record("Todo", "t1", ChangeRecord::Delete { snapshot: None });
        assert_eq!(event.kind, ChangeKind::Delete);
        assert!(event.data.is_none());
    }

    #[test]
    fn op_id_first_claim_proceeds() {
        let log = ChangeLog::new();
        match log.claim_op_id("op-1") {
            OpClaim::Proceed => {}
            other => panic!("expected Proceed, got {other:?}"),
        }
        // Still Pending until complete.
        assert!(!log.has_seen_op_id("op-1"));
    }

    #[test]
    fn op_id_concurrent_retry_during_pending_returns_inflight() {
        // Codex P1: pre-fix this returned `false` (deduped + claimed),
        // and if the first writer then errored, the retry was lost
        // because the claim was rolled back AFTER the retry had been
        // told "you're already done". InFlight lets the client try
        // again later.
        let log = ChangeLog::new();
        assert!(matches!(log.claim_op_id("op-1"), OpClaim::Proceed));
        match log.claim_op_id("op-1") {
            OpClaim::InFlight => {}
            other => panic!("expected InFlight while Pending, got {other:?}"),
        }
    }

    #[test]
    fn op_id_replay_after_apply_returns_cached_seq() {
        // The whole point of the redesign: a retry that arrives AFTER
        // the first write committed should learn the seq so the
        // client's optimistic ghost can adopt the canonical seq rather
        // than waiting for the WS rebroadcast.
        let log = ChangeLog::new();
        assert!(matches!(log.claim_op_id("op-1"), OpClaim::Proceed));
        log.complete_op_id("op-1", 42);
        match log.claim_op_id("op-1") {
            OpClaim::Replayed { seq: 42 } => {}
            other => panic!("expected Replayed{{42}}, got {other:?}"),
        }
        assert!(log.has_seen_op_id("op-1"));
    }

    #[test]
    fn op_tracker_complete_claimed_preserves_fifo_entry() {
        let mut tracker = OpTracker::with_capacity(2);
        assert!(matches!(tracker.claim("op-1"), OpClaim::Proceed));
        assert!(matches!(tracker.claim("op-2"), OpClaim::Proceed));

        tracker.complete("op-1", 42, None);

        assert_eq!(tracker.order, ["op-1", "op-2"]);
        assert_eq!(tracker.applied_seq("op-1"), Some(42));
    }

    #[test]
    fn op_tracker_complete_without_claim_respects_capacity() {
        let mut tracker = OpTracker::with_capacity(2);
        tracker.complete("op-1", 1, None);
        tracker.complete("op-2", 2, None);
        tracker.complete("op-3", 3, None);

        assert_eq!(tracker.order, ["op-2", "op-3"]);
        assert_eq!(tracker.applied_seq("op-1"), None);
        assert_eq!(tracker.applied_seq("op-2"), Some(2));
        assert_eq!(tracker.applied_seq("op-3"), Some(3));
    }

    #[test]
    fn op_id_forget_clears_pending_for_retry() {
        // Failure path: the writer errored, forget() runs, the next
        // claim from the client's retry must succeed (Proceed) — not
        // be silently swallowed as a stale claim.
        let log = ChangeLog::new();
        assert!(matches!(log.claim_op_id("op-1"), OpClaim::Proceed));
        log.forget_op_id("op-1");
        match log.claim_op_id("op-1") {
            OpClaim::Proceed => {}
            other => panic!("expected Proceed after forget, got {other:?}"),
        }
    }

    #[test]
    fn op_id_forget_does_not_clear_applied() {
        // Once an op_id is Applied it's immutable history — a stray
        // forget call (e.g. error after a successful broadcast) must
        // not let the client re-apply by retrying.
        let log = ChangeLog::new();
        assert!(matches!(log.claim_op_id("op-1"), OpClaim::Proceed));
        log.complete_op_id("op-1", 7);
        log.forget_op_id("op-1");
        match log.claim_op_id("op-1") {
            OpClaim::Replayed { seq: 7 } => {}
            other => panic!("Applied must survive forget, got {other:?}"),
        }
    }

    #[test]
    fn op_id_concurrent_claim_complete_does_not_deadlock() {
        // Regression for codex round-7: the previous design held
        // op_order during eviction (line ~349) then locked op_state,
        // while complete_op_id held op_state then tried to lock
        // op_order. Under capacity pressure two threads could form a
        // cycle. The combined-mutex design has only one lock order, so
        // this test exercises the path that used to deadlock and
        // checks it converges in bounded wall-clock.
        use std::sync::Arc;
        use std::thread;
        use std::time::Duration;

        let log = Arc::new(ChangeLog::new());
        let mut handles = Vec::new();
        let started = std::time::Instant::now();
        for thread_id in 0..8 {
            let log = Arc::clone(&log);
            handles.push(thread::spawn(move || {
                for i in 0..2_000 {
                    let op_id = format!("t{}-op{}", thread_id, i);
                    if matches!(log.claim_op_id(&op_id), OpClaim::Proceed) {
                        // Half complete, half forget — both paths now
                        // share the same mutex with claim.
                        if i % 2 == 0 {
                            log.complete_op_id(&op_id, i as u64);
                        } else {
                            log.forget_op_id(&op_id);
                        }
                    }
                }
            }));
        }
        for h in handles {
            h.join().expect("worker panicked");
        }
        // Under a deadlock this assertion never reaches us; the test
        // process hangs. Bound it conservatively so a regression that
        // reintroduces the cycle (or any other contention pathology)
        // surfaces as a timeout when run under `cargo test --timeout`.
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "concurrent claim/complete/forget took too long — possible deadlock"
        );
    }

    /// In-memory `ChangeLogStore` for testing the persistence hooks
    /// without dragging SQLite into `pylon-sync`'s tests.
    #[derive(Debug, Default)]
    struct MemStore {
        events: Mutex<Vec<ChangeEvent>>,
    }
    impl MemStore {
        fn write(&self, event: &ChangeEvent) {
            self.events.lock().unwrap().push(event.clone());
        }
    }

    /// What a write transaction does: number the event after the log's
    /// head, write it with `write` (the durable log), then publish it.
    fn commit(
        log: &ChangeLog,
        write: impl Fn(&ChangeEvent),
        entity: &str,
        row_id: &str,
        data: Option<serde_json::Value>,
    ) -> ChangeEvent {
        commit_kind(log, write, entity, row_id, ChangeKind::Insert, data)
    }

    fn commit_kind(
        log: &ChangeLog,
        write: impl Fn(&ChangeEvent),
        entity: &str,
        row_id: &str,
        kind: ChangeKind,
        data: Option<serde_json::Value>,
    ) -> ChangeEvent {
        let mut events = vec![ChangeEvent {
            seq: log.current_seq() + 1,
            entity: entity.into(),
            row_id: row_id.into(),
            kind,
            data,
            prev_data: None,
            timestamp: String::new(),
        }];
        log.prepare(&mut events);
        for event in &events {
            write(event);
        }
        log.publish(events).remove(0)
    }

    impl ChangeLogStore for MemStore {
        fn load_recent(&self, limit: usize, max_bytes: usize) -> Vec<ChangeEvent> {
            let v = self.events.lock().unwrap();
            newest_within(v.iter().rev().take(limit).cloned(), max_bytes)
        }
        fn pull_range(&self, since: u64, limit: usize) -> Result<Vec<ChangeEvent>, StoreReadError> {
            Ok(self
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| e.seq > since)
                .take(limit)
                .cloned()
                .collect())
        }
    }

    fn numbered(seq: u64) -> ChangeEvent {
        ChangeEvent {
            seq,
            entity: "Message".into(),
            row_id: format!("m{seq}"),
            kind: ChangeKind::Insert,
            data: Some(serde_json::json!({ "n": seq })),
            prev_data: None,
            timestamp: String::new(),
        }
    }

    fn run_seqs(events: &[ChangeEvent]) -> Vec<u64> {
        events.iter().map(|e| e.seq).collect()
    }

    #[test]
    fn ring_run_after_stops_at_a_missing_number() {
        let log = ChangeLog::new();
        log.append_committed(vec![numbered(1), numbered(2), numbered(4)]);
        let run = log.ring_run_after(0, 10);
        assert_eq!(run_seqs(&run.events), vec![1, 2]);
        assert_eq!(run.next, Some(4));
        let run = log.ring_run_after(2, 10);
        assert!(run.events.is_empty());
        assert_eq!(run.next, Some(4));
        log.append_committed(vec![numbered(3)]);
        let run = log.ring_run_after(2, 10);
        assert_eq!(run_seqs(&run.events), vec![3, 4]);
        assert_eq!(run.next, None);
        // A page stops at `max`; nothing after the ring's end.
        assert_eq!(run_seqs(&log.ring_run_after(0, 3).events), vec![1, 2, 3]);
        assert!(log.ring_run_after(4, 10).events.is_empty());
    }

    #[test]
    fn ring_run_after_zero_needs_number_one() {
        let log = ChangeLog::new();
        log.append_committed(vec![numbered(5), numbered(6)]);
        let run = log.ring_run_after(0, 10);
        assert!(run.events.is_empty());
        assert_eq!(run.next, Some(5));
    }

    #[test]
    fn ring_run_after_crosses_holes_at_or_below_the_gap_floor() {
        let log = ChangeLog::new().with_gap_floor(10);
        log.append_committed(vec![numbered(3), numbered(7), numbered(11), numbered(13)]);
        let run = log.ring_run_after(2, 10);
        assert_eq!(run_seqs(&run.events), vec![3, 7, 11]);
        assert_eq!(run.next, Some(13));
    }

    #[test]
    fn fill_after_reads_the_unbroken_durable_run() {
        let store = std::sync::Arc::new(MemStore::default());
        for seq in [1, 2, 3, 5] {
            store.write(&numbered(seq));
        }
        let log = ChangeLog::with_capacity(1).with_store(store.clone());
        match log.fill_after(0, 10) {
            Fill::Run(events) => assert_eq!(run_seqs(&events), vec![1, 2, 3]),
            other => panic!("expected a run, got {other:?}"),
        }
        // After 3 the log has a hole (4): the event is missing.
        match log.fill_after(3, 10) {
            Fill::Missing { head } => assert!(head >= 5),
            other => panic!("expected missing, got {other:?}"),
        }
    }

    #[test]
    fn fill_after_without_a_store_or_with_a_failed_read() {
        let log = ChangeLog::new();
        log.append_committed(vec![numbered(1), numbered(3)]);
        match log.fill_after(1, 10) {
            Fill::Missing { head } => assert_eq!(head, 3),
            other => panic!("expected missing, got {other:?}"),
        }
        let failing = ChangeLog::new().with_store(std::sync::Arc::new(FailingStore));
        assert!(matches!(
            failing.fill_after(0, 10),
            Fill::Failed(StoreReadError::Unavailable)
        ));
        let pruned = ChangeLog::new().with_store(std::sync::Arc::new(PrunedStore));
        assert!(matches!(pruned.fill_after(0, 10), Fill::Missing { .. }));
    }

    #[test]
    fn the_wake_hook_runs_after_each_append_outside_the_locks() {
        let log = std::sync::Arc::new(ChangeLog::new());
        let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
        {
            let weak = std::sync::Arc::downgrade(&log);
            let seen = std::sync::Arc::clone(&seen);
            log.set_wake(std::sync::Arc::new(move || {
                // Reads the ring: the hook runs after its locks are released.
                let log = weak.upgrade().unwrap();
                let last = log.ring_run_after(0, 100).events.last().map(|e| e.seq);
                seen.lock().unwrap().push(last);
            }));
        }
        log.append_committed(vec![numbered(1)]);
        log.append_peer(numbered(2));
        log.append_committed(vec![numbered(3)]);
        assert_eq!(*seen.lock().unwrap(), vec![Some(1), Some(2), Some(3)]);
        let memory = std::sync::Arc::new(ChangeLog::new());
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        {
            let count = std::sync::Arc::clone(&count);
            memory.set_wake(std::sync::Arc::new(move || {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }));
        }
        memory.append_all(vec![numbered(0)]);
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// Persisted events are visible after a fresh ChangeLog is rebuilt
    /// from the same store — proves the "send message, restart server,
    /// refresh page" sequence works.
    #[test]
    fn store_hydrates_in_memory_ring_after_restart() {
        let store = std::sync::Arc::new(MemStore::default());

        // First session: append a few events.
        let log1 = ChangeLog::new().with_store(store.clone());
        commit(
            &log1,
            |e| store.write(e),
            "Message",
            "m1",
            Some(serde_json::json!({"body": "hello"})),
        );
        commit(
            &log1,
            |e| store.write(e),
            "Message",
            "m2",
            Some(serde_json::json!({"body": "world"})),
        );
        let current_seq_before = log1.current_seq();
        assert_eq!(current_seq_before, 2);

        // Simulate process restart: drop log1, build a fresh ChangeLog
        // from the same store.
        drop(log1);
        let log2 = ChangeLog::new().with_store(store.clone());

        // current_seq must resume from the hydrated state — otherwise
        // a client cursor from before the restart trips ResyncRequired
        // (the bug we're fixing).
        assert_eq!(log2.current_seq(), 2);

        // Pulling from cursor=0 returns both hydrated events.
        let resp = log2
            .pull(&SyncCursor { last_seq: 0 }, 10)
            .expect("pull from 0");
        assert_eq!(resp.changes.len(), 2);
        assert_eq!(resp.changes[0].row_id, "m1");
        assert_eq!(resp.changes[1].row_id, "m2");
    }

    /// When the in-memory ring is smaller than the persisted log,
    /// pull falls back to the store instead of 410-ing. Critical for
    /// long-running deployments — a client offline for a day still
    /// gets a clean catch-up.
    #[test]
    fn pull_falls_back_to_store_when_ring_evicts() {
        let store = std::sync::Arc::new(MemStore::default());
        // Capacity = 2; we'll append 5 events so the ring rolls.
        let log = ChangeLog::with_capacity(2).with_store(store.clone());
        for i in 1..=5 {
            commit(
                &log,
                |e| store.write(e),
                "Message",
                &format!("m{}", i),
                Some(serde_json::json!({"i": i})),
            );
        }
        // In-memory ring now holds seqs [4, 5]; store has all 5.
        assert_eq!(log.current_seq(), 5);

        // Cursor=1 is past the ring's oldest (seq=4) — without a
        // store this would be ResyncRequired. With the store, pull
        // returns events 2..=5.
        let resp = log
            .pull(&SyncCursor { last_seq: 1 }, 10)
            .expect("pull from old cursor with store fallback");
        assert_eq!(resp.changes.len(), 4);
        assert_eq!(resp.changes[0].seq, 2);
        assert_eq!(resp.changes[3].seq, 5);
    }

    /// A store whose pages are capped below the caller's `limit` —
    /// models a persisted log serving short pages (bounded reads,
    /// persist lag). Delegates to `MemStore` and truncates.
    #[derive(Debug)]
    struct LaggedStore {
        inner: MemStore,
        max_page: usize,
    }
    impl ChangeLogStore for LaggedStore {
        fn load_recent(&self, limit: usize, max_bytes: usize) -> Vec<ChangeEvent> {
            self.inner.load_recent(limit, max_bytes)
        }
        fn pull_range(&self, since: u64, limit: usize) -> Result<Vec<ChangeEvent>, StoreReadError> {
            self.inner.pull_range(since, limit.min(self.max_page))
        }
    }

    /// A store page that ends short of the tip must report `has_more`.
    /// "More" means the caller is not at the TIP — not "the page was
    /// full". Pre-fix, a short page (a store serving fewer events than
    /// the caller's limit while the client is still behind) returned
    /// has_more=false and stranded the client mid-catch-up until an
    /// unrelated poll or live event nudged it forward.
    #[test]
    fn store_fallback_short_page_still_reports_more() {
        let store = std::sync::Arc::new(LaggedStore {
            inner: MemStore::default(),
            max_page: 2,
        });
        let log = ChangeLog::with_capacity(2).with_store(store.clone());
        for i in 1..=6 {
            commit(
                &log,
                |e| store.inner.write(e),
                "Message",
                &format!("m{}", i),
                Some(serde_json::json!({"i": i})),
            );
        }
        // Ring holds [5, 6]; store has all 6 but serves ≤2 per page.

        // limit=10 from cursor=1 → store serves only 2..=3: a SHORT page
        // (2 < 10) with the client still 3 events behind. Pre-fix this
        // reported has_more=false and the catch-up stalled here.
        let page1 = log.pull(&SyncCursor { last_seq: 1 }, 10).expect("page 1");
        assert_eq!(page1.changes.len(), 2);
        assert_eq!(page1.cursor.last_seq, 3);
        assert!(page1.has_more, "short mid-catch-up page must report more");

        // Following has_more drains the rest: 4..=5 from the store, then
        // 6 from the ring, which reports no-more at the tip.
        let page2 = log.pull(&SyncCursor { last_seq: 3 }, 10).expect("page 2");
        assert_eq!(page2.cursor.last_seq, 5);
        assert!(page2.has_more);
        let page3 = log.pull(&SyncCursor { last_seq: 5 }, 10).expect("page 3");
        assert_eq!(page3.cursor.last_seq, 6);
        assert!(!page3.has_more, "at tip there is nothing more");
    }

    /// A "pruned" store that holds nothing — models the persisted log
    /// after the pruner deleted events past retention. Reads SUCCEED and
    /// return empty (`Some(vec![])`), which is the signal for a genuine
    /// unrecoverable gap → resync.
    #[derive(Debug, Default)]
    struct PrunedStore;
    impl ChangeLogStore for PrunedStore {
        fn load_recent(&self, _limit: usize, _max_bytes: usize) -> Vec<ChangeEvent> {
            Vec::new()
        }
        fn pull_range(
            &self,
            _since: u64,
            _limit: usize,
        ) -> Result<Vec<ChangeEvent>, StoreReadError> {
            Ok(Vec::new())
        }
    }

    /// A store whose reads always FAIL — models a momentarily-unavailable
    /// backend (poisoned lock, SQLITE_BUSY, PG client error). Distinct
    /// from `PrunedStore`: a failed read must NOT force a resync.
    #[derive(Debug, Default)]
    struct FailingStore;
    impl ChangeLogStore for FailingStore {
        fn load_recent(&self, _limit: usize, _max_bytes: usize) -> Vec<ChangeEvent> {
            Vec::new()
        }
        fn pull_range(
            &self,
            _since: u64,
            _limit: usize,
        ) -> Result<Vec<ChangeEvent>, StoreReadError> {
            Err(StoreReadError::Unavailable)
        }
    }

    /// When the cursor is behind the ring front AND the store can't fill
    /// the gap (pruned past retention), pull MUST force a resync — not
    /// return an empty "caught up" page. The empty-page behavior silently
    /// skipped the evicted events and left the client believing it was
    /// synced. Regression for the store-fallback gap.
    #[test]
    fn pull_with_evicted_cursor_and_pruned_store_requires_resync() {
        let log = ChangeLog::with_capacity(2).with_store(std::sync::Arc::new(PrunedStore));
        for i in 1..=5 {
            commit(&log, |_| {}, "A", &format!("a{}", i), None);
        }
        // Ring holds [4, 5]; the store is pruned (returns nothing). A
        // cursor of 1 is a genuine gap: events 2,3 are gone from BOTH the
        // ring and the store.
        let err = log
            .pull(&SyncCursor { last_seq: 1 }, 10)
            .expect_err("an unfillable gap must force resync, not an empty page");
        match err {
            PullError::Store(e) => panic!("unexpected store error {e:?}"),
            PullError::ResyncRequired { oldest_seq, cursor } => {
                assert_eq!(oldest_seq, 4, "oldest retained ring seq");
                assert_eq!(cursor.last_seq, 1);
            }
        }
    }

    /// When the cursor is behind the ring front AND the store READ FAILS
    /// (transient backend blip, not pruning), pull must NOT force a
    /// resync — that would turn one struggling-DB blip into a fleet-wide
    /// full-snapshot storm (the 280GB-egress failure mode). It fails with
    /// a store error, so the client retries the same cursor once the store
    /// recovers. Regression for the store-read-error → resync storm.
    #[test]
    fn pull_with_evicted_cursor_and_failing_store_fails_without_resync() {
        let log = ChangeLog::with_capacity(2).with_store(std::sync::Arc::new(FailingStore));
        for i in 1..=5 {
            commit(&log, |_| {}, "A", &format!("a{}", i), None);
        }
        // Ring holds [4, 5]; the store read fails. A cursor of 1 is behind
        // the front: the gap cannot be confirmed pruned, so no 410, and
        // nothing past the cursor can be served.
        let err = log
            .pull(&SyncCursor { last_seq: 1 }, 10)
            .expect_err("nothing can be served past the cursor");
        assert!(
            matches!(err, PullError::Store(StoreReadError::Unavailable)),
            "a store read failure must not force a resync: {err:?}"
        );
    }

    /// A store with a HOLE: it persists every appended event EXCEPT the
    /// one whose seq matches `drop_seq` — modelling the bg persister
    /// dropping an event when its channel was full under load. `pull_range`
    /// then returns a non-contiguous run (e.g. [2, 4, 5] with 3 missing).
    #[derive(Debug)]
    struct GappedStore {
        events: Mutex<Vec<ChangeEvent>>,
        drop_seq: u64,
    }
    impl GappedStore {
        fn write(&self, event: &ChangeEvent) {
            if event.seq == self.drop_seq {
                return; // the hole
            }
            self.events.lock().unwrap().push(event.clone());
        }
    }
    impl ChangeLogStore for GappedStore {
        fn load_recent(&self, limit: usize, max_bytes: usize) -> Vec<ChangeEvent> {
            let v = self.events.lock().unwrap();
            newest_within(v.iter().rev().take(limit).cloned(), max_bytes)
        }
        fn pull_range(&self, since: u64, limit: usize) -> Result<Vec<ChangeEvent>, StoreReadError> {
            Ok(self
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| e.seq > since)
                .take(limit)
                .cloned()
                .collect())
        }
    }

    /// When the cursor is behind the ring front AND the persisted log has
    /// a HOLE (an event the bg persister dropped under a full channel),
    /// pull MUST force a resync — NOT ship the surviving events as a
    /// gapless delta. The old code set `last_seq` to the max seq returned,
    /// so the client advanced its cursor across the missing seq and
    /// skipped that change forever with no 410 to recover. Regression for
    /// the on-disk change-log gap (Rust P1).
    #[test]
    fn pull_with_evicted_cursor_and_gapped_store_requires_resync() {
        let store = std::sync::Arc::new(GappedStore {
            events: Mutex::new(Vec::new()),
            drop_seq: 3, // the persister "dropped" seq 3
        });
        let log = ChangeLog::with_capacity(2).with_store(store.clone());
        for i in 1..=5 {
            commit(&log, |e| store.write(e), "A", &format!("a{}", i), None);
        }
        // Ring holds [4, 5]; the store holds [1, 2, 4, 5] (3 was dropped).
        // A cursor of 1 is behind the ring front (4), so pull falls back
        // to the store, which returns [2, 4, 5] — an internal gap at 3.
        let err = log
            .pull(&SyncCursor { last_seq: 1 }, 10)
            .expect_err("a seq gap in the persisted delta must force resync, not a silent skip");
        match err {
            PullError::Store(e) => panic!("unexpected store error {e:?}"),
            PullError::ResyncRequired { cursor, .. } => {
                assert_eq!(cursor.last_seq, 1, "echoes the caller's cursor");
            }
        }
    }

    /// Companion to the gap test: a store whose persisted log is INTACT
    /// (no drop) must still serve the disk-fallback delta normally — the
    /// contiguity fence must NOT false-positive into a spurious resync,
    /// which would be the 280GB-egress failure mode. Belt to the gap
    /// test's braces.
    #[test]
    fn pull_with_evicted_cursor_and_intact_store_serves_delta() {
        let store = std::sync::Arc::new(GappedStore {
            events: Mutex::new(Vec::new()),
            drop_seq: 0, // never drops (no event has seq 0)
        });
        let log = ChangeLog::with_capacity(2).with_store(store.clone());
        for i in 1..=5 {
            commit(&log, |e| store.write(e), "A", &format!("a{}", i), None);
        }
        // Ring holds [4, 5]; the store holds [1..=5] contiguously. Cursor=1
        // → disk fallback returns [2, 3, 4, 5], a clean contiguous run.
        let resp = log
            .pull(&SyncCursor { last_seq: 1 }, 10)
            .expect("an intact persisted log must serve the delta, not resync");
        assert_eq!(resp.changes.len(), 4);
        assert_eq!(resp.changes.first().map(|e| e.seq), Some(2));
        assert_eq!(resp.changes.last().map(|e| e.seq), Some(5));
        assert_eq!(resp.cursor.last_seq, 5);
    }

    #[test]
    fn client_change_deserializes_base_seq_and_camel_case_alias() {
        let snake: ClientChange = serde_json::from_str(
            r#"{"entity":"Task","row_id":"t1","kind":"update","data":{"title":"x"},"base_seq":42}"#,
        )
        .unwrap();
        assert_eq!(snake.base_seq, Some(42));

        let camel: ClientChange =
            serde_json::from_str(r#"{"entity":"Task","row_id":"t1","kind":"delete","baseSeq":99}"#)
                .unwrap();
        assert_eq!(camel.base_seq, Some(99));

        let omitted: ClientChange =
            serde_json::from_str(r#"{"entity":"Task","row_id":"t1","kind":"delete"}"#).unwrap();
        assert_eq!(omitted.base_seq, None);
    }

    #[test]
    fn check_row_conflict_detects_in_memory_modifications_and_clean_rows() {
        let log = ChangeLog::new();
        let s1 = log.append("Task", "t1", ChangeKind::Insert, None);
        let s2 = log.append("Task", "t2", ChangeKind::Insert, None);
        let s3 = log.append("Task", "t1", ChangeKind::Update, None);
        let s4 = log.append("Task", "t2", ChangeKind::Update, None);

        // t1 was updated at s3; base_seq=s1 or s2 conflicts at s3, base_seq=s3 or s4 is clean.
        assert_eq!(
            log.check_row_conflict("Task", "t1", s1),
            RowConflictCheck::Modified { server_seq: s3 }
        );
        assert_eq!(
            log.check_row_conflict("Task", "t1", s2),
            RowConflictCheck::Modified { server_seq: s3 }
        );
        assert_eq!(
            log.check_row_conflict("Task", "t1", s3),
            RowConflictCheck::Clean
        );
        assert_eq!(
            log.check_row_conflict("Task", "t1", s4),
            RowConflictCheck::Clean
        );
        // base_seq ahead of current_seq fails closed (server restarted without log).
        assert_eq!(
            log.check_row_conflict("Task", "t1", s4 + 5),
            RowConflictCheck::HistoryUnavailable { server_seq: s4 }
        );
    }

    #[test]
    fn check_row_conflict_falls_back_to_store_when_evicted_and_fails_closed_on_gap() {
        // Intact store: detects evicted modification and confirms clean rows.
        let intact = std::sync::Arc::new(GappedStore {
            events: Mutex::new(Vec::new()),
            drop_seq: 0,
        });
        let log = ChangeLog::with_capacity(2).with_store(intact.clone());
        let write = |e: &ChangeEvent| intact.write(e);
        let s1 = commit_kind(&log, write, "Task", "t1", ChangeKind::Insert, None).seq;
        let s2 = commit_kind(&log, write, "Task", "t1", ChangeKind::Update, None).seq;
        for row in ["t2", "t3", "t4"] {
            commit(&log, write, "Task", row, None);
        }

        // Ring holds [4, 5]; s2 is only in the persisted store.
        assert_eq!(
            log.check_row_conflict("Task", "t1", s1),
            RowConflictCheck::Modified { server_seq: s2 }
        );
        // t99 was never modified; intact store proves clean back to s1.
        assert_eq!(
            log.check_row_conflict("Task", "t99", s1),
            RowConflictCheck::Clean
        );

        // Without a store, evicted history fails closed.
        let mem_only = ChangeLog::with_capacity(2);
        for i in 1..=5 {
            mem_only.append("Task", &format!("t{}", i), ChangeKind::Insert, None);
        }
        assert_eq!(
            mem_only.check_row_conflict("Task", "t99", 1),
            RowConflictCheck::HistoryUnavailable { server_seq: 5 }
        );

        // Gapped store also fails closed when no match was found.
        let gapped = std::sync::Arc::new(GappedStore {
            events: Mutex::new(Vec::new()),
            drop_seq: 3,
        });
        let gapped_log = ChangeLog::with_capacity(2).with_store(gapped.clone());
        for i in 1..=5 {
            commit(
                &gapped_log,
                |e| gapped.write(e),
                "Task",
                &format!("t{}", i),
                None,
            );
        }
        assert_eq!(
            gapped_log.check_row_conflict("Task", "t99", 1),
            RowConflictCheck::HistoryUnavailable { server_seq: 5 }
        );
    }

    #[test]
    fn check_row_conflict_handles_out_of_order_peer_events() {
        let log = ChangeLog::new();
        log.append_peer(ChangeEvent {
            seq: 10,
            entity: "Task".into(),
            row_id: "t1".into(),
            kind: ChangeKind::Update,
            data: None,
            prev_data: None,
            timestamp: "2026-01-01T00:00:00Z".into(),
        });
        // Out-of-order peer event with lower seq appended after seq 10.
        log.append_peer(ChangeEvent {
            seq: 5,
            entity: "Task".into(),
            row_id: "t2".into(),
            kind: ChangeKind::Update,
            data: None,
            prev_data: None,
            timestamp: "2026-01-01T00:00:00Z".into(),
        });
        assert_eq!(
            log.check_row_conflict("Task", "t1", 8),
            RowConflictCheck::Modified { server_seq: 10 }
        );
    }

    #[test]
    fn check_row_conflict_with_epoch_rejects_prior_lifetime_even_when_seq_matches() {
        let log1 = ChangeLog::new();
        let epoch1 = log1
            .log_epoch()
            .expect("in-memory log has epoch")
            .to_string();
        log1.append("Task", "t1", ChangeKind::Insert, None);
        log1.append("Task", "t1", ChangeKind::Update, None);

        // Simulated non-persistent server restart: new log reaches seq 2 on t1.
        let log2 = ChangeLog::new();
        let epoch2 = log2
            .log_epoch()
            .expect("restarted log has epoch")
            .to_string();
        assert_ne!(epoch1, epoch2);
        log2.append("Task", "t1", ChangeKind::Insert, None);
        log2.append("Task", "t1", ChangeKind::Update, None);

        // Stale watermark from log1 MUST fail closed even though seq == current_seq.
        assert_eq!(
            log2.check_row_conflict_with_epoch("Task", "t1", 2, Some(&epoch1)),
            RowConflictCheck::HistoryUnavailable { server_seq: 2 }
        );
        // Matching epoch at tip is Clean.
        assert_eq!(
            log2.check_row_conflict_with_epoch("Task", "t1", 2, Some(&epoch2)),
            RowConflictCheck::Clean
        );
    }

    #[test]
    fn check_row_conflict_detects_gap_after_out_of_order_peer_eviction() {
        // Capacity-2 ring: seq 12 (t1), seq 13 (t2), seq 11 (t3).
        // Sorted insertion keeps the two newest seqs [12, 13] and evicts seq 11 (t3).
        let log = ChangeLog::with_capacity(2);
        for (seq, row_id) in [(12, "t1"), (13, "t2"), (11, "t3")] {
            log.append_peer(ChangeEvent {
                seq,
                entity: "Task".into(),
                row_id: row_id.into(),
                kind: ChangeKind::Update,
                data: None,
                prev_data: None,
                timestamp: "2026-01-01T00:00:00Z".into(),
            });
        }
        // Seq 12 is still retained in the ring.
        assert_eq!(
            log.check_row_conflict("Task", "t1", 10),
            RowConflictCheck::Modified { server_seq: 12 }
        );
        // Seq 11 (t3) was evicted; must return HistoryUnavailable, NOT Clean.
        assert_eq!(
            log.check_row_conflict("Task", "t3", 10),
            RowConflictCheck::HistoryUnavailable { server_seq: 13 }
        );
    }

    #[test]
    fn check_row_conflict_disk_prefix_stops_at_ring_boundary() {
        // Ring holds [4, 5]; disk dropped seq 4 so disk holds [1, 2, 3, 5].
        // Together disk [2, 3] + ring [4, 5] cover (1, 5] completely!
        let store = std::sync::Arc::new(GappedStore {
            events: Mutex::new(Vec::new()),
            drop_seq: 4,
        });
        let log = ChangeLog::with_capacity(2).with_store(store.clone());
        for i in 1..=5 {
            commit(&log, |e| store.write(e), "Task", &format!("t{}", i), None);
        }
        assert_eq!(
            log.check_row_conflict("Task", "t99", 1),
            RowConflictCheck::Clean
        );
    }

    #[test]
    fn event_data_at_seq_matches_entity_and_row_id() {
        let log = ChangeLog::new();
        log.append_peer(ChangeEvent {
            seq: 7,
            entity: "Note".into(),
            row_id: "bob_n1".into(),
            kind: ChangeKind::Delete,
            data: Some(serde_json::json!({"id": "bob_n1", "userId": "bob"})),
            prev_data: None,
            timestamp: "2026-01-01T00:00:00Z".into(),
        });
        // Duplicate peer seq on a different row appended later.
        log.append_peer(ChangeEvent {
            seq: 7,
            entity: "Note".into(),
            row_id: "alice_n1".into(),
            kind: ChangeKind::Insert,
            data: Some(serde_json::json!({"id": "alice_n1", "userId": "alice"})),
            prev_data: None,
            timestamp: "2026-01-01T00:00:00Z".into(),
        });
        let bob = log.event_data_at_seq("Note", "bob_n1", 7).unwrap();
        assert_eq!(bob["userId"], "bob");
        assert!(log.event_data_at_seq("Note", "other", 7).is_none());
    }

    #[test]
    fn check_row_conflict_returns_store_unavailable_on_transient_read_error() {
        #[derive(Debug)]
        struct FailingStore;
        impl ChangeLogStore for FailingStore {
            fn load_recent(&self, _limit: usize, _max_bytes: usize) -> Vec<ChangeEvent> {
                Vec::new()
            }
            fn pull_range(
                &self,
                _since: u64,
                _limit: usize,
            ) -> Result<Vec<ChangeEvent>, StoreReadError> {
                Err(StoreReadError::Unavailable) // transient read failure
            }
        }
        let log = ChangeLog::with_capacity(2).with_store(std::sync::Arc::new(FailingStore));
        for i in 1..=5 {
            commit(&log, |_| {}, "Task", &format!("t{}", i), None);
        }
        assert_eq!(
            log.check_row_conflict("Task", "t99", 1),
            RowConflictCheck::StoreUnavailable
        );
    }

    #[test]
    fn check_row_conflict_merges_ring_and_disk_coverage_for_split_sequences() {
        // Disk holds [3, 4]; ring holds [2, 4] (seq 2 arrived as a late peer
        // event after seq 3 was evicted). Together ring ∪ disk cover {2, 3, 4}.
        #[derive(Debug)]
        struct StaticDisk(Vec<ChangeEvent>);
        impl ChangeLogStore for StaticDisk {
            fn load_recent(&self, _limit: usize, _max_bytes: usize) -> Vec<ChangeEvent> {
                Vec::new()
            }
            fn pull_range(
                &self,
                since: u64,
                limit: usize,
            ) -> Result<Vec<ChangeEvent>, StoreReadError> {
                Ok(self
                    .0
                    .iter()
                    .filter(|e| e.seq > since)
                    .take(limit)
                    .cloned()
                    .collect())
            }
        }
        let ev = |seq: u64, row: &str| ChangeEvent {
            seq,
            entity: "Task".into(),
            row_id: row.into(),
            kind: ChangeKind::Insert,
            data: None,
            prev_data: None,
            timestamp: "2026-01-01T00:00:00Z".into(),
        };
        let disk = std::sync::Arc::new(StaticDisk(vec![ev(2, "t2"), ev(4, "t4")]));
        let log = ChangeLog::with_capacity(2).with_store(disk);
        log.append_peer(ev(2, "t2"));
        log.append_peer(ev(4, "t4"));
        log.append_peer(ev(3, "t3")); // sorted [2, 3, 4] -> evicts 2 (on disk); ring holds [3, 4]

        assert_eq!(
            log.check_row_conflict("Task", "t99", 1),
            RowConflictCheck::Clean
        );
    }

    #[test]
    fn pull_returns_out_of_order_peer_events_in_seq_order() {
        let log = ChangeLog::new();
        // Higher seq arrives before lower seq (e.g. out-of-order cluster delivery).
        log.append_peer(ChangeEvent {
            seq: 10,
            entity: "Task".into(),
            row_id: "t10".into(),
            kind: ChangeKind::Insert,
            data: Some(serde_json::json!({"id": "t10"})),
            prev_data: None,
            timestamp: "2026-01-01T00:00:02Z".into(),
        });
        log.append_peer(ChangeEvent {
            seq: 9,
            entity: "Task".into(),
            row_id: "t9".into(),
            kind: ChangeKind::Insert,
            data: Some(serde_json::json!({"id": "t9"})),
            prev_data: None,
            timestamp: "2026-01-01T00:00:01Z".into(),
        });

        let pulled = log.pull(&SyncCursor { last_seq: 0 }, 10).unwrap();
        let seqs: Vec<u64> = pulled.changes.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![9, 10]);
        assert_eq!(pulled.cursor.last_seq, 10);

        // One-event pagination from seq 8 must return seq 9 first, then seq 10.
        let page1 = log.pull(&SyncCursor { last_seq: 8 }, 1).unwrap();
        assert_eq!(page1.changes.len(), 1);
        assert_eq!(page1.changes[0].seq, 9);
        assert!(page1.has_more);
        let page2 = log.pull(&page1.cursor, 1).unwrap();
        assert_eq!(page2.changes.len(), 1);
        assert_eq!(page2.changes[0].seq, 10);
        assert!(!page2.has_more);
    }

    fn committed(seq: u64) -> ChangeEvent {
        ChangeEvent {
            seq,
            entity: "Task".into(),
            row_id: format!("t{seq}"),
            kind: ChangeKind::Insert,
            data: Some(serde_json::json!({ "id": format!("t{seq}") })),
            prev_data: None,
            timestamp: "2026-12-11T00:00:00Z".into(),
        }
    }

    #[derive(Debug, Default)]
    struct DurableLog(Mutex<Vec<ChangeEvent>>);

    impl ChangeLogStore for DurableLog {
        fn load_recent(&self, _limit: usize, _max_bytes: usize) -> Vec<ChangeEvent> {
            Vec::new()
        }
        fn pull_range(&self, since: u64, limit: usize) -> Result<Vec<ChangeEvent>, StoreReadError> {
            let mut rows: Vec<ChangeEvent> = self
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|e| e.seq > since)
                .cloned()
                .collect();
            rows.sort_by_key(|e| e.seq);
            rows.truncate(limit);
            Ok(rows)
        }
    }

    /// A durable log several servers write: `head` is the last number any
    /// of them committed.
    #[derive(Debug, Default)]
    struct SharedLog {
        events: Mutex<Vec<ChangeEvent>>,
        head: Mutex<Option<u64>>,
        /// The head read fails.
        down: std::sync::atomic::AtomicBool,
        /// Events from this number on cannot be read.
        unreadable_from: Mutex<Option<u64>>,
    }

    impl SharedLog {
        fn with(seqs: std::ops::RangeInclusive<u64>) -> std::sync::Arc<Self> {
            let log = Self::default();
            *log.head.lock().unwrap() = Some(*seqs.end());
            log.events.lock().unwrap().extend(seqs.map(committed));
            std::sync::Arc::new(log)
        }
    }

    impl ChangeLogStore for SharedLog {
        fn load_recent(&self, _limit: usize, _max_bytes: usize) -> Vec<ChangeEvent> {
            Vec::new()
        }
        fn pull_range(&self, since: u64, limit: usize) -> Result<Vec<ChangeEvent>, StoreReadError> {
            let unreadable_from = *self.unreadable_from.lock().unwrap();
            let readable: Vec<ChangeEvent> = self
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| e.seq > since)
                .take(limit)
                .take_while(|e| unreadable_from.is_none_or(|bad| e.seq < bad))
                .cloned()
                .collect();
            if readable.is_empty() && unreadable_from.is_some_and(|bad| bad > since) {
                return Err(StoreReadError::Unreadable);
            }
            Ok(readable)
        }
        fn head(&self) -> StoreHead {
            if self.down.load(std::sync::atomic::Ordering::SeqCst) {
                return StoreHead::Unavailable;
            }
            self.head
                .lock()
                .unwrap()
                .map_or(StoreHead::Unsupported, StoreHead::At)
        }
    }

    fn seqs(page: &PullResponse) -> Vec<u64> {
        page.changes.iter().map(|e| e.seq).collect()
    }

    // The ring holds 1 and 3, the log 1 to 5, and the head cannot be read.
    // A store page that reaches the ring's tip does not report the client
    // current: the log may hold more.
    #[test]
    fn a_store_page_at_the_ring_tip_with_an_unread_head_has_more() {
        let store = SharedLog::with(1..=5);
        let log = ChangeLog::new().with_store(store.clone());
        log.append_committed(vec![committed(1), committed(3)]);
        store.down.store(true, std::sync::atomic::Ordering::SeqCst);

        let page = log.pull(&SyncCursor { last_seq: 1 }, 2).unwrap();
        assert_eq!(seqs(&page), [2, 3]);
        assert!(page.has_more);
        let probe = log.pull(&SyncCursor { last_seq: 3 }, 0).unwrap();
        assert!(probe.has_more);
    }

    // The head sits at the gap floor and the ring is empty: its boot load
    // stopped at an event it could not read. A pull from before it reads
    // the log and fails; it does not report the client current.
    #[test]
    fn an_unreadable_event_at_the_floor_fails_the_pull() {
        let store = SharedLog::with(1..=10);
        *store.unreadable_from.lock().unwrap() = Some(10);
        let log = ChangeLog::new()
            .with_initial_seq(10)
            .with_gap_floor(10)
            .with_store(store);
        let pulled = log.pull(&SyncCursor { last_seq: 9 }, 10);
        assert_eq!(
            pulled.unwrap_err(),
            PullError::Store(StoreReadError::Unreadable)
        );
        // The events before it are served.
        let page = log.pull(&SyncCursor { last_seq: 7 }, 10).unwrap();
        assert_eq!(seqs(&page), [8, 9]);
        assert!(page.has_more);
    }

    // A head at the floor that the old allocator took and never logged
    // leaves the client current, without a resync.
    #[test]
    fn an_unlogged_head_at_the_floor_leaves_the_client_current() {
        let store = SharedLog::with(1..=7);
        *store.head.lock().unwrap() = Some(10);
        let log = ChangeLog::new()
            .with_initial_seq(10)
            .with_gap_floor(10)
            .with_store(store);
        let page = log.pull(&SyncCursor { last_seq: 7 }, 10).unwrap();
        assert!(page.changes.is_empty());
        assert!(!page.has_more);
        // Holes below the floor are crossed.
        let page = log.pull(&SyncCursor { last_seq: 3 }, 10).unwrap();
        assert_eq!(seqs(&page), [4, 5, 6, 7]);
    }

    // Another server committed 11, and its event never reached this ring.
    // A client at this ring's tip gets 11 on its first pull.
    #[test]
    fn pull_sees_an_event_another_server_committed() {
        let store = SharedLog::with(1..=11);
        let log = ChangeLog::new().with_store(store);
        log.append_committed((1..=10).map(committed).collect());

        let page = log.pull(&SyncCursor { last_seq: 10 }, 10).unwrap();
        assert_eq!(seqs(&page), vec![11]);
        assert!(!page.has_more);
    }

    // A page that ends at this ring's tip says more exists when another
    // server committed past it, so the client pulls again.
    #[test]
    fn a_page_at_the_ring_tip_reports_events_another_server_committed() {
        let store = SharedLog::with(1..=11);
        let log = ChangeLog::new().with_store(store);
        log.append_committed((1..=10).map(committed).collect());

        let page = log.pull(&SyncCursor { last_seq: 8 }, 10).unwrap();
        assert_eq!(seqs(&page), vec![9, 10]);
        assert!(page.has_more);
        let next = log.pull(&page.cursor, 10).unwrap();
        assert_eq!(seqs(&next), vec![11]);
        assert!(!next.has_more);
    }

    // A cursor that another server gave the client is ahead of this ring,
    // but not of the durable head. It is not a resync.
    #[test]
    fn a_cursor_from_another_server_is_not_a_resync() {
        let store = SharedLog::with(1..=11);
        let log = ChangeLog::new().with_store(store);
        log.append_committed((1..=10).map(committed).collect());

        let page = log.pull(&SyncCursor { last_seq: 11 }, 10).unwrap();
        assert!(page.changes.is_empty());
        assert_eq!(page.cursor.last_seq, 11);
        assert!(!page.has_more);
        assert!(matches!(
            log.pull(&SyncCursor { last_seq: 12 }, 10),
            Err(PullError::ResyncRequired { .. })
        ));
    }

    // After the cutover the head can sit on a number the old allocator
    // took and never logged. A client at the last logged event is caught
    // up: no endless "more", no resync.
    #[test]
    fn a_head_at_the_gap_floor_is_not_more_events() {
        let store = SharedLog::with(1..=20);
        *store.head.lock().unwrap() = Some(41);
        let log = ChangeLog::new()
            .with_initial_seq(41)
            .with_gap_floor(41)
            .with_store(store);
        log.append_committed((15..=20).map(committed).collect());

        let page = log.pull(&SyncCursor { last_seq: 18 }, 10).unwrap();
        assert_eq!(seqs(&page), vec![19, 20]);
        assert!(!page.has_more);
        let tip = log.pull(&page.cursor, 10).unwrap();
        assert!(tip.changes.is_empty());
        assert!(!tip.has_more);
    }

    // Below the floor, a ring that holds every number after the cursor
    // may cross the old allocator's holes. A durable log pruned past the
    // ring must not replace ring events it no longer has.
    #[test]
    fn a_pruned_durable_log_does_not_replace_ring_events() {
        let store = std::sync::Arc::new(DurableLog::default());
        store.0.lock().unwrap().extend([committed(6), committed(8)]);
        let log = ChangeLog::new().with_gap_floor(8).with_store(store);
        log.append_committed([2, 4, 6, 8].map(committed).to_vec());

        let page = log.pull(&SyncCursor { last_seq: 1 }, 10).unwrap();
        assert_eq!(seqs(&page), vec![2, 4, 6, 8]);
    }

    // The ring starts past the cursor, so numbers between them may be
    // evicted events, and the durable log was pruned past the ring's first
    // event. No delta can cover them: resync rather than skip event 4.
    #[test]
    fn a_log_pruned_past_the_ring_front_needs_a_resync() {
        let store = std::sync::Arc::new(DurableLog::default());
        store.0.lock().unwrap().extend([committed(6), committed(8)]);
        let log = ChangeLog::new().with_gap_floor(8).with_store(store);
        log.append_committed([4, 6, 8].map(committed).to_vec());

        assert!(matches!(
            log.pull(&SyncCursor { last_seq: 1 }, 10),
            Err(PullError::ResyncRequired { .. })
        ));
    }

    // The ring has 1 and 3; the durable log has 1..=5. A page from the
    // durable log that fills the ring's gap reports the events past it.
    #[test]
    fn a_store_page_filling_a_ring_gap_reports_more_past_the_ring() {
        let store = SharedLog::with(1..=5);
        let log = ChangeLog::new().with_store(store);
        log.append_committed(vec![committed(1), committed(3)]);

        let page = log.pull(&SyncCursor { last_seq: 1 }, 2).unwrap();
        assert_eq!(seqs(&page), vec![2, 3]);
        assert!(page.has_more);
        let next = log.pull(&page.cursor, 2).unwrap();
        assert_eq!(seqs(&next), vec![4, 5]);
        assert!(!next.has_more);
    }

    // A client whose cursor came from the durable log can still push: the
    // conflict check reads the head instead of calling the number unknown.
    #[test]
    fn a_conflict_check_accepts_a_number_from_the_durable_log() {
        let store = SharedLog::with(1..=5);
        let log = ChangeLog::new().with_store(store);
        log.append_committed((1..=3).map(committed).collect());

        let check = log.check_row_conflict_excluding(
            "Doc",
            "untouched",
            5,
            None,
            &std::collections::HashSet::new(),
        );
        assert_eq!(check, RowConflictCheck::Clean);
    }

    // A snapshot or a new stream starts from the store's head, not from
    // this ring's tip.
    #[test]
    fn durable_seq_reads_the_store_head() {
        let store = SharedLog::with(1..=14);
        let log = ChangeLog::new().with_store(store);
        log.append_committed((1..=10).map(committed).collect());
        assert_eq!(log.durable_seq(), 14);
        assert_eq!(log.current_seq(), 14);
    }

    // A cursor ahead of this ring, while the head cannot be read, fails
    // the pull: no resync (a database blip must not resync every client),
    // and no page that reports the client current.
    #[test]
    fn a_failed_head_read_fails_a_pull_ahead_of_the_ring() {
        let store = SharedLog::with(1..=11);
        let log = ChangeLog::new().with_store(store.clone());
        log.append_committed((1..=10).map(committed).collect());
        store.down.store(true, std::sync::atomic::Ordering::SeqCst);

        let pulled = log.pull(&SyncCursor { last_seq: 11 }, 10);
        assert_eq!(
            pulled.unwrap_err(),
            PullError::Store(StoreReadError::Unavailable)
        );
    }

    // At the end of the ring, a head that cannot be read may hide events
    // another server committed and the bus lost: a page with events says
    // there may be more, and an empty one fails.
    #[test]
    fn a_failed_head_read_at_the_end_of_the_ring_never_reports_current() {
        let store = SharedLog::with(1..=12);
        let log = ChangeLog::new().with_store(store.clone());
        log.append_committed((1..=10).map(committed).collect());
        store.down.store(true, std::sync::atomic::Ordering::SeqCst);

        let page = log.pull(&SyncCursor { last_seq: 8 }, 10).unwrap();
        assert_eq!(page.cursor.last_seq, 10);
        assert!(page.has_more);
        let pulled = log.pull(&SyncCursor { last_seq: 10 }, 10);
        assert_eq!(
            pulled.unwrap_err(),
            PullError::Store(StoreReadError::Unavailable)
        );
    }

    #[test]
    fn a_zero_limit_pull_behind_the_store_head_is_empty() {
        let store = SharedLog::with(1..=5);
        let log = ChangeLog::new().with_store(store);
        log.append_committed((1..=3).map(committed).collect());

        let page = log.pull(&SyncCursor { last_seq: 3 }, 0).unwrap();
        assert!(page.changes.is_empty());
        assert_eq!(page.cursor.last_seq, 3);
        assert!(page.has_more);
    }

    // B pulled through 5; A then changed the row at 6, and the event did
    // not reach B. A push to B based on 5 conflicts.
    #[test]
    fn a_conflict_check_sees_a_change_another_server_committed() {
        let store = SharedLog::with(1..=5);
        let log = ChangeLog::new().with_store(store.clone());
        log.append_committed((1..=5).map(committed).collect());
        let mut change = committed(6);
        change.row_id = "row".into();
        store.events.lock().unwrap().push(change.clone());
        *store.head.lock().unwrap() = Some(6);

        let check = log.check_row_conflict_excluding(
            &change.entity,
            "row",
            5,
            None,
            &std::collections::HashSet::new(),
        );
        assert_eq!(check, RowConflictCheck::Modified { server_seq: 6 });
    }

    // One push shares what its checks read: 500 checks of a 2,000-event
    // history read the log once.
    #[test]
    fn the_checks_of_one_push_read_the_log_once() {
        let store = SharedLog::with(1..=2_000);
        let log = ChangeLog::new().with_store(store);
        let mut history = ConflictHistory::default();
        let none = std::collections::HashSet::new();

        for n in 1..=500u64 {
            let row = format!("t{n}");
            let mut check = |base| {
                log.check_row_conflict_in("Task", &row, base, None, &none, &mut history, usize::MAX)
            };
            assert_eq!(
                check(0),
                RowConflictCheck::Modified { server_seq: n },
                "row {row}"
            );
            assert_eq!(check(n), RowConflictCheck::Clean, "row {row}");
        }
        assert!(
            history.events_read < 2_000 + ConflictHistory::PAGE_SIZE,
            "read {} events",
            history.events_read
        );
    }

    // The log lost number 5. A base before it cannot be verified; one after
    // it can, in the same push.
    #[test]
    fn a_missing_number_fails_only_the_checks_that_need_it() {
        let store = SharedLog::with(1..=20);
        store.events.lock().unwrap().retain(|e| e.seq != 5);
        let log = ChangeLog::new().with_store(store);
        let mut history = ConflictHistory::default();
        let none = std::collections::HashSet::new();
        let mut check = |row: &str, base| {
            log.check_row_conflict_in("Task", row, base, None, &none, &mut history, usize::MAX)
        };

        let unavailable = RowConflictCheck::HistoryUnavailable { server_seq: 20 };
        assert_eq!(check("other", 2), unavailable);
        assert_eq!(check("other", 10), RowConflictCheck::Clean);
        assert_eq!(
            check("t15", 10),
            RowConflictCheck::Modified { server_seq: 15 }
        );
        assert_eq!(check("other", 2), unavailable);
        // Found below the missing number: still a change.
        assert_eq!(check("t4", 2), RowConflictCheck::Modified { server_seq: 4 });
    }

    // A check that stopped early leaves the rest unread. A later base does
    // not read, or depend on, the numbers in between.
    #[test]
    fn a_later_base_skips_the_numbers_in_between() {
        let store = SharedLog::with(1..=20_000);
        store.events.lock().unwrap().retain(|e| e.seq != 9_000);
        let log = ChangeLog::new().with_store(store);
        let mut history = ConflictHistory::default();
        let none = std::collections::HashSet::new();

        log.check_row_conflict_in("Task", "gone", 0, None, &none, &mut history, 1_000);
        let read = history.events_read;
        let check =
            log.check_row_conflict_in("Task", "t5", 19_900, None, &none, &mut history, usize::MAX);
        assert_eq!(check, RowConflictCheck::Clean);
        assert!(history.events_read - read <= ConflictHistory::PAGE_SIZE);
    }

    #[test]
    fn a_check_stops_when_the_allowance_is_used_up() {
        let store = SharedLog::with(1..=5_000);
        let log = ChangeLog::new().with_store(store);
        let mut history = ConflictHistory::default();
        let none = std::collections::HashSet::new();

        let limited =
            log.check_row_conflict_in("Task", "other", 0, None, &none, &mut history, 1_000);
        assert_eq!(
            limited,
            RowConflictCheck::HistoryUnavailable { server_seq: 5_000 }
        );
        assert!(history.events_read < 1_000 + ConflictHistory::PAGE_SIZE);

        // Another op of the push with no limit reads on from there.
        let full =
            log.check_row_conflict_in("Task", "other", 0, None, &none, &mut history, usize::MAX);
        assert_eq!(full, RowConflictCheck::Clean);
        assert!(history.events_read < 5_000 + 2 * ConflictHistory::PAGE_SIZE);
    }

    // When the head cannot be read, a guarded write cannot be verified:
    // retry, do not resync.
    #[test]
    fn a_failed_head_read_makes_a_conflict_check_retryable() {
        let store = SharedLog::with(1..=5);
        let log = ChangeLog::new().with_store(store.clone());
        log.append_committed((1..=3).map(committed).collect());
        store.down.store(true, std::sync::atomic::Ordering::SeqCst);

        let check = log.check_row_conflict_excluding(
            "Doc",
            "row",
            5,
            None,
            &std::collections::HashSet::new(),
        );
        assert_eq!(check, RowConflictCheck::StoreUnavailable);
    }

    /// A head read that blocks the first call until released.
    #[derive(Debug, Default)]
    struct SlowHead {
        calls: std::sync::atomic::AtomicU64,
        gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    }

    impl ChangeLogStore for SlowHead {
        fn load_recent(&self, _limit: usize, _max_bytes: usize) -> Vec<ChangeEvent> {
            Vec::new()
        }
        fn pull_range(
            &self,
            _since: u64,
            _limit: usize,
        ) -> Result<Vec<ChangeEvent>, StoreReadError> {
            Ok(Vec::new())
        }
        fn head(&self) -> StoreHead {
            let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if call == 1 {
                let gate = self.gate.lock().unwrap().take().unwrap();
                gate.recv().unwrap();
            }
            StoreHead::At(call)
        }
    }

    // Pulls that ask while a head read runs do not use it (it may have
    // started before their event committed). They share the next read.
    #[test]
    fn waiting_pulls_share_one_head_read_that_started_after_them() {
        let (release, gate) = std::sync::mpsc::channel();
        let store = std::sync::Arc::new(SlowHead::default());
        *store.gate.lock().unwrap() = Some(gate);
        let shared = std::sync::Arc::new(SharedHeadRead::default());

        let first = {
            let (shared, store) = (shared.clone(), store.clone());
            std::thread::spawn(move || shared.read(store.as_ref()))
        };
        while store.calls.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            std::thread::yield_now();
        }
        let waiters: Vec<_> = (0..6)
            .map(|_| {
                let (shared, store) = (shared.clone(), store.clone());
                std::thread::spawn(move || shared.read(store.as_ref()))
            })
            .collect();
        while shared.state.lock().unwrap().waiting < 6 {
            std::thread::yield_now();
        }
        release.send(()).unwrap();

        assert_eq!(first.join().unwrap(), StoreHead::At(1));
        for waiter in waiters {
            assert_eq!(waiter.join().unwrap(), StoreHead::At(2));
        }
        assert_eq!(store.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    // Events 1 and 3 arrive, then 2 arrives late. A reader at 1 must not
    // move to 3 before 2 is here.
    #[test]
    fn pull_does_not_skip_an_event_that_arrives_late() {
        let log = ChangeLog::new();
        log.append_committed(vec![committed(1), committed(3)]);

        let page = log.pull(&SyncCursor { last_seq: 1 }, 10).unwrap();
        assert!(page.changes.is_empty());
        assert_eq!(page.cursor.last_seq, 1);

        log.append_committed(vec![committed(2)]);
        let page = log.pull(&SyncCursor { last_seq: 1 }, 10).unwrap();
        let seqs: Vec<u64> = page.changes.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![2, 3]);
        assert_eq!(page.cursor.last_seq, 3);
    }

    #[test]
    fn pull_serves_the_run_before_a_gap_and_stops_there() {
        let log = ChangeLog::new();
        log.append_committed(vec![committed(1), committed(2), committed(4)]);
        let page = log.pull(&SyncCursor { last_seq: 1 }, 10).unwrap();
        let seqs: Vec<u64> = page.changes.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![2]);
        assert_eq!(page.cursor.last_seq, 2);
    }

    // The durable log already holds an event the ring has not received.
    #[test]
    fn pull_reads_the_durable_log_across_a_ring_gap() {
        let durable = std::sync::Arc::new(DurableLog::default());
        durable
            .0
            .lock()
            .unwrap()
            .extend([committed(1), committed(2), committed(3)]);
        let log = ChangeLog::new().with_store(durable.clone());
        log.append_committed(vec![committed(1), committed(3)]);

        let page = log.pull(&SyncCursor { last_seq: 1 }, 10).unwrap();
        let seqs: Vec<u64> = page.changes.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![2, 3]);
        assert_eq!(page.cursor.last_seq, 3);
        assert!(!page.has_more);
    }

    #[test]
    fn pull_resyncs_when_the_durable_log_has_a_hole() {
        let durable = std::sync::Arc::new(DurableLog::default());
        durable
            .0
            .lock()
            .unwrap()
            .extend([committed(1), committed(3)]);
        let log = ChangeLog::new().with_store(durable.clone());
        log.append_committed(vec![committed(1), committed(3)]);

        let err = log.pull(&SyncCursor { last_seq: 1 }, 10).unwrap_err();
        assert!(matches!(err, PullError::ResyncRequired { .. }));
    }

    // Numbers at or below the floor came from the old allocator, which
    // skipped numbers. A delta may cross those holes.
    #[test]
    fn pull_crosses_holes_at_or_below_the_gap_floor() {
        let log = ChangeLog::new().with_gap_floor(10);
        log.append_committed(vec![
            committed(4),
            committed(9),
            committed(11),
            committed(12),
        ]);
        let page = log.pull(&SyncCursor { last_seq: 4 }, 10).unwrap();
        let seqs: Vec<u64> = page.changes.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![9, 11, 12]);

        log.append_committed(vec![committed(14)]);
        let page = log.pull(&SyncCursor { last_seq: 12 }, 10).unwrap();
        assert!(page.changes.is_empty());
        assert_eq!(page.cursor.last_seq, 12);
    }

    // After an upgrade, a client behind the ring must get the old events
    // still on disk. The ring's first event is within the floor of the
    // cursor, but the events between them are on disk, not holes.
    #[test]
    fn pull_reads_disk_before_crossing_the_floor_at_the_ring_front() {
        let store = std::sync::Arc::new(MemStore::default());
        for seq in (801..=999).step_by(2) {
            store.write(&committed(seq));
        }
        let log = ChangeLog::with_capacity(50)
            .with_gap_floor(1000)
            .with_store(store);
        assert_eq!(
            log.pull(&SyncCursor { last_seq: 950 }, 1).unwrap().changes[0].seq,
            951
        );

        let page = log.pull(&SyncCursor { last_seq: 800 }, 10).unwrap();
        let seqs: Vec<u64> = page.changes.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, (801..=819).step_by(2).collect::<Vec<_>>());
        assert!(page.has_more);
    }

    #[test]
    fn append_committed_keeps_numbers_and_fires_sinks() {
        #[derive(Debug, Default)]
        struct Seen(Mutex<Vec<u64>>);
        impl ChangeLogSink for Seen {
            fn push(&self, event: &ChangeEvent) {
                self.0.lock().unwrap().push(event.seq);
            }
        }
        let seen = std::sync::Arc::new(Seen::default());
        let log = ChangeLog::new().with_sink(seen.clone());
        log.append_committed(vec![committed(7), committed(8)]);
        assert_eq!(log.current_seq(), 8);
        assert_eq!(*seen.0.lock().unwrap(), vec![7, 8]);
    }
}
