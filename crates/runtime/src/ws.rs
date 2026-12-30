use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

use pylon_auth::AuthContext;
use pylon_policy::{PolicyEngine, PolicyResult};

pub use crate::request_auth::AuthEnricher;
use crate::request_auth::{AuthResolver, Credentials, Identity, Surface};
use pylon_sync::{ChangeEvent, ChangeKind};
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::protocol::Role;
use tungstenite::{accept_hdr_with_config, protocol::WebSocketConfig, Message, WebSocket};

use crate::change_audience::{change_frame, reads_any, ChangeFrame};
use crate::ip_limit::ConnSlot;
use crate::ws_admission::{Admission, Refused};
use crate::ws_limits::{
    outbound_queue, ControlRates, InboundRate, OutboundReceiver, OutboundSender, QueueBudget,
    RelayRate, Silence, MAX_CONTROL_NAME_BYTES, MAX_CRDT_ROWS_PER_CLIENT, MAX_QUEUED_BYTES,
    MAX_QUEUED_BYTES_ANONYMOUS, MAX_ROOM_NAME_BYTES, SNAPSHOT_QUEUE_WAIT, WAIT_KEEPALIVE,
};

/// Marker trait that lets the WS hub hold sockets from multiple
/// origins behind the same handle: native TCP connections from the
/// dedicated `:4322` listener AND HTTP-upgraded streams that bubble
/// up from tiny_http when a client multiplexes WS on the main port.
///
/// `Send + 'static` are required because reader threads own the
/// stream and broadcasts cross threads via the shard channels.
pub trait WsStream: Read + Write + Send + 'static {}
impl<T: Read + Write + Send + 'static> WsStream for T {}

// ---------------------------------------------------------------------------
// CRDT subscription manager
//
// Per-client subscriptions to (entity, row_id) pairs. Lets the binary CRDT
// broadcast filter to only the clients that asked, instead of fanning out
// every CRDT write to every connected WS client.
//
// Two reverse maps so both hot paths are O(subscribers per row) and
// O(rows per client): the broadcast looks up subscribers by row, the
// disconnect cleanup walks rows by client.
//
// Subscriptions are explicit and ephemeral — a client subscribes when
// useLoroDoc(entity, id) mounts, unsubscribes on unmount or disconnect.
// Server doesn't persist subscriptions across reconnects; the client
// re-sends them.
// ---------------------------------------------------------------------------

#[derive(Default)]
struct SubsState {
    /// (entity, row_id) → set of client_ids subscribed to that row.
    by_row: HashMap<(String, String), HashSet<u64>>,
    /// client_id → set of (entity, row_id) it subscribes to.
    /// Inverted to make disconnect cleanup O(rows per client) instead of
    /// O(total rows in by_row).
    by_client: HashMap<u64, HashSet<(String, String)>>,
}

pub struct CrdtSubscriptions {
    /// Single mutex covers both reverse maps so any pair of operations
    /// (subscribe + unsubscribe across threads, broadcast + disconnect
    /// cleanup) sees a consistent view. Two separate mutexes would let
    /// `subscribe` land in `by_row` while a concurrent `unsubscribe_all`
    /// snapshots `by_client` mid-update, leaving the maps divergent.
    state: Mutex<SubsState>,
}

impl Default for CrdtSubscriptions {
    fn default() -> Self {
        Self {
            state: Mutex::new(SubsState::default()),
        }
    }
}

impl CrdtSubscriptions {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Register a client's interest in a row. Idempotent — re-subscribing
    /// the same client to the same row is a no-op (HashSet semantics).
    /// Returns false, and registers nothing, when the client already holds
    /// [`MAX_CRDT_ROWS_PER_CLIENT`] other rows.
    pub fn subscribe(&self, client_id: u64, entity: &str, row_id: &str) -> bool {
        let key = (entity.to_string(), row_id.to_string());
        let mut state = self.state.lock().unwrap();
        if state
            .by_client
            .get(&client_id)
            .is_some_and(|rows| rows.len() >= MAX_CRDT_ROWS_PER_CLIENT && !rows.contains(&key))
        {
            return false;
        }
        state
            .by_row
            .entry(key.clone())
            .or_default()
            .insert(client_id);
        state.by_client.entry(client_id).or_default().insert(key);
        true
    }

    /// Drop one subscription. Cleans up empty maps so the working set
    /// stays bounded — long-running connections that subscribe and
    /// unsubscribe to many rows over their lifetime don't accumulate
    /// orphan empty entries.
    pub fn unsubscribe(&self, client_id: u64, entity: &str, row_id: &str) {
        let key = (entity.to_string(), row_id.to_string());
        let mut state = self.state.lock().unwrap();
        if let Some(set) = state.by_row.get_mut(&key) {
            set.remove(&client_id);
            if set.is_empty() {
                state.by_row.remove(&key);
            }
        }
        if let Some(set) = state.by_client.get_mut(&client_id) {
            set.remove(&key);
            if set.is_empty() {
                state.by_client.remove(&client_id);
            }
        }
    }

    /// Drop every subscription for a client (called on WS disconnect or
    /// when a broadcast send fails for that client). Atomic over the
    /// whole client's subscription set — broadcast snapshots taken
    /// concurrently see the client either fully present or fully gone.
    pub fn unsubscribe_all(&self, client_id: u64) {
        let mut state = self.state.lock().unwrap();
        let rows: Vec<(String, String)> = state
            .by_client
            .remove(&client_id)
            .map(|set| set.into_iter().collect())
            .unwrap_or_default();
        for key in rows {
            if let Some(set) = state.by_row.get_mut(&key) {
                set.remove(&client_id);
                if set.is_empty() {
                    state.by_row.remove(&key);
                }
            }
        }
    }

    /// Snapshot the subscriber set for a row. Returns an owned `Vec`
    /// rather than a guard so the broadcast hot path doesn't hold the
    /// mutex during the per-client send loop.
    pub fn subscribers(&self, entity: &str, row_id: &str) -> Vec<u64> {
        let key = (entity.to_string(), row_id.to_string());
        let state = self.state.lock().unwrap();
        state
            .by_row
            .get(&key)
            .map(|set| set.iter().copied().collect())
            .unwrap_or_default()
    }

    /// Diagnostic: total number of (client, row) pairs.
    pub fn total_subscriptions(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .by_row
            .values()
            .map(|s| s.len())
            .sum()
    }
}

// ---------------------------------------------------------------------------
// Room subscription manager
//
// Per-client subscriptions to room names. Lets `room-update` pushes fan
// out only to clients that explicitly subscribed to a room, instead of
// blasting every connected WS client (which `broadcast_presence` does
// for the legacy SDK firehose).
//
// Same two-map design as `CrdtSubscriptions`:
//   - by_room: room → set of client_ids
//   - by_client: client_id → set of rooms
// plus user_by_client (client_id → the user it subscribed as), so a
// closing connection can tell whether another connection of the same
// user still holds a room. All maps live under a single mutex so
// disconnect cleanup and concurrent subscribe never tear.
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RoomSubsState {
    /// room → set of client_ids subscribed to that room.
    by_room: HashMap<String, HashSet<u64>>,
    /// client_id → set of rooms it subscribes to.
    by_client: HashMap<u64, HashSet<String>>,
    /// client_id → user id the client subscribed as. No entry for a
    /// client that subscribed without a user id (an admin context with no user).
    user_by_client: HashMap<u64, String>,
}

/// The result of [`RoomSubscriptions::release_client`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReleasedRooms {
    /// The user the client subscribed as, if any.
    pub user_id: Option<String>,
    /// Rooms the client subscribed to where no other client of the same
    /// user is still subscribed. Empty when `user_id` is `None`.
    pub last_rooms: Vec<String>,
}

pub struct RoomSubscriptions {
    state: Mutex<RoomSubsState>,
}

impl Default for RoomSubscriptions {
    fn default() -> Self {
        Self {
            state: Mutex::new(RoomSubsState::default()),
        }
    }
}

impl RoomSubscriptions {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Record that `client_id` receives pushes for `room`. `user_id` is
    /// the user the connection is authenticated as; `release_client`
    /// uses it to decide whether the user still holds the room.
    pub fn subscribe(&self, client_id: u64, room: &str, user_id: Option<&str>) {
        let mut state = self.state.lock().unwrap();
        state
            .by_room
            .entry(room.to_string())
            .or_default()
            .insert(client_id);
        state
            .by_client
            .entry(client_id)
            .or_default()
            .insert(room.to_string());
        if let Some(uid) = user_id {
            state.user_by_client.insert(client_id, uid.to_string());
        }
    }

    pub fn unsubscribe(&self, client_id: u64, room: &str) {
        let mut state = self.state.lock().unwrap();
        if let Some(set) = state.by_room.get_mut(room) {
            set.remove(&client_id);
            if set.is_empty() {
                state.by_room.remove(room);
            }
        }
        if let Some(set) = state.by_client.get_mut(&client_id) {
            set.remove(room);
            if set.is_empty() {
                state.by_client.remove(&client_id);
                state.user_by_client.remove(&client_id);
            }
        }
    }

    /// Drop every subscription `user_id`'s clients hold to `room`, and
    /// return those clients. Called when the user leaves the room (or is
    /// removed from it): a subscription without membership would keep
    /// receiving the room's events.
    pub fn unsubscribe_user(&self, room: &str, user_id: &str) -> Vec<u64> {
        let mut guard = self.state.lock().unwrap();
        let state = &mut *guard;
        let clients: Vec<u64> = state
            .by_room
            .get(room)
            .map(|set| {
                set.iter()
                    .copied()
                    .filter(|c| state.user_by_client.get(c).map(String::as_str) == Some(user_id))
                    .collect()
            })
            .unwrap_or_default();
        for client in &clients {
            if let Some(set) = state.by_room.get_mut(room) {
                set.remove(client);
                if set.is_empty() {
                    state.by_room.remove(room);
                }
            }
            if let Some(set) = state.by_client.get_mut(client) {
                set.remove(room);
                if set.is_empty() {
                    state.by_client.remove(client);
                    state.user_by_client.remove(client);
                }
            }
        }
        clients
    }

    /// Drop every room subscription for this client. Called on WS
    /// disconnect. Returns the client's user and the rooms that user no
    /// longer holds through any other client, in one step under the
    /// lock, so two connections of one user closing at the same time
    /// cannot both conclude that the other still holds the room.
    pub fn release_client(&self, client_id: u64) -> ReleasedRooms {
        let mut guard = self.state.lock().unwrap();
        let state = &mut *guard;
        let user_id = state.user_by_client.remove(&client_id);
        let rooms: Vec<String> = state
            .by_client
            .remove(&client_id)
            .map(|set| set.into_iter().collect())
            .unwrap_or_default();
        let mut last_rooms = Vec::new();
        for room in rooms {
            let mut held_elsewhere = false;
            if let Some(set) = state.by_room.get_mut(&room) {
                set.remove(&client_id);
                if let Some(uid) = user_id.as_deref() {
                    held_elsewhere = set.iter().any(|other| {
                        state.user_by_client.get(other).map(String::as_str) == Some(uid)
                    });
                }
                if set.is_empty() {
                    state.by_room.remove(&room);
                }
            }
            if user_id.is_some() && !held_elsewhere {
                last_rooms.push(room);
            }
        }
        ReleasedRooms {
            user_id,
            last_rooms,
        }
    }

    /// Snapshot the subscriber set for a room. Returns an owned `Vec`
    /// rather than a guard so the per-client send loop runs without
    /// holding the mutex.
    pub fn subscribers(&self, room: &str) -> Vec<u64> {
        let state = self.state.lock().unwrap();
        state
            .by_room
            .get(room)
            .map(|set| set.iter().copied().collect())
            .unwrap_or_default()
    }

    pub fn total_subscriptions(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .by_room
            .values()
            .map(|s| s.len())
            .sum()
    }
}

/// Number of shards for distributing WebSocket clients.
/// Must be a power of two for even modulo distribution.
const NUM_SHARDS: usize = 16;

/// Where a `presence`/`topic` WS frame should be delivered.
#[derive(Debug, PartialEq, Eq)]
enum PresenceTarget {
    /// Room-scoped fanout to that room's subscribers (sender is a member).
    Room,
    /// Legacy un-scoped global broadcast (opt-in only).
    Global,
    /// Don't relay — roomless without opt-in, or a non-member sender.
    Drop,
}

/// The frame other clients receive for a client's `presence` or `topic`
/// frame. Only the fields of that protocol are copied: `room`, `event`,
/// `topic` and `data`. The sync protocol's own fields (`seq`, `entity`,
/// `row_id`, `kind`) share this socket, so a client's copy of them must
/// never reach another client. `from` is always the authenticated sender.
fn relayed_peer_frame(kind: &str, frame: &serde_json::Value, from: &str) -> serde_json::Value {
    let mut relayed = serde_json::Map::new();
    relayed.insert("type".into(), kind.into());
    relayed.insert("from".into(), from.into());
    for field in ["room", "event", "topic", "data"] {
        if let Some(value) = frame.get(field) {
            relayed.insert(field.into(), value.clone());
        }
    }
    serde_json::Value::Object(relayed)
}

/// The `from` of a relayed `presence`/`topic` frame. An anonymous connection
/// has no sender name and relays nothing.
fn relay_sender(auth: &pylon_auth::AuthContext) -> Option<&str> {
    auth.user_id
        .as_deref()
        .or_else(|| auth.is_admin.then_some("admin"))
}

/// Routing decision for a `presence`/`topic` frame. Secure by default:
/// a frame with a `room` relays ONLY if the sender is a member; a roomless
/// frame is dropped unless the operator opted into the global firehose. This
/// closes the cross-tenant relay where `broadcast_presence` fanned every
/// frame to every connected client with no scoping.
fn presence_target(has_room: bool, room_member: bool, allow_unscoped: bool) -> PresenceTarget {
    match (has_room, room_member, allow_unscoped) {
        (true, true, _) => PresenceTarget::Room,
        (true, false, _) => PresenceTarget::Drop,
        (false, _, true) => PresenceTarget::Global,
        (false, _, false) => PresenceTarget::Drop,
    }
}

/// Maximum number of outbound messages queued per shard. Once the broadcast
/// worker thread falls this many behind, the OLDEST queued message is
/// dropped to make room for the new one. That means slow subscribers can
/// miss messages — but the alternative (unbounded queue) was OOM when a
/// single stuck client blocked its shard worker.
///
/// Callers that need exact delivery should layer their own retry on top
/// (the change-log cursor protocol already does this for sync).
const BROADCAST_QUEUE_DEPTH: usize = 1024;

/// Read timeout on each WebSocket read. Kept low so the mutex guarding the
/// socket is released frequently, letting the broadcaster get its turn even
/// if the client never sends anything. Previously this was 120s, which meant
/// one quiet client could wedge the shard's writer for up to two minutes.
const WS_READ_TIMEOUT: Duration = Duration::from_millis(200);

/// The close code for "resync required": live delivery skipped changes
/// this connection may need. The client reconnects and pulls. The relay
/// uses the same code.
pub const RESYNC_REQUIRED_CLOSE: u16 = 4410;

/// One entry per connected client. The socket lives behind its OWN
/// `Mutex`, not a shard-wide one, so the reader thread's blocking
/// `socket.read()` doesn't hold a lock that covers every client in the
/// same shard. The broadcaster iterates the client map (outer lock is
/// brief — O(count of clients in shard)), then grabs each client's
/// individual mutex to do the `socket.send`. Contention is now per-
/// client instead of per-shard.
///
/// Auth context is captured at registration time (post-handshake auth
/// resolution). It's wrapped in `RwLock` so the runtime can refresh
/// the tenant slot in place when the user's session mutates (POST
/// /api/auth/select-org, /api/auth/clear-org, session revoke) without
/// forcing the client to reconnect. Without the in-place refresh, the
/// per-client filter on every change-event broadcast would keep
/// running against the pre-select-org tenant for the connection's
/// lifetime — silently dropping rows the user just gained access to,
/// or worse, leaking rows from the org they switched away from.
///
/// Read lock is held briefly during `broadcast_change`'s policy check
/// + `send_text_to_user`'s user-id filter — both fast field reads,
/// not socket I/O. Write lock is held only by `update_auth_for_user`
/// at session-change time (rare). RwLock vs Mutex chosen because the
/// hot path is read-only and N clients per shard fan out to the same
/// lock pattern.
/// Per-client outbound queue depth. When the queue fills, the
/// broadcaster's `try_send` fails for this client and the event is
/// dropped (logged at error level). The client's next pull catches
/// it back up via the cursor protocol. 256 events / client is enough
/// for any realistic burst — broadcasters that overrun a single client
/// at this rate are probably misconfigured.
const PER_CLIENT_OUTBOUND_DEPTH: usize = 256;

pub use pylon_sync::SYNC_READY_ORDERED_FRAME;

/// A queued payload. Shared data becomes an owned WebSocket message only
/// when the writer removes it from the queue.
#[derive(Debug)]
pub enum OutboundMessage {
    Text(Arc<str>),
    Binary(Arc<[u8]>),
    Control(Message),
}

impl OutboundMessage {
    pub(crate) fn payload_bytes(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Binary(bytes) => bytes.len(),
            Self::Control(message) => message.len(),
        }
    }

    /// How many receivers share the payload's allocation, about.
    pub(crate) fn shared_by(&self) -> usize {
        let references = match self {
            Self::Text(text) => Arc::strong_count(text),
            Self::Binary(bytes) => Arc::strong_count(bytes),
            Self::Control(_) => 1,
        };
        // The sender holds one while it fans out.
        references.saturating_sub(1).max(1)
    }

    fn into_message(self) -> Message {
        match self {
            Self::Text(text) => Message::Text(text.to_string()),
            Self::Binary(bytes) => Message::Binary(bytes.to_vec()),
            Self::Control(message) => message,
        }
    }
}

pub struct WsClient {
    /// The WebSocket struct itself, behind a per-client mutex. Reader
    /// thread holds this during `ws.read()`. Direct-send paths that
    /// don't go through the broadcast queue (e.g. the auto-pong reply
    /// inside the read loop) still take the mutex briefly — they're
    /// already holding it from the reader's context anyway.
    pub socket: Mutex<WebSocket<Box<dyn WsStream>>>,
    /// Outbound queue used by broadcasters. Pushing here via `try_send`
    /// never blocks on the socket mutex, so a wedged reader (waiting on
    /// `ws.read()` with no client traffic) can't starve broadcasts the
    /// way it did pre-refactor. The reader drains this queue between
    /// reads under the same lock it already holds.
    ///
    /// Bounded by frames and by payload bytes (see [`crate::ws_limits`]).
    pub outbound_tx: OutboundSender,
    /// Receiver half of the outbound queue, parked here so the reader
    /// thread can take ownership during `run_authenticated_session`.
    /// The receiver is `!Sync`, so we hand it out once via `take()`
    /// rather than try to share it. After the reader takes the Receiver
    /// this slot is `None`; broadcasters only use `outbound_tx`.
    pub outbound_rx: Mutex<Option<OutboundReceiver>>,
    pub auth: RwLock<AuthContext>,
    /// The bearer token the connection authenticated with. Re-resolved
    /// when a session of this user ends (see [`WsHub::revalidate_user`]).
    token: Option<String>,
    /// Set once when the server ends the connection: its credentials
    /// ended, or live delivery can no longer reach it in order. The client
    /// is out of the fan-out; the reader thread ends the session at its
    /// next iteration and processes no further control messages, and the
    /// writer sends what is queued, then this close.
    ///
    /// Shared with the dedicated writer, which holds no sender: it still
    /// sends the close after the hub and the reader drop the client.
    ended: Arc<std::sync::OnceLock<EndReason>>,
    /// The roles the connection's credential itself carries (JWT claims),
    /// before the active org's role was added. A role refresh starts from
    /// these, so it replaces the org role and keeps the credential's.
    base_roles: RwLock<Vec<String>>,
}

/// Why the server ended a connection: its close frame.
#[derive(Clone, Copy, Debug)]
struct EndReason {
    code: u16,
    reason: &'static str,
}

impl EndReason {
    /// Credentials ended.
    const SESSION_ENDED: Self = Self {
        code: 1008,
        reason: "session ended",
    };
    /// Live delivery skipped changes this connection may need.
    const RESYNC_REQUIRED: Self = Self {
        code: RESYNC_REQUIRED_CLOSE,
        reason: "resync required",
    };
    /// The client answers no ping.
    const SILENT: Self = Self {
        code: 1001,
        reason: "no answer to a ping",
    };
    /// The client sent a message over the limit.
    const MESSAGE_TOO_BIG: Self = Self {
        code: 1009,
        reason: "the message is larger than PYLON_WS_MAX_MESSAGE",
    };

    fn close_message(self) -> Message {
        Message::Close(Some(tungstenite::protocol::CloseFrame {
            code: tungstenite::protocol::frame::coding::CloseCode::from(self.code),
            reason: self.reason.into(),
        }))
    }
}

impl WsClient {
    fn is_ended(&self) -> bool {
        self.ended.get().is_some()
    }

    /// The identity the connection has now (see [`WsHub::refresh_identity`]).
    fn current_auth(&self) -> AuthContext {
        self.auth
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// End the connection. The first reason wins. The close goes through
    /// the outbound queue when it has room; when the queue is full, the
    /// writer sends it after the queued frames (see `drain_outbound`).
    /// Removing the client from the fan-out is the caller's part.
    fn end(&self, reason: EndReason) {
        if self.ended.set(reason).is_ok() {
            let _ = self
                .outbound_tx
                .try_send_close(OutboundMessage::Control(reason.close_message()));
        }
    }
}

/// End a client for which a read rule of `entity` could not be answered. To
/// skip the change would leave a wrong row in its replica; it connects again
/// and pulls.
fn end_unchecked(id: u64, client: &ClientSocket, entity: &str, unanswered: &PolicyResult) {
    tracing::warn!(
        client_id = id,
        entity,
        error = ?unanswered,
        "[ws] a policy could not be checked; closed the client with 4410"
    );
    client.end(EndReason::RESYNC_REQUIRED);
}

/// Send one queued frame. Returns false when the connection is finished:
/// the send failed or the frame was the close.
fn send_outbound(ws: &mut WebSocket<Box<dyn WsStream>>, msg: OutboundMessage) -> bool {
    let close = matches!(&msg, OutboundMessage::Control(Message::Close(_)));
    ws.send(msg.into_message()).is_ok() && !close
}

/// The dedicated writer thread's loop: send each frame as it is queued,
/// until a send fails, the close goes out, or the queue closes (the
/// client was dropped; the close follows the frames still queued).
fn write_until_finished(
    ws: &mut WebSocket<Box<dyn WsStream>>,
    rx: &OutboundReceiver,
    ended: &std::sync::OnceLock<EndReason>,
) {
    loop {
        if !drain_outbound(ws, rx, ended) {
            return;
        }
        // A close `end` cannot queue comes after a full queue, which
        // wakes this.
        match rx.recv() {
            Ok(msg) => {
                if !send_outbound(ws, msg) {
                    return;
                }
            }
            Err(_) => {
                send_end_close(ws, ended);
                return;
            }
        }
    }
}

/// The queue closed: send the close of a connection the server ended.
fn send_end_close(ws: &mut WebSocket<Box<dyn WsStream>>, ended: &std::sync::OnceLock<EndReason>) {
    if let Some(reason) = ended.get() {
        let _ = ws.send(reason.close_message());
    }
}

/// Send queued frames, ending with the close when the connection has
/// ended. Returns false when the connection is finished: a send failed or
/// the close went out. Used by both writer modes.
fn drain_outbound(
    ws: &mut WebSocket<Box<dyn WsStream>>,
    rx: &OutboundReceiver,
    ended: &std::sync::OnceLock<EndReason>,
) -> bool {
    loop {
        match rx.try_recv() {
            Ok(msg) => {
                if !send_outbound(ws, msg) {
                    return false;
                }
            }
            Err(mpsc::TryRecvError::Empty) => {
                let Some(reason) = ended.get() else {
                    return true;
                };
                // Frames queued before the end are visible now; the close
                // may be among them (it is missing when the queue was full).
                while let Ok(msg) = rx.try_recv() {
                    if !send_outbound(ws, msg) {
                        return false;
                    }
                }
                let _ = ws.send(reason.close_message());
                return false;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                send_end_close(ws, ended);
                return false;
            }
        }
    }
}

type ClientSocket = Arc<WsClient>;

/// A single shard holding a subset of WebSocket clients.
///
/// The outer `Mutex<HashMap>` is held only for insert/remove and while
/// enumerating client handles — never across I/O.
struct Shard {
    clients: Mutex<HashMap<u64, ClientSocket>>,
    /// The queued bytes of all clients of the hub.
    budget: Arc<QueueBudget>,
}

impl Shard {
    #[cfg(test)]
    fn new() -> Self {
        Self::with_budget(QueueBudget::new().0)
    }

    fn with_budget(budget: Arc<QueueBudget>) -> Self {
        Self {
            clients: Mutex::new(HashMap::new()),
            budget,
        }
    }

    fn add(
        &self,
        id: u64,
        ws: WebSocket<Box<dyn WsStream>>,
        auth: AuthContext,
        token: Option<String>,
        base_roles: Vec<String>,
    ) -> ClientSocket {
        // One slot more than the change budget, for the ready frame.
        let max_bytes = if auth.user_id.is_some() || auth.is_admin {
            MAX_QUEUED_BYTES
        } else {
            MAX_QUEUED_BYTES_ANONYMOUS
        };
        let (outbound_tx, outbound_rx) = outbound_queue(
            PER_CLIENT_OUTBOUND_DEPTH + 1,
            max_bytes,
            Arc::clone(&self.budget),
        );
        // First frame, queued before the client joins the fan-out map, so
        // it precedes every change this socket gets. A client starts its
        // catch-up pull when it arrives: an event committed before then
        // is in the pull, and one committed after reaches this socket.
        let _ = outbound_tx.try_send(OutboundMessage::Text(Arc::from(SYNC_READY_ORDERED_FRAME)));
        let handle = Arc::new(WsClient {
            socket: Mutex::new(ws),
            outbound_tx,
            outbound_rx: Mutex::new(Some(outbound_rx)),
            auth: RwLock::new(auth),
            token,
            ended: Arc::new(std::sync::OnceLock::new()),
            base_roles: RwLock::new(base_roles),
        });
        self.clients.lock().unwrap().insert(id, Arc::clone(&handle));
        handle
    }

    /// A connected client's auth and its credential's own roles.
    /// Add this shard's clients authenticated as one of `users` to `out`.
    fn client_ids_by_user(&self, users: &HashSet<String>, out: &mut HashMap<String, Vec<u64>>) {
        let clients = self.clients.lock().unwrap();
        for (id, handle) in clients.iter() {
            let auth = match handle.auth.read() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let Some(user) = auth.user_id.as_deref() {
                if users.contains(user) {
                    out.entry(user.to_string()).or_default().push(*id);
                }
            }
        }
    }

    fn auth_and_base_roles(&self, id: u64) -> Option<(pylon_auth::AuthContext, Vec<String>)> {
        let handle = self.clients.lock().unwrap().get(&id).map(Arc::clone)?;
        let auth = match handle.auth.read() {
            Ok(g) => g.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        let base = match handle.base_roles.read() {
            Ok(g) => g.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        Some((auth, base))
    }

    fn remove(&self, id: u64) {
        self.clients.lock().unwrap().remove(&id);
    }

    /// Send a string message to ALL clients in this shard, no filtering.
    /// Used for presence/topic relays where every client in the room
    /// genuinely should see the message — those messages don't carry
    /// row data. Change events go through `broadcast_change` instead so
    /// the per-client tenant filter runs.
    ///
    /// Snapshot the client handles under the shard lock, drop the shard
    /// lock, then contend only with per-client mutexes to do the writes.
    /// This is what lets a reader thread hold its client's mutex for a
    /// socket.read() without stalling broadcasts for the whole shard.
    fn broadcast(&self, msg: &Arc<str>) {
        let handles: Vec<(u64, ClientSocket)> = {
            let clients = self.clients.lock().unwrap();
            clients.iter().map(|(id, h)| (*id, Arc::clone(h))).collect()
        };
        let mut dead: Vec<u64> = Vec::new();
        for (id, handle) in handles {
            match handle
                .outbound_tx
                .try_send_peer(OutboundMessage::Text(Arc::clone(msg)))
            {
                Ok(()) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => dead.push(id),
                Err(mpsc::TrySendError::Full(_)) => {
                    tracing::debug!(
                        client_id = id,
                        "[ws] per-client outbound queue full — dropping presence/topic message"
                    );
                }
            }
        }
        if !dead.is_empty() {
            let mut clients = self.clients.lock().unwrap();
            for id in &dead {
                clients.remove(id);
            }
        }
    }

    /// Send a change event to clients in this shard whose stored
    /// `AuthContext` passes the entity's read policy. Skips clients
    /// without permission so client A never sees client B's tenant
    /// data.
    ///
    /// For Update events with `event.prev_data`, runs a two-stage
    /// check per subscriber: post first (against `event.data`); on
    /// deny, pre (against `event.prev_data`). When pre allowed and
    /// post denied (the visibility-flip case), the subscriber gets
    /// the pre-serialized synthesized Delete JSON instead of being
    /// silently dropped — closing the stale-row ghost where a row
    /// that "moves away" stays in the replica indefinitely.
    fn broadcast_change(
        &self,
        event: &ChangeEvent,
        json: &Arc<str>,
        synth_delete_json: Option<&Arc<str>>,
        id_only_delete_json: Option<&Arc<str>>,
        policy: &PolicyEngine,
    ) {
        let _exists_memo = pylon_policy::ExistsMemo::scope();
        let handles: Vec<(u64, ClientSocket)> = {
            let clients = self.clients.lock().unwrap();
            clients.iter().map(|(id, h)| (*id, Arc::clone(h))).collect()
        };
        let mut dead: Vec<u64> = Vec::new();
        let mut delivered = 0u32;
        let mut denied = 0u32;
        let mut tombstoned = 0u32;
        for (id, handle) in handles {
            // Ended since the snapshot: it gets no later change.
            if handle.is_ended() {
                continue;
            }
            // Per-client policy check. Read-lock the per-client auth
            // so a concurrent session-changed update doesn't tear
            // the AuthContext mid-check.
            let auth = match handle.auth.read() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            let frame = change_frame(policy, event, &auth);
            drop(auth);
            let payload = match frame {
                Ok(Some(ChangeFrame::Full)) => Some(json),
                Ok(Some(frame)) => {
                    tombstoned += 1;
                    synth_delete_json
                        .filter(|_| frame == ChangeFrame::SynthDelete)
                        .or(id_only_delete_json)
                }
                Ok(None) => None,
                Err(unanswered) => {
                    end_unchecked(id, &handle, &event.entity, &unanswered);
                    dead.push(id);
                    continue;
                }
            };
            let Some(payload) = payload else {
                denied += 1;
                continue;
            };
            // Push to the per-client outbound channel rather than
            // grabbing the socket mutex. The reader thread drains the
            // channel under its own lock between reads — broadcasters
            // never contend.
            match handle
                .outbound_tx
                .try_send(OutboundMessage::Text(Arc::clone(payload)))
            {
                Ok(()) => delivered += 1,
                Err(mpsc::TrySendError::Disconnected(_)) => dead.push(id),
                Err(mpsc::TrySendError::Full(_)) => {
                    // A later change must not reach this client: its
                    // cursor would move past this one. End it; it
                    // reconnects and pulls.
                    tracing::warn!(
                        client_id = id,
                        entity = %event.entity,
                        seq = event.seq,
                        "[ws] client outbound queue full; closed it with 4410"
                    );
                    handle.end(EndReason::RESYNC_REQUIRED);
                    dead.push(id);
                }
            }
        }
        let _ = tombstoned;
        tracing::debug!(
            entity = %event.entity,
            delivered,
            denied,
            dead = dead.len(),
            "[ws.broadcast_change] fanout complete"
        );
        if !dead.is_empty() {
            let mut clients = self.clients.lock().unwrap();
            for id in &dead {
                clients.remove(id);
            }
        }
    }

    /// Send a binary frame to a SPECIFIC subset of this shard's clients.
    /// Used by the per-client subscription path — `WsHub::broadcast_binary_to`
    /// computes which ids each shard owns and calls this with just those.
    ///
    /// Same per-client lock pattern as `broadcast` / `broadcast_binary`,
    /// just filtered up front instead of iterating the whole shard.
    ///
    /// Returns the list of client ids whose send failed so the caller
    /// can also clear those ids from the CRDT subscription registry —
    /// without that step a dead client's subscription entries linger
    /// until the reader thread notices the EOF and runs unsubscribe_all,
    /// which can take up to one read-timeout (200ms) longer than the
    /// send-side death detection.
    /// Partition `ids` into (allowed, denied) by re-running
    /// `check_entity_read` against each client's current `AuthContext`.
    /// Admins bypass the gate (matches `broadcast_change`). Clients
    /// whose handles have already been swept (Disconnected from the
    /// shard map) are silently dropped from both lists — they're
    /// dead, not denied. A client whose rule could not be answered is ended
    /// with 4410 and is in the third list.
    ///
    /// Used by `broadcast_binary_to_authed` (codex P1 — CRDT
    /// subscriptions leaked frames after permission revocation).
    fn filter_binary_recipients(
        &self,
        ids: &[u64],
        entity: &str,
        row: &serde_json::Value,
        policy: &PolicyEngine,
    ) -> (Vec<u64>, Vec<u64>, Vec<u64>) {
        let _exists_memo = pylon_policy::ExistsMemo::scope();
        let handles: Vec<(u64, ClientSocket)> = {
            let clients = self.clients.lock().unwrap();
            ids.iter()
                .filter_map(|id| clients.get(id).map(|h| (*id, Arc::clone(h))))
                .collect()
        };
        let mut allowed: Vec<u64> = Vec::with_capacity(handles.len());
        let mut denied: Vec<u64> = Vec::new();
        let mut ended: Vec<u64> = Vec::new();
        for (id, handle) in handles {
            let auth = match handle.auth.read() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            // Unscoped admin (no active tenant) bypasses; admin-with-tenant is
            // scoped via check_entity_read below. See is_unscoped_admin.
            if auth.is_unscoped_admin() {
                allowed.push(id);
                continue;
            }
            match policy.check_entity_read(entity, &auth, Some(row)).decided() {
                Ok(true) => allowed.push(id),
                Ok(false) => denied.push(id),
                Err(unanswered) => {
                    end_unchecked(id, &handle, entity, &unanswered);
                    ended.push(id);
                }
            }
        }
        for id in &ended {
            self.remove(*id);
        }
        (allowed, denied, ended)
    }

    fn send_binary_to(&self, ids: &[u64], msg: &Arc<[u8]>) -> Vec<u64> {
        let handles: Vec<(u64, ClientSocket)> = {
            let clients = self.clients.lock().unwrap();
            ids.iter()
                .filter_map(|id| clients.get(id).map(|h| (*id, Arc::clone(h))))
                .collect()
        };
        let mut dead: Vec<u64> = Vec::new();
        for (id, handle) in handles {
            match handle
                .outbound_tx
                .try_send(OutboundMessage::Binary(Arc::clone(msg)))
            {
                Ok(()) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => dead.push(id),
                Err(mpsc::TrySendError::Full(_)) => {
                    // A document that misses an update cannot apply the
                    // later ones. End the client; it reconnects and gets
                    // fresh snapshots.
                    tracing::warn!(
                        client_id = id,
                        "[ws] client outbound queue full; closed it with 4410"
                    );
                    handle.end(EndReason::RESYNC_REQUIRED);
                    dead.push(id);
                }
            }
        }
        if !dead.is_empty() {
            let mut clients = self.clients.lock().unwrap();
            for id in &dead {
                clients.remove(id);
            }
        }
        dead
    }

    /// Send a single text frame to one client by id. Reactive query
    /// push path: re-runner calls this with the new JSON result
    /// envelope. No-op if the id has already been swept out (dead
    /// connection). A client whose queue is full is ended with 4410.
    fn client(&self, client_id: u64) -> Option<ClientSocket> {
        self.clients.lock().unwrap().get(&client_id).map(Arc::clone)
    }

    /// Queue a frame that nothing sends again. A client with no room for it
    /// is ended; it connects again and subscribes again.
    fn send_text_to_one(&self, client_id: u64, text: &Arc<str>) {
        if self.offer_text_to_one(client_id, text) {
            return;
        }
        tracing::warn!(
            client_id,
            "[ws] client outbound queue full; closed it with 4410"
        );
        if let Some(client) = self.client(client_id) {
            client.end(EndReason::RESYNC_REQUIRED);
        }
        self.clients.lock().unwrap().remove(&client_id);
    }

    /// Queue a frame. False when the client has no room for it now.
    fn offer_text_to_one(&self, client_id: u64, text: &Arc<str>) -> bool {
        let Some(client) = self.client(client_id) else {
            return true;
        };
        let msg = OutboundMessage::Text(Arc::clone(text));
        match client.outbound_tx.try_send(msg) {
            Ok(()) => true,
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.clients.lock().unwrap().remove(&client_id);
                true
            }
            Err(mpsc::TrySendError::Full(_)) => false,
        }
    }

    fn send_text_to_many(&self, ids: &[u64], text: &Arc<str>) {
        if ids.is_empty() {
            return;
        }
        let handles: Vec<_> = {
            let clients = self.clients.lock().unwrap();
            ids.iter()
                .filter_map(|id| clients.get(id).map(|handle| (*id, Arc::clone(handle))))
                .collect()
        };
        let mut dead = Vec::new();
        for (id, handle) in handles {
            match handle
                .outbound_tx
                .try_send_peer(OutboundMessage::Text(Arc::clone(text)))
            {
                Ok(()) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => dead.push((id, handle)),
                Err(mpsc::TrySendError::Full(_)) => {
                    tracing::debug!(
                        client_id = id,
                        "[ws] per-client outbound full — dropping room frame"
                    );
                }
            }
        }
        if !dead.is_empty() {
            let mut clients = self.clients.lock().unwrap();
            for (id, handle) in dead {
                if clients
                    .get(&id)
                    .is_some_and(|current| Arc::ptr_eq(current, &handle))
                {
                    clients.remove(&id);
                }
            }
        }
    }

    /// Binary fanout for CRDT updates. Same per-client outbound-queue
    /// pattern as `broadcast` above. Queues share the payload; the writer
    /// copies it into the owned buffer required by tungstenite.
    fn broadcast_binary(&self, msg: &Arc<[u8]>) {
        let handles: Vec<(u64, ClientSocket)> = {
            let clients = self.clients.lock().unwrap();
            clients.iter().map(|(id, h)| (*id, Arc::clone(h))).collect()
        };
        let mut dead: Vec<u64> = Vec::new();
        for (id, handle) in handles {
            match handle
                .outbound_tx
                .try_send(OutboundMessage::Binary(Arc::clone(msg)))
            {
                Ok(()) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => dead.push(id),
                Err(mpsc::TrySendError::Full(_)) => {
                    tracing::error!(
                        client_id = id,
                        "[ws] per-client outbound full — dropping CRDT binary frame"
                    );
                }
            }
        }
        if !dead.is_empty() {
            let mut clients = self.clients.lock().unwrap();
            for id in &dead {
                clients.remove(id);
            }
        }
    }

    /// Send a text message to every client in this shard whose
    /// authenticated user_id matches. Used by the session-changed
    /// push: when SessionStore mutates a session's tenant, the hub
    /// fans the new state to all of that user's connected tabs so
    /// each engine refreshes without app-level notifySessionChanged
    /// calls. Admin-token connections (no user_id) are skipped.
    fn send_text_to_user(&self, user_id: &str, msg: &Arc<str>) {
        self.send_text_to_user_if(user_id, msg, "", |_| Ok(true));
    }

    /// [`Self::send_text_to_user`] to the clients whose auth passes `allow`,
    /// a check on `entity`. A client whose check could not be answered is
    /// ended with 4410.
    fn send_text_to_user_if(
        &self,
        user_id: &str,
        msg: &Arc<str>,
        entity: &str,
        allow: impl Fn(&AuthContext) -> Result<bool, PolicyResult>,
    ) {
        let _exists_memo = pylon_policy::ExistsMemo::scope();
        let handles: Vec<(u64, ClientSocket)> = {
            let clients = self.clients.lock().unwrap();
            clients
                .iter()
                .filter(|(_, h)| {
                    let auth = match h.auth.read() {
                        Ok(g) => g,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    auth.user_id.as_deref() == Some(user_id)
                })
                .map(|(id, h)| (*id, Arc::clone(h)))
                .collect()
        };
        let mut dead: Vec<u64> = Vec::new();
        for (id, handle) in handles {
            // Checked outside the clients lock: a read policy can query
            // the store.
            let allowed = {
                let auth = match handle.auth.read() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                allow(&auth)
            };
            match allowed {
                Ok(true) => {}
                Ok(false) => continue,
                Err(unanswered) => {
                    end_unchecked(id, &handle, entity, &unanswered);
                    dead.push(id);
                    continue;
                }
            }
            match handle
                .outbound_tx
                .try_send(OutboundMessage::Text(Arc::clone(msg)))
            {
                Ok(()) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => dead.push(id),
                Err(mpsc::TrySendError::Full(_)) => {
                    // A session change or a re-sync hint for this user.
                    // Without it the replica can keep rows it may no
                    // longer read: end the connection so it resyncs.
                    tracing::warn!(
                        client_id = id,
                        user_id = %user_id,
                        "[ws] client outbound queue full; closed it with 4410"
                    );
                    handle.end(EndReason::RESYNC_REQUIRED);
                    dead.push(id);
                }
            }
        }
        if !dead.is_empty() {
            let mut clients = self.clients.lock().unwrap();
            for id in &dead {
                clients.remove(id);
            }
        }
    }

    fn count(&self) -> usize {
        self.clients.lock().unwrap().len()
    }

    fn all_clients(&self) -> Vec<(u64, ClientSocket)> {
        let clients = self.clients.lock().unwrap();
        clients.iter().map(|(id, h)| (*id, Arc::clone(h))).collect()
    }

    /// The connections in this shard authenticated as one of `users`.
    fn clients_of_users(&self, users: &HashSet<&str>) -> Vec<(u64, ClientSocket)> {
        let clients = self.clients.lock().unwrap();
        clients
            .iter()
            .filter(|(_, h)| {
                let auth = match h.auth.read() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                auth.user_id.as_deref().is_some_and(|u| users.contains(u))
            })
            .map(|(id, h)| (*id, Arc::clone(h)))
            .collect()
    }
}

/// What [`WsHub::refresh_identity`] did.
#[derive(Default)]
pub struct RefreshedClients {
    /// Connections that act as this identity now.
    pub updated: Vec<(u64, AuthContext)>,
    /// Connections that were ended.
    pub ended: Vec<u64>,
}

/// High-performance WebSocket broadcast hub with sharded client storage.
///
/// Supports 10k+ concurrent connections with bounded thread count.
/// Uses NUM_SHARDS (16) shards to reduce lock contention.
///
/// Architecture:
/// - Client connections are assigned to shards via round-robin (id % NUM_SHARDS).
/// - Each shard has a dedicated broadcast worker thread that consumes from a channel.
/// - Broadcast calls are non-blocking for the caller: they push to each shard's channel
///   and return immediately.
/// - Read-side threads use 64KB stacks (vs 2-8MB default) to keep memory bounded.
/// - Total thread count: NUM_SHARDS broadcast workers + 1 per connected client (with
///   minimal stack), plus the accept thread.
/// What each broadcast shard worker consumes off its mpsc channel.
///
/// `Change` carries a deserialized event PLUS the pre-serialized JSON.
/// Workers iterate clients in their shard, run the policy engine
/// against each client's stored auth + the event's row data, and only
/// forward the JSON to clients that pass. `Plain` skips the filter and
/// goes to every client — used for presence/topic relay where the
/// payload doesn't carry row data.
pub enum BroadcastJob {
    Change {
        event: Arc<ChangeEvent>,
        /// Pre-serialized JSON for the "post-allowed" case (subscribers
        /// whose policy passes against `event.data`).
        json: Arc<str>,
        /// Pre-serialized JSON of a synthesized Delete event at the
        /// same seq, used for subscribers whose policy passed against
        /// `event.prev_data` but denies `event.data` (visibility-flip).
        /// `None` when the event has no `prev_data` (Insert/Delete or
        /// Update without a captured pre-row) — those events just
        /// drop denied subscribers without a tombstone.
        synth_delete_json: Option<Arc<str>>,
        /// Pre-serialized JSON of a safe ID-only Delete tombstone (`data: None`)
        /// for entities with dynamic (`exists(...)` / `ago(...)` / `now`)
        /// `syncScope`, used on Delete or Update when post-mutation scope
        /// evaluation fails for read-authorized subscribers.
        id_only_delete_json: Option<Arc<str>>,
    },
    Plain(Arc<str>),
    /// Per-user text fanout: deliver `msg` to every client in this
    /// shard whose authenticated user_id matches `user_id`. Used by
    /// `notify_session_changed` — has to run on the worker thread
    /// (not the HTTP request thread) because the per-client socket
    /// send can block on a slow/dead WS client and would otherwise
    /// peg the HTTP handler that emitted the notification. Hung
    /// `POST /api/auth/select-org` symptom on 2026-05-18: a single
    /// stuck WS client blocked the request thread, then the next
    /// requests piled up behind it, then the health check failed
    /// 12s later and Fly's LB pulled the machine.
    PerUser {
        user_id: Arc<str>,
        msg: Arc<str>,
    },
    /// A `sync-reconcile` hint for one user's clients that may read one of
    /// `rows` of `source` (see `WsHub::hint_dependent_reconcile`).
    DependencyHint {
        user_id: Arc<str>,
        frame: Arc<str>,
        source: Arc<str>,
        rows: Arc<Vec<serde_json::Value>>,
    },
}

pub struct WsHub {
    shards: Vec<Arc<Shard>>,
    next_id: Mutex<u64>,
    /// Bounded-capacity senders for each shard's broadcast worker. The
    /// `Change` variant carries the event so the worker can run the
    /// per-client tenant filter; the `Plain` variant is unfiltered.
    broadcast_txs: Vec<mpsc::SyncSender<BroadcastJob>>,
    #[allow(dead_code)]
    queue_depth: usize,
    /// Policy engine for per-client read checks on every change-event
    /// broadcast. Wrapped in Arc so worker threads can clone cheaply.
    policy: Arc<PolicyEngine>,
    /// Manifest snapshot for client wire projection. Workers check the
    /// raw row against each client's policy before sending the projected frame.
    /// Pre-fix the notifier projected before broadcast, stripping
    /// fields from the policy check input.
    manifest: Arc<pylon_kernel::AppManifest>,
    crdt_private_entities: std::sync::OnceLock<Arc<dyn Fn(&str) -> bool + Send + Sync>>,
    /// Whether a caller may use a room (`pylon_router::check_room_access`).
    /// Set once by the server. Without it, rooms tied to a row are refused.
    room_access: std::sync::OnceLock<RoomAccessFn>,
    /// Recent answers of `room_access` per (client, room), so a room tied to
    /// a row re-checks its recipients at most every [`ROOM_ACCESS_TTL`]
    /// instead of on every cursor move.
    room_access_cache: Mutex<HashMap<(u64, String), (bool, std::time::Instant)>>,
    /// Synced entities whose read rules depend on other entities through
    /// `exists(... == auth.userId)`, by source entity. See
    /// [`WsHub::hint_dependent_reconcile`].
    sync_dependencies: HashMap<String, Vec<pylon_policy::SyncDependency>>,
    /// Auth-user manifest config, used by `maybe_project_user_row`
    /// inside the wire projection.
    auth_user: pylon_kernel::ManifestAuthUserConfig,
    /// Identity-completion hook re-applied when a client's active org
    /// changes (`refresh_identity`). See [`AuthEnricher`].
    auth_enricher: Mutex<Option<AuthEnricher>>,
    /// The token resolver the connections authenticated with, used to
    /// re-resolve them when a session ends ([`WsHub::revalidate_user`]).
    /// Set once at boot by the server.
    auth_resolver: Mutex<Option<Arc<AuthResolver>>>,
    /// Per-client CRDT subscriptions. Reader threads register `(entity,
    /// row_id)` pairs as the client mounts/unmounts useLoroDoc hooks;
    /// the binary CRDT broadcast path uses `subscribers()` to filter the
    /// fanout. Wrapped in Arc so the notifier (which holds `Arc<WsHub>`)
    /// can read the subscriber set without taking an extra lock layer.
    subscriptions: Arc<CrdtSubscriptions>,
    /// Per-client room subscriptions. Populated by `room-subscribe`
    /// control frames; consumed by `push_room_update` to fan out
    /// `room-update` envelopes only to clients that asked to listen.
    /// Replaces the 5s HTTP polling loop the SDK used to run against
    /// `/api/rooms/<room>` — new clients subscribe over WS and the
    /// server pushes membership deltas as they happen.
    room_subscriptions: Arc<RoomSubscriptions>,
    /// How fast one identity may subscribe and relay.
    control_rates: ControlRates,
    /// How many connections the server accepts, on both ports.
    admission: Admission,
}

/// How often the hub looks for silent clients.
const KEEPER_INTERVAL: Duration = Duration::from_secs(15);

/// A client that sent nothing for this long gets a ping, and is gone when it
/// does not answer for this long.
const CLIENT_QUIET: Duration = Duration::from_secs(45);

/// Ping silent clients, end those that do not answer, and end the clients
/// with the most queued bytes when `woken` tells that the budget is
/// exceeded. Ends with the hub.
fn keep_clients(hub: std::sync::Weak<WsHub>, budget: Arc<QueueBudget>, woken: mpsc::Receiver<()>) {
    let mut next_check = std::time::Instant::now() + KEEPER_INTERVAL;
    loop {
        let now = std::time::Instant::now();
        let _ = woken.recv_timeout(next_check.saturating_duration_since(now));
        let Some(hub) = hub.upgrade() else { return };
        if budget.exceeded() {
            hub.end_largest_queues(&budget);
        }
        let now = std::time::Instant::now();
        if now >= next_check {
            hub.end_silent_clients(now);
            next_check = now + KEEPER_INTERVAL;
        }
    }
}

impl WsHub {
    pub fn new(
        policy: Arc<PolicyEngine>,
        manifest: Arc<pylon_kernel::AppManifest>,
        auth_user: pylon_kernel::ManifestAuthUserConfig,
    ) -> Arc<Self> {
        let mut shards = Vec::with_capacity(NUM_SHARDS);
        let mut broadcast_txs = Vec::with_capacity(NUM_SHARDS);
        let (budget, woken) = QueueBudget::new();

        for i in 0..NUM_SHARDS {
            let shard = Arc::new(Shard::with_budget(Arc::clone(&budget)));
            let (tx, rx) = mpsc::sync_channel::<BroadcastJob>(BROADCAST_QUEUE_DEPTH);

            let shard_clone = Arc::clone(&shard);
            let policy_clone = Arc::clone(&policy);
            thread::Builder::new()
                .name(format!("ws-broadcast-{i}"))
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        match job {
                            BroadcastJob::Change {
                                event,
                                json,
                                synth_delete_json,
                                id_only_delete_json,
                            } => {
                                shard_clone.broadcast_change(
                                    &event,
                                    &json,
                                    synth_delete_json.as_ref(),
                                    id_only_delete_json.as_ref(),
                                    &policy_clone,
                                );
                            }
                            BroadcastJob::Plain(msg) => {
                                shard_clone.broadcast(&msg);
                            }
                            BroadcastJob::PerUser { user_id, msg } => {
                                shard_clone.send_text_to_user(&user_id, &msg);
                            }
                            BroadcastJob::DependencyHint {
                                user_id,
                                frame,
                                source,
                                rows,
                            } => {
                                shard_clone.send_text_to_user_if(
                                    &user_id,
                                    &frame,
                                    &source,
                                    |auth| reads_any(&policy_clone, &source, auth, &rows),
                                );
                            }
                        }
                    }
                })
                .expect("Failed to spawn broadcast worker");

            shards.push(shard);
            broadcast_txs.push(tx);
        }

        let sync_dependencies = pylon_policy::sync_dependencies(&manifest);
        let hub = Arc::new(Self {
            shards,
            next_id: Mutex::new(0),
            broadcast_txs,
            queue_depth: BROADCAST_QUEUE_DEPTH,
            policy,
            manifest,
            crdt_private_entities: std::sync::OnceLock::new(),
            room_access: std::sync::OnceLock::new(),
            room_access_cache: Mutex::new(HashMap::new()),
            sync_dependencies,
            auth_user,
            auth_enricher: Mutex::new(None),
            auth_resolver: Mutex::new(None),
            subscriptions: CrdtSubscriptions::new(),
            room_subscriptions: RoomSubscriptions::new(),
            control_rates: ControlRates::default(),
            admission: Admission::from_env(),
        });
        let weak = Arc::downgrade(&hub);
        thread::Builder::new()
            .name("ws-keeper".into())
            .spawn(move || keep_clients(weak, budget, woken))
            .expect("Failed to spawn the WebSocket keeper");
        hub
    }

    pub(crate) fn admission(&self) -> &Admission {
        &self.admission
    }

    fn end_silent_clients(&self, now: std::time::Instant) {
        for shard in &self.shards {
            for (id, client) in shard.all_clients() {
                if client.outbound_tx.check_silence(now, CLIENT_QUIET) == Silence::Gone {
                    client.end(EndReason::SILENT);
                    shard.remove(id);
                }
            }
        }
    }

    /// End the clients that hold the most queued bytes until all queues fit
    /// in the budget. They reconnect and pull.
    fn end_largest_queues(&self, budget: &QueueBudget) {
        let mut queues: Vec<(usize, u64, ClientSocket)> = self
            .shards
            .iter()
            .flat_map(|shard| shard.all_clients())
            .map(|(id, client)| (client.outbound_tx.charged_bytes(), id, client))
            .collect();
        queues.sort_unstable_by_key(|(bytes, id, _)| (std::cmp::Reverse(*bytes), *id));
        for (bytes, id, client) in queues {
            if !budget.exceeded() || bytes == 0 {
                return;
            }
            tracing::warn!(
                client_id = id,
                "[ws] the queued messages of all clients are over the limit; closed a slow client"
            );
            client.outbound_tx.discard();
            client.end(EndReason::RESYNC_REQUIRED);
            self.shards[(id as usize) % NUM_SHARDS].remove(id);
        }
    }

    /// Access the per-client room subscription registry. The notifier /
    /// cluster-bus subscriber looks up subscribers via
    /// `room_subscriptions().subscribers(room)` and feeds the ids into
    /// `push_to_room_subscribers`.
    pub fn room_subscriptions(&self) -> &Arc<RoomSubscriptions> {
        &self.room_subscriptions
    }

    /// Fan a text frame to every client subscribed to `room`. Indexed by
    /// room name, so cost is O(subscribers per room) — NOT O(all
    /// connections). Used by `push_room_update` and `push_room_snapshot`.
    /// Dead client ids are evicted from the room registry on send
    /// failure so the next fanout doesn't pay the cost again.
    pub fn push_to_room_subscribers(&self, room: &str, text: &str) {
        let mut subscribers = self.room_subscriptions.subscribers(room);
        if subscribers.is_empty() {
            return;
        }
        if room.starts_with('@') {
            subscribers = self.room_recipients_with_access(room, subscribers);
        }
        // Resolve all recipients in each shard under one lock.
        let mut by_shard: Vec<Vec<u64>> = (0..NUM_SHARDS).map(|_| Vec::new()).collect();
        for id in &subscribers {
            by_shard[(*id as usize) % NUM_SHARDS].push(*id);
        }
        let shared: Arc<str> = Arc::from(text);
        for (idx, ids) in by_shard.iter().enumerate() {
            self.shards[idx].send_text_to_many(ids, &shared);
        }
        // The reader removes room subscriptions when it observes EOF.
    }

    /// `auth` with the caller's roles as they are now. A socket keeps the
    /// roles it had when it connected (or last switched org); someone removed
    /// from an org, or demoted, must not keep a role-gated room on them. The
    /// refresh starts from the credential's own roles (`base_roles`, JWT
    /// claims) and re-adds the active org's role, as a tenant switch does.
    /// Admin and API-key identities keep theirs.
    fn current_auth(
        &self,
        auth: &pylon_auth::AuthContext,
        base_roles: Vec<String>,
    ) -> pylon_auth::AuthContext {
        let mut fresh = auth.clone();
        let enrich = match self.auth_enricher.lock() {
            Ok(g) => g.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        if let Some(enrich) = enrich {
            if !fresh.is_admin && !fresh.is_api_key_auth() {
                fresh.roles = base_roles;
            }
            enrich(&mut fresh);
        }
        fresh
    }

    /// Whether connected client `id` may use `room`, with its current roles.
    /// A room tied to a row runs the row's read policy; the answer is cached
    /// per (client, room) for [`ROOM_ACCESS_TTL`] unless `fresh` is set.
    pub(crate) fn client_may_use_room(&self, id: u64, room: &str, fresh: bool) -> bool {
        self.connected_client_room_access(id, room, fresh)
            .unwrap_or(false)
    }

    /// [`Self::client_may_use_room`], or None when client `id` is no longer
    /// connected (its socket closed and the reader has not yet released its
    /// subscriptions). A gone client is neither allowed nor revoked.
    fn connected_client_room_access(&self, id: u64, room: &str, fresh: bool) -> Option<bool> {
        if !room.starts_with('@') {
            return Some(true);
        }
        let now = std::time::Instant::now();
        let key = (id, room.to_string());
        if !fresh {
            let cached = self
                .room_access_cache
                .lock()
                .unwrap()
                .get(&key)
                .filter(|(_, at)| now.duration_since(*at) < ROOM_ACCESS_TTL)
                .map(|(ok, _)| *ok);
            if let Some(ok) = cached {
                return Some(ok);
            }
        }
        let (auth, base_roles) = self.shards[(id as usize) % NUM_SHARDS].auth_and_base_roles(id)?;
        let auth = self.current_auth(&auth, base_roles);
        let ok = auth.is_unscoped_admin() || self.room_allowed(&auth, room);
        self.room_access_cache
            .lock()
            .unwrap()
            .insert(key, (ok, now));
        Some(ok)
    }

    /// Every connected client of each of `users`, by user, in one pass over
    /// the shards.
    pub fn connected_clients_by_user(&self, users: &HashSet<String>) -> HashMap<String, Vec<u64>> {
        let mut out: HashMap<String, Vec<u64>> = HashMap::new();
        if users.is_empty() {
            return out;
        }
        for shard in self.shards.iter() {
            shard.client_ids_by_user(users, &mut out);
        }
        out
    }

    /// Whether any of `clients` (one user's connections) may use room `room`
    /// now: None when none of them is still connected. Checks are cached for
    /// [`ROOM_ACCESS_TTL`].
    pub fn clients_may_use_room(&self, clients: &[u64], room: &str) -> Option<bool> {
        let mut seen = false;
        for id in clients {
            match self.connected_client_room_access(*id, room, false) {
                Some(true) => return Some(true),
                Some(false) => seen = true,
                None => {}
            }
        }
        seen.then_some(false)
    }

    /// The subscribers of a room tied to a row who may still read the row.
    /// One who may not is unsubscribed and told (`room-revoked`), so access
    /// lost after joining (an unshare, a removed org member) stops the room's
    /// events within [`ROOM_ACCESS_TTL`] instead of at the member's next
    /// heartbeat.
    fn room_recipients_with_access(&self, room: &str, subscribers: Vec<u64>) -> Vec<u64> {
        let mut allowed = Vec::with_capacity(subscribers.len());
        let mut denied = Vec::new();
        for id in subscribers {
            if self.client_may_use_room(id, room, false) {
                allowed.push(id);
            } else {
                denied.push(id);
            }
        }
        if !denied.is_empty() {
            let revoked = serde_json::json!({ "type": "room-revoked", "room": room }).to_string();
            let mut cache = self.room_access_cache.lock().unwrap();
            for id in denied {
                self.room_subscriptions.unsubscribe(id, room);
                cache.remove(&(id, room.to_string()));
                self.send_text_to(id, &revoked);
            }
        }
        allowed
    }

    /// Push a `room-snapshot` envelope to a single client. Used at
    /// subscribe time so the new subscriber has the current member list
    /// without waiting for the next mutation. Returns the frame's bytes.
    pub fn push_room_snapshot(
        &self,
        client_id: u64,
        room: &str,
        members: &serde_json::Value,
    ) -> usize {
        let frame = serde_json::json!({
            "type": "room-snapshot",
            "room": room,
            "members": members,
        });
        let text = frame.to_string();
        self.send_text_to(client_id, &text);
        text.len()
    }

    /// Push a `room-update` envelope to every subscriber of `room`. The
    /// `action` is one of `join`, `leave`, `presence`, `broadcast`
    /// (mirrors the RoomEvent variants). `member` carries the affected
    /// peer's info (None for broadcast). `data` carries action-specific
    /// payload (presence data, broadcast payload, etc).
    pub fn push_room_update(
        &self,
        room: &str,
        action: &str,
        member: Option<serde_json::Value>,
        data: Option<serde_json::Value>,
    ) {
        let mut frame = serde_json::json!({
            "type": "room-update",
            "room": room,
            "action": action,
        });
        if let Some(obj) = frame.as_object_mut() {
            if let Some(m) = member {
                obj.insert("member".to_string(), m);
            }
            if let Some(d) = data {
                obj.insert("data".to_string(), d);
            }
        }
        if let Ok(text) = serde_json::to_string(&frame) {
            self.push_to_room_subscribers(room, &text);
        }
    }

    pub(crate) fn set_room_access(&self, check: RoomAccessFn) {
        assert!(
            self.room_access.set(check).is_ok(),
            "room access is set once before accepting clients"
        );
    }

    /// Whether `auth` may use `room`. A room tied to a row (`@Entity/id`)
    /// is refused when the server installed no check.
    pub(crate) fn room_allowed(&self, auth: &pylon_auth::AuthContext, room: &str) -> bool {
        match self.room_access.get() {
            Some(check) => check(auth, room),
            None => !room.starts_with('@'),
        }
    }

    pub(crate) fn set_crdt_private_history(&self, check: Arc<dyn Fn(&str) -> bool + Send + Sync>) {
        assert!(
            self.crdt_private_entities.set(check).is_ok(),
            "CRDT privacy history is set once before accepting clients"
        );
    }

    pub(crate) fn supports_crdt_replication(&self, entity: &str) -> bool {
        pylon_router::supports_crdt_replication(&self.manifest, &self.auth_user, entity)
            && !self
                .crdt_private_entities
                .get()
                .is_some_and(|check| check(entity))
    }

    /// Access the per-client CRDT subscription registry. The notifier
    /// looks up subscribers via `subscriptions().subscribers(entity, row)`
    /// and feeds them to `broadcast_binary_to`.
    pub fn subscriptions(&self) -> &Arc<CrdtSubscriptions> {
        &self.subscriptions
    }

    /// Broadcast a change event to clients whose stored auth passes the
    /// entity's read policy. Non-blocking: pushes to each shard's channel
    /// and returns immediately.
    ///
    /// Serializes the event JSON once and ships it via `BroadcastJob::Change`
    /// alongside the deserialized event. Workers run the policy engine
    /// per-client before sending, so a client without read access never
    /// sees the row data. This is the v0.3.72 fix for the cross-tenant
    /// data leak the codex pass-3 audit flagged.
    pub fn broadcast(&self, event: &ChangeEvent) {
        // `sync: false` entities never reach a client replica; the pull
        // path skips them, and so does the live fan-out.
        if pylon_router::is_replicated_entity(&self.manifest, &event.entity) {
            self.broadcast_replicated(event);
        }
        self.hint_dependent_reconcile(event);
    }

    /// When `event` changes a row that other synced entities' read rules
    /// depend on (`exists(Source where ... userId == auth.userId)`), tell
    /// the users the row names, before and after the change, to re-sync
    /// those entities: `{"type":"sync-reconcile","entities":[...]}`. A
    /// share or an unshare changes who may read a document without
    /// changing the document, so no change event of its own reaches them.
    /// Queued after the change event on the same per-shard channels.
    fn hint_dependent_reconcile(&self, event: &ChangeEvent) {
        let source: Arc<str> = Arc::from(event.entity.as_str());
        for hint in dependent_reconcile_hints(&self.sync_dependencies, event) {
            let user_id: Arc<str> = Arc::from(hint.user_id);
            let frame: Arc<str> = Arc::from(hint.frame);
            let rows = Arc::new(hint.rows);
            for (shard, tx) in self.broadcast_txs.iter().enumerate() {
                let job = BroadcastJob::DependencyHint {
                    user_id: Arc::clone(&user_id),
                    frame: Arc::clone(&frame),
                    source: Arc::clone(&source),
                    rows: Arc::clone(&rows),
                };
                if let Err(mpsc::TrySendError::Full(_)) = tx.try_send(job) {
                    self.shard_overflowed(shard);
                }
            }
        }
    }

    fn broadcast_replicated(&self, event: &ChangeEvent) {
        // Project NOW for wire serialization. The raw event in the
        // `BroadcastJob` keeps `data` / `prev_data` intact so the
        // per-client policy check evaluates against the unprojected
        // row — read policies that reference `serverOnly` fields
        // (e.g. `auth.userId == data.ownerId` where ownerId is
        // serverOnly) need those fields to be present at auth time.
        // Once auth passes, the worker ships the PROJECTED wire
        // JSON: User-entity allowlist + serverOnly field strip +
        // prev_data stripped (since prev_data is server-internal
        // only).
        let projected_data = pylon_router::project_row_for_replication_opt_ref(
            self.manifest.as_ref(),
            &self.auth_user,
            &event.entity,
            event.data.as_ref(),
        );
        let wire_event_for_clients = ChangeEvent {
            seq: event.seq,
            entity: event.entity.clone(),
            row_id: event.row_id.clone(),
            kind: event.kind.clone(),
            data: projected_data,
            prev_data: None,
            timestamp: event.timestamp.clone(),
        };
        let json = match serde_json::to_string(&wire_event_for_clients) {
            Ok(j) => j,
            Err(_) => return,
        };
        let json_arc: Arc<str> = Arc::from(json.into_boxed_str());
        // Pre-serialize the synthesized Delete-at-this-seq JSON for
        // visibility-flip subscribers. Only computed when the event
        // is an Update carrying `prev_data` — that's the only case
        // where the dual-check might fire. The synth-delete uses
        // the PROJECTED prev_data as its wire `data` so server-only
        // fields on the pre-row don't leak via the tombstone path.
        let synth_delete_arc: Option<Arc<str>> =
            if matches!(event.kind, ChangeKind::Update) && event.prev_data.is_some() {
                let projected_prev = pylon_router::project_row_for_replication_opt_ref(
                    self.manifest.as_ref(),
                    &self.auth_user,
                    &event.entity,
                    event.prev_data.as_ref(),
                );
                let synth = ChangeEvent {
                    seq: event.seq,
                    entity: event.entity.clone(),
                    row_id: event.row_id.clone(),
                    kind: ChangeKind::Delete,
                    data: projected_prev,
                    prev_data: None,
                    timestamp: event.timestamp.clone(),
                };
                serde_json::to_string(&synth)
                    .ok()
                    .map(|s| Arc::from(s.into_boxed_str()))
            } else {
                None
            };
        let id_only_delete_arc: Option<Arc<str>> =
            if (matches!(event.kind, ChangeKind::Update | ChangeKind::Delete)
                && self.policy.sync_scope_is_dynamic(&event.entity))
                || (matches!(event.kind, ChangeKind::Update) && event.prev_data.is_none())
            {
                let id_only = ChangeEvent {
                    seq: event.seq,
                    entity: event.entity.clone(),
                    row_id: event.row_id.clone(),
                    kind: ChangeKind::Delete,
                    data: None,
                    prev_data: None,
                    timestamp: event.timestamp.clone(),
                };
                serde_json::to_string(&id_only)
                    .ok()
                    .map(|s| Arc::from(s.into_boxed_str()))
            } else {
                None
            };
        let event_arc: Arc<ChangeEvent> = Arc::new(event.clone());
        for (shard, tx) in self.broadcast_txs.iter().enumerate() {
            let job = BroadcastJob::Change {
                event: Arc::clone(&event_arc),
                json: Arc::clone(&json_arc),
                synth_delete_json: synth_delete_arc.clone(),
                id_only_delete_json: id_only_delete_arc.clone(),
            };
            if let Err(mpsc::TrySendError::Full(_)) = tx.try_send(job) {
                tracing::warn!(
                    shard,
                    entity = %event.entity,
                    seq = event.seq,
                    "[ws] shard broadcast queue full; closed its connections with 4410"
                );
                self.shard_overflowed(shard);
            }
        }
    }

    /// A shard's queue had no room for a change or hint. Every client in
    /// the shard misses it: end them all before a later job can reach
    /// them. A client that joins the shard after this starts from a pull
    /// that includes the change.
    fn shard_overflowed(&self, shard: usize) {
        for (id, handle) in self.shards[shard].all_clients() {
            self.close_client(id, &handle, EndReason::RESYNC_REQUIRED);
        }
    }

    /// Broadcast a raw string message to ALL clients, no per-client
    /// filter. Used for presence/topic relays where the message
    /// doesn't carry tenant-scoped row data and every connected client
    /// is a legitimate recipient.
    pub fn broadcast_presence(&self, msg: &str) {
        let shared: Arc<str> = Arc::from(msg.to_string().into_boxed_str());
        for tx in &self.broadcast_txs {
            let _ = tx.try_send(BroadcastJob::Plain(Arc::clone(&shared)));
        }
    }

    /// Broadcast a binary frame to every connected client across all
    /// shards. Used for CRDT updates (see `pylon_router::encode_crdt_frame`
    /// for the wire shape). The bytes are wrapped in an `Arc` so each
    /// shard's per-client fanout shares one allocation; the per-send
    /// `to_vec()` cost is the tungstenite 0.24 contract.
    ///
    /// Synchronous fanout — iterates shards directly rather than going
    /// through the per-shard mpsc workers. CRDT writes happen at most
    /// once per logical mutation so the throughput shape is "occasional
    /// burst" not "every keystroke", and direct fanout avoids growing a
    /// second per-shard channel (Arc<[u8]> can't share the Arc<str>
    /// channel without an enum, which costs more than the bypass).
    pub fn broadcast_binary(&self, bytes: Vec<u8>) {
        let shared: Arc<[u8]> = Arc::from(bytes.into_boxed_slice());
        for shard in &self.shards {
            shard.broadcast_binary(&shared);
        }
    }

    /// Send a binary frame to a specific subset of client IDs only.
    /// Used by the CRDT broadcast path to fan out only to clients
    /// subscribed to the row that just changed (instead of every
    /// connected client). Routes each id to its owning shard via
    /// `id % NUM_SHARDS`.
    ///
    /// `client_ids` typically comes from `CrdtSubscriptions::subscribers`.
    /// An empty list is a no-op — the row had no subscribers, so the
    /// CRDT write is durable on the server but no client sees the
    /// binary frame (they'll learn about the change via the JSON
    /// change-event broadcast which always fires).
    pub fn broadcast_binary_to(&self, client_ids: &[u64], bytes: Vec<u8>) {
        if client_ids.is_empty() {
            return;
        }
        let shared: Arc<[u8]> = Arc::from(bytes.into_boxed_slice());
        // Group ids by shard so each shard's per-client lock is only
        // grabbed once even if many subscribers landed in the same one.
        let mut by_shard: Vec<Vec<u64>> = (0..NUM_SHARDS).map(|_| Vec::new()).collect();
        for id in client_ids {
            by_shard[(*id as usize) % NUM_SHARDS].push(*id);
        }
        for (idx, ids) in by_shard.iter().enumerate() {
            if ids.is_empty() {
                continue;
            }
            for dead_id in self.shards[idx].send_binary_to(ids, &shared) {
                // Drop the dead client's subscription entries too —
                // otherwise they leak until the reader thread's read
                // timeout fires and runs unsubscribe_all on its own,
                // and a future broadcast might re-attempt the dead id.
                self.subscriptions.unsubscribe_all(dead_id);
            }
        }
    }

    /// Per-subscriber-authorized variant of `broadcast_binary_to`. Used
    /// by the CRDT broadcast path so a client whose entity-read
    /// permission was revoked mid-session stops receiving frames
    /// immediately — instead of only on disconnect.
    ///
    /// For every subscriber, re-evaluates `check_entity_read` against
    /// the client's current `AuthContext` and the post-write row data. On
    /// deny, the subscription is removed from the row's registry so
    /// the next broadcast skips the auth work entirely. Admins
    /// bypass (matches the JSON broadcast filter behavior).
    ///
    /// Codex P1: pre-fix the auth check ran ONLY at subscribe time and
    /// the broadcast filtered solely by subscription membership, so a
    /// user removed from a private channel kept receiving its Loro
    /// deltas until they closed the tab.
    pub fn broadcast_binary_to_authed(
        &self,
        client_ids: &[u64],
        bytes: Vec<u8>,
        entity: &str,
        row_id: &str,
        row: &serde_json::Value,
        seq: u64,
        policy: &PolicyEngine,
    ) {
        if !self.supports_crdt_replication(entity) || client_ids.is_empty() {
            return;
        }
        let shared: Arc<[u8]> = Arc::from(bytes.into_boxed_slice());
        let mut by_shard: Vec<Vec<u64>> = (0..NUM_SHARDS).map(|_| Vec::new()).collect();
        for id in client_ids {
            by_shard[(*id as usize) % NUM_SHARDS].push(*id);
        }
        // For subscribers whose policy now denies them, also send a
        // revocation envelope so their local replica drops the row.
        //
        // We use a dedicated `{ type: "row-revoked", entity, row_id }`
        // envelope rather than a synthetic Delete change event: the
        // client's apply pipeline filters change events by seq vs.
        // cursor, and a synthetic event has no real seq to compare
        // against (using 0 or current_seq either gets dropped by the
        // seq guard or wedges the cursor). The revocation envelope
        // bypasses seq logic entirely — the SyncEngine handles it
        // by calling `store.reconcileRemove` at the current cursor
        // seq, and `@pylonsync/loro` evicts the LoroDoc registry
        // entry for that (entity, row_id) pair.
        let revocation_signal: Option<Arc<str>> = {
            // `seq` is the high-water seq at the time of revocation.
            // The client uses it as the tombstone seq so any stale
            // in-flight WS frame with `seq <= tombstone` is filtered;
            // anything strictly greater stays admissible (so a
            // legitimate re-grant + re-insert at a higher seq can
            // still land). The client ALSO fires a catch-up pull on
            // receipt — closes the race where a stale frame with
            // seq > tombstone arrives before the next legit event
            // does, by forcing reconciliation against server truth.
            let envelope = serde_json::json!({
                "type": "row-revoked",
                "entity": entity,
                "row_id": row_id,
                "seq": seq,
            });
            serde_json::to_string(&envelope)
                .ok()
                .map(|s| Arc::from(s.into_boxed_str()))
        };
        let _exists_memo = pylon_policy::ExistsMemo::scope();
        for (idx, ids) in by_shard.iter().enumerate() {
            if ids.is_empty() {
                continue;
            }
            // Partition into allowed/denied by per-client policy
            // check. Hold the per-client auth read-lock only across
            // the policy call, then drop before the broadcast send.
            let (allowed, denied, ended) =
                self.shards[idx].filter_binary_recipients(ids, entity, row, policy);
            for id in ended {
                self.subscriptions.unsubscribe_all(id);
            }
            for revoked_id in denied {
                // Drop the subscription entry so subsequent broadcasts
                // don't pay this filter cost for the same revoked
                // client. unsubscribe is keyed by (entity, row_id),
                // not all-subs — a client may still be a legitimate
                // subscriber to OTHER rows under different policies.
                self.subscriptions.unsubscribe(revoked_id, entity, row_id);
                // Ship the revocation signal so the client drops the
                // row's Loro doc locally. Best-effort: if the send
                // fails the next reconcile will catch up.
                if let Some(ref signal) = revocation_signal {
                    self.shards[idx].send_text_to_one(revoked_id, signal);
                }
            }
            if !allowed.is_empty() {
                for dead_id in self.shards[idx].send_binary_to(&allowed, &shared) {
                    self.subscriptions.unsubscribe_all(dead_id);
                }
            }
        }
    }

    /// The identity the connection has now, or `None` when the client is
    /// gone.
    pub(crate) fn identity_of(&self, client_id: u64) -> Option<AuthContext> {
        self.client(client_id).map(|c| c.current_auth())
    }

    fn client(&self, client_id: u64) -> Option<ClientSocket> {
        let shard = &self.shards[(client_id as usize) % NUM_SHARDS];
        let clients = shard.clients.lock().unwrap();
        clients.get(&client_id).cloned()
    }

    /// A client whose frames nobody reads.
    #[cfg(test)]
    pub(crate) fn add_test_client(&self, client_id: u64, auth: AuthContext) -> ClientSocket {
        let stream: Box<dyn WsStream> = Box::new(std::io::Cursor::new(Vec::<u8>::new()));
        self.shards[(client_id as usize) % NUM_SHARDS].add(
            client_id,
            WebSocket::from_raw_socket(stream, Role::Server, None),
            auth,
            None,
            Vec::new(),
        )
    }

    /// Send a binary frame to a single client by id. Used by the
    /// subscribe path: when a client subscribes to a row, the server
    /// immediately ships the current snapshot so the new subscriber
    /// has the up-to-date state without waiting for the next write.
    pub fn send_binary_to_one(&self, client_id: u64, bytes: Vec<u8>) {
        let shared: Arc<[u8]> = Arc::from(bytes.into_boxed_slice());
        let shard_idx = (client_id as usize) % NUM_SHARDS;
        for dead_id in self.shards[shard_idx].send_binary_to(&[client_id], &shared) {
            self.subscriptions.unsubscribe_all(dead_id);
        }
    }

    /// Send a text frame (JSON) to a single client by id. Used by the
    /// reactive query re-runner — when a sub's result changes, push
    /// the new payload directly to the subscribed client rather than
    /// broadcasting to every WS connection. Silently drops if the
    /// client has disconnected since the registry indexed it.
    /// Fan a text message to every connected client whose authenticated
    /// user_id matches. Used by the session-changed push so all of a
    /// user's open tabs refresh in lockstep when their session mutates.
    ///
    /// Non-blocking: each shard's send happens on its broadcast worker
    /// thread, not the caller's thread. CRITICAL — the per-client
    /// socket send can block on a slow/dead WS client, so doing this
    /// on an HTTP request thread (where session-changed gets called)
    /// would peg the HTTP handler. 2026-05-18 outage: a single stuck
    /// WS client blocked POST /api/auth/select-org, subsequent
    /// requests stacked behind it, health check failed 12s later,
    /// Fly LB pulled the machine. Now identical fire-and-forget
    /// semantics as `broadcast()` / `broadcast_change()`.
    ///
    /// Backpressure: try_send drops the job if the worker channel is
    /// full (worker thread is behind). That's acceptable for the
    /// session-changed surface — the SDK already pulls /api/auth/me
    /// on focus + periodically, so a dropped push delays update by
    /// at most one pull cycle. Logging suppressed because dropping
    /// per-user pushes is expected under load.
    pub fn send_text_to_user(&self, user_id: &str, text: &str) {
        let msg: Arc<str> = Arc::from(text);
        let user: Arc<str> = Arc::from(user_id);
        for tx in &self.broadcast_txs {
            let _ = tx.try_send(BroadcastJob::PerUser {
                user_id: Arc::clone(&user),
                msg: Arc::clone(&msg),
            });
        }
    }

    /// Resolve the token of every connection of `user_id` again, and move
    /// the connection to the identity it stands for now: another org after
    /// `/api/auth/select-org`, and the role in that org. Each connection
    /// follows its own token, so selecting an org in one session does not
    /// move the sockets of another session, a JWT or an API key.
    ///
    /// Called by the session-changed hook, here and for a change on another
    /// server. Without it a socket keeps the identity from its handshake: it
    /// would show nothing from the org the user just selected, and keep
    /// delivering rows from the one they left.
    ///
    /// A connection whose token no longer resolves to the user is ended.
    pub fn refresh_identity(&self, user_id: &str) -> RefreshedClients {
        let mut refreshed = RefreshedClients::default();
        let Some(resolver) = self.auth_resolver() else {
            return refreshed;
        };
        let users = HashSet::from([user_id]);
        for shard in &self.shards {
            for (id, handle) in shard.clients_of_users(&users) {
                let Some(token) = handle.token.as_deref() else {
                    continue;
                };
                let resolved = resolver
                    .recheck_token(Some(token), Surface::App)
                    .ok()
                    .filter(|ctx| ctx.user_id.as_deref() == Some(user_id));
                let Some(resolved) = resolved else {
                    // A key or JWT whose lookup failed is checked again by
                    // the next pass.
                    if !resolver.has_ended(token, || false) {
                        continue;
                    }
                    self.end_client(id, &handle);
                    refreshed.ended.push(id);
                    continue;
                };
                let base_roles = resolved.roles.clone();
                let auth = self.current_auth(&resolved, base_roles.clone());
                *handle
                    .base_roles
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = base_roles;
                *handle
                    .auth
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = auth.clone();
                self.room_access_cache
                    .lock()
                    .unwrap()
                    .retain(|(client, _), _| *client != id);
                refreshed.updated.push((id, auth));
            }
        }
        refreshed
    }

    fn auth_resolver(&self) -> Option<Arc<AuthResolver>> {
        self.auth_resolver
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Install the resolver used to re-check connection tokens when a
    /// session ends. Set once at boot by the server.
    pub fn set_auth_resolver(&self, auth: Arc<AuthResolver>) {
        match self.auth_resolver.lock() {
            Ok(mut g) => *g = Some(auth),
            Err(poisoned) => *poisoned.into_inner() = Some(auth),
        }
    }

    /// Re-resolve the token of every connection authenticated as
    /// `user_id`, and end each connection whose token no longer resolves
    /// to that user (logout, session revocation, password change). Returns
    /// the ended connections' ids so the caller can drop their reactive
    /// subscriptions.
    ///
    /// An ended connection is dropped from the hub at once (no further
    /// broadcast, per-user push, or CRDT / room frame reaches it) and
    /// gets a Policy close frame. The client reconnects with whatever
    /// token it holds now: a refreshed one, or none after a logout. Its
    /// reader thread processes no further messages.
    pub fn revalidate_user(&self, user_id: &str) -> Vec<u64> {
        self.revalidate_users(&[user_id.to_string()])
    }

    /// [`WsHub::revalidate_user`] for several users in one pass over the
    /// connections (a session sweep ends many at once).
    pub fn revalidate_users(&self, user_ids: &[String]) -> Vec<u64> {
        let users: HashSet<&str> = user_ids.iter().map(String::as_str).collect();
        self.revalidate(Some(&users))
    }

    /// [`WsHub::revalidate_user`] for every authenticated connection.
    /// Catches what no session event reports: an expired session or JWT,
    /// a revoked API key.
    pub fn revalidate_all_clients(&self) -> Vec<u64> {
        self.revalidate(None)
    }

    fn revalidate(&self, only_users: Option<&HashSet<&str>>) -> Vec<u64> {
        let Some(resolver) = self.auth_resolver() else {
            return Vec::new();
        };
        let mut ended = Vec::new();
        for shard in &self.shards {
            let handles: Vec<(u64, ClientSocket)> = match only_users {
                Some(users) => shard.clients_of_users(users),
                None => shard.all_clients(),
            };
            for (id, handle) in handles {
                // An anonymous connection has no credential to end.
                let Some(token) = handle.token.as_deref() else {
                    continue;
                };
                let previous = match handle.auth.read() {
                    Ok(g) => g.clone(),
                    Err(poisoned) => poisoned.into_inner().clone(),
                };
                // Resolve from the credential before adding current database
                // roles and admin status. Stored privileges can be revoked
                // without changing the user or active tenant.
                let ended_now = resolver.has_ended(token, || {
                    resolver
                        .recheck_token(Some(token), Surface::App)
                        .is_ok_and(|ctx| self.current_auth(&ctx, ctx.roles.clone()) == previous)
                });
                if ended_now {
                    self.end_client(id, &handle);
                    ended.push(id);
                }
            }
        }
        ended
    }

    /// Drop a connection whose credentials ended: out of the hub and every
    /// subscription registry, marked revoked, and sent a Policy close.
    fn end_client(&self, id: u64, handle: &ClientSocket) {
        self.close_client(id, handle, EndReason::SESSION_ENDED);
    }

    /// Close every connection with 4410 (`resync required`): live delivery
    /// skipped changes they may need. Each is out of the fan-out before
    /// this returns; its client reconnects and pulls. Returns how many
    /// were closed.
    pub fn invalidate_all(&self) -> usize {
        let mut closed = 0;
        for shard in &self.shards {
            for (id, handle) in shard.all_clients() {
                self.close_client(id, &handle, EndReason::RESYNC_REQUIRED);
                closed += 1;
            }
        }
        closed
    }

    /// End a connection (see [`WsClient::end`]) and take it out of the hub
    /// and every subscription registry. Its reader stops at the next read.
    fn close_client(&self, id: u64, handle: &ClientSocket, reason: EndReason) {
        // Ended first: a broadcaster holding an older snapshot of the
        // shard skips it.
        handle.end(reason);
        // Room subscriptions stay until the reader's `end_session`: only it
        // holds the room bridge that announces the leaves.
        self.subscriptions.unsubscribe_all(id);
        self.remove_client(id);
    }

    /// Install the identity-completion hook used when a connection's
    /// active org changes. Set once at boot by the server, which owns the
    /// org store; see [`AuthEnricher`].
    pub fn set_auth_enricher(&self, enrich: AuthEnricher) {
        match self.auth_enricher.lock() {
            Ok(mut g) => *g = Some(enrich),
            Err(poisoned) => *poisoned.into_inner() = Some(enrich),
        }
    }

    pub fn send_text_to(&self, client_id: u64, text: &str) {
        let shard_idx = (client_id as usize) % NUM_SHARDS;
        self.shards[shard_idx].send_text_to_one(client_id, &Arc::from(text));
    }

    /// Queue a frame for a client. False when the client has no room for it
    /// now; [`Self::when_room`] tells when it has.
    pub(crate) fn offer_text_to(&self, client_id: u64, text: &str) -> bool {
        let shard_idx = (client_id as usize) % NUM_SHARDS;
        self.shards[shard_idx].offer_text_to_one(client_id, &Arc::from(text))
    }

    /// Call `run` once when the client's queue has room for a frame of any
    /// size. A client that is gone gets no call.
    pub(crate) fn when_room(&self, client_id: u64, run: impl FnOnce() + Send + 'static) {
        let shard_idx = (client_id as usize) % NUM_SHARDS;
        if let Some(client) = self.shards[shard_idx].client(client_id) {
            client.outbound_tx.when_room(run);
        }
    }

    /// Assign a client to a shard via round-robin and register it.
    /// Returns `(id, socket_handle)` — the caller keeps the handle and uses
    /// it for reads; the shard also keeps an Arc clone for broadcasts.
    /// `auth` is captured at registration time and lives for the
    /// connection's lifetime so per-client filtering can evaluate
    /// against the same identity that authenticated the handshake.
    /// Register a connection. `base_roles` are the credential's own roles
    /// (before the org role was added), set before the socket is visible so
    /// no role refresh can see it without them.
    fn add_client(
        &self,
        ws: WebSocket<Box<dyn WsStream>>,
        auth: AuthContext,
        token: Option<String>,
        base_roles: Vec<String>,
    ) -> (u64, ClientSocket) {
        let mut next_id = self.next_id.lock().unwrap();
        let id = *next_id;
        *next_id += 1;
        let shard_idx = (id as usize) % NUM_SHARDS;
        let handle = self.shards[shard_idx].add(id, ws, auth, token, base_roles);
        (id, handle)
    }

    pub(crate) fn remove_client(&self, id: u64) {
        let shard_idx = (id as usize) % NUM_SHARDS;
        self.shards[shard_idx].remove(id);
        self.room_access_cache
            .lock()
            .unwrap()
            .retain(|(client, _), _| *client != id);
    }

    /// Total number of connected clients across all shards.
    pub fn client_count(&self) -> usize {
        self.shards.iter().map(|s| s.count()).sum()
    }
}

/// Snapshot fetcher: given the caller's auth context + `(entity,
/// row_id)`, return the encoded binary CRDT frame for the row's
/// current state, or `None` if either the caller can't read the row
/// (read policy denies) or the row has no snapshot (uninitialized
/// CRDT or non-CRDT entity).
///
/// Auth context is passed in (rather than checked at the WS layer)
/// because the policy engine + DataStore handles live in the runtime
/// crate. Without this check an authenticated client could subscribe
/// to any `(entity, row_id)` and receive every binary CRDT frame
/// even for rows their query policy would reject — a silent read-
/// policy bypass.
///
/// Wrapped in an Arc<dyn Fn> so the runtime can build it once, capturing
/// the LoroStore + PolicyEngine handles, and hand the same closure to
/// every accepted connection.
/// How long a recipient's access to a room tied to a row is trusted before
/// the next event re-checks it. Bounds how long someone who lost access
/// keeps receiving the room's events.
pub const ROOM_ACCESS_TTL: Duration = Duration::from_secs(5);

/// `pylon_router::check_room_access` with the server's store and policies.
pub type RoomAccessFn = Arc<dyn Fn(&pylon_auth::AuthContext, &str) -> bool + Send + Sync>;

pub type SnapshotFetcher =
    Arc<dyn Fn(&pylon_auth::AuthContext, &str, &str) -> SnapshotAnswer + Send + Sync>;

/// The first document frame of a subscription, `None` when the row does not
/// exist or the caller may not read it, or the error of a read rule that
/// could not be answered.
pub type SnapshotAnswer = Result<Option<Vec<u8>>, PolicyResult>;

/// Bridge between the WS reader and the RoomManager.
///
/// The WS layer doesn't depend on `pylon_runtime::rooms::RoomManager`
/// directly — we'd rather take a trait so test harnesses can plug in a
/// stub, and so the runtime's `RoomManager` can grow without forcing
/// every WS test to keep up.
///
/// Methods returned as raw JSON `serde_json::Value` because that's the
/// wire-ready shape the reader pushes back to the client without extra
/// marshalling.
pub trait RoomBridge: Send + Sync {
    /// Return the current member list for the room. Empty list when the
    /// room doesn't exist (matches RoomManager::members semantics).
    fn members(&self, room: &str) -> Vec<serde_json::Value>;

    /// Is this user currently in the room? Used to gate `room-subscribe`
    /// — non-members get `NOT_IN_ROOM` error. Admins bypass this check
    /// at the caller layer (the reader passes through `is_admin` before
    /// calling this).
    fn is_in_room(&self, room: &str, user_id: &str) -> bool;

    /// Remove the user from the room and deliver `room-update`
    /// action:leave to the room's subscribers. Returns false, and
    /// delivers nothing, when the user was not in the room. Called at
    /// WS close for each room the closing connection was the user's
    /// last subscriber to.
    fn leave(&self, room: &str, user_id: &str) -> bool;
}

/// Start the WebSocket server on the given port.
///
/// The accept loop runs on the calling thread (blocking). Each accepted
/// connection spawns a lightweight reader thread with a 64KB stack.
/// Broadcast writes are handled by the shard worker threads, not by
/// per-client threads.
///
/// The session store is required: every connection must present a valid
/// bearer token (Authorization header or `bearer.<token>` subprotocol —
/// browsers can't set WS headers directly). Previously the notifier hub
/// accepted any connection and streamed every ChangeEvent/presence event
/// to it, which was a silent read-policy bypass.
///
/// `snapshot_fetcher` is optional — when present, the reader will ship
/// the current CRDT snapshot to the subscribing client immediately on
/// `crdt-subscribe`, so the new tab sees the latest converged state
/// without waiting for the next write. When absent, subscribe is still
/// recorded but the catch-up frame is skipped.
pub fn start_ws_server(
    hub: Arc<WsHub>,
    auth: Arc<AuthResolver>,
    port: u16,
    snapshot_fetcher: Option<SnapshotFetcher>,
    reactive: Option<Arc<crate::reactive::ReactiveRegistry>>,
    rooms: Option<Arc<dyn RoomBridge>>,
    scope: &crate::listen::ListenScope,
) {
    // Dual-stack v6+v4 for `ListenScope::All`. The Yapless Mac app + any
    // client that resolves `localhost` to `::1` first (the macOS default)
    // would otherwise see "connection refused" on the WS port even though
    // the HTTP server on the next port up is reachable. See
    // crate::bind_dual_stack_tcp for the rationale. `Loopback` binds
    // 127.0.0.1 and ::1 for the same reason.
    let listener = match crate::listen::Listeners::bind(port, scope) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("[ws] Failed to bind on port {port}: {e}");
            return;
        }
    };

    tracing::info!(
        "[ws] WebSocket server listening on ws://localhost:{port} (sharded, {NUM_SHARDS} shards)"
    );

    loop {
        // Panic-proof accept. libstd's accept/peer_addr `sockaddr` conversion
        // ASSERTS (panics, not errors) when the kernel returns a short
        // address — observed on macOS dual-stack `[::]` when the peer
        // disconnects mid-accept. crate::accept_tcp accepts with a null addr
        // (nothing to parse) and decodes the peer IP defensively.
        let (stream, peer_ip) = match listener.accept() {
            Ok(v) => v,
            Err(_) => {
                std::thread::sleep(std::time::Duration::from_millis(1));
                continue;
            }
        };

        // Bound the handshakes that are not finished. The handshake itself
        // counts the client's connections, by the address its headers give.
        let ip = peer_ip.unwrap_or(std::net::IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED));
        let Some(pending) = hub.admission().begin(ip) else {
            continue;
        };

        let hub = Arc::clone(&hub);
        let auth = Arc::clone(&auth);
        let fetcher = snapshot_fetcher.clone();
        let reactive_cl = reactive.as_ref().map(Arc::clone);
        let rooms_cl = rooms.as_ref().map(Arc::clone);
        let spawn_result = thread::Builder::new()
            .name("ws-client".into())
            .stack_size(CONNECTION_STACK_BYTES)
            .spawn(move || {
                handle_ws_connection(
                    hub,
                    auth,
                    stream,
                    pending,
                    peer_ip.map(|ip| ip.to_string()).unwrap_or_default(),
                    fetcher,
                    reactive_cl,
                    rooms_cl,
                );
            });
        if spawn_result.is_err() {
            // Thread creation failed — guard is already dropped here, slot
            // returned. We deliberately don't call `continue` before the
            // spawn: we've paid the acquire cost and want to avoid leaking
            // a slot under transient thread-limit pressure.
        }
    }
}

/// Handle a single WebSocket client connection.
///
/// Sets a read timeout to prevent zombie threads on dead connections.
/// Handles ping/pong for keepalive, presence/topic message relay,
/// and clean disconnect with presence broadcast.
fn handle_ws_connection(
    hub: Arc<WsHub>,
    auth: Arc<AuthResolver>,
    stream: TcpStream,
    // The place among the handshakes that are not finished.
    pending: ConnSlot,
    // The socket peer's address; empty when it could not be read.
    socket_ip: String,
    snapshot_fetcher: Option<SnapshotFetcher>,
    reactive: Option<Arc<crate::reactive::ReactiveRegistry>>,
    rooms: Option<Arc<dyn RoomBridge>>,
) {
    // Short read timeout bounds how long the PER-CLIENT mutex is held
    // while this thread is blocked in socket.read(). Each client now has
    // its own mutex (not a shard-wide one), so a quiet client only stalls
    // the broadcaster when it's broadcasting to THAT specific client —
    // other clients in the same shard proceed without contention.
    stream.set_read_timeout(Some(WS_READ_TIMEOUT)).ok();
    // Also cap write time. A stuck kernel send (slow client, full send
    // buffer, dropped packets) would otherwise stall the shard's
    // broadcast worker holding this client's mutex — backpressure
    // becomes head-of-line blocking for everyone. Capped at 5s; slow
    // clients get disconnected rather than stalling the hub.
    stream.set_write_timeout(Some(WS_READ_TIMEOUT)).ok();

    // Clone the underlying TcpStream BEFORE the handshake consumes the
    // original. TcpStream::try_clone is `dup()` under the hood — both
    // handles refer to the same kernel socket, so closing either one
    // shuts the connection cleanly. The clone is for the dedicated
    // writer thread that owns the WS write-half — it lets the broadcast
    // path wake INSTANTLY on every event instead of waiting for the
    // reader to loop back through its drain block (the architectural
    // fix the v0.3.181 single-thread design couldn't deliver). If the
    // clone fails (rare; should only happen at extreme fd pressure),
    // fall back to single-thread mode with the reader-drains-outbound
    // pattern.
    let write_stream: Option<Box<dyn WsStream>> = stream.try_clone().ok().map(|cloned| {
        cloned.set_write_timeout(Some(WS_READ_TIMEOUT)).ok();
        Box::new(cloned) as Box<dyn WsStream>
    });

    // The handshake's credentials: the Authorization header (native
    // clients) or the `bearer.<token>` subprotocol (browsers). This listener
    // takes no session cookie. They are resolved AFTER accept_hdr completes,
    // since the header callback must return synchronously with a Response.
    let token_slot: Arc<Mutex<Credentials>> = Arc::new(Mutex::new(Credentials::default()));
    let slot_for_cb = Arc::clone(&token_slot);
    // The client's address as the HTTP server would resolve it (trusted
    // proxy hops, client-IP headers), from the handshake headers.
    let ip_slot: Arc<Mutex<String>> = Arc::new(Mutex::new(socket_ip.clone()));
    let ip_for_cb = Arc::clone(&ip_slot);
    // The place in the connection caps, held until the session ends.
    let slot: Arc<Mutex<Option<ConnSlot>>> = Arc::new(Mutex::new(None));
    let slot_in_cb = Arc::clone(&slot);
    let hub_for_cb = Arc::clone(&hub);
    // Box the TcpStream as a `WsStream` so the hub can hold native and
    // HTTP-upgraded clients behind the same handle. Tungstenite owns
    // the boxed stream after the handshake; the dyn dispatch overhead
    // is one virtual call per socket op and not measurable next to
    // the actual network I/O.
    let stream: Box<dyn WsStream> = Box::new(stream);
    let ws = match accept_hdr_with_config(
        stream,
        move |req: &Request, mut resp: Response| -> Result<Response, ErrorResponse> {
            let creds = Credentials::from_headers(
                req.headers()
                    .iter()
                    .filter_map(|(name, value)| Some((name.as_str(), value.to_str().ok()?))),
                &[],
            );
            // RFC 6455 §11.3.4 — echo the chosen subprotocol in the response or
            // browsers will refuse the connection.
            if let Some(chosen) = &creds.subprotocol {
                if let Ok(hv) = tungstenite::http::HeaderValue::from_str(chosen) {
                    resp.headers_mut().insert("Sec-WebSocket-Protocol", hv);
                }
            }
            *slot_for_cb.lock().unwrap() = creds;
            let client_ip = handshake_client_ip(
                req,
                socket_ip.clone(),
                crate::server::client_ip_headers(),
                crate::server::trust_proxy_hops_from_env(),
            );
            *slot_in_cb.lock().unwrap() = Some(
                hub_for_cb
                    .admission()
                    .admit(&client_ip)
                    .map_err(refused_handshake)?,
            );
            *ip_for_cb.lock().unwrap() = client_ip;
            Ok(resp)
        },
        Some(inbound_config()),
    ) {
        Ok(ws) => ws,
        Err(_) => return,
    };
    drop(pending);
    let Some(slot) = slot.lock().unwrap().take() else {
        return;
    };

    // Reject unauthenticated or invalid-token handshakes AFTER accept —
    // tungstenite's handshake callback can't easily return a 401 without
    // a custom error response, and we already have the socket open for
    // a clean close frame.
    let creds = token_slot.lock().unwrap().clone();
    let identity = auth.identify(&creds, Surface::App, || false);
    let client_ip = Some(ip_slot.lock().unwrap().clone()).filter(|ip| !ip.is_empty());

    // Auth resolution happens inside run_authenticated_session so we
    // can't add the client to the hub until that completes — but we
    // need the client to exist BEFORE the writer thread can borrow
    // its `outbound_rx`. Solve this by running the auth handshake
    // inline here (duplicates a small amount of logic from
    // `run_authenticated_session`), adding the client to the hub,
    // spawning the writer thread on the cloned stream, and then
    // calling run_authenticated_session with a pre-existing client_id
    // — except the function takes `ws` ownership and adds it itself.
    //
    // Cleaner: do the writer-spawn inside `run_authenticated_session`
    // and pass the cloned stream alongside the read-half WS.
    run_authenticated_session(
        ws,
        hub,
        auth,
        identity,
        client_ip,
        snapshot_fetcher,
        reactive,
        rooms,
        write_stream,
        slot,
    );
}

/// The limits of what a client may send. The parser refuses a larger
/// message before it holds it.
fn inbound_config() -> WebSocketConfig {
    let max = crate::ws_limits::max_inbound_message();
    WebSocketConfig {
        max_message_size: Some(max),
        max_frame_size: Some(max),
        ..Default::default()
    }
}

/// The handshake answer for a connection over a cap.
fn refused_handshake(refused: Refused) -> ErrorResponse {
    let mut response = ErrorResponse::new(Some(refused.message));
    *response.status_mut() = tungstenite::http::StatusCode::from_u16(refused.status)
        .unwrap_or(tungstenite::http::StatusCode::SERVICE_UNAVAILABLE);
    response
        .headers_mut()
        .insert("Retry-After", refused.retry_after.into());
    response
}

/// The client IP of a WebSocket handshake on the dedicated listener,
/// resolved as the HTTP server resolves a request's.
fn handshake_client_ip(
    req: &Request,
    socket_ip: String,
    client_ip_headers: &[String],
    trust_proxy_hops: usize,
) -> String {
    crate::server::client_ip_from(
        socket_ip,
        |name| {
            crate::server::join_header_lines(
                name,
                req.headers()
                    .get_all(name)
                    .iter()
                    .filter_map(|v| v.to_str().ok()),
            )
        },
        client_ip_headers,
        trust_proxy_hops,
    )
}

/// Take an already-handshaken WebSocket, resolve its bearer token,
/// and run the per-client message loop. Shared between the dedicated
/// `:4322` listener and the HTTP-multiplexed entry point on the main
/// port — both arrive here once the WS handshake is done and the
/// only remaining work is auth + the message pump.
///
/// Sends a clean close frame with a Policy code on auth failure so
/// the client can surface a sensible error instead of a generic
/// network drop.
#[allow(clippy::too_many_arguments)]
fn run_authenticated_session(
    ws: WebSocket<Box<dyn WsStream>>,
    hub: Arc<WsHub>,
    auth: Arc<AuthResolver>,
    // The handshake's identity, from `AuthResolver::identify`.
    identity: Result<Identity, &'static str>,
    // The client's address, for the per-function rate limit of an
    // anonymous caller's reactive subscriptions. `None` when unknown.
    client_ip: Option<String>,
    snapshot_fetcher: Option<SnapshotFetcher>,
    reactive: Option<Arc<crate::reactive::ReactiveRegistry>>,
    rooms: Option<Arc<dyn RoomBridge>>,
    // When `Some`, the caller supplies an independent WRITE half (a
    // try_clone'd TcpStream on the dedicated listener, the split write
    // half on the HTTP-upgrade path) and gets the dual-thread design —
    // a dedicated writer thread blocks on `outbound_rx.recv()` and
    // sends every broadcast immediately, no ping-bounded latency.
    // When `None`, the reader drains outbound between reads
    // (single-thread fallback; no remaining production caller).
    dual_write_stream: Option<Box<dyn WsStream>>,
    // The connection's place in the caps. The reader and the writer hold it.
    slot: ConnSlot,
) {
    let slot = Arc::new(slot);
    let Identity {
        ctx: mut auth_ctx,
        token,
        ..
    } = match identity {
        Ok(identity) => identity,
        Err(reason) => {
            let mut ws = ws;
            use tungstenite::protocol::frame::coding::CloseCode;
            let (code, reason) = if reason == pylon_auth::CREDENTIAL_CHECK_FAILED {
                (CloseCode::Again, reason.to_string())
            } else {
                (CloseCode::Policy, format!("unauthorized: {reason}"))
            };
            let _ = ws.close(Some(tungstenite::protocol::CloseFrame {
                code,
                reason: reason.into(),
            }));
            return;
        }
    };
    // The credential's own roles (JWT claims), before the org role joins
    // them: a later role refresh starts from these.
    let base_roles = auth_ctx.roles.clone();
    // Admin lift + active-org role, as every transport does. Without the
    // role, every `auth.hasAnyRole(...)` read policy denies the broadcast.
    auth.enrich(&mut auth_ctx);
    // Anonymous WS connections are accepted — they subscribe to the
    // public broadcast firehose. Per-broadcast policy filtering
    // (`Shard::broadcast_change` runs `check_entity_read` against this
    // client's stored AuthContext on every event) decides which events
    // they actually receive. So an open-policy entity ("Todo" in the
    // create-pylon starter) shows up over the wire even without a
    // session, matching the HTTP behavior of `/api/sync/pull` and
    // `/api/fn/listTodos` which both serve anonymous when policy
    // allows. Pre-fix the WS layer rejected anonymous upgrades up
    // front, contradicting the rest of the stack and making the live
    // sync demo silently fall back to no-broadcasts.
    let (client_id, socket_handle) = hub.add_client(ws, auth_ctx.clone(), token, base_roles);

    // Dual-thread path: spawn the writer thread on the cloned TcpStream.
    // It owns `outbound_rx` and `WebSocket::from_raw_socket`-wraps the
    // cloned stream — no shared mutex with the reader, so broadcasts
    // wake the writer instantly via `recv()` instead of waiting for the
    // reader's drain block to run between blocking reads.
    let outbound_rx_for_reader = if let Some(write_stream) = dual_write_stream {
        // Take the receiver out of WsClient and into the writer
        // thread's exclusive ownership.
        let outbound_rx = socket_handle
            .outbound_rx
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
            .expect("outbound_rx vacant before writer thread could claim it");
        // Wrap the cloned stream in a Role::Server WebSocket. The
        // original `ws` (now owned by the hub via `socket_handle`)
        // has the inbound framing state; this fresh WebSocket has
        // its own outbound state and writes through the cloned
        // stream — TCP duplex semantics keep the two halves from
        // interfering.
        let max_frame: usize = std::env::var("PYLON_WS_MAX_FRAME")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(16 * 1024 * 1024);
        let ws_config = WebSocketConfig {
            max_message_size: Some(max_frame),
            max_frame_size: Some(max_frame),
            ..Default::default()
        };
        let mut writer_ws = WebSocket::from_raw_socket(write_stream, Role::Server, Some(ws_config));
        let hub_for_writer = Arc::clone(&hub);
        let writer_client_id = client_id;
        // No client reference: dropping the client closes the queue and
        // ends this thread, after the queued frames and the close.
        let writer_ended = Arc::clone(&socket_handle.ended);
        let writer_slot = Arc::clone(&slot);
        let _ = std::thread::Builder::new()
            .name(format!("ws-writer-{client_id}"))
            .stack_size(64 * 1024)
            .spawn(move || {
                let _slot = writer_slot;
                // Block on the channel. Wakes instantly the moment a
                // broadcaster pushes via `try_send`. No mutex
                // contention; no ping-bounded latency; no polling.
                write_until_finished(&mut writer_ws, &outbound_rx, &writer_ended);
                // Channel closed (client swept out of hub) or send
                // failed — sweep ourselves to be defensive. Cheap if
                // the reader already removed us.
                hub_for_writer.remove_client(writer_client_id);
            });
        None
    } else {
        // Single-thread mode: the reader takes outbound_rx and
        // drains it between reads (HTTP-upgrade path that can't
        // split its stream).
        socket_handle
            .outbound_rx
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    };

    let mut relay_rate = RelayRate::new(std::time::Instant::now());
    let mut inbound_rate = InboundRate::new(std::time::Instant::now());
    // When a wait last told the client that the connection is alive.
    let mut keepalive_at = std::time::Instant::now();
    loop {
        // The hub ended this connection (its session ended). It is already
        // out of the hub and every registry; drop what the reader still
        // holds and stop.
        if socket_handle.is_ended() {
            // The hub already dropped this connection from its client map
            // and CRDT registry; release its rooms (leaving only those no
            // other connection holds), its reactive subscriptions, and
            // announce the disconnect, as every other exit does.
            end_session(
                &hub,
                client_id,
                &socket_handle,
                reactive.as_ref(),
                rooms.as_ref(),
            );
            if let Some(ref outbound_rx) = outbound_rx_for_reader {
                // Single-thread mode: this thread owns the send side.
                let mut guard = match socket_handle.socket.lock() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                drain_outbound(&mut guard, outbound_rx, &socket_handle.ended);
            }
            break;
        }
        // Drain queued outbound BEFORE blocking on read — but ONLY if
        // we own the receiver (single-thread mode). In dual-thread mode
        // the writer thread handles delivery and broadcasts have zero
        // ping-bounded latency.
        if let Some(ref outbound_rx) = outbound_rx_for_reader {
            let mut guard = match socket_handle.socket.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            if !drain_outbound(&mut guard, outbound_rx, &socket_handle.ended) {
                // The socket failed or the close went out. Sweep the
                // client and exit the session; frames still queued are
                // discarded with the channel.
                drop(guard);
                end_session(
                    &hub,
                    client_id,
                    &socket_handle,
                    reactive.as_ref(),
                    rooms.as_ref(),
                );
                return;
            }
        }

        // Lock this client's socket mutex only for the duration of the
        // read. With a 5s read timeout, broadcasters waiting to send to
        // THIS client wait at most 5s. Other clients are never blocked
        // by this lock — they have their own.
        let msg = {
            let mut guard = match socket_handle.socket.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.read()
        };

        if let Ok(message) = &msg {
            socket_handle.outbound_tx.heard();
            let wait = inbound_rate.take(message.len(), std::time::Instant::now());
            if !wait.is_zero() {
                // Read no more until the rate allows it: the client's own
                // sends wait for this connection.
                thread::sleep(wait);
            }
        }

        match msg {
            Ok(Message::Text(text)) => {
                // Parse once and dispatch on the type field instead of
                // matching prefix bytes — that approach silently dropped
                // valid JSON with whitespace, key reordering, or any
                // other formatting variation. Non-object / no-`type`
                // messages are ignored.
                let parsed: serde_json::Value = match serde_json::from_str(&text) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let kind = parsed.get("type").and_then(|v| v.as_str()).unwrap_or("");
                // A message that arrived after the session ended is not
                // processed under the ended identity.
                if socket_handle.is_ended() {
                    continue;
                }
                // Refresh the per-message auth view from the
                // shard-stored RwLock. `update_tenant_for_user`
                // mutates this slot when the user's session flips
                // tenants (POST /api/auth/select-org); without
                // re-reading per message, control handlers below
                // (crdt-subscribe, reactive-subscribe) would keep
                // running against the auth captured at handshake
                // time and miss the new tenant's rows.
                let mut auth_ctx = socket_handle.current_auth();
                // Rate-limit key: the user, else the address.
                let rate_identity = reactive_rate_identity(
                    auth_ctx.user_id.as_deref(),
                    auth_ctx.is_guest,
                    client_ip.as_deref(),
                    client_id,
                );
                if matches!(kind, "crdt-subscribe" | "room-subscribe") {
                    // With one thread for both directions, nothing would
                    // empty the queue during the wait.
                    let writer_runs = outbound_rx_for_reader.is_none();
                    if !wait_for_subscribe_turn(
                        &hub,
                        &socket_handle,
                        &rate_identity,
                        writer_runs,
                        &mut keepalive_at,
                    ) {
                        continue;
                    }
                    auth_ctx = socket_handle.current_auth();
                }
                match kind {
                    "ping" => {
                        // Reply directly through this client's outbound queue
                        // (zero shard-lock contention) so browser clients can
                        // enforce a pong-timeout watchdog and tear down
                        // half-open mobile/proxy sockets promptly. Matches the
                        // Cloudflare DO relay (`crates/workers/src/sync_do.rs`).
                        let _ = socket_handle
                            .outbound_tx
                            .try_send(OutboundMessage::Text(Arc::from(r#"{"type":"pong"}"#)));
                    }
                    "presence" | "topic" => {
                        let Some(from) = relay_sender(&auth_ctx) else {
                            continue;
                        };
                        let text = relayed_peer_frame(kind, &parsed, from).to_string();
                        let now = std::time::Instant::now();
                        let refused = if text.len() > pylon_router::MAX_ROOM_MESSAGE_BYTES {
                            Some(("ROOM_DATA_TOO_LARGE", "The message is larger than 64 KB."))
                        } else if !auth_ctx.is_unscoped_admin()
                            && !hub.control_rates.relay(
                                &mut relay_rate,
                                &rate_identity,
                                text.len(),
                                now,
                            )
                        {
                            Some((
                                "RATE_LIMITED",
                                "You send presence or topic messages too fast. The server dropped some.",
                            ))
                        } else {
                            None
                        };
                        if let Some((code, message)) = refused {
                            if relay_rate.tell(code, now) {
                                let frame = serde_json::json!({
                                    "type": "error",
                                    "code": code,
                                    "message": message,
                                });
                                hub.send_text_to(client_id, &frame.to_string());
                            }
                            continue;
                        }

                        // SECURITY: `broadcast_presence` fans a frame to EVERY
                        // connected client with no tenant/room scoping (and the
                        // WS layer accepts anonymous connections), so an
                        // un-scoped relay is a cross-tenant message-injection +
                        // presence-leak channel. Route by `room` instead:
                        //   - room present  → require membership (admin bypass)
                        //     and deliver ONLY to that room's subscribers.
                        //   - room absent   → DROP by default; opt back into the
                        //     legacy global firehose with
                        //     PYLON_WS_UNSCOPED_PRESENCE=1 (single-tenant apps).
                        let room = parsed
                            .get("room")
                            .and_then(|v| v.as_str())
                            .filter(|r| !r.is_empty());
                        let is_member = match room {
                            Some(room) => {
                                (auth_ctx.is_admin
                                    || auth_ctx.user_id.as_deref().is_some_and(|uid| {
                                        rooms
                                            .as_ref()
                                            .map(|b| b.is_in_room(room, uid))
                                            .unwrap_or(false)
                                    }))
                                    && hub.client_may_use_room(client_id, room, false)
                            }
                            None => false,
                        };
                        match presence_target(
                            room.is_some(),
                            is_member,
                            crate::datastore::unscoped_presence_enabled(),
                        ) {
                            PresenceTarget::Room => {
                                if let Some(room) = room {
                                    hub.push_to_room_subscribers(room, &text);
                                }
                            }
                            PresenceTarget::Global => hub.broadcast_presence(&text),
                            PresenceTarget::Drop => {}
                        }
                    }
                    "crdt-subscribe" | "crdt-unsubscribe" => {
                        let sent = handle_crdt_control(
                            &hub,
                            client_id,
                            &auth_ctx,
                            kind,
                            &parsed,
                            snapshot_fetcher.as_ref(),
                        );
                        hub.control_rates.charge_snapshot(
                            &rate_identity,
                            sent,
                            std::time::Instant::now(),
                        );
                    }
                    "room-subscribe" | "room-unsubscribe" => {
                        let sent = handle_room_control(
                            &hub,
                            client_id,
                            &auth_ctx,
                            kind,
                            &parsed,
                            rooms.as_ref(),
                        );
                        hub.control_rates.charge_snapshot(
                            &rate_identity,
                            sent,
                            std::time::Instant::now(),
                        );
                    }
                    "reactive-subscribe" | "reactive-unsubscribe"
                        if control_name_too_long(&parsed) =>
                    {
                        hub.send_text_to(client_id, REACTIVE_NAME_TOO_LONG_FRAME);
                    }
                    "reactive-subscribe" | "reactive-unsubscribe" => {
                        if let Some(reg) = reactive.as_ref() {
                            handle_reactive_control(
                                reg,
                                client_id,
                                &auth_ctx,
                                &rate_identity,
                                kind,
                                &parsed,
                            );
                        } else {
                            // Reactive not wired (binary built without
                            // the function runtime, or no
                            // functions/ directory). Tell the client
                            // explicitly so the React hook can fall
                            // back to a one-shot fetch instead of
                            // hanging on a sub_id that will never
                            // deliver.
                            let sub_id =
                                parsed.get("sub_id").and_then(|v| v.as_str()).unwrap_or("");
                            let frame = serde_json::json!({
                                "type": "reactive-error",
                                "sub_id": sub_id,
                                "code": "REACTIVE_UNAVAILABLE",
                                "message": "reactive queries require the TS function runtime",
                            })
                            .to_string();
                            hub.send_text_to(client_id, &frame);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Message::Ping(data)) => {
                // Route the Pong through the outbound channel so the
                // writer thread (dual-thread mode) sends it, or the
                // reader's own drain loop sends it on the next
                // iteration (single-thread mode). Sending directly
                // here under socket.lock would race with the writer
                // thread on dual-thread connections and interleave
                // partial frames on the underlying TCP stream.
                let _ = socket_handle
                    .outbound_tx
                    .try_send(OutboundMessage::Control(Message::Pong(data)));
            }
            Ok(Message::Close(_)) => {
                end_session(
                    &hub,
                    client_id,
                    &socket_handle,
                    reactive.as_ref(),
                    rooms.as_ref(),
                );
                break;
            }
            Err(tungstenite::Error::Io(io_err))
                if io_err.kind() == std::io::ErrorKind::WouldBlock
                    || io_err.kind() == std::io::ErrorKind::TimedOut =>
            {
                // Read timed out — this is EXPECTED with the short
                // timeout. In theory the mutex is released between
                // iterations, but `std::sync::Mutex` is not fair: a tight
                // loop of lock→read→unlock→lock starves the broadcaster
                // that's been waiting on the same mutex. Explicitly sleep
                // for a tick so the broadcaster gets scheduled. 1ms is
                // long enough to hand off, short enough that client→server
                // latency stays sub-5ms.
                std::thread::sleep(std::time::Duration::from_millis(1));
                continue;
            }
            Err(tungstenite::Error::Capacity(_)) => {
                socket_handle.end(EndReason::MESSAGE_TOO_BIG);
                end_session(
                    &hub,
                    client_id,
                    &socket_handle,
                    reactive.as_ref(),
                    rooms.as_ref(),
                );
                break;
            }
            Err(_) => {
                end_session(
                    &hub,
                    client_id,
                    &socket_handle,
                    reactive.as_ref(),
                    rooms.as_ref(),
                );
                break;
            }
            _ => {}
        }
    }
}

/// Hold a `crdt-subscribe` or `room-subscribe` until the identity's rate
/// allows it and the client has read most of what is queued. Only this
/// connection waits. Returns false when the connection ended, or when the
/// client did not read for [`SNAPSHOT_QUEUE_WAIT`]: it is ended then.
/// `writer_runs`: whether another thread empties the queue.
///
/// No ping is answered during the wait, and clients drop a connection that
/// sends nothing for 10 seconds after a ping. So a wait sends a pong every
/// [`WAIT_KEEPALIVE`]; `keepalive_at` is the last one, across waits.
fn wait_for_subscribe_turn(
    hub: &WsHub,
    client: &WsClient,
    identity: &str,
    writer_runs: bool,
    keepalive_at: &mut std::time::Instant,
) -> bool {
    let mut keepalive = |now: std::time::Instant| {
        if now.saturating_duration_since(*keepalive_at) >= WAIT_KEEPALIVE {
            *keepalive_at = now;
            let _ = client
                .outbound_tx
                .try_send(OutboundMessage::Text(Arc::from(r#"{"type":"pong"}"#)));
        }
    };
    let start = std::time::Instant::now();
    let turn = start + hub.control_rates.subscribe(identity, start);
    loop {
        if client.is_ended() {
            return false;
        }
        client.outbound_tx.heard();
        let now = std::time::Instant::now();
        if now >= turn {
            break;
        }
        keepalive(now);
        thread::sleep((turn - now).min(Duration::from_millis(100)));
    }
    let deadline = std::time::Instant::now() + SNAPSHOT_QUEUE_WAIT;
    let threshold = client.outbound_tx.snapshot_threshold();
    while writer_runs && client.outbound_tx.queued_bytes() > threshold {
        if client.is_ended() {
            return false;
        }
        client.outbound_tx.heard();
        if std::time::Instant::now() >= deadline {
            client.end(EndReason::RESYNC_REQUIRED);
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
    true
}

/// Clean up after a WS connection ends, for every way the reader loop
/// exits.
///
/// CRDT and room subscriptions are dropped BEFORE `remove_client`, so
/// the broadcast path never looks up a stale client_id between the two
/// steps. The user leaves each room this connection was their last
/// subscriber to (see [`leave_released_rooms`]).
fn end_session(
    hub: &Arc<WsHub>,
    client_id: u64,
    client: &WsClient,
    reactive: Option<&Arc<crate::reactive::ReactiveRegistry>>,
    rooms: Option<&Arc<dyn RoomBridge>>,
) {
    hub.subscriptions.unsubscribe_all(client_id);
    let released = hub.room_subscriptions.release_client(client_id);
    leave_released_rooms(&released, rooms);
    hub.remove_client(client_id);
    if let Some(reg) = reactive {
        reg.disconnect_client(client_id);
    }
    // Rooms announce who left. The message to every client belongs to
    // presence without a room.
    if client.current_auth().user_id.is_some() && crate::datastore::unscoped_presence_enabled() {
        let disconnect = serde_json::json!({
            "type": "presence",
            "event": "disconnect",
            "clientId": client_id,
        });
        hub.broadcast_presence(&disconnect.to_string());
    }
}

/// Apply a parsed `crdt-subscribe` / `crdt-unsubscribe` control
/// message. Both messages have the shape:
///
///   { "type": "crdt-subscribe",   "entity": "<E>", "rowId": "<id>" }
///   { "type": "crdt-unsubscribe", "entity": "<E>", "rowId": "<id>" }
///
/// On subscribe the snapshot fetcher checks read policy for the
/// caller's auth context — if the caller can't read the row we
/// register no subscription and ship nothing back, so a malicious
/// client can't peek at a row their query policy would block by
/// just subscribing to its CRDT stream.
///
/// Malformed messages are silently dropped — there's no client-visible
/// ACK protocol, so a typo in the payload would just look like a
/// row that never receives updates. Logging would invite a noise
/// channel for misbehaving clients.
///
/// A repeated subscribe sends the snapshot again: a tab that shares the
/// connection uses it to get the full history. Returns the snapshot bytes
/// sent, which the caller charges to the identity's rate.
fn handle_crdt_control(
    hub: &Arc<WsHub>,
    client_id: u64,
    auth_ctx: &pylon_auth::AuthContext,
    kind: &str,
    parsed: &serde_json::Value,
    snapshot_fetcher: Option<&SnapshotFetcher>,
) -> usize {
    let entity = match parsed.get("entity").and_then(|v| v.as_str()) {
        Some(e) if !e.is_empty() => e,
        _ => return 0,
    };
    let row_id = match parsed
        .get("rowId")
        .or_else(|| parsed.get("row_id"))
        .and_then(|v| v.as_str())
    {
        Some(r) if !r.is_empty() && r.len() <= MAX_ROOM_NAME_BYTES => r,
        _ => return 0,
    };

    match kind {
        "crdt-subscribe" => {
            if !hub.supports_crdt_replication(entity) {
                return 0;
            }
            // Authz check happens INSIDE the fetcher (it has access to
            // the policy engine + DataStore). When a fetcher is wired
            // and returns None, the caller is either denied or the row
            // doesn't exist — in both cases we refuse to register the
            // subscription so a denied caller can't silently hold an
            // open slot waiting for future writes.
            //
            // When no fetcher is wired (test harnesses, future
            // workers backend without DataStore access) we trust the
            // caller and register without the auth gate. Production
            // server.rs always wires one, so this loophole is
            // unreachable in deployed configurations.
            // Codex P1 fix: SUBSCRIBE first, then FETCH the snapshot.
            // Pre-fix ordering (fetch then subscribe) had a race window
            // where an update arriving between the two lines was lost
            // — the snapshot was taken before the update, the
            // subscription started after the update's broadcast fanout
            // had already completed. The client applied a stale
            // snapshot and never observed the missing update until
            // reconcile.
            //
            // Authorize FIRST (peek-fetch under auth) so an
            // unauthorized client can't subscribe and observe future
            // updates they shouldn't see. Then subscribe, then fetch
            // the snapshot a second time AFTER subscribe — if an
            // update lands in between, the broadcast includes us, and
            // sending the post-subscribe snapshot afterwards gives the
            // client a consistent post-update view.
            // A client that is not subscribed because its rule could not be
            // answered would show an old document. End it; it connects
            // again and subscribes.
            let end = |unanswered: PolicyResult| {
                if let Some(client) = hub.client(client_id) {
                    end_unchecked(client_id, &client, entity, &unanswered);
                    hub.close_client(client_id, &client, EndReason::RESYNC_REQUIRED);
                }
                0
            };
            let allow_subscribe = match snapshot_fetcher.map(|f| f(auth_ctx, entity, row_id)) {
                Some(Ok(frame)) => frame.is_some(),
                Some(Err(unanswered)) => return end(unanswered),
                None => true,
            };
            if allow_subscribe {
                if !hub.subscriptions.subscribe(client_id, entity, row_id) {
                    let refused = serde_json::json!({
                        "type": "error",
                        "code": "CRDT_SUBSCRIBE_LIMIT",
                        "entity": entity,
                        "row_id": row_id,
                        "message": format!(
                            "This connection has {MAX_CRDT_ROWS_PER_CLIENT} open documents. \
                             Close a document before you open one."
                        ),
                    });
                    hub.send_text_to(client_id, &refused.to_string());
                    return 0;
                }
                // Refetch AFTER subscribing so any concurrent update
                // is observable by the client either via the broadcast
                // (because it ran after subscribe) or via the snapshot
                // (because it ran before this refetch). Both cases
                // converge — no update is silently lost.
                let snapshot = match snapshot_fetcher.map(|f| f(auth_ctx, entity, row_id)) {
                    Some(Ok(frame)) => frame,
                    Some(Err(unanswered)) => return end(unanswered),
                    None => None,
                };
                if !hub.supports_crdt_replication(entity) {
                    hub.subscriptions.unsubscribe(client_id, entity, row_id);
                    return 0;
                }
                if let Some(bytes) = snapshot {
                    let sent = bytes.len();
                    hub.send_binary_to_one(client_id, bytes);
                    return sent;
                }
            }
        }
        "crdt-unsubscribe" => {
            hub.subscriptions.unsubscribe(client_id, entity, row_id);
        }
        _ => {}
    }
    0
}

/// Apply a parsed `room-subscribe` / `room-unsubscribe` control message.
///
/// Subscribe shape:
///
/// ```text
/// { "type": "room-subscribe", "room": "channel:foo" }
/// ```
///
/// On subscribe the membership check runs against `RoomBridge::is_in_room`
/// (mirrors the HTTP `/api/rooms/broadcast` membership gate added in
/// v0.3.212): non-admin callers must already be in the room, or the
/// reader pushes `{ "type": "error", "code": "NOT_IN_ROOM" }` back and
/// registers no subscription. Admins bypass the check — server-to-
/// server presence dashboards subscribe across rooms without joining
/// them.
///
/// On subscribe success the reader fetches the current members from
/// the bridge and pushes a `room-snapshot` so the new subscriber has
/// the full peer list without waiting for the next mutation. Then it
/// records the subscription in the room registry.
///
/// Unsubscribe shape:
///
/// ```text
/// { "type": "room-unsubscribe", "room": "channel:foo" }
/// ```
///
/// Unsubscribe drops the registry entry — no ACK. Disconnect cleanup
/// uses the same path via `room_subscriptions.unsubscribe_all`.
///
/// When no bridge is wired (test harnesses, future backends without a
/// RoomManager) subscribe is silently dropped — without the bridge we
/// can't validate membership or fetch the snapshot, so a sub would
/// register but never receive anything useful. Silently refusing keeps
/// the registry clean.
///
/// Returns the snapshot bytes sent, as [`handle_crdt_control`] does.
fn handle_room_control(
    hub: &Arc<WsHub>,
    client_id: u64,
    auth_ctx: &pylon_auth::AuthContext,
    kind: &str,
    parsed: &serde_json::Value,
    rooms: Option<&Arc<dyn RoomBridge>>,
) -> usize {
    let room = match parsed.get("room").and_then(|v| v.as_str()) {
        Some(r) if r.len() > MAX_ROOM_NAME_BYTES => {
            hub.send_text_to(client_id, ROOM_NAME_TOO_LONG_FRAME);
            return 0;
        }
        Some(r) if !r.is_empty() => r,
        _ => return 0,
    };
    let Some(bridge) = rooms else {
        // No bridge → silently refuse. See doc comment above.
        return 0;
    };
    match kind {
        "room-subscribe" => {
            // Membership gate: non-admin callers must be in the room.
            // Mirrors the v0.3.212 /api/rooms/broadcast gate so a
            // malicious client can't subscribe to a private channel
            // they never joined and start collecting presence/
            // broadcast events from it. Admins (server dashboards)
            // bypass — they need to observe arbitrary rooms.
            //
            // No user_id on the connection (anonymous WS) means we
            // can't evaluate "are they in the room" — treat as
            // NOT_IN_ROOM so anon clients can't peek at any room.
            // Admin tokens have is_admin=true and skip the check
            // even without a user_id.
            let allowed = if auth_ctx.is_admin {
                true
            } else if let Some(user_id) = auth_ctx.user_id.as_deref() {
                bridge.is_in_room(room, user_id)
            } else {
                false
            };
            if !allowed {
                let err = serde_json::json!({
                    "type": "error",
                    "code": "NOT_IN_ROOM",
                    "room": room,
                });
                if let Ok(text) = serde_json::to_string(&err) {
                    hub.send_text_to(client_id, &text);
                }
                return 0;
            }
            // A room tied to a row: the row's read policy, checked again
            // here in case access was lost after joining.
            if !hub.client_may_use_room(client_id, room, true) {
                let err = serde_json::json!({
                    "type": "error",
                    "code": "ROOM_FORBIDDEN",
                    "room": room,
                });
                if let Ok(text) = serde_json::to_string(&err) {
                    hub.send_text_to(client_id, &text);
                }
                return 0;
            }
            // Register FIRST, then snapshot. Same ordering as
            // `crdt-subscribe` (codex P1 fix) — any update racing
            // between subscribe and the snapshot fetch is observable
            // either via the push (because we subscribed before it
            // fanned out) or via the snapshot (because it landed
            // before the snapshot read). No room update is silently
            // lost across the subscribe boundary.
            hub.room_subscriptions
                .subscribe(client_id, room, auth_ctx.user_id.as_deref());
            let members = bridge.members(room);
            let members_json = serde_json::Value::Array(members);
            return hub.push_room_snapshot(client_id, room, &members_json);
        }
        "room-unsubscribe" => {
            hub.room_subscriptions.unsubscribe(client_id, room);
        }
        _ => {}
    }
    0
}

/// Auto-leave on WS close. For each room in `released.last_rooms` (rooms
/// the closing connection subscribed to, with no other connection of
/// the same user still subscribed), the bridge removes the user and
/// pushes `room-update` action:leave to the room's subscribers.
///
/// Rooms the connection never subscribed to are not touched: a user
/// can be in a room over HTTP only, or hold it from another device.
/// The idle sweep removes members that stop sending heartbeats.
///
/// A connection that subscribed without a user id (an admin context) has
/// `user_id: None` and leaves nothing.
fn leave_released_rooms(released: &ReleasedRooms, rooms: Option<&Arc<dyn RoomBridge>>) {
    let Some(bridge) = rooms else {
        return;
    };
    let Some(user_id) = released.user_id.as_deref() else {
        return;
    };
    for room in &released.last_rooms {
        bridge.leave(room, user_id);
    }
}

/// The rate-limit key for a connection's reactive subscriptions:
/// [`pylon_router::rate_identity`], or this connection alone when neither a
/// user nor an address is known. A shared fallback key would let one such
/// client use up the allowance of every other.
fn reactive_rate_identity(
    user_id: Option<&str>,
    is_guest: bool,
    client_ip: Option<&str>,
    client_id: u64,
) -> String {
    if user_id.is_none() && client_ip.is_none() {
        return format!("ws-client:{client_id}");
    }
    pylon_router::rate_identity(user_id, is_guest, client_ip.unwrap_or_default())
}

/// The answers to a control message with a name over the limit. They do not
/// repeat the name.
const ROOM_NAME_TOO_LONG_FRAME: &str = r#"{"type":"error","code":"ROOM_NAME_TOO_LONG","message":"The room name is longer than 512 bytes."}"#;
const REACTIVE_NAME_TOO_LONG_FRAME: &str = r#"{"type":"error","code":"NAME_TOO_LONG","message":"The subscription id or the function name is longer than 256 bytes."}"#;

/// Whether a reactive control message has an id or a function name over
/// [`MAX_CONTROL_NAME_BYTES`].
fn control_name_too_long(parsed: &serde_json::Value) -> bool {
    ["sub_id", "fn_name", "fnName"].iter().any(|key| {
        parsed
            .get(key)
            .and_then(|v| v.as_str())
            .is_some_and(|name| name.len() > MAX_CONTROL_NAME_BYTES)
    })
}

/// Apply a parsed `reactive-subscribe` / `reactive-unsubscribe`
/// control message.
///
/// Subscribe shape:
///
/// ```text
/// {
///   "type": "reactive-subscribe",
///   "sub_id": "<client-minted id>",
///   "fn_name": "getMessagesWithAuthors",
///   "args": { ... }
/// }
/// ```
///
/// The server runs the handler under the connection's auth context,
/// records the dep set, and pushes the initial result back. From then
/// on, any change event matching the dep set triggers a re-run + push.
///
/// Auth carry-over: the `auth_ctx` for re-runs is captured here
/// (the WS connection's resolved identity). Mutations from other
/// users do NOT cause re-runs under those users' auth — re-runs
/// always use the original subscriber's identity, so a sub gated
/// behind `auth.userId == row.ownerId` keeps that gate every time.
///
/// Unsubscribe shape:
///
/// ```text
/// { "type": "reactive-unsubscribe", "sub_id": "..." }
/// ```
///
/// Errors push a `reactive-error` frame so the client can surface
/// the failure instead of waiting indefinitely for a `reactive-result`.
fn handle_reactive_control(
    reg: &Arc<crate::reactive::ReactiveRegistry>,
    client_id: u64,
    auth_ctx: &pylon_auth::AuthContext,
    rate_identity: &str,
    kind: &str,
    parsed: &serde_json::Value,
) {
    let sub_id = match parsed.get("sub_id").and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => return,
    };
    match kind {
        "reactive-subscribe" => {
            let fn_name = parsed
                .get("fn_name")
                .or_else(|| parsed.get("fnName"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if fn_name.is_empty() {
                let message = "reactive-subscribe requires fn_name";
                reg.push_error(&sub_id, client_id, "MISSING_FN_NAME", message);
                return;
            }
            let args = parsed.get("args").cloned().unwrap_or(serde_json::json!({}));
            if let Err((code, message)) =
                reg.check_subscribe(&fn_name, auth_ctx, rate_identity, client_id, &sub_id, &args)
            {
                reg.push_error(&sub_id, client_id, &code, &message);
                return;
            }
            // Map AuthContext → AuthInfo. Carries the FULL identity
            // (roles included) so RBAC-style policies see the same
            // values on re-run as on the first run.
            let auth_info = crate::reactive::auth_info(auth_ctx);
            // Dispatch the initial run to the re-runner thread —
            // the WS reader thread MUST NOT block on fn_ops.call.
            // The re-runner picks it up, runs the handler, captures
            // deps, and pushes the result via reactive-result.
            let outcome = reg.register(
                rate_identity,
                sub_id.clone(),
                fn_name,
                args,
                auth_info,
                client_id,
            );
            if let crate::reactive::RegisterOutcome::OverLimit(message) = outcome {
                reg.push_error(&sub_id, client_id, "REACTIVE_LIMIT", &message);
            }
        }
        "reactive-unsubscribe" => {
            reg.unsubscribe(client_id, &sub_id);
        }
        _ => {}
    }
}

/// Strict percent-decode for the `bearer.<token>` subprotocol. Returns
/// `None` on any malformed byte rather than silently passing garbage
/// through to the session store (which would just fail to resolve and
/// look like a plain unauth attempt).
pub(crate) fn percent_decode_token(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                if i + 2 >= bytes.len() {
                    return None;
                }
                let hi = (bytes[i + 1] as char).to_digit(16)?;
                let lo = (bytes[i + 2] as char).to_digit(16)?;
                out.push(((hi << 4) | lo) as u8);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

// ---------------------------------------------------------------------------
// HTTP-multiplexed WebSocket entry point
//
// The dedicated `:4322` listener stays — single-port deploys (Vercel
// rewrites, naive reverse proxies that don't pass through `Upgrade`)
// can still rely on a separate WS port. But for proxies that DO carry
// the upgrade through (Cloudflare, Caddy, modern Vercel rewrites),
// running WS on the same `:4321` port the HTTP server uses means the
// `wss://<host>/api/sync/ws` URL just works without per-deployment
// config.
//
// Flow:
//   1. server.rs detects `Upgrade: websocket` on a /api/sync/ws GET
//      and hands the crate::http_transport::Request here along with the bearer
//      token already extracted from headers / subprotocol.
//   2. We compute Sec-WebSocket-Accept ourselves (sha1 + base64 of
//      the client's Sec-WebSocket-Key + the magic GUID), build a
//      101 response, and call request.upgrade("websocket", response)
//      which writes the response and hijacks the underlying socket.
//   3. The hijacked stream wraps in WebSocket::from_raw_socket
//      (bypassing tungstenite's accept handshake — we already did it).
//   4. From there the per-client lifecycle is identical to the
//      :4322 path via `run_authenticated_session`.
// ---------------------------------------------------------------------------

const WS_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Compute the `Sec-WebSocket-Accept` header value per RFC 6455 §4.2.2.
/// Returns a base64-encoded sha1 of `<client-key><GUID>`.
pub(crate) fn ws_accept_value(client_key: &str) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use sha1::{Digest, Sha1};
    let mut hasher = Sha1::new();
    hasher.update(client_key.as_bytes());
    hasher.update(WS_GUID);
    let digest = hasher.finalize();
    STANDARD.encode(digest)
}

/// Result of inspecting an incoming HTTP request for a WS upgrade.
pub struct WsUpgradeRequest {
    pub sec_key: String,
    /// The handshake's credentials: `Authorization: Bearer`, the
    /// `bearer.<token>` subprotocol (echoed back, or browsers refuse the
    /// connection), and the session cookie. The dispatch site resolves them
    /// with `AuthResolver::identify`, trusting the cookie only from a trusted
    /// Origin: a browser attaches the victim's cookie to a cross-origin
    /// handshake (cross-site WebSocket hijacking), while an explicit token
    /// is not ambient and stays Origin-agnostic for native clients.
    pub credentials: Credentials,
    /// The client's address as the HTTP server resolved it (trusted
    /// proxy hops applied). Set by the dispatch site; `None` from
    /// [`inspect_ws_upgrade`].
    pub client_ip: Option<String>,
}

/// Pull the headers we need to perform a WS upgrade. Returns `None`
/// when the request isn't a WebSocket upgrade attempt (no
/// `Sec-WebSocket-Key`, or no `Upgrade: websocket`). `cookie_names` are the
/// session cookies to read, first match wins (see `Credentials`).
pub fn inspect_ws_upgrade(
    headers: &[crate::http_transport::Header],
    cookie_names: &[&str],
) -> Option<WsUpgradeRequest> {
    let header = |name: &str| {
        headers
            .iter()
            .find(|h| h.field.as_str().eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    };
    if !header("Upgrade").is_some_and(|v| v.eq_ignore_ascii_case("websocket")) {
        return None;
    }
    let sec_key = header("Sec-WebSocket-Key")?.to_string();
    let credentials = Credentials::from_headers(
        headers.iter().map(|h| (h.field.as_str(), h.value.as_str())),
        cookie_names,
    );
    Some(WsUpgradeRequest {
        sec_key,
        credentials,
        client_ip: None,
    })
}

/// Stack of a thread that serves one WebSocket connection. The thread parses
/// client JSON of up to 128 levels, and runs auth, policy checks and database
/// reads. The size is reserved address space; pages are committed only as
/// used.
pub(crate) const CONNECTION_STACK_BYTES: usize = 512 * 1024;

/// Hijack a tiny_http request as a WebSocket. Writes the 101
/// response, takes ownership of the raw stream, wraps in tungstenite
/// without re-handshaking, and runs the standard per-client loop.
/// Spawn this on its own thread — the loop blocks on `socket.read()`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_http_upgrade(
    request: crate::http_transport::Request,
    upgrade: WsUpgradeRequest,
    identity: Result<Identity, &'static str>,
    hub: Arc<WsHub>,
    auth: Arc<AuthResolver>,
    snapshot_fetcher: Option<SnapshotFetcher>,
    reactive: Option<Arc<crate::reactive::ReactiveRegistry>>,
    rooms: Option<Arc<dyn RoomBridge>>,
    // The connection's place in the caps (see [`Admission::admit`]).
    slot: ConnSlot,
) {
    let accept = ws_accept_value(&upgrade.sec_key);
    let mut response = crate::http_transport::Response::empty(101)
        .with_header(
            crate::http_transport::Header::from_bytes(&b"Upgrade"[..], &b"websocket"[..]).unwrap(),
        )
        .with_header(
            crate::http_transport::Header::from_bytes(&b"Connection"[..], &b"Upgrade"[..]).unwrap(),
        )
        .with_header(
            crate::http_transport::Header::from_bytes(
                &b"Sec-WebSocket-Accept"[..],
                accept.as_bytes(),
            )
            .unwrap(),
        );
    if let Some(proto) = &upgrade.credentials.subprotocol {
        if let Ok(h) = crate::http_transport::Header::from_bytes(
            &b"Sec-WebSocket-Protocol"[..],
            proto.as_bytes(),
        ) {
            response = response.with_header(h);
        }
    }
    // Take the upgraded connection's read and write halves separately so the
    // reader can block in read() forever while the writer thread delivers
    // broadcasts instantly (see WriteHalfStream below).
    let (reader, writer) = match request.upgrade_split("websocket", response) {
        Ok(pair) => pair,
        Err(e) => {
            tracing::warn!("[ws] HTTP WebSocket upgrade failed: {e}");
            return;
        }
    };
    let stream: Box<dyn WsStream> = Box::new(ReadHalfStream(reader));
    let ws = WebSocket::from_raw_socket(stream, Role::Server, Some(inbound_config()));
    // Dual-thread delivery, same as the standalone listener: the
    // vendored tiny_http exposes the connection's WRITE half
    // separately (`upgrade_split`), so the per-client writer thread
    // flushes broadcasts the instant they're queued. The previous
    // fused-stream fallback drained outbound only between reads — a
    // quiet client (browser sync engines only ping every 25 s) saw
    // realtime events arrive in 25-second batches. Symptom that
    // caught it: world3d players "teleporting" instead of moving.
    run_authenticated_session(
        ws,
        hub,
        auth,
        identity,
        upgrade.client_ip,
        snapshot_fetcher,
        reactive,
        rooms,
        Some(Box::new(WriteHalfStream(writer))),
        slot,
    );
}

/// The write half of an upgraded connection shaped as a full
/// `WsStream`. The writer-side tungstenite socket only ever sends, so
/// `Read` answers `WouldBlock` defensively.
struct WriteHalfStream(Box<dyn Write + Send>);

impl Read for WriteHalfStream {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            "write-half stream is not readable",
        ))
    }
}
impl Write for WriteHalfStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// The read half shaped as a full `WsStream`. Tungstenite's reader
/// may try to flush protocol replies (pong/close) through its own
/// socket; those are swallowed here — the writer thread owns the real
/// outbound half, and the sync protocol's keepalive is an app-level
/// text frame that rides it. Erroring instead would kill the
/// connection on the first protocol ping.
struct ReadHalfStream(Box<dyn Read + Send>);

impl Read for ReadHalfStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}
impl Write for ReadHalfStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A `sync-reconcile` frame for one user: their sockets get it only if
/// they may read one of `rows` (the changed source row, before or after),
/// so a hint never reveals activity on a row the reader cannot see.
pub(crate) struct DependencyHint {
    pub user_id: String,
    pub frame: String,
    pub rows: Vec<serde_json::Value>,
}

/// The `sync-reconcile` hints a change event calls for: for each synced
/// entity whose read rules depend on `event.entity` through
/// `exists(... field == auth.userId)`, and that the change can affect (an
/// insert, a delete, or an update to a condition field), the users the
/// row names in those fields, before and after the change. Shared by the
/// WebSocket and SSE hubs.
pub(crate) fn dependent_reconcile_hints(
    dependencies: &HashMap<String, Vec<pylon_policy::SyncDependency>>,
    event: &ChangeEvent,
) -> Vec<DependencyHint> {
    let Some(deps) = dependencies.get(&event.entity) else {
        return Vec::new();
    };
    // user -> (dependent entities, the rows naming them)
    let mut by_user: std::collections::BTreeMap<
        String,
        (std::collections::BTreeSet<&str>, Vec<&serde_json::Value>),
    > = std::collections::BTreeMap::new();
    for dep in deps {
        if !dep.affected_by(event.data.as_ref(), event.prev_data.as_ref()) {
            continue;
        }
        for field in &dep.user_fields {
            for row in [event.data.as_ref(), event.prev_data.as_ref()]
                .into_iter()
                .flatten()
            {
                let user = field
                    .split('.')
                    .try_fold(row, |value, key| value.get(key))
                    .and_then(|v| v.as_str());
                if let Some(user) = user.filter(|u| !u.is_empty()) {
                    let entry = by_user.entry(user.to_string()).or_default();
                    entry.0.insert(dep.dependent.as_str());
                    if !entry.1.iter().any(|r| std::ptr::eq(*r, row)) {
                        entry.1.push(row);
                    }
                }
            }
        }
    }
    by_user
        .into_iter()
        .map(|(user_id, (entities, rows))| DependencyHint {
            user_id,
            frame: serde_json::json!({ "type": "sync-reconcile", "entities": entities })
                .to_string(),
            rows: rows.into_iter().cloned().collect(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queued_client(shard: &Shard, id: u64) -> ClientSocket {
        queued_client_as(shard, id, AuthContext::admin())
    }

    fn queued_client_as(shard: &Shard, id: u64, auth: AuthContext) -> ClientSocket {
        let stream: Box<dyn WsStream> = Box::new(std::io::Cursor::new(Vec::<u8>::new()));
        let client = shard.add(
            id,
            WebSocket::from_raw_socket(stream, Role::Server, None),
            auth,
            None,
            Vec::new(),
        );
        take_ready_frame(&client);
        client
    }

    /// Remove the ready frame every new client gets first.
    fn take_ready_frame(client: &ClientSocket) {
        let rx = client.outbound_rx.lock().unwrap();
        match rx.as_ref().expect("receiver").try_recv() {
            Ok(OutboundMessage::Text(text)) => assert_eq!(&*text, SYNC_READY_ORDERED_FRAME),
            _ => panic!("the first queued frame is not the ready frame"),
        }
    }

    fn doc_event(seq: u64) -> ChangeEvent {
        ChangeEvent {
            seq,
            entity: "Doc".into(),
            row_id: format!("doc-{seq}"),
            kind: ChangeKind::Insert,
            data: Some(serde_json::json!({ "id": format!("doc-{seq}") })),
            prev_data: None,
            timestamp: String::new(),
        }
    }

    fn open_doc_policy() -> PolicyEngine {
        PolicyEngine::from_manifest(&pylon_kernel::AppManifest {
            policies: vec![pylon_kernel::ManifestPolicy {
                name: "open".into(),
                entity: Some("Doc".into()),
                allow_read: Some("true".into()),
                ..Default::default()
            }],
            ..Default::default()
        })
    }

    /// The change numbers in the queued frames.
    fn queued_seqs(rx: &OutboundReceiver) -> Vec<u64> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|msg| match msg {
                OutboundMessage::Text(text) => serde_json::from_str::<serde_json::Value>(&text)
                    .ok()
                    .and_then(|v| v.get("seq").and_then(|s| s.as_u64())),
                _ => None,
            })
            .collect()
    }

    fn change_payload(seq: u64) -> Arc<str> {
        Arc::from(format!(r#"{{"seq":{seq}}}"#))
    }

    /// A client whose queue has no room for 10 never gets 11, even
    /// after its queue drains. A healthy client gets both.
    #[test]
    fn a_full_client_queue_ends_the_client_before_a_later_change() {
        let shard = Shard::new();
        let policy = open_doc_policy();
        let slow = queued_client(&shard, 1);
        let healthy = queued_client(&shard, 2);
        let slow_rx = slow.outbound_rx.lock().unwrap().take().unwrap();
        let healthy_rx = healthy.outbound_rx.lock().unwrap().take().unwrap();
        while slow
            .outbound_tx
            .try_send(OutboundMessage::Text(Arc::from("filler")))
            .is_ok()
        {}
        shard.broadcast_change(&doc_event(10), &change_payload(10), None, None, &policy);
        assert_eq!(
            slow.ended.get().map(|r| r.code),
            Some(RESYNC_REQUIRED_CLOSE)
        );
        assert_eq!(shard.count(), 1);
        // The writer frees the queue; 11 still does not reach it.
        let drained = queued_seqs(&slow_rx);
        assert!(drained.is_empty(), "{drained:?}");
        shard.broadcast_change(&doc_event(11), &change_payload(11), None, None, &policy);
        assert!(queued_seqs(&slow_rx).is_empty());
        assert_eq!(queued_seqs(&healthy_rx), vec![10, 11]);
    }

    /// Bytes a WebSocket wrote, readable after it is gone.
    #[derive(Clone, Default)]
    struct Written(Arc<Mutex<Vec<u8>>>);

    impl Read for Written {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Ok(0)
        }
    }

    impl Write for Written {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn read_messages(bytes: Vec<u8>) -> Vec<Message> {
        let mut ws = WebSocket::from_raw_socket(std::io::Cursor::new(bytes), Role::Client, None);
        std::iter::from_fn(|| ws.read().ok()).collect()
    }

    /// The close cannot go into a full queue. The writer sends the queued
    /// frames, then the close.
    #[test]
    fn a_client_ended_with_a_full_queue_gets_its_frames_then_the_close() {
        let shard = Shard::new();
        let client = queued_client(&shard, 1);
        let rx = client.outbound_rx.lock().unwrap().take().unwrap();
        let mut queued = 0;
        while client
            .outbound_tx
            .try_send(OutboundMessage::Text(Arc::from(format!("frame {queued}"))))
            .is_ok()
        {
            queued += 1;
        }
        client.end(EndReason::RESYNC_REQUIRED);
        let written = Written::default();
        let mut ws = WebSocket::from_raw_socket(
            Box::new(written.clone()) as Box<dyn WsStream>,
            Role::Server,
            None,
        );
        assert!(!drain_outbound(&mut ws, &rx, &client.ended));
        let messages = read_messages(written.0.lock().unwrap().clone());
        assert_eq!(messages.len(), queued + 1);
        assert!(messages[..queued]
            .iter()
            .enumerate()
            .all(|(i, m)| *m == Message::Text(format!("frame {i}"))));
        match &messages[queued] {
            Message::Close(Some(frame)) => {
                assert_eq!(u16::from(frame.code), RESYNC_REQUIRED_CLOSE);
                assert_eq!(frame.reason, "resync required");
            }
            other => panic!("expected the close, got {other:?}"),
        }
    }

    /// The hub and the reader drop an ended client before its writer has
    /// sent the queue. The writer still sends the frames, then the close.
    #[test]
    fn the_writer_sends_the_close_after_the_client_is_dropped() {
        let shard = Shard::new();
        let client = queued_client(&shard, 1);
        let rx = client.outbound_rx.lock().unwrap().take().unwrap();
        let mut queued = 0;
        while client
            .outbound_tx
            .try_send(OutboundMessage::Text(Arc::from(format!("frame {queued}"))))
            .is_ok()
        {
            queued += 1;
        }
        client.end(EndReason::RESYNC_REQUIRED);
        let ended = Arc::clone(&client.ended);
        shard.remove(1);
        drop(client);
        let written = Written::default();
        let mut ws = WebSocket::from_raw_socket(
            Box::new(written.clone()) as Box<dyn WsStream>,
            Role::Server,
            None,
        );
        write_until_finished(&mut ws, &rx, &ended);
        let messages = read_messages(written.0.lock().unwrap().clone());
        assert_eq!(messages.len(), queued + 1);
        assert!(matches!(
            &messages[queued],
            Message::Close(Some(frame)) if u16::from(frame.code) == RESYNC_REQUIRED_CLOSE
        ));
    }

    /// A shard queue with no room for a change ends every client in the
    /// shard: none of them gets that change or a later one.
    #[test]
    fn a_full_shard_queue_ends_every_client_in_the_shard() {
        use std::sync::atomic::{AtomicBool, Ordering};
        /// Holds the shard worker inside a policy check until released.
        struct Gate {
            entered: AtomicBool,
            open: Mutex<()>,
        }
        impl pylon_policy::PolicyDataResolver for Gate {
            fn entity_exists(
                &self,
                _: &str,
                _: &[(Vec<String>, pylon_policy::ExistsOp, serde_json::Value)],
            ) -> Result<bool, pylon_policy::LookupError> {
                self.entered.store(true, Ordering::SeqCst);
                drop(self.open.lock().unwrap());
                Ok(true)
            }
        }
        let manifest = Arc::new(pylon_kernel::AppManifest {
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Doc".into(),
                sync: true,
                ..Default::default()
            }],
            policies: vec![pylon_kernel::ManifestPolicy {
                name: "gated".into(),
                entity: Some("Doc".into()),
                allow_read: Some("exists(Gate where id == data.id)".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        let policy = Arc::new(PolicyEngine::from_manifest(&manifest));
        let gate = Arc::new(Gate {
            entered: AtomicBool::new(false),
            open: Mutex::new(()),
        });
        policy.set_resolver(gate.clone());
        let hub = WsHub::new(
            Arc::clone(&policy),
            manifest.clone(),
            manifest.auth.user.clone(),
        );
        // Signed-in users: an admin skips read policies.
        let a = queued_client_as(&hub.shards[0], 0, AuthContext::user("a".into()));
        let b = queued_client_as(
            &hub.shards[0],
            NUM_SHARDS as u64,
            AuthContext::user("b".into()),
        );
        let a_rx = a.outbound_rx.lock().unwrap().take().unwrap();
        let b_rx = b.outbound_rx.lock().unwrap().take().unwrap();

        let held = gate.open.lock().unwrap();
        hub.broadcast(&doc_event(1));
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while !gate.entered.load(Ordering::SeqCst) && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(gate.entered.load(Ordering::SeqCst));
        // The worker holds 1. These fill shard 0's queue; the last one
        // has no room.
        let last = BROADCAST_QUEUE_DEPTH as u64 + 2;
        for seq in 2..=last {
            hub.broadcast(&doc_event(seq));
        }
        for client in [&a, &b] {
            assert_eq!(
                client.ended.get().map(|r| r.code),
                Some(RESYNC_REQUIRED_CLOSE)
            );
        }
        assert_eq!(hub.shards[0].count(), 0);
        drop(held);
        // The worker finishes the queue; nothing past 1 reaches them.
        std::thread::sleep(Duration::from_millis(100));
        for rx in [&a_rx, &b_rx] {
            assert!(queued_seqs(rx).iter().all(|&seq| seq == 1));
        }
    }

    /// A new socket's first frame says it is registered for changes, and
    /// it comes before any change.
    #[test]
    fn a_new_client_gets_the_ready_frame_before_any_change() {
        let shard = Shard::new();
        let stream: Box<dyn WsStream> = Box::new(std::io::Cursor::new(Vec::<u8>::new()));
        let client = shard.add(
            1,
            WebSocket::from_raw_socket(stream, Role::Server, None),
            AuthContext::admin(),
            None,
            Vec::new(),
        );
        shard.broadcast(&Arc::from(r#"{"seq":1}"#));
        let rx = client.outbound_rx.lock().unwrap();
        let rx = rx.as_ref().unwrap();
        let texts: Vec<String> = std::iter::from_fn(|| match rx.try_recv() {
            Ok(OutboundMessage::Text(text)) => Some(text.to_string()),
            _ => None,
        })
        .collect();
        assert_eq!(texts, [SYNC_READY_ORDERED_FRAME, r#"{"seq":1}"#]);
    }

    #[test]
    fn privacy_change_during_snapshot_fetch_blocks_bootstrap() {
        use std::sync::atomic::Ordering;
        let manifest = Arc::new(pylon_kernel::AppManifest {
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Doc".into(),
                crdt: true,
                sync: true,
                ..Default::default()
            }],
            ..Default::default()
        });
        let hub = WsHub::new(
            Arc::new(PolicyEngine::from_manifest(&manifest)),
            manifest.clone(),
            manifest.auth.user.clone(),
        );
        let restricted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let check = restricted.clone();
        hub.set_crdt_private_history(Arc::new(move |_| check.load(Ordering::SeqCst)));
        let client = queued_client(&hub.shards[0], 0);
        let rx = client.outbound_rx.lock().unwrap().take().unwrap();
        let fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = fetches.clone();
        let fetcher: SnapshotFetcher = Arc::new(move |_, _, _| {
            if calls.fetch_add(1, Ordering::SeqCst) == 1 {
                restricted.store(true, Ordering::SeqCst);
            }
            Ok(Some(b"private-history".to_vec()))
        });
        handle_crdt_control(
            &hub,
            0,
            &AuthContext::admin(),
            "crdt-subscribe",
            &serde_json::json!({"entity":"Doc","rowId":"row"}),
            Some(&fetcher),
        );
        assert_eq!(fetches.load(Ordering::SeqCst), 2);
        assert!(hub.subscriptions.subscribers("Doc", "row").is_empty());
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    }

    #[test]
    fn private_crdt_history_is_denied_on_subscribe_and_incoming_cluster_frames() {
        use pylon_kernel::{AppManifest, ManifestEntity, ManifestField};
        struct Bus(Mutex<Option<pylon_cluster::SubscriberHandler>>);
        impl pylon_cluster::ClusterBus for Bus {
            fn publish(&self, _: &pylon_cluster::Envelope) {}
            fn subscribe(&self, handler: pylon_cluster::SubscriberHandler) {
                *self.0.lock().unwrap() = Some(handler);
            }
            fn instance_id(&self) -> &str {
                "local"
            }
            fn is_active(&self) -> bool {
                true
            }
        }
        let manifest = Arc::new(AppManifest {
            entities: vec![
                ManifestEntity {
                    name: "Restricted".into(),
                    crdt: true,
                    sync: true,
                    fields: vec![ManifestField {
                        name: "secret".into(),
                        field_type: "string".into(),
                        server_only: true,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                ManifestEntity {
                    name: "FormerlyPrivate".into(),
                    crdt: true,
                    sync: true,
                    ..Default::default()
                },
                ManifestEntity {
                    name: "Public".into(),
                    crdt: true,
                    sync: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        let policy = Arc::new(PolicyEngine::from_manifest(&manifest));
        let hub = WsHub::new(policy.clone(), manifest.clone(), manifest.auth.user.clone());
        hub.set_crdt_private_history(Arc::new(|entity| entity == "FormerlyPrivate"));
        let client = queued_client(&hub.shards[0], 0);
        let rx = client.outbound_rx.lock().unwrap().take().unwrap();
        let bus = Arc::new(Bus(Mutex::new(None)));
        let dyn_bus: Arc<dyn pylon_cluster::ClusterBus> = bus.clone();
        let policy_engine = policy.clone();
        let store = Arc::new(crate::Runtime::in_memory((*manifest).clone()).unwrap());
        let sse = crate::sse::SseHub::new(policy, manifest.clone(), manifest.auth.user.clone());
        crate::datastore::install_cluster_bus_subscriber(
            &dyn_bus,
            hub.clone(),
            sse,
            Arc::new(pylon_sync::ChangeLog::new()),
            manifest.auth.user.clone(),
            manifest,
            None,
            policy_engine,
            Arc::downgrade(&store),
            None,
        );
        let handler = bus.0.lock().unwrap().clone().unwrap();
        let row = "a".repeat(40);
        for (entity, data) in [
            ("Restricted", serde_json::json!({"id": row, "secret": "s"})),
            ("FormerlyPrivate", serde_json::json!({"id": row})),
            ("Public", serde_json::json!({"id": row})),
        ] {
            pylon_http::DataStore::insert(&*store, entity, &data).unwrap();
        }
        for entity in ["Restricted", "FormerlyPrivate", "User", "Unknown"] {
            handle_crdt_control(
                &hub,
                0,
                &AuthContext::admin(),
                "crdt-subscribe",
                &serde_json::json!({"entity":entity,"rowId":row}),
                None,
            );
            assert!(hub.subscriptions.subscribers(entity, &row).is_empty());
            // Simulate a subscription registered before the restriction.
            hub.subscriptions.subscribe(0, entity, &row);
            handler(pylon_cluster::Envelope::crdt(
                "peer",
                entity,
                &row,
                b"private-history",
            ));
            assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        }
        hub.subscriptions.subscribe(0, "Public", &row);
        handler(pylon_cluster::Envelope::crdt(
            "peer",
            "Public",
            &row,
            b"public-history",
        ));
        assert!(
            rx.try_recv().is_ok(),
            "public peer frames must still reach the client"
        );
    }

    /// A CRDT frame from a peer machine reaches a subscriber only when the
    /// read rule allows the row as it is now.
    #[test]
    fn a_peer_crdt_frame_follows_the_row_read_rule() {
        type Handler = Arc<dyn Fn(pylon_cluster::Envelope) + Send + Sync>;
        struct Bus(Mutex<Option<Handler>>);
        impl pylon_cluster::ClusterBus for Bus {
            fn publish(&self, _: &pylon_cluster::Envelope) {}
            fn subscribe(&self, handler: Handler) {
                *self.0.lock().unwrap() = Some(handler);
            }
            fn instance_id(&self) -> &str {
                "local"
            }
            fn is_active(&self) -> bool {
                true
            }
        }
        let manifest = Arc::new(pylon_kernel::AppManifest {
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Doc".into(),
                crdt: true,
                sync: true,
                fields: vec![pylon_kernel::ManifestField {
                    name: "private".into(),
                    field_type: "bool".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            policies: vec![pylon_kernel::ManifestPolicy {
                name: "public docs".into(),
                entity: Some("Doc".into()),
                allow_read: Some("data.private != true".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        let policy = Arc::new(PolicyEngine::from_manifest(&manifest));
        let hub = WsHub::new(policy.clone(), manifest.clone(), manifest.auth.user.clone());
        let client = queued_client_as(&hub.shards[0], 0, AuthContext::authenticated("u1".into()));
        let rx = client.outbound_rx.lock().unwrap().take().unwrap();
        let store = Arc::new(crate::Runtime::in_memory((*manifest).clone()).unwrap());
        let doc = |private: bool| {
            pylon_http::DataStore::insert(
                &*store,
                "Doc",
                &serde_json::json!({ "private": private }),
            )
            .unwrap()
        };
        let (open, closed) = (doc(false), doc(true));
        let bus = Arc::new(Bus(Mutex::new(None)));
        let dyn_bus: Arc<dyn pylon_cluster::ClusterBus> = bus.clone();
        crate::datastore::install_cluster_bus_subscriber(
            &dyn_bus,
            hub.clone(),
            crate::sse::SseHub::new(policy.clone(), manifest.clone(), manifest.auth.user.clone()),
            Arc::new(pylon_sync::ChangeLog::new()),
            manifest.auth.user.clone(),
            manifest,
            None,
            policy,
            Arc::downgrade(&store),
            None,
        );
        let handler = bus.0.lock().unwrap().clone().unwrap();
        let frame_for = |row: &str| {
            hub.subscriptions.subscribe(0, "Doc", row);
            handler(pylon_cluster::Envelope::crdt("peer", "Doc", row, b"doc"));
            rx.try_recv()
        };
        assert!(matches!(frame_for(&open), Ok(OutboundMessage::Binary(_))));
        match frame_for(&closed) {
            Ok(OutboundMessage::Text(t)) => assert!(t.contains("row-revoked"), "{t}"),
            other => panic!("expected the revocation, got {other:?}"),
        }
        assert!(hub.subscriptions.subscribers("Doc", &closed).is_empty());
        // No row: nothing to check, nothing sent.
        assert!(matches!(
            frame_for("missing"),
            Err(mpsc::TryRecvError::Empty)
        ));
    }

    /// Frames other clients cause leave room for the client's own changes. A
    /// document frame that does not fit ends the client, which then
    /// reconnects and gets the whole document.
    #[test]
    fn peer_frames_do_not_end_a_client_and_a_lost_document_frame_does() {
        let shard = Shard::new();
        let policy = open_doc_policy();
        let client = queued_client(&shard, 1);
        let text: Arc<str> = Arc::from("presence");
        for _ in 0..PER_CLIENT_OUTBOUND_DEPTH * 2 {
            shard.broadcast(&text);
        }
        shard.broadcast_change(&doc_event(10), &change_payload(10), None, None, &policy);
        assert!(!client.is_ended());
        let frame: Arc<[u8]> = Arc::from(vec![1u8; 8]);
        let mut dead = Vec::new();
        for _ in 0..PER_CLIENT_OUTBOUND_DEPTH {
            dead.extend(shard.send_binary_to(&[1], &frame));
        }
        assert_eq!(dead, vec![1]);
        assert_eq!(
            client.ended.get().map(|r| r.code),
            Some(RESYNC_REQUIRED_CLOSE)
        );
        let rx = client.outbound_rx.lock().unwrap().take().unwrap();
        assert_eq!(queued_seqs(&rx), vec![10]);
    }

    #[test]
    fn a_crdt_subscribe_over_the_connection_limit_gets_an_error() {
        let policy = Arc::new(open_doc_policy());
        let manifest = Arc::new(pylon_kernel::AppManifest {
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Doc".into(),
                crdt: true,
                sync: true,
                ..Default::default()
            }],
            ..Default::default()
        });
        let hub = WsHub::new(policy, manifest.clone(), manifest.auth.user.clone());
        let client = queued_client(&hub.shards[0], 0);
        let rx = client.outbound_rx.lock().unwrap().take().unwrap();
        for i in 0..MAX_CRDT_ROWS_PER_CLIENT {
            assert!(hub.subscriptions.subscribe(0, "Doc", &format!("d{i}")));
        }
        let subscribe = |row: &str| {
            handle_crdt_control(
                &hub,
                0,
                &AuthContext::admin(),
                "crdt-subscribe",
                &serde_json::json!({ "entity": "Doc", "rowId": row }),
                None,
            )
        };
        subscribe("one-more");
        match rx.try_recv() {
            Ok(OutboundMessage::Text(t)) => assert!(t.contains("CRDT_SUBSCRIBE_LIMIT"), "{t}"),
            other => panic!("expected the error, got {other:?}"),
        }
        assert!(hub.subscriptions.subscribers("Doc", "one-more").is_empty());
        // A document the connection already holds is not another one.
        subscribe("d0");
        hub.subscriptions.unsubscribe(0, "Doc", "d1");
        subscribe("one-more");
        assert_eq!(hub.subscriptions.subscribers("Doc", "one-more"), vec![0]);
        assert!(rx.try_recv().is_err());
    }

    /// A subscribe over the rate waits, and the client hears from the server
    /// during the wait.
    #[test]
    fn a_subscribe_over_the_rate_waits_and_keeps_the_connection_alive() {
        let manifest = Arc::new(pylon_kernel::AppManifest::default());
        let hub = WsHub::new(
            Arc::new(open_doc_policy()),
            manifest.clone(),
            manifest.auth.user.clone(),
        );
        let client = queued_client(&hub.shards[0], 0);
        let rx = client.outbound_rx.lock().unwrap().take().unwrap();
        let start = std::time::Instant::now();
        let mut keepalive_at = start.checked_sub(WAIT_KEEPALIVE).unwrap();
        let mut turn = || wait_for_subscribe_turn(&hub, &client, "u1", true, &mut keepalive_at);
        assert!(turn());
        assert!(rx.try_recv().is_err(), "no wait, no pong");
        // 80 MB of snapshots: over the burst by 280 units, 5.6 seconds.
        hub.control_rates
            .charge_snapshot("u1", 80 * 1024 * 1024, start);
        let end = std::time::Instant::now() + Duration::from_millis(300);
        let waiting = Arc::clone(&client);
        let stopper = thread::spawn(move || {
            thread::sleep(end.saturating_duration_since(std::time::Instant::now()));
            waiting.end(EndReason::RESYNC_REQUIRED);
        });
        assert!(!turn(), "the connection ended during the wait");
        stopper.join().unwrap();
        match rx.try_recv() {
            Ok(OutboundMessage::Text(t)) => assert!(t.contains("pong"), "{t}"),
            other => panic!("expected a pong, got {other:?}"),
        }
    }

    #[test]
    fn slow_clients_share_queued_payload_allocations() {
        let shard = Shard::new();
        let clients: Vec<_> = (0..16).map(|id| queued_client(&shard, id)).collect();
        let text: Arc<str> = Arc::from("x".repeat(32 * 1024));
        let binary: Arc<[u8]> = Arc::from(vec![42; 32 * 1024]);
        // Leave every receiver idle until relayed frames fill their half of every queue.
        for _ in 0..PER_CLIENT_OUTBOUND_DEPTH / 4 {
            shard.broadcast(&text);
            shard.broadcast_binary(&binary);
        }
        let copies = clients.len() * (PER_CLIENT_OUTBOUND_DEPTH / 4);
        assert_eq!(Arc::strong_count(&text), copies + 1);
        assert_eq!(Arc::strong_count(&binary), copies + 1);
        for client in clients {
            let rx = client.outbound_rx.lock().unwrap().take().unwrap();
            for _ in 0..PER_CLIENT_OUTBOUND_DEPTH / 4 {
                match rx.try_recv().unwrap() {
                    OutboundMessage::Text(queued) => assert!(Arc::ptr_eq(&text, &queued)),
                    other => panic!("expected text, got {other:?}"),
                }
                match rx.try_recv().unwrap() {
                    OutboundMessage::Binary(queued) => assert!(Arc::ptr_eq(&binary, &queued)),
                    other => panic!("expected binary, got {other:?}"),
                }
            }
            assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        }
        assert_eq!(Arc::strong_count(&text), 1);
        assert_eq!(Arc::strong_count(&binary), 1);
    }

    #[test]
    fn targeted_text_batch_preserves_recipients_and_queue_behavior() {
        let shard = Shard::new();
        let healthy = queued_client(&shard, 1);
        let full = queued_client(&shard, 2);
        let disconnected = queued_client(&shard, 3);
        let other = queued_client(&shard, 4);
        drop(disconnected.outbound_rx.lock().unwrap().take().unwrap());
        let text: Arc<str> = Arc::from("room update");
        // The channel has one slot for the ready frame on top of the
        // change budget; that slot is free once the frame is taken.
        let filler: Arc<str> = Arc::from("filler");
        let mut queued = 0;
        while full
            .outbound_tx
            .try_send(OutboundMessage::Text(filler.clone()))
            .is_ok()
        {
            queued += 1;
        }
        assert_eq!(queued, PER_CLIENT_OUTBOUND_DEPTH + 1);
        shard.send_text_to_many(&[1, 2, 3, 999], &text);
        {
            let rx = full.outbound_rx.lock().unwrap();
            let rx = rx.as_ref().unwrap();
            for _ in 0..queued {
                match rx.try_recv().unwrap() {
                    OutboundMessage::Text(t) => assert!(Arc::ptr_eq(&t, &filler)),
                    message => panic!("unexpected message: {message:?}"),
                }
            }
            assert!(
                matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
                "a full queue does not take the batch message"
            );
        }
        let rx = healthy.outbound_rx.lock().unwrap().take().unwrap();
        match rx.try_recv().unwrap() {
            OutboundMessage::Text(queued) => assert!(Arc::ptr_eq(&text, &queued)),
            message => panic!("unexpected message: {message:?}"),
        }
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(matches!(
            other
                .outbound_rx
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        let clients = shard.clients.lock().unwrap();
        assert!(clients.contains_key(&1));
        assert!(clients.contains_key(&2));
        assert!(!clients.contains_key(&3));
        assert!(clients.contains_key(&4));
    }

    #[test]
    fn full_queue_returns_shared_payload_without_conversion() {
        let (tx, rx) = mpsc::sync_channel(1);
        tx.try_send(OutboundMessage::Control(Message::Pong(vec![1])))
            .unwrap();
        let text: Arc<str> = Arc::from("queued text");
        let binary: Arc<[u8]> = Arc::from(vec![2; 32 * 1024]);
        match tx.try_send(OutboundMessage::Text(Arc::clone(&text))) {
            Err(mpsc::TrySendError::Full(OutboundMessage::Text(rejected))) => {
                assert!(Arc::ptr_eq(&text, &rejected));
            }
            other => panic!("expected full text queue, got {other:?}"),
        }
        match tx.try_send(OutboundMessage::Binary(Arc::clone(&binary))) {
            Err(mpsc::TrySendError::Full(OutboundMessage::Binary(rejected))) => {
                assert!(Arc::ptr_eq(&binary, &rejected));
            }
            other => panic!("expected full binary queue, got {other:?}"),
        }
        assert_eq!(Arc::strong_count(&text), 1);
        assert_eq!(Arc::strong_count(&binary), 1);
        assert_eq!(rx.recv().unwrap().into_message(), Message::Pong(vec![1]));
    }

    #[test]
    fn a_client_with_no_room_for_a_result_is_ended() {
        let shard = Shard::new();
        let client = queued_client(&shard, 1);
        let result: Arc<str> = Arc::from("x".repeat(MAX_QUEUED_BYTES / 2 + 1));
        shard.send_text_to_one(1, &result);
        assert_eq!(shard.clients.lock().unwrap().len(), 1);
        shard.send_text_to_one(1, &result);
        assert!(shard.clients.lock().unwrap().is_empty());
        let rx = client.outbound_rx.lock().unwrap().take().unwrap();
        assert!(matches!(
            rx.recv().unwrap().into_message(),
            Message::Text(_)
        ));
        match rx.recv().unwrap().into_message() {
            Message::Close(Some(frame)) => {
                assert_eq!(u16::from(frame.code), RESYNC_REQUIRED_CLOSE);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn queued_data_and_control_frames_keep_order_and_contents() {
        let shard = Shard::new();
        let client = queued_client(&shard, 1);
        let text: Arc<str> = Arc::from("hello");
        let binary: Arc<[u8]> = Arc::from(vec![2, 3]);
        shard.send_text_to_one(1, &text);
        client
            .outbound_tx
            .try_send(OutboundMessage::Control(Message::Pong(vec![4])))
            .unwrap();
        shard.send_binary_to(&[1], &binary);
        let close = Message::Close(Some(tungstenite::protocol::CloseFrame {
            code: tungstenite::protocol::frame::coding::CloseCode::Policy,
            reason: "session ended".into(),
        }));
        client
            .outbound_tx
            .try_send(OutboundMessage::Control(close.clone()))
            .unwrap();
        let rx = client.outbound_rx.lock().unwrap().take().unwrap();
        for expected in [
            Message::Text("hello".into()),
            Message::Pong(vec![4]),
            Message::Binary(vec![2, 3]),
            close,
        ] {
            assert_eq!(rx.recv().unwrap().into_message(), expected);
        }
    }

    #[test]
    fn shard_count_starts_at_zero() {
        let shard = Shard::new();
        assert_eq!(shard.count(), 0);
    }

    #[test]
    fn only_an_admin_relays_as_admin() {
        let anonymous = pylon_auth::AuthContext::anonymous();
        assert_eq!(relay_sender(&anonymous), None);
        assert_eq!(
            relay_sender(&pylon_auth::AuthContext::authenticated("u1".into())),
            Some("u1")
        );
        let mut admin = pylon_auth::AuthContext::admin();
        admin.user_id = None;
        assert_eq!(relay_sender(&admin), Some("admin"));
    }

    #[test]
    fn a_relayed_peer_frame_carries_no_sync_fields() {
        let sent = serde_json::json!({
            "type": "presence", "room": "r1", "event": "update", "topic": "t",
            "data": { "x": 1 }, "from": "someone-else",
            "seq": 9, "entity": "Note", "row_id": "n1", "kind": "delete", "sub_id": "s",
        });
        assert_eq!(
            relayed_peer_frame("presence", &sent, "u1"),
            serde_json::json!({
                "type": "presence", "room": "r1", "event": "update", "topic": "t",
                "data": { "x": 1 }, "from": "u1",
            })
        );
    }

    // presence/topic must NOT global-firehose across tenants by default.
    #[test]
    fn presence_target_is_secure_by_default() {
        // Roomless frame, no opt-in → DROP (was: global cross-tenant relay).
        assert_eq!(presence_target(false, false, false), PresenceTarget::Drop);
        // Roomless + explicit opt-in → global (single-tenant apps).
        assert_eq!(presence_target(false, false, true), PresenceTarget::Global);
        // Room + member → room-scoped delivery.
        assert_eq!(presence_target(true, true, false), PresenceTarget::Room);
        // Room + NON-member → drop (can't inject into a room you're not in).
        assert_eq!(presence_target(true, false, false), PresenceTarget::Drop);
        // Opt-in flag never widens a non-member's room frame.
        assert_eq!(presence_target(true, false, true), PresenceTarget::Drop);
    }

    #[test]
    fn upgrade_credentials_resolve_through_the_shared_rules() {
        // CSWSH gate: the cookie counts only when the dispatch site trusts
        // the Origin; an explicit token (header or subprotocol) is not
        // ambient and needs no Origin.
        fn hdr(name: &str, value: &str) -> crate::http_transport::Header {
            crate::http_transport::Header::from_bytes(name.as_bytes(), value.as_bytes()).unwrap()
        }
        let sessions = Arc::new(pylon_auth::SessionStore::new());
        let cookie_session = sessions.create("user-cookie".into());
        let bearer_session = sessions.create("user-bearer".into());
        let auth = AuthResolver {
            sessions: Arc::clone(&sessions),
            api_keys: Arc::new(pylon_auth::api_key::ApiKeyStore::new()),
            admin_token: None,
            jwt_secret: None,
            jwt_issuer: None,
            accounts: None,
            enrich: None,
            watched: Arc::default(),
            database: Default::default(),
        };
        let upgrade = |extra: Vec<crate::http_transport::Header>| {
            let mut headers = vec![
                hdr("Upgrade", "websocket"),
                hdr("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ];
            headers.extend(extra);
            inspect_ws_upgrade(&headers, &["app_session"]).unwrap()
        };
        let cookie = || hdr("Cookie", &format!("app_session={}", cookie_session.token));
        let user = |r: &WsUpgradeRequest, trusted: bool| {
            auth.identify(&r.credentials, Surface::App, || trusted)
                .unwrap()
        };

        // Cookie only: used from a trusted Origin, refused otherwise.
        let r = upgrade(vec![cookie()]);
        let id = user(&r, true);
        assert_eq!(id.ctx.user_id.as_deref(), Some("user-cookie"));
        assert!(id.cookie_auth);
        assert!(user(&r, false).cookie_refused);

        // A valid explicit token wins over the cookie, from any Origin.
        let r = upgrade(vec![
            hdr(
                "Sec-WebSocket-Protocol",
                &format!("bearer.{}", bearer_session.token),
            ),
            cookie(),
        ]);
        let id = user(&r, false);
        assert_eq!(id.ctx.user_id.as_deref(), Some("user-bearer"));
        assert!(!id.cookie_auth);
        assert_eq!(
            r.credentials.subprotocol.as_deref(),
            Some(format!("bearer.{}", bearer_session.token).as_str())
        );

        // A stale explicit token gives way to the cookie only from a
        // trusted Origin; the stale subprotocol is still echoed.
        let r = upgrade(vec![
            hdr("Sec-WebSocket-Protocol", "bearer.stale-token"),
            cookie(),
        ]);
        let id = user(&r, true);
        assert_eq!(id.ctx.user_id.as_deref(), Some("user-cookie"));
        assert!(id.cookie_auth && id.explicit_rejected);
        assert_eq!(
            r.credentials.subprotocol.as_deref(),
            Some("bearer.stale-token")
        );
        let id = user(&r, false);
        assert_eq!(id.ctx.user_id, None);
        assert_eq!(id.token.as_deref(), Some("stale-token"));

        // A revoked cookie is no fallback.
        sessions.revoke(&cookie_session.token);
        let id = user(&r, true);
        assert_eq!(id.ctx.user_id, None);

        // Not an upgrade without `Upgrade: websocket`.
        assert!(inspect_ws_upgrade(&[hdr("Sec-WebSocket-Key", "k")], &["app_session"]).is_none());
    }

    #[test]
    fn hub_starts_with_zero_clients() {
        let hub = {
            let m = pylon_kernel::AppManifest::default();
            let auth_user = m.auth.user.clone();
            WsHub::new(
                Arc::new(PolicyEngine::from_manifest(&m)),
                Arc::new(m),
                auth_user,
            )
        };
        assert_eq!(hub.client_count(), 0);
    }

    #[test]
    fn broadcast_to_empty_hub_doesnt_panic() {
        let hub = {
            let m = pylon_kernel::AppManifest::default();
            let auth_user = m.auth.user.clone();
            WsHub::new(
                Arc::new(PolicyEngine::from_manifest(&m)),
                Arc::new(m),
                auth_user,
            )
        };
        let event = ChangeEvent {
            seq: 1,
            entity: "Test".into(),
            row_id: "1".into(),
            kind: pylon_sync::ChangeKind::Insert,
            data: None,
            prev_data: None,
            timestamp: String::new(),
        };
        hub.broadcast(&event);
        hub.broadcast_presence("test");
    }

    /// Per-client tenant filter regression. Without it, the WS shard's
    /// `broadcast_change` would fan a tenant-A row to a tenant-B
    /// subscriber. The `Shard::broadcast_change` path runs the policy
    /// engine against each client's stored auth — this test verifies
    /// the gate by constructing a manifest with a tenant-scoped read
    /// rule, two clients with different tenants, and asserting only
    /// the matching one would be allowed.
    #[test]
    fn change_event_filters_per_client_tenant() {
        use pylon_kernel::{ManifestEntity, ManifestField, ManifestPolicy};

        let manifest = pylon_kernel::AppManifest {
            manifest_version: pylon_kernel::MANIFEST_VERSION,
            name: "t".into(),
            version: "0".into(),
            entities: vec![ManifestEntity {
                name: "Doc".into(),
                fields: vec![
                    ManifestField {
                        name: "id".into(),
                        field_type: "string".into(),
                        optional: false,
                        unique: false,
                        crdt: None,
                        server_only: false,
                        readonly: false,
                        default: None,
                        enum_values: None,
                        encrypted: false,
                        sync_omit: false,
                        max_length: None,
                        unsearchable: false,
                    },
                    ManifestField {
                        name: "tenantId".into(),
                        field_type: "string".into(),
                        optional: false,
                        unique: false,
                        crdt: None,
                        server_only: false,
                        readonly: false,
                        default: None,
                        enum_values: None,
                        encrypted: false,
                        sync_omit: false,
                        max_length: None,
                        unsearchable: false,
                    },
                ],
                ..Default::default()
            }],
            policies: vec![ManifestPolicy {
                name: "doc_tenant_read".into(),
                entity: Some("Doc".into()),
                allow_read: Some("auth.tenantId == data.tenantId".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let policy = Arc::new(PolicyEngine::from_manifest(&manifest));

        // Tenant-A client should see the row; tenant-B client should not.
        let auth_a = AuthContext::user("alice".into()).with_tenant("tA".into());
        let auth_b = AuthContext::user("bob".into()).with_tenant("tB".into());
        let row = serde_json::json!({"id": "r1", "tenantId": "tA"});

        match policy.check_entity_read("Doc", &auth_a, Some(&row)) {
            PolicyResult::Allowed => {}
            PolicyResult::Denied { reason, .. } => {
                panic!("tenant-A should be allowed: {reason}")
            }
        }
        match policy.check_entity_read("Doc", &auth_b, Some(&row)) {
            PolicyResult::Allowed => panic!("tenant-B must be denied"),
            PolicyResult::Denied { .. } => {}
        }
    }

    /// Regression: a WS connection must resolve its identity the SAME
    /// way HTTP does, including the caller's role in their active org.
    ///
    /// `resolve_bearer_token` yields user + tenant but an EMPTY `roles`
    /// vec — org membership lives in the app's entities, not the session
    /// store. HTTP and SSR each ran `enrich_active_org_role` afterwards;
    /// the WS handshake did not. Any read policy calling
    /// `auth.hasAnyRole(...)` therefore denied EVERY change broadcast to
    /// that socket, which read as "realtime is dead" while unfiltered
    /// presence frames kept arriving on the same connection.
    #[test]
    fn role_gated_read_needs_the_ws_auth_enricher() {
        use pylon_kernel::{ManifestEntity, ManifestField, ManifestPolicy};

        let field = |name: &str| ManifestField {
            name: name.into(),
            field_type: "string".into(),
            optional: false,
            unique: false,
            crdt: None,
            server_only: false,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        };
        let manifest = pylon_kernel::AppManifest {
            manifest_version: pylon_kernel::MANIFEST_VERSION,
            name: "t".into(),
            version: "0".into(),
            entities: vec![ManifestEntity {
                name: "Room".into(),
                fields: vec![field("id"), field("orgId")],
                ..Default::default()
            }],
            // The exact shape a role-gated multi-tenant app uses.
            policies: vec![ManifestPolicy {
                name: "room_read".into(),
                entity: Some("Room".into()),
                allow_read: Some(
                    r#"auth.tenantId == data.orgId && auth.hasAnyRole("owner","admin")"#.into(),
                ),
                ..Default::default()
            }],
            ..Default::default()
        };
        let policy = PolicyEngine::from_manifest(&manifest);
        let row = serde_json::json!({"id": "r1", "orgId": "org1"});

        // What the WS handshake produced before the fix: right user, right
        // tenant, no roles.
        let mut ctx = AuthContext::user("alice".into()).with_tenant("org1".into());
        assert!(
            matches!(
                policy.check_entity_read("Room", &ctx, Some(&row)),
                PolicyResult::Denied { .. }
            ),
            "an un-enriched socket identity must be denied — this is the bug"
        );

        // Applying an enricher (server installs one that reads the org
        // store) completes the identity and the same row now passes.
        let enrich: AuthEnricher = Arc::new(|c: &mut AuthContext| {
            if c.roles.is_empty() {
                c.roles = vec!["owner".to_string()];
            }
        });
        enrich(&mut ctx);
        assert!(
            matches!(
                policy.check_entity_read("Room", &ctx, Some(&row)),
                PolicyResult::Allowed
            ),
            "enriched identity must receive the broadcast"
        );

        // Org switch: the previous org's role must not survive, or a
        // member of org1 keeps owner rights while scoped to org2. The
        // enricher no-ops on a non-empty `roles`, which is why
        // `refresh_identity` starts from the credential's own roles.
        ctx.tenant_id = Some("org2".into());
        ctx.roles.clear();
        let deny_enrich: AuthEnricher = Arc::new(|_c: &mut AuthContext| {});
        deny_enrich(&mut ctx);
        let other_org_row = serde_json::json!({"id": "r2", "orgId": "org2"});
        assert!(
            matches!(
                policy.check_entity_read("Room", &ctx, Some(&other_org_row)),
                PolicyResult::Denied { .. }
            ),
            "stale roles must not carry across an org switch"
        );
    }

    #[test]
    fn num_shards_is_power_of_two() {
        // Power-of-two shard count ensures even distribution with modulo.
        assert!(
            NUM_SHARDS.is_power_of_two(),
            "NUM_SHARDS ({NUM_SHARDS}) must be a power of two for even distribution"
        );
    }

    /// A socket keeps the roles it connected with. A room check must use the
    /// roles the user has now (the server's enricher reads the org store),
    /// or someone removed from an org keeps a role-gated room.
    #[test]
    fn room_checks_use_current_roles_not_the_sockets() {
        let manifest = Arc::new(pylon_kernel::AppManifest::default());
        let hub = WsHub::new(
            Arc::new(PolicyEngine::from_manifest(&manifest)),
            manifest.clone(),
            manifest.auth.user.clone(),
        );
        hub.set_room_access(Arc::new(|auth: &AuthContext, _room: &str| {
            auth.roles.iter().any(|r| r == "editor")
        }));
        let stream: Box<dyn WsStream> = Box::new(std::io::Cursor::new(Vec::<u8>::new()));
        let mut auth = AuthContext::user("alice".into()).with_tenant("org1".into());
        auth.roles = vec!["editor".into()];
        hub.shards[0].add(
            0,
            WebSocket::from_raw_socket(stream, Role::Server, None),
            auth,
            None,
            Vec::new(),
        );
        // The enricher behaves like `enrich_active_org_role`: it fills empty
        // roles from the org store and leaves populated ones alone.
        let store_role: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(Some("editor".into())));
        let role_for_enricher = Arc::clone(&store_role);
        hub.set_auth_enricher(Arc::new(move |c: &mut AuthContext| {
            if c.roles.is_empty() {
                if let Some(role) = role_for_enricher.lock().unwrap().clone() {
                    c.roles = vec![role];
                }
            }
        }));
        assert!(hub.client_may_use_room(0, "@Doc/d1", true));
        // Alice is demoted in the org store; her socket still says "editor".
        *store_role.lock().unwrap() = Some("viewer".into());
        assert!(!hub.client_may_use_room(0, "@Doc/d1", true));
        // Removed from the org entirely.
        *store_role.lock().unwrap() = None;
        assert!(!hub.client_may_use_room(0, "@Doc/d1", true));
        // Free rooms are not checked.
        assert!(hub.client_may_use_room(0, "chat-1", true));

        // A JWT's claim roles are the credential's own: a refresh keeps them
        // (the enricher only fills empty roles) instead of trading them for
        // an org role.
        let stream: Box<dyn WsStream> = Box::new(std::io::Cursor::new(Vec::<u8>::new()));
        let mut jwt = AuthContext::user("bob".into()).with_tenant("org1".into());
        jwt.roles = vec!["editor".into()];
        hub.shards[1].add(
            1,
            WebSocket::from_raw_socket(stream, Role::Server, None),
            jwt,
            None,
            vec!["editor".into()],
        );
        assert!(hub.client_may_use_room(1, "@Doc/d1", true));
    }

    /// A socket authenticated with an org selected is closed by the
    /// revalidation pass once the user is removed from that org: the session
    /// now resolves without the org, so the socket's identity is stale.
    #[test]
    fn revalidation_closes_a_socket_whose_org_membership_ended() {
        let manifest = Arc::new(pylon_kernel::AppManifest::default());
        let hub = WsHub::new(
            Arc::new(PolicyEngine::from_manifest(&manifest)),
            manifest.clone(),
            manifest.auth.user.clone(),
        );
        let sessions = Arc::new(pylon_auth::SessionStore::new());
        let member = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let member_for_check = Arc::clone(&member);
        sessions.set_tenant_membership_check(Arc::new(move |tenant: &str, user: &str| {
            tenant == "org1"
                && user == "alice"
                && member_for_check.load(std::sync::atomic::Ordering::SeqCst)
        }));
        let session = sessions.create("alice".into());
        assert!(sessions.set_tenant(&session.token, Some("org1".into())));
        hub.set_auth_resolver(crate::request_auth::AuthResolver::from_sessions(
            Arc::clone(&sessions),
        ));
        let stream: Box<dyn WsStream> = Box::new(std::io::Cursor::new(Vec::<u8>::new()));
        let auth = sessions.resolve(Some(&session.token));
        assert_eq!(auth.tenant_id.as_deref(), Some("org1"));
        hub.shards[0].add(
            0,
            WebSocket::from_raw_socket(stream, Role::Server, None),
            auth,
            Some(session.token.clone()),
            Vec::new(),
        );

        assert!(hub.revalidate_all_clients().is_empty(), "still a member");
        member.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(hub.revalidate_all_clients(), vec![0]);
        assert_eq!(hub.client_count(), 0);
    }

    #[test]
    fn revalidation_closes_a_socket_after_role_or_admin_revocation() {
        for revoke_admin in [false, true] {
            let manifest = Arc::new(pylon_kernel::AppManifest {
                entities: vec![pylon_kernel::ManifestEntity {
                    name: "Doc".into(),
                    ..Default::default()
                }],
                policies: vec![pylon_kernel::ManifestPolicy {
                    name: "owner_only".into(),
                    entity: Some("Doc".into()),
                    allow_read: Some("auth.hasAnyRole(\"owner\")".into()),
                    ..Default::default()
                }],
                ..Default::default()
            });
            let policy = PolicyEngine::from_manifest(&manifest);
            let event = ChangeEvent {
                seq: 1,
                entity: "Doc".into(),
                row_id: "private".into(),
                kind: pylon_sync::ChangeKind::Insert,
                data: Some(serde_json::json!({"id": "private"})),
                prev_data: None,
                timestamp: String::new(),
            };
            let payload: Arc<str> = Arc::from("private update");
            let hub = WsHub::new(
                Arc::new(PolicyEngine::from_manifest(&manifest)),
                manifest.clone(),
                manifest.auth.user.clone(),
            );
            let sessions = Arc::new(pylon_auth::SessionStore::new());
            let session = sessions.create("alice".into());
            hub.set_auth_resolver(crate::request_auth::AuthResolver::from_sessions(
                Arc::clone(&sessions),
            ));
            let privileged = Arc::new(std::sync::atomic::AtomicBool::new(true));
            let current = Arc::clone(&privileged);
            let enrich: AuthEnricher = Arc::new(move |ctx| {
                let allowed = current.load(std::sync::atomic::Ordering::SeqCst);
                if revoke_admin {
                    ctx.is_admin = allowed;
                } else if ctx.roles.is_empty() {
                    ctx.roles = vec![if allowed { "owner" } else { "member" }.into()];
                }
            });
            hub.set_auth_enricher(Arc::clone(&enrich));
            let mut auth = sessions.resolve(Some(&session.token));
            enrich(&mut auth);
            let stream: Box<dyn WsStream> = Box::new(std::io::Cursor::new(Vec::<u8>::new()));
            let client = hub.shards[0].add(
                0,
                WebSocket::from_raw_socket(stream, Role::Server, None),
                auth,
                Some(session.token.clone()),
                Vec::new(),
            );
            take_ready_frame(&client);
            let rx = client.outbound_rx.lock().unwrap().take().unwrap();
            hub.subscriptions.subscribe(0, "Doc", "private");
            assert!(hub.revalidate_all_clients().is_empty());
            hub.shards[0].broadcast_change(&event, &payload, None, None, &policy);
            assert!(matches!(rx.try_recv(), Ok(OutboundMessage::Text(_))));
            privileged.store(false, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(hub.revalidate_all_clients(), vec![0]);
            assert_eq!(hub.client_count(), 0);
            assert!(hub.subscriptions.subscribers("Doc", "private").is_empty());
            assert!(matches!(
                rx.try_recv(),
                Ok(OutboundMessage::Control(Message::Close(_)))
            ));
            hub.shards[0].broadcast_change(&event, &payload, None, None, &policy);
            assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        }
    }

    #[test]
    fn unsubscribe_user_drops_only_that_users_clients_in_that_room() {
        let subs = RoomSubscriptions::new();
        subs.subscribe(1, "r", Some("alice"));
        subs.subscribe(2, "r", Some("alice"));
        subs.subscribe(3, "r", Some("bob"));
        subs.subscribe(1, "other", Some("alice"));
        let mut gone = subs.unsubscribe_user("r", "alice");
        gone.sort();
        assert_eq!(gone, vec![1, 2]);
        assert_eq!(subs.subscribers("r"), vec![3]);
        assert_eq!(subs.subscribers("other"), vec![1]);
        assert!(subs.unsubscribe_user("r", "alice").is_empty());
    }

    #[test]
    fn crdt_subscriptions_subscribe_dedups() {
        let subs = CrdtSubscriptions::default();
        subs.subscribe(1, "Channel", "abc");
        subs.subscribe(1, "Channel", "abc");
        assert_eq!(subs.subscribers("Channel", "abc"), vec![1]);
        assert_eq!(subs.total_subscriptions(), 1);
    }

    #[test]
    fn crdt_subscriptions_returns_all_subscribers() {
        let subs = CrdtSubscriptions::default();
        subs.subscribe(1, "Channel", "abc");
        subs.subscribe(2, "Channel", "abc");
        subs.subscribe(3, "Channel", "abc");
        let mut ids = subs.subscribers("Channel", "abc");
        ids.sort();
        assert_eq!(ids, vec![1, 2, 3]);
    }

    #[test]
    fn crdt_subscriptions_unsubscribe_cleans_empty_rows() {
        let subs = CrdtSubscriptions::default();
        subs.subscribe(1, "Channel", "abc");
        subs.unsubscribe(1, "Channel", "abc");
        assert!(subs.subscribers("Channel", "abc").is_empty());
        // total should drop the empty by_row entry, not leave a 0-set
        // around forever.
        assert_eq!(subs.total_subscriptions(), 0);
    }

    #[test]
    fn crdt_subscriptions_unsubscribe_all_drops_every_row() {
        let subs = CrdtSubscriptions::default();
        subs.subscribe(1, "Channel", "a");
        subs.subscribe(1, "Channel", "b");
        subs.subscribe(1, "Message", "m1");
        subs.subscribe(2, "Channel", "a"); // someone else, must survive
        subs.unsubscribe_all(1);
        assert!(subs.subscribers("Channel", "b").is_empty());
        assert!(subs.subscribers("Message", "m1").is_empty());
        // Client 2 is still there.
        assert_eq!(subs.subscribers("Channel", "a"), vec![2]);
    }

    #[test]
    fn crdt_subscriptions_unsubscribe_unknown_client_is_noop() {
        let subs = CrdtSubscriptions::default();
        subs.unsubscribe(99, "Channel", "abc");
        subs.unsubscribe_all(99);
        assert_eq!(subs.total_subscriptions(), 0);
    }

    #[test]
    fn crdt_subscriptions_concurrent_subscribe_and_unsubscribe() {
        // Hammer subscribe + unsubscribe from many threads to verify
        // the single-mutex design keeps by_row and by_client in sync.
        // Previous two-mutex version could leave the maps divergent
        // under interleaving.
        let subs = Arc::new(CrdtSubscriptions::default());
        let mut handles = Vec::new();
        for client_id in 0..16u64 {
            let subs = Arc::clone(&subs);
            handles.push(std::thread::spawn(move || {
                for i in 0..200 {
                    let row = format!("row-{i}");
                    subs.subscribe(client_id, "Channel", &row);
                    subs.unsubscribe(client_id, "Channel", &row);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        // Every subscribe paired with an unsubscribe — registry must be
        // fully drained.
        assert_eq!(subs.total_subscriptions(), 0);
    }

    #[test]
    fn crdt_subscriptions_unsubscribe_all_after_concurrent_subscribes() {
        let subs = Arc::new(CrdtSubscriptions::default());
        let mut handles = Vec::new();
        for client_id in 0..8u64 {
            let subs = Arc::clone(&subs);
            handles.push(std::thread::spawn(move || {
                for i in 0..100 {
                    let row = format!("row-{i}");
                    subs.subscribe(client_id, "Channel", &row);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        // Now wipe each client and confirm no orphan rows remain.
        for client_id in 0..8u64 {
            subs.unsubscribe_all(client_id);
        }
        assert_eq!(subs.total_subscriptions(), 0);
    }

    // -------------------------------------------------------------------
    // Room subscription registry tests
    // -------------------------------------------------------------------

    #[test]
    fn room_subs_subscribe_dedups() {
        let subs = RoomSubscriptions::default();
        subs.subscribe(1, "channel:foo", None);
        subs.subscribe(1, "channel:foo", None);
        assert_eq!(subs.subscribers("channel:foo"), vec![1]);
        assert_eq!(subs.total_subscriptions(), 1);
    }

    #[test]
    fn room_subs_indexes_by_room() {
        // O(subscribers per room) — verify many clients on one room
        // all show up via the room key.
        let subs = RoomSubscriptions::default();
        subs.subscribe(1, "channel:foo", None);
        subs.subscribe(2, "channel:foo", None);
        subs.subscribe(3, "channel:foo", None);
        subs.subscribe(4, "channel:bar", None); // unrelated
        let mut ids = subs.subscribers("channel:foo");
        ids.sort();
        assert_eq!(ids, vec![1, 2, 3]);
        // The unrelated subscription doesn't leak across rooms.
        assert_eq!(subs.subscribers("channel:bar"), vec![4]);
    }

    #[test]
    fn room_subs_unsubscribe_removes_empty_rooms() {
        let subs = RoomSubscriptions::default();
        subs.subscribe(1, "channel:foo", None);
        subs.unsubscribe(1, "channel:foo");
        assert!(subs.subscribers("channel:foo").is_empty());
        // total drops, empty room entry cleaned up — long-running
        // connections that churn through rooms don't leak.
        assert_eq!(subs.total_subscriptions(), 0);
    }

    #[test]
    fn room_subs_release_client_drops_every_room() {
        let subs = RoomSubscriptions::default();
        subs.subscribe(1, "channel:a", Some("alice"));
        subs.subscribe(1, "channel:b", Some("alice"));
        subs.subscribe(2, "channel:a", Some("bob"));
        let mut released = subs.release_client(1);
        released.last_rooms.sort();
        assert_eq!(released.user_id.as_deref(), Some("alice"));
        assert_eq!(released.last_rooms, vec!["channel:a", "channel:b"]);
        // Client 2 must still be present on channel:a.
        assert_eq!(subs.subscribers("channel:a"), vec![2]);
        assert!(subs.subscribers("channel:b").is_empty());
    }

    /// Two connections of one user subscribed to a room: releasing one
    /// does not report the room, releasing the second does. A room only
    /// the released connection held is reported at once.
    #[test]
    fn room_subs_release_client_keeps_rooms_held_by_another_connection() {
        let subs = RoomSubscriptions::default();
        subs.subscribe(1, "channel:shared", Some("alice"));
        subs.subscribe(1, "channel:only-1", Some("alice"));
        subs.subscribe(2, "channel:shared", Some("alice"));
        subs.subscribe(3, "channel:shared", Some("bob"));

        let first = subs.release_client(1);
        assert_eq!(first.user_id.as_deref(), Some("alice"));
        assert_eq!(first.last_rooms, vec!["channel:only-1"]);

        let second = subs.release_client(2);
        assert_eq!(second.last_rooms, vec!["channel:shared"]);

        // Bob's connection is unaffected by alice's.
        assert_eq!(subs.subscribers("channel:shared"), vec![3]);
    }

    #[test]
    fn room_subs_release_client_without_user_reports_no_rooms() {
        let subs = RoomSubscriptions::default();
        subs.subscribe(1, "channel:a", None);
        let released = subs.release_client(1);
        assert_eq!(released, ReleasedRooms::default());
        assert!(subs.subscribers("channel:a").is_empty());
    }

    /// An explicit room-unsubscribe of the connection's last room
    /// forgets its user, so a later release reports nothing stale.
    #[test]
    fn room_subs_unsubscribe_last_room_forgets_the_user() {
        let subs = RoomSubscriptions::default();
        subs.subscribe(1, "channel:a", Some("alice"));
        subs.subscribe(2, "channel:a", Some("alice"));
        subs.unsubscribe(1, "channel:a");
        let released = subs.release_client(2);
        assert_eq!(released.last_rooms, vec!["channel:a"]);
        assert_eq!(subs.release_client(1), ReleasedRooms::default());
    }

    #[test]
    fn room_subs_unsubscribe_unknown_is_noop() {
        let subs = RoomSubscriptions::default();
        assert_eq!(subs.release_client(99), ReleasedRooms::default());
        subs.unsubscribe(99, "channel:foo");
        assert_eq!(subs.total_subscriptions(), 0);
    }

    // -------------------------------------------------------------------
    // Room push tests via WsHub
    //
    // These tests use the in-memory registry + push surface; the actual
    // socket I/O happens in the end-to-end integration test in
    // `tests/rooms_ws_push.rs`.
    // -------------------------------------------------------------------

    fn make_test_hub() -> Arc<WsHub> {
        let m = pylon_kernel::AppManifest::default();
        let auth_user = m.auth.user.clone();
        WsHub::new(
            Arc::new(PolicyEngine::from_manifest(&m)),
            Arc::new(m),
            auth_user,
        )
    }

    /// FnOps that only answers `get_fn`; the reactive runner isn't started.
    struct GateOnlyFns;

    impl pylon_router::FnOps for GateOnlyFns {
        fn get_fn(&self, name: &str) -> Option<pylon_functions::registry::FnDef> {
            use pylon_functions::protocol::FnType;
            let fn_type = match name {
                "feed" => FnType::Query,
                "deleteAll" => FnType::Mutation,
                _ => return None,
            };
            Some(pylon_functions::registry::FnDef {
                name: name.into(),
                fn_type,
                args_schema: None,
                internal: false,
                auth: pylon_functions::registry::FnAuthMode::Public,
                timeout_secs: None,
            })
        }
        fn list_fns(&self) -> Vec<pylon_functions::registry::FnDef> {
            vec![]
        }
        fn call(
            &self,
            _: &str,
            _: serde_json::Value,
            _: pylon_functions::protocol::AuthInfo,
            _: Option<pylon_functions::runner::StreamCallback>,
            _: Option<pylon_functions::protocol::RequestInfo>,
            _: Option<String>,
        ) -> Result<
            (serde_json::Value, pylon_functions::trace::FnTrace),
            pylon_functions::runner::FnCallError,
        > {
            unreachable!("runner not started")
        }
        fn recent_traces(&self, _: usize) -> Vec<pylon_functions::trace::FnTrace> {
            vec![]
        }
    }

    fn handshake(headers: &[(&str, &str)]) -> Request {
        let mut req = Request::builder().uri("/");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        req.body(()).unwrap()
    }

    /// Review P2: the dedicated WS listener keyed an anonymous
    /// subscriber's rate limit on the raw socket address (behind a proxy,
    /// every client shared the proxy's) and on the literal "anon" when the
    /// address was unknown. It now resolves the client IP as HTTP does.
    #[test]
    fn the_ws_listener_resolves_the_client_ip_like_http() {
        let proxy = "10.0.0.2".to_string();
        let xff = handshake(&[("X-Forwarded-For", "203.0.113.9, 10.0.0.1")]);
        // No trusted hop: the socket address, whatever the header says.
        assert_eq!(handshake_client_ip(&xff, proxy.clone(), &[], 0), "10.0.0.2");
        // One trusted proxy: the address it saw.
        assert_eq!(handshake_client_ip(&xff, proxy.clone(), &[], 1), "10.0.0.1");
        assert_eq!(
            handshake_client_ip(&xff, proxy.clone(), &[], 2),
            "203.0.113.9"
        );
        // A configured client-IP header wins.
        let tci = handshake(&[("True-Client-IP", "198.51.100.4")]);
        assert_eq!(
            handshake_client_ip(&tci, proxy.clone(), &["true-client-ip".to_string()], 0),
            "198.51.100.4"
        );
        // CF-Connecting-IP counts only from a Cloudflare edge peer.
        let cf = handshake(&[("CF-Connecting-IP", "198.51.100.4")]);
        let chain = ["cf-connecting-ip".to_string()];
        assert_eq!(handshake_client_ip(&cf, proxy, &chain, 0), "10.0.0.2");
        assert_eq!(
            handshake_client_ip(&cf, "162.158.0.9".to_string(), &chain, 0),
            "198.51.100.4"
        );

        assert_eq!(
            reactive_rate_identity(Some("u1"), false, Some("1.2.3.4"), 7),
            "u1"
        );
        assert_eq!(
            reactive_rate_identity(Some("guest_1"), true, Some("1.2.3.4"), 7),
            "ip:1.2.3.4"
        );
        assert_eq!(
            reactive_rate_identity(None, false, Some("1.2.3.4"), 7),
            "ip:1.2.3.4"
        );
        assert_eq!(
            reactive_rate_identity(None, false, Some("2001:db8::1"), 7),
            reactive_rate_identity(None, false, Some("2001:db8::2"), 7),
            "one IPv6 /64 is one client"
        );
        assert_eq!(reactive_rate_identity(None, false, None, 7), "ws-client:7");
        assert_ne!(
            reactive_rate_identity(None, false, None, 7),
            reactive_rate_identity(None, false, None, 8)
        );
    }

    #[test]
    fn reactive_subscribe_is_gated_before_registration() {
        let hub = make_test_hub();
        let reg = crate::reactive::ReactiveRegistry::new(Arc::clone(&hub));
        reg.set_fn_ops(Arc::new(GateOnlyFns));
        let anon = pylon_auth::AuthContext::anonymous();
        for name in ["deleteAll", "missing"] {
            handle_reactive_control(
                &reg,
                7,
                &anon,
                "127.0.0.1",
                "reactive-subscribe",
                &serde_json::json!({ "sub_id": name, "fn_name": name }),
            );
        }
        assert_eq!(reg.len(), 0, "refused subscriptions must not register");
        handle_reactive_control(
            &reg,
            7,
            &anon,
            "127.0.0.1",
            "reactive-subscribe",
            &serde_json::json!({ "sub_id": "s1", "fn_name": "feed" }),
        );
        assert_eq!(reg.len(), 1);
    }

    /// Stub RoomBridge for handle_room_control tests.
    ///
    /// Records each (room, user_id) passed to `leave` so the test can
    /// assert which rooms the auto-leave path leaves, and as whom.
    struct StubBridge {
        is_member: bool,
        peers: Vec<serde_json::Value>,
        leave_log: Mutex<Vec<(String, String)>>,
    }

    impl RoomBridge for StubBridge {
        fn members(&self, _room: &str) -> Vec<serde_json::Value> {
            self.peers.clone()
        }
        fn is_in_room(&self, _room: &str, _user_id: &str) -> bool {
            self.is_member
        }
        fn leave(&self, room: &str, user_id: &str) -> bool {
            self.leave_log
                .lock()
                .unwrap()
                .push((room.to_string(), user_id.to_string()));
            self.is_member
        }
    }

    #[test]
    fn room_subscribe_records_membership_when_in_room() {
        // Member of the room → subscribe succeeds, registry records id.
        let hub = make_test_hub();
        let bridge: Arc<dyn RoomBridge> = Arc::new(StubBridge {
            is_member: true,
            peers: vec![],
            leave_log: Mutex::new(Vec::new()),
        });
        let auth_ctx = pylon_auth::AuthContext::user("alice".into());
        let parsed = serde_json::json!({
            "type": "room-subscribe",
            "room": "channel:foo"
        });
        handle_room_control(
            &hub,
            42,
            &auth_ctx,
            "room-subscribe",
            &parsed,
            Some(&bridge),
        );
        assert_eq!(
            hub.room_subscriptions().subscribers("channel:foo"),
            vec![42]
        );
    }

    #[test]
    fn room_subscribe_rejects_non_member() {
        // Non-member → NOT_IN_ROOM, no registry entry recorded.
        let hub = make_test_hub();
        let bridge: Arc<dyn RoomBridge> = Arc::new(StubBridge {
            is_member: false,
            peers: vec![],
            leave_log: Mutex::new(Vec::new()),
        });
        let auth_ctx = pylon_auth::AuthContext::user("bob".into());
        let parsed = serde_json::json!({
            "type": "room-subscribe",
            "room": "channel:foo"
        });
        handle_room_control(&hub, 7, &auth_ctx, "room-subscribe", &parsed, Some(&bridge));
        // No subscription registered — non-members can't passively
        // collect future room-updates.
        assert!(hub
            .room_subscriptions()
            .subscribers("channel:foo")
            .is_empty());
    }

    #[test]
    fn room_subscribe_admin_bypasses_membership_check() {
        // Admin (e.g. server-side dashboard) subscribes to any room
        // without joining — needed for cross-room observability.
        let hub = make_test_hub();
        let bridge: Arc<dyn RoomBridge> = Arc::new(StubBridge {
            // Even with is_member=false, admins go through.
            is_member: false,
            peers: vec![],
            leave_log: Mutex::new(Vec::new()),
        });
        let auth_ctx = pylon_auth::AuthContext::admin();
        let parsed = serde_json::json!({
            "type": "room-subscribe",
            "room": "channel:private"
        });
        handle_room_control(
            &hub,
            99,
            &auth_ctx,
            "room-subscribe",
            &parsed,
            Some(&bridge),
        );
        assert_eq!(
            hub.room_subscriptions().subscribers("channel:private"),
            vec![99]
        );
    }

    #[test]
    fn room_subscribe_rejects_anonymous() {
        // Anonymous WS (no user_id) → can't evaluate membership →
        // treated as NOT_IN_ROOM. Anonymous clients can't peek at any
        // room's future deltas.
        let hub = make_test_hub();
        let bridge: Arc<dyn RoomBridge> = Arc::new(StubBridge {
            is_member: true, // even if bridge would allow, we don't ask
            peers: vec![],
            leave_log: Mutex::new(Vec::new()),
        });
        let auth_ctx = pylon_auth::AuthContext::anonymous();
        let parsed = serde_json::json!({
            "type": "room-subscribe",
            "room": "channel:foo"
        });
        handle_room_control(
            &hub,
            13,
            &auth_ctx,
            "room-subscribe",
            &parsed,
            Some(&bridge),
        );
        assert!(hub
            .room_subscriptions()
            .subscribers("channel:foo")
            .is_empty());
    }

    #[test]
    fn room_unsubscribe_drops_registry_entry() {
        let hub = make_test_hub();
        // Pre-populate.
        hub.room_subscriptions.subscribe(42, "channel:foo", None);
        let bridge: Arc<dyn RoomBridge> = Arc::new(StubBridge {
            is_member: true,
            peers: vec![],
            leave_log: Mutex::new(Vec::new()),
        });
        let auth_ctx = pylon_auth::AuthContext::user("alice".into());
        let parsed = serde_json::json!({
            "type": "room-unsubscribe",
            "room": "channel:foo"
        });
        handle_room_control(
            &hub,
            42,
            &auth_ctx,
            "room-unsubscribe",
            &parsed,
            Some(&bridge),
        );
        assert!(hub
            .room_subscriptions()
            .subscribers("channel:foo")
            .is_empty());
    }

    fn subscribe_as(
        hub: &Arc<WsHub>,
        bridge: &Arc<dyn RoomBridge>,
        client_id: u64,
        auth_ctx: &pylon_auth::AuthContext,
        room: &str,
    ) {
        handle_room_control(
            hub,
            client_id,
            auth_ctx,
            "room-subscribe",
            &serde_json::json!({ "type": "room-subscribe", "room": room }),
            Some(bridge),
        );
    }

    /// Closing one of a user's two connections leaves only the rooms no
    /// other connection of that user subscribed to. Closing the second
    /// connection leaves the shared room.
    #[test]
    fn end_session_leaves_only_rooms_no_other_connection_holds() {
        let hub = make_test_hub();
        let bridge_struct = Arc::new(StubBridge {
            is_member: true,
            peers: vec![],
            leave_log: Mutex::new(Vec::new()),
        });
        let bridge: Arc<dyn RoomBridge> = bridge_struct.clone();
        let alice = pylon_auth::AuthContext::user("alice".into());
        subscribe_as(&hub, &bridge, 1, &alice, "channel:shared");
        subscribe_as(&hub, &bridge, 1, &alice, "channel:tab-1");
        subscribe_as(&hub, &bridge, 2, &alice, "channel:shared");

        end_session(
            &hub,
            1,
            &queued_client(&Shard::new(), 1),
            None,
            Some(&bridge),
        );
        assert_eq!(
            *bridge_struct.leave_log.lock().unwrap(),
            vec![("channel:tab-1".to_string(), "alice".to_string())]
        );

        end_session(
            &hub,
            2,
            &queued_client(&Shard::new(), 2),
            None,
            Some(&bridge),
        );
        assert_eq!(
            bridge_struct.leave_log.lock().unwrap().last(),
            Some(&("channel:shared".to_string(), "alice".to_string()))
        );
        assert_eq!(bridge_struct.leave_log.lock().unwrap().len(), 2);
    }

    #[test]
    fn end_session_without_a_user_leaves_nothing() {
        // An admin context with no user id subscribes; its
        // close must not remove anyone from the room.
        let hub = make_test_hub();
        let bridge_struct = Arc::new(StubBridge {
            is_member: true,
            peers: vec![],
            leave_log: Mutex::new(Vec::new()),
        });
        let bridge: Arc<dyn RoomBridge> = bridge_struct.clone();
        let admin = pylon_auth::AuthContext {
            user_id: None,
            ..pylon_auth::AuthContext::admin()
        };
        subscribe_as(&hub, &bridge, 1, &admin, "channel:a");
        assert_eq!(hub.room_subscriptions().subscribers("channel:a"), vec![1]);
        end_session(
            &hub,
            1,
            &queued_client(&Shard::new(), 1),
            None,
            Some(&bridge),
        );
        assert!(bridge_struct.leave_log.lock().unwrap().is_empty());
        assert!(hub.room_subscriptions().subscribers("channel:a").is_empty());
    }

    #[test]
    fn end_session_without_subscriptions_leaves_nothing() {
        // A connection that never subscribed to a room leaves nothing,
        // even though its user may be in rooms over HTTP.
        let hub = make_test_hub();
        let bridge_struct = Arc::new(StubBridge {
            is_member: true,
            peers: vec![],
            leave_log: Mutex::new(Vec::new()),
        });
        let bridge: Arc<dyn RoomBridge> = bridge_struct.clone();
        end_session(
            &hub,
            7,
            &queued_client(&Shard::new(), 7),
            None,
            Some(&bridge),
        );
        assert!(bridge_struct.leave_log.lock().unwrap().is_empty());
    }

    #[test]
    fn shard_assignment_distributes_evenly() {
        // Verify that sequential IDs spread across all shards.
        let mut counts = vec![0usize; NUM_SHARDS];
        for id in 0..(NUM_SHARDS as u64 * 100) {
            counts[(id as usize) % NUM_SHARDS] += 1;
        }
        // Every shard should get exactly 100 clients.
        for (i, count) in counts.iter().enumerate() {
            assert_eq!(*count, 100, "Shard {i} got {count} clients, expected 100");
        }
    }

    #[test]
    fn json_ping_replies_with_json_pong() {
        use std::net::{TcpListener, TcpStream};
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral loopback");
        let addr = listener.local_addr().unwrap();

        let client_tcp = TcpStream::connect(addr).expect("connect client");
        client_tcp
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let (server_tcp, _) = listener.accept().expect("accept server");
        let server_write = server_tcp.try_clone().expect("clone server write half");

        let hub = make_test_hub();
        let auth = Arc::new(AuthResolver {
            sessions: Arc::new(pylon_auth::SessionStore::new()),
            api_keys: Arc::new(pylon_auth::api_key::ApiKeyStore::new()),
            admin_token: None,
            jwt_secret: None,
            jwt_issuer: None,
            accounts: None,
            enrich: None,
            watched: Arc::default(),
            database: Default::default(),
        });
        let identity = Ok(Identity {
            ctx: AuthContext::user("ping-tester".into()),
            token: None,
            cookie_auth: false,
            explicit_rejected: false,
            cookie_refused: false,
        });

        let server_ws = WebSocket::from_raw_socket(
            Box::new(server_tcp) as Box<dyn WsStream>,
            Role::Server,
            None,
        );
        let slot = hub.admission().admit("127.0.0.1").ok().unwrap();
        let handle = std::thread::spawn(move || {
            run_authenticated_session(
                server_ws,
                hub,
                auth,
                identity,
                None,
                None,
                None,
                None,
                Some(Box::new(server_write) as Box<dyn WsStream>),
                slot,
            );
        });

        let mut client_ws = WebSocket::from_raw_socket(client_tcp, Role::Client, None);
        match client_ws.read().expect("read ready") {
            Message::Text(text) => assert_eq!(text, SYNC_READY_ORDERED_FRAME),
            other => panic!("expected the ready frame, got {other:?}"),
        }
        client_ws
            .send(Message::Text(r#"{"type":"ping"}"#.into()))
            .expect("send ping");
        let reply = client_ws.read().expect("read pong");
        match reply {
            Message::Text(text) => assert_eq!(text, r#"{"type":"pong"}"#),
            other => panic!("expected text pong frame, got {other:?}"),
        }

        let _ = client_ws.send(Message::Close(None));
        handle.join().expect("server thread exited cleanly");
    }

    #[test]
    fn ws_broadcast_change_memoizes_exists_across_clients() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingResolver {
            calls: AtomicUsize,
        }
        impl pylon_policy::PolicyDataResolver for CountingResolver {
            fn entity_exists(
                &self,
                entity: &str,
                conditions: &[(Vec<String>, pylon_policy::ExistsOp, serde_json::Value)],
            ) -> Result<bool, pylon_policy::LookupError> {
                assert_eq!(entity, "Subscription");
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(conditions.iter().any(|(path, op, value)| {
                    *op == pylon_policy::ExistsOp::Eq && path == &["orgId"] && value == "org-1"
                }) && conditions.iter().any(|(path, op, value)| {
                    *op == pylon_policy::ExistsOp::Eq && path == &["status"] && value == "active"
                }))
            }
        }

        let shard = Shard::new();
        let mut receivers = Vec::with_capacity(5);
        for id in 1..=5u64 {
            let stream: Box<dyn WsStream> = Box::new(std::io::Cursor::new(Vec::<u8>::new()));
            let client = shard.add(
                id,
                WebSocket::from_raw_socket(stream, Role::Server, None),
                AuthContext::user(format!("user-{id}")).with_tenant("org-1".into()),
                None,
                Vec::new(),
            );
            take_ready_frame(&client);
            let rx = client.outbound_rx.lock().unwrap().take().unwrap();
            receivers.push(rx);
        }

        let policy = PolicyEngine::from_manifest(&pylon_kernel::AppManifest {
            policies: vec![pylon_kernel::ManifestPolicy {
                name: "sub_active".into(),
                entity: Some("Doc".into()),
                allow_read: Some(
                    "exists(Subscription where orgId == data.orgId and status == \"active\")"
                        .into(),
                ),
                ..Default::default()
            }],
            ..Default::default()
        });
        let resolver = Arc::new(CountingResolver {
            calls: AtomicUsize::new(0),
        });
        policy.set_resolver(resolver.clone());

        let row = serde_json::json!({"id": "doc-1", "orgId": "org-1"});
        let event = ChangeEvent {
            seq: 1,
            entity: "Doc".into(),
            row_id: "doc-1".into(),
            kind: ChangeKind::Insert,
            data: Some(row.clone()),
            prev_data: None,
            timestamp: String::new(),
        };
        let payload: Arc<str> = Arc::from(r#"{"id":"doc-1"}"#);
        shard.broadcast_change(&event, &payload, None, None, &policy);
        for rx in &receivers {
            assert!(matches!(rx.try_recv(), Ok(OutboundMessage::Text(_))));
        }
        assert_eq!(
            resolver.calls.load(Ordering::SeqCst),
            1,
            "identical exists(...) check across 5 WS clients should resolve once"
        );

        let (allowed, denied, ended) =
            shard.filter_binary_recipients(&[1, 2, 3, 4, 5], "Doc", &row, &policy);
        assert_eq!(allowed, vec![1, 2, 3, 4, 5]);
        assert!(denied.is_empty() && ended.is_empty());
        assert_eq!(
            resolver.calls.load(Ordering::SeqCst),
            2,
            "filter_binary_recipients should also resolve identical exists(...) once across 5 clients"
        );
    }

    /// A client whose rule cannot be answered is not told nothing, and not
    /// told that the row is gone: it is ended with 4410, connects again and
    /// pulls.
    #[test]
    fn a_failed_policy_lookup_ends_the_client() {
        let policy = Arc::new(crate::change_audience::tests::unanswered_policy());
        let row = serde_json::json!({ "id": "d1" });
        let payload: Arc<str> = Arc::from("change");
        let delete: Arc<str> = Arc::from("delete");
        for event in crate::change_audience::tests::doc_events(&row) {
            let shard = Shard::new();
            let member = queued_client_as(&shard, 1, AuthContext::user("u-1".into()));
            let admin = queued_client(&shard, 2);
            let rx = |client: &ClientSocket| client.outbound_rx.lock().unwrap().take().unwrap();
            let (member_rx, admin_rx) = (rx(&member), rx(&admin));
            shard.broadcast_change(&event, &payload, Some(&delete), Some(&delete), &policy);
            assert!(member.is_ended() && !admin.is_ended(), "{event:?}");
            assert_eq!(shard.all_clients().len(), 1);
            assert!(matches!(
                member_rx.try_recv(),
                Ok(OutboundMessage::Control(Message::Close(Some(close))))
                    if u16::from(close.code) == RESYNC_REQUIRED_CLOSE
            ));
            assert!(matches!(admin_rx.try_recv(), Ok(OutboundMessage::Text(_))));
        }

        let shard = Shard::new();
        let hinted = queued_client_as(&shard, 1, AuthContext::user("u-1".into()));
        shard.send_text_to_user_if("u-1", &payload, "Doc", |auth| {
            reads_any(&policy, "Doc", auth, std::slice::from_ref(&row))
        });
        assert!(hinted.is_ended() && shard.all_clients().is_empty());

        let manifest = Arc::new(pylon_kernel::AppManifest {
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Doc".into(),
                crdt: true,
                sync: true,
                ..Default::default()
            }],
            ..Default::default()
        });
        let hub = WsHub::new(
            Arc::clone(&policy),
            Arc::clone(&manifest),
            manifest.auth.user.clone(),
        );
        let editor = hub.add_test_client(1, AuthContext::user("u-1".into()));
        let rx = editor.outbound_rx.lock().unwrap().take().unwrap();
        assert!(hub.subscriptions.subscribe(1, "Doc", "d1"));
        hub.broadcast_binary_to_authed(&[1], vec![1], "Doc", "d1", &row, 1, &policy);
        assert!(editor.is_ended() && hub.client(1).is_none());
        assert!(hub.subscriptions.subscribers("Doc", "d1").is_empty());
        while let Ok(frame) = rx.try_recv() {
            assert!(!matches!(frame, OutboundMessage::Text(text) if text.contains("row-revoked")));
        }

        // A subscription that could not be checked.
        let editor = hub.add_test_client(2, AuthContext::user("u-1".into()));
        let fetcher: SnapshotFetcher = Arc::new(move |auth, _, _| {
            Err(policy.check_entity_read("Doc", auth, Some(&serde_json::json!({ "id": "d1" }))))
        });
        handle_crdt_control(
            &hub,
            2,
            &AuthContext::user("u-1".into()),
            "crdt-subscribe",
            &serde_json::json!({ "entity": "Doc", "rowId": "d1" }),
            Some(&fetcher),
        );
        assert!(editor.is_ended() && hub.client(2).is_none());
    }

    #[test]
    fn ws_broadcast_change_enforces_sync_scope_and_synthesizes_delete() {
        let shard = Shard::new();
        let stream: Box<dyn WsStream> = Box::new(std::io::Cursor::new(Vec::<u8>::new()));
        let client = shard.add(
            1,
            WebSocket::from_raw_socket(stream, Role::Server, None),
            AuthContext::user("u-1".into()),
            None,
            Vec::new(),
        );
        take_ready_frame(&client);
        let rx = client.outbound_rx.lock().unwrap().take().unwrap();
        let policy = PolicyEngine::from_manifest(&pylon_kernel::AppManifest {
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Task".into(),
                sync: true,
                sync_scope: Some("data.archived == false".into()),
                ..Default::default()
            }],
            policies: vec![pylon_kernel::ManifestPolicy {
                name: "task-read".into(),
                entity: Some("Task".into()),
                allow_read: Some("true".into()),
                ..Default::default()
            }],
            ..Default::default()
        });

        let payload: Arc<str> = Arc::from(r#"{"kind":"update"}"#);
        let synth_delete: Arc<str> = Arc::from(r#"{"kind":"delete"}"#);

        // 1. Out-of-scope insert is dropped.
        let out_insert = ChangeEvent {
            seq: 1,
            entity: "Task".into(),
            row_id: "t-1".into(),
            kind: ChangeKind::Insert,
            data: Some(serde_json::json!({"id": "t-1", "archived": true})),
            prev_data: None,
            timestamp: String::new(),
        };
        shard.broadcast_change(&out_insert, &payload, None, None, &policy);
        assert!(rx.try_recv().is_err());

        // 2. Update moving row out of sync_scope sends synthesized delete tombstone.
        let leave_scope = ChangeEvent {
            seq: 2,
            entity: "Task".into(),
            row_id: "t-2".into(),
            kind: ChangeKind::Update,
            data: Some(serde_json::json!({"id": "t-2", "archived": true})),
            prev_data: Some(serde_json::json!({"id": "t-2", "archived": false})),
            timestamp: String::new(),
        };
        shard.broadcast_change(&leave_scope, &payload, Some(&synth_delete), None, &policy);
        match rx.try_recv() {
            Ok(OutboundMessage::Text(msg)) => assert_eq!(msg.as_ref(), synth_delete.as_ref()),
            other => panic!("expected synthesized delete tombstone, got {other:?}"),
        }

        // 3. Update staying out of sync_scope is silently dropped.
        let stay_out = ChangeEvent {
            seq: 3,
            entity: "Task".into(),
            row_id: "t-2".into(),
            kind: ChangeKind::Update,
            data: Some(serde_json::json!({"id": "t-2", "archived": true})),
            prev_data: Some(serde_json::json!({"id": "t-2", "archived": true})),
            timestamp: String::new(),
        };
        shard.broadcast_change(&stay_out, &payload, Some(&synth_delete), None, &policy);
        assert!(rx.try_recv().is_err());

        // 4. Delete on an entity with a DB-dependent `exists(...)` syncScope
        //    is NOT suppressed when post-delete `exists` returns false: the
        //    subscriber receives the safe ID-only delete tombstone.
        let dynamic_policy = PolicyEngine::from_manifest(&pylon_kernel::AppManifest {
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Task".into(),
                sync: true,
                sync_scope: Some("exists(Task where id == data.id)".into()),
                ..Default::default()
            }],
            policies: vec![pylon_kernel::ManifestPolicy {
                name: "task-read".into(),
                entity: Some("Task".into()),
                allow_read: Some("true".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        let id_only_delete: Arc<str> = Arc::from(r#"{"kind":"delete","data":null}"#);
        let delete_ev = ChangeEvent {
            seq: 4,
            entity: "Task".into(),
            row_id: "t-3".into(),
            kind: ChangeKind::Delete,
            data: Some(serde_json::json!({"id": "t-3"})),
            prev_data: None,
            timestamp: String::new(),
        };
        shard.broadcast_change(
            &delete_ev,
            &payload,
            None,
            Some(&id_only_delete),
            &dynamic_policy,
        );
        match rx.try_recv() {
            Ok(OutboundMessage::Text(msg)) => assert_eq!(msg.as_ref(), id_only_delete.as_ref()),
            other => panic!("expected ID-only delete tombstone, got {other:?}"),
        }

        // 5. Update on a dynamic `exists(...)` syncScope where both post-row
        //    and pre-row fail against post-update DB state still delivers the
        //    ID-only delete tombstone to read-authorized subscribers.
        let dynamic_update = ChangeEvent {
            seq: 5,
            entity: "Task".into(),
            row_id: "t-3".into(),
            kind: ChangeKind::Update,
            data: Some(serde_json::json!({"id": "t-3", "status": "closed"})),
            prev_data: Some(serde_json::json!({"id": "t-3", "status": "open"})),
            timestamp: String::new(),
        };
        shard.broadcast_change(
            &dynamic_update,
            &payload,
            Some(&synth_delete),
            Some(&id_only_delete),
            &dynamic_policy,
        );
        match rx.try_recv() {
            Ok(OutboundMessage::Text(msg)) => assert_eq!(msg.as_ref(), id_only_delete.as_ref()),
            other => panic!("expected ID-only delete tombstone on dynamic update, got {other:?}"),
        }

        // 6. Update without a pre-row snapshot (`prev_data: None`, e.g. link/unlink)
        //    leaving a static syncScope still delivers the ID-only delete tombstone
        //    to read-authorized subscribers so stale cached rows are evicted.
        let update_no_prev = ChangeEvent {
            seq: 6,
            entity: "Task".into(),
            row_id: "t-4".into(),
            kind: ChangeKind::Update,
            data: Some(serde_json::json!({"id": "t-4", "archived": true})),
            prev_data: None,
            timestamp: String::new(),
        };
        shard.broadcast_change(
            &update_no_prev,
            &payload,
            None,
            Some(&id_only_delete),
            &policy,
        );
        match rx.try_recv() {
            Ok(OutboundMessage::Text(msg)) => assert_eq!(msg.as_ref(), id_only_delete.as_ref()),
            other => panic!(
                "expected ID-only delete tombstone on update without prev_data, got {other:?}"
            ),
        }

        // 7. A Delete whose row was redacted reaches a subscriber whose rule
        //    needs the row, and not one the rule refuses for every row.
        let redacted = ChangeEvent {
            data: None,
            ..delete_ev
        };
        let rule = |allow_read: &str| {
            PolicyEngine::from_manifest(&pylon_kernel::AppManifest {
                entities: vec![pylon_kernel::ManifestEntity {
                    name: "Task".into(),
                    sync: true,
                    ..Default::default()
                }],
                policies: vec![pylon_kernel::ManifestPolicy {
                    name: "task-read".into(),
                    entity: Some("Task".into()),
                    allow_read: Some(allow_read.into()),
                    ..Default::default()
                }],
                ..Default::default()
            })
        };
        let by_row = rule("auth.userId == data.owner");
        shard.broadcast_change(&redacted, &payload, None, None, &by_row);
        assert!(matches!(rx.try_recv(), Ok(OutboundMessage::Text(_))));
        shard.broadcast_change(&redacted, &payload, None, None, &rule("false"));
        assert!(rx.try_recv().is_err());
    }
}
