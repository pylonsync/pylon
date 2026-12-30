//! The core [`Shard`] abstraction.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::holder::{holder_among, Departed, Holder};
use crate::interest::{
    EntityId, EntityPos, InterestArea, InterestConfig, InterestManager, Visibility,
};
use crate::outbound::{OutboundConfig, OutboundQueue};
use crate::replication::{
    entity_positions, DatagramInput, FrameInput, ReplicatedRef, ReplicationConfig, Replicator,
};
use crate::rewind::{clamp_view_tick, LagCompensation, Rewind};
use crate::snapshot::EncodeSnapshot;
use crate::stats::{Phases, ShardStats, StatsRecorder, TickSample};
use crate::subscriber::{Subscriber, SubscriberId};
use crate::ticket::ShardTicket;
use crate::wire::{InputRejection, ShardInput};

// ---------------------------------------------------------------------------
// ShardAuth — auth context passed to authorization hooks
// ---------------------------------------------------------------------------

/// Auth context for shard operations.
///
/// Mirrors the HTTP auth context but shaped for shard-level checks.
/// Implementations of `SimState::authorize_subscribe` and
/// `SimState::authorize_input` use it to decide whether a subscriber
/// can join a match or submit a given input, without a database call.
#[derive(Debug, Clone, Default)]
pub struct ShardAuth {
    pub user_id: Option<String>,
    pub is_admin: bool,
    /// The session's roles, as policies see them.
    pub roles: Vec<String>,
    /// The session's active tenant (organization), if any.
    pub tenant_id: Option<String>,
    /// A shard ticket the client presented, with a verified signature.
    /// The shard has already checked that it names this shard and this
    /// subscriber and has not expired. See [`crate::ticket`].
    pub ticket: Option<ShardTicket>,
}

impl ShardAuth {
    pub fn anonymous() -> Self {
        Self::default()
    }

    /// Admin context: passes the default authorization hooks.
    pub fn admin() -> Self {
        Self {
            is_admin: true,
            ..Self::default()
        }
    }

    pub fn has_role(&self, role: &str) -> bool {
        self.roles.iter().any(|r| r == role)
    }

    /// One app claim from the ticket, by key.
    pub fn claim(&self, key: &str) -> Option<&serde_json::Value> {
        self.ticket.as_ref().and_then(|t| t.claim(key))
    }
}

// ---------------------------------------------------------------------------
// SimState — user-defined game/simulation logic
// ---------------------------------------------------------------------------

/// The time a tick has used, and the time it may use (see
/// [`SimState::tick_time`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TickTime {
    pub used: Duration,
    pub budget: Duration,
}

/// The parts of a tick's time budget that inputs may use: one subscriber's,
/// and all together. The inputs that remain wait for the next tick.
const SUBSCRIBER_INPUT_SHARE: u32 = 10;
const ALL_INPUTS_SHARE: u32 = 2;

/// User-defined simulation state for a shard.
///
/// Implemented once per game type / workload. The [`Shard`] owns an instance
/// of `Self` and drives it through its input queue and tick loop.
///
/// # Contract
///
/// - `apply_input` is called synchronously for every queued input, in order.
///   Implementations must validate inputs — the shard does not.
/// - `tick` is called at `config.tick_rate_hz` with the elapsed duration.
///   It may be called with `dt = 0` on the first tick.
/// - `snapshot` must be cheap — it runs after every tick. Use lazy
///   computation if needed; clone only what clients see.
/// - `snapshot_for` lets each subscriber get a filtered view (area-of-interest,
///   fog-of-war, role-based visibility). Default: same snapshot for everyone.
pub trait SimState: Send + 'static {
    type Input: ShardInput;
    type Snapshot: EncodeSnapshot + Send + Clone + 'static;
    /// Returned by [`Self::apply_input`]. Its `Display` text is the
    /// `message` the client receives in the input-rejection frame, as is.
    type Error: std::fmt::Debug + std::fmt::Display + Send + 'static;

    /// Apply a player/client input.
    ///
    /// Called for each queued input on every tick, in FIFO order.
    /// Returning `Err` logs the error but doesn't halt the simulation.
    fn apply_input(
        &mut self,
        subscriber_id: &SubscriberId,
        input: Self::Input,
        now: Instant,
    ) -> Result<(), Self::Error>;

    /// Advance simulation time by `dt`.
    fn tick(&mut self, dt: Duration);

    /// The time budget of the running tick, for a simulation that has one.
    /// The shard then stops applying inputs before they use the whole tick
    /// (see [`Shard::run_tick`]). Default: none.
    fn tick_time(&self) -> Option<TickTime> {
        None
    }

    /// Produce a broadcast snapshot.
    fn snapshot(&self) -> Self::Snapshot;

    /// Produce a per-subscriber snapshot (for area-of-interest filtering,
    /// fog-of-war, etc.). Default: same snapshot for all.
    fn snapshot_for(&self, _subscriber_id: &SubscriberId) -> Self::Snapshot {
        self.snapshot()
    }

    /// Return true when the shard should shut down (e.g. match ended).
    /// Called after every tick. Default: never ends.
    fn is_finished(&self) -> bool {
        false
    }

    /// A message another shard (or a server function) sent this one (see
    /// [`Shard::push_message`]). Called at the start of the tick after it
    /// arrived, before that tick's inputs. Default: ignored.
    fn on_message(&mut self, _message: &ShardMessage) {}

    /// The result of a server function the shard called (see
    /// [`Shard::push_call_result`]). Called at the start of the tick after it
    /// arrived, before that tick's messages and inputs. Default: ignored.
    fn on_call_result(&mut self, _result: &CallResult) {}

    /// Authorize a subscriber joining this shard. Return `Err(reason)` to reject.
    ///
    /// Default: allow an admin; allow a caller with a ticket (the shard has
    /// already checked it names this shard and this subscriber id); else
    /// require that `auth.user_id` matches the requested `subscriber_id`, so
    /// Alice cannot subscribe as Bob. Apps that want looser coupling (e.g.
    /// spectator mode) or that require a ticket override this hook.
    fn authorize_subscribe(
        &self,
        subscriber_id: &SubscriberId,
        auth: &ShardAuth,
    ) -> Result<(), String> {
        if auth.is_admin || auth.ticket.is_some() {
            return Ok(());
        }
        match &auth.user_id {
            Some(uid) if uid == subscriber_id.as_str() => Ok(()),
            Some(_) => Err(format!(
                "subscriber id \"{}\" does not match authenticated user",
                subscriber_id.as_str()
            )),
            None => Err("authenticated user required".into()),
        }
    }

    /// Authorize an input before it enters the queue. Return `Err(reason)` to reject.
    ///
    /// Default: allow all. Override to enforce "subscriber may only move
    /// their own unit", cheat detection, etc.
    fn authorize_input(
        &self,
        _subscriber_id: &SubscriberId,
        _auth: &ShardAuth,
        _input: &Self::Input,
    ) -> Result<(), String> {
        Ok(())
    }

    // -- Interest management (optional; see crate::interest) ---------------

    /// Return a config to have the shard compute, each tick, which entities
    /// each subscriber sees, and build snapshots with
    /// [`SimState::snapshot_visible`] instead of `snapshot_for`.
    /// Default: off.
    fn interest_config(&self) -> Option<InterestConfig> {
        None
    }

    /// This tick's entity positions. Called once per tick when interest
    /// management is on.
    fn entities(&self, _out: &mut Vec<EntityPos>) {}

    /// Where a subscriber looks from, usually the entity it controls.
    /// `None` sees no entities.
    fn interest_area(&self, _subscriber_id: &SubscriberId) -> Option<InterestArea> {
        None
    }

    /// Hide an entity in range from a subscriber (stealth, fog of war).
    /// Default: every entity in range is visible.
    fn can_see(&self, _subscriber_id: &SubscriberId, _entity: EntityId) -> bool {
        true
    }

    /// Remove the ids in `ids` a subscriber must not see. Default: keep
    /// the ids `can_see` admits. Override it to filter in one pass (a
    /// WebAssembly shard does, to make one call per subscriber).
    fn filter_visible(&self, subscriber_id: &SubscriberId, ids: &mut Vec<EntityId>) {
        ids.retain(|id| self.can_see(subscriber_id, *id));
    }

    /// The snapshot for a subscriber, given its view. Default:
    /// `snapshot_for`.
    fn snapshot_visible(&self, subscriber_id: &SubscriberId, _view: &Visibility) -> Self::Snapshot {
        self.snapshot_for(subscriber_id)
    }

    /// Return true when `snapshot_visible` depends only on `view.visible`
    /// (not on the subscriber id, `entered`, or `left`). Subscribers that
    /// see the same entities then share one snapshot and one encoding.
    fn shares_visible_snapshots(&self) -> bool {
        false
    }

    // -- Entity replication (optional; see crate::replication) ---------------

    /// Return the entity store to send subscribers replication frames
    /// (spawn, update, despawn) instead of snapshots. With an interest
    /// config, each subscriber's view comes from the store's positions and
    /// `interest_area`; without one, every entity is in view. Either way
    /// `can_see` / `filter_visible` hides entities. `entities`,
    /// `snapshot_visible`, and `snapshot_for` are not used.
    fn replicated(&self) -> Option<ReplicatedRef<'_>> {
        None
    }

    /// Settings for the replication frames. Called once per tick while
    /// `replicated` returns a store.
    fn replication_config(&self) -> ReplicationConfig {
        ReplicationConfig::default()
    }

    /// Lag compensation (see [`crate::rewind`]): keep what each subscriber
    /// was sent, and give [`apply_input_at`](Self::apply_input_at) a view of
    /// what it drew. Called once per tick while `replicated` returns a
    /// store. Default: off.
    fn lag_compensation(&self) -> Option<LagCompensation> {
        None
    }

    /// [`apply_input`](Self::apply_input), with what the subscriber drew when
    /// it acted. `view` is set when lag compensation is on and the input
    /// carried a view tick: check an aimed action against
    /// [`Rewind::position_at`] or [`Rewind::entities_near`]. Default: calls
    /// `apply_input`.
    fn apply_input_at(
        &mut self,
        subscriber_id: &SubscriberId,
        input: Self::Input,
        now: Instant,
        view: Option<&Rewind>,
    ) -> Result<(), Self::Error> {
        let _ = view;
        self.apply_input(subscriber_id, input, now)
    }
}

// ---------------------------------------------------------------------------
// ShardConfig
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ShardConfig {
    /// Tick rate in Hz. `0` means event-driven (ticks only when inputs arrive).
    pub tick_rate_hz: u32,
    /// Pass `SimState::tick` a constant `dt` of `1 / tick_rate_hz` instead
    /// of the measured time since the last tick, so cooldowns and
    /// damage-over-time do not drift with server load and a replay
    /// reproduces the run. Ignored when `tick_rate_hz` is 0.
    pub fixed_timestep: bool,
    /// When the tick loop falls behind, run at most this many extra ticks
    /// back to back to catch up; further missed ticks are skipped and
    /// counted in [`Shard::overrun_ticks`].
    pub max_catch_up_ticks: u32,
    /// Max subscribers permitted. 0 = unlimited.
    pub max_subscribers: usize,
    /// Shut down the shard after this many consecutive empty ticks
    /// (no inputs, no subscribers). 0 = never.
    pub idle_ticks_before_shutdown: u32,
    /// Drop inputs if the shard's whole queue exceeds this. The last guard
    /// behind the per-subscriber limits below. 0 = unlimited (careful).
    pub max_input_queue: usize,
    /// Inputs one subscriber may have queued. Further inputs from that
    /// subscriber are dropped until the tick drains some. 0 = unlimited.
    pub max_queued_inputs_per_subscriber: usize,
    /// Inputs applied per subscriber per tick. The rest wait for the next
    /// tick, in order. 0 = unlimited.
    pub max_inputs_per_subscriber_per_tick: usize,
    /// Sustained inputs per second per subscriber (token bucket refill
    /// rate). 0 = unlimited.
    pub input_rate_per_subscriber: f64,
    /// Token bucket size: inputs a subscriber may send in a burst above the
    /// sustained rate.
    pub input_burst_per_subscriber: f64,
    /// Frames each queued subscriber's outbound queue holds before snapshots
    /// are dropped for newer ones.
    pub outbound_queue_frames: usize,
    /// Disconnect a subscriber whose outbound queue filled and whose writer
    /// then took no frame for this long.
    pub slow_subscriber_timeout: Duration,
    /// Snapshot format used on the wire.
    pub snapshot_format: crate::snapshot::SnapshotFormat,
}

impl Default for ShardConfig {
    fn default() -> Self {
        Self {
            tick_rate_hz: 20,
            fixed_timestep: true,
            max_catch_up_ticks: 5,
            max_subscribers: 256,
            idle_ticks_before_shutdown: 60 * 30, // 30s at 20Hz
            max_input_queue: 10_000,
            max_queued_inputs_per_subscriber: 256,
            max_inputs_per_subscriber_per_tick: 32,
            input_rate_per_subscriber: 120.0,
            input_burst_per_subscriber: 240.0,
            outbound_queue_frames: 64,
            slow_subscriber_timeout: Duration::from_secs(10),
            snapshot_format: crate::snapshot::SnapshotFormat::Json,
        }
    }
}

impl ShardConfig {
    /// The outbound queue settings for one subscriber.
    pub fn outbound(&self) -> OutboundConfig {
        OutboundConfig {
            max_frames: self.outbound_queue_frames,
            disconnect_after: self.slow_subscriber_timeout,
        }
    }
}

// ---------------------------------------------------------------------------
// ShardError
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum ShardError {
    Full,
    InputQueueFull,
    /// This subscriber is over its own input limits. Other subscribers are
    /// not affected.
    InputRateLimited,
    Stopped,
    SubscriberNotFound,
    Unauthorized(String),
    /// The subscriber is moving to another shard; its inputs go there.
    Transferring,
    Other(String),
}

impl std::fmt::Display for ShardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Full => write!(f, "shard is at max subscribers"),
            Self::InputQueueFull => write!(f, "shard input queue is full"),
            Self::InputRateLimited => write!(f, "too many inputs from this subscriber"),
            Self::Stopped => write!(f, "shard is stopped"),
            Self::SubscriberNotFound => write!(f, "subscriber not found"),
            Self::Unauthorized(reason) => write!(f, "unauthorized: {reason}"),
            Self::Transferring => write!(f, "the subscriber is moving to another shard"),
            Self::Other(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for ShardError {}

// ---------------------------------------------------------------------------
// Messages between shards
// ---------------------------------------------------------------------------

/// A message from another shard or a server function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardMessage {
    /// The sending shard's id, or `""` for a server function.
    pub from: String,
    /// The app's name for the message.
    pub topic: String,
    pub data: Arc<[u8]>,
}

/// The result of a server function a shard called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallResult {
    /// The key the shard gave the call.
    pub key: String,
    /// True when the function returned; `data` is then its JSON value.
    /// False when it failed; `data` is then an error text.
    pub ok: bool,
    pub data: Arc<[u8]>,
}

/// Call results a shard holds for its next ticks. Past this, a result is
/// dropped, and the shard sends its call again (a mutation's key returns
/// the same result).
pub const MAX_QUEUED_CALL_RESULTS: usize = 1024;

/// Messages a shard holds for its next ticks. Past this, new ones are
/// dropped (delivery is at most once).
pub const MAX_QUEUED_MESSAGES: usize = 1024;
/// Messages applied in one tick; the rest wait for the next ones, so a
/// flood of messages cannot push a tick past its time budget.
pub const MAX_MESSAGES_PER_TICK: usize = 64;

// ---------------------------------------------------------------------------
// Pending input — bundles the input with its originator
// ---------------------------------------------------------------------------

struct PendingInput<I> {
    subscriber_id: SubscriberId,
    /// The subscriber id's connection generation when the input was
    /// queued. Its ack is recorded only while the generation is current, so
    /// a reconnect never inherits an ack for an input the old connection
    /// sent.
    generation: u64,
    input: I,
    /// The client's sequence number, echoed back as the subscriber's ack
    /// (see [`crate::wire`]).
    seq: Option<u64>,
    /// The tick the client was drawing when it sent the input, unclamped.
    view_tick: Option<f64>,
    received_at: Instant,
}

/// Per-subscriber input accounting.
struct SubscriberInputs {
    /// Inputs this subscriber has in the queue.
    queued: usize,
    /// Token bucket for `input_rate_per_subscriber`.
    tokens: f64,
    last_refill: Instant,
    /// Inputs dropped since the last log line for this subscriber.
    dropped_since_log: u64,
    last_log: Option<Instant>,
}

impl SubscriberInputs {
    fn new(config: &ShardConfig, now: Instant) -> Self {
        Self {
            queued: 0,
            tokens: config.input_burst_per_subscriber.max(1.0),
            last_refill: now,
            dropped_since_log: 0,
            last_log: None,
        }
    }
}

type InputRecorder<I> = Box<dyn Fn(u64, &SubscriberId, &I) + Send + Sync>;

/// The part of a tick's time budget that its inputs have used.
#[derive(Default)]
struct InputTime {
    all: Duration,
    by_subscriber: HashMap<SubscriberId, Duration>,
    budget: Option<Duration>,
}

impl InputTime {
    /// Whether an input of `subscriber` waits for the next tick. The
    /// server's inputs (the empty id) have no share of their own.
    fn is_used_up(&self, subscriber: &SubscriberId) -> bool {
        let Some(budget) = self.budget else {
            return false;
        };
        self.all >= budget / ALL_INPUTS_SHARE
            || (!subscriber.as_str().is_empty()
                && self
                    .by_subscriber
                    .get(subscriber)
                    .is_some_and(|used| *used >= budget / SUBSCRIBER_INPUT_SHARE))
    }

    fn count(&mut self, subscriber: SubscriberId, used_before: Duration, time: TickTime) {
        let used = time.used.saturating_sub(used_before);
        self.budget = Some(time.budget);
        self.all += used;
        *self.by_subscriber.entry(subscriber).or_default() += used;
    }
}

/// Log dropped inputs for one subscriber at most this often.
const DROP_LOG_INTERVAL: Duration = Duration::from_secs(5);

/// The shard's input queue plus the per-subscriber accounting, under one
/// lock so the counts always match the queue.
struct InputQueue<I> {
    queue: VecDeque<PendingInput<I>>,
    per_subscriber: HashMap<SubscriberId, SubscriberInputs>,
}

// ---------------------------------------------------------------------------
// Shard
// ---------------------------------------------------------------------------

/// A subscriber's recent move to another shard (see `Shard::hand_off`).
struct Moved {
    notice: crate::wire::TransferNotice,
    /// Whose connections get the notice.
    holder: Option<Holder>,
    /// When the notice stops being repeated.
    until: Instant,
    /// When the move happened, in seconds since the Unix epoch.
    at: u64,
}

/// An isolated, authoritative simulation driven by a tick loop.
///
/// Each shard has its own lock, state, inputs, and subscribers. Shards
/// run independently — there is no shared state between them.
pub struct Shard<S: SimState> {
    id: String,
    config: ShardConfig,
    state: Mutex<S>,
    inputs: Mutex<InputQueue<S::Input>>,
    subscribers: Mutex<Vec<Arc<Subscriber<S::Snapshot>>>>,
    /// Who held each id whose last connection ended recently.
    departed: Mutex<Departed>,
    /// Messages for the next tick (see [`Shard::push_message`]).
    messages: Mutex<VecDeque<ShardMessage>>,
    /// Call results for the next tick (see [`Shard::push_call_result`]).
    call_results: Mutex<VecDeque<CallResult>>,
    /// Subscribers being moved to another shard: their inputs are refused.
    transferring: Mutex<std::collections::HashSet<SubscriberId>>,
    /// Subscribers moved to another shard recently, with the notice and when
    /// it stops being repeated. A connection that was down during the move
    /// gets the notice when it comes back.
    moved: Mutex<HashMap<SubscriberId, Moved>>,
    running: AtomicBool,
    /// Set by [`Shard::pause`]: no tick runs, and connections stay open.
    paused: AtomicBool,
    /// Test hook: told when a tick is about to take the state lock.
    #[cfg(test)]
    tick_at_state_lock: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    /// Test hook: told when [`Shard::wait_for_tick`] finds a tick running.
    #[cfg(test)]
    pub(crate) waits_on_tick: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    /// Monotonically increasing tick number. Used for reconciliation and
    /// lockstep protocols.
    tick_no: Mutex<u64>,
    /// Monotonic input sequence counter (global per shard).
    input_seq: Mutex<u64>,
    /// Per subscriber, the highest `client_seq` processed so far (applied
    /// or rejected by `apply_input`). Sent in each snapshot frame.
    acks: Mutex<HashMap<SubscriberId, u64>>,
    created_at: Instant,
    last_input_at: Mutex<Instant>,
    last_tick_at: Mutex<Option<Instant>>,
    /// Count of consecutive idle ticks (no inputs, no subscribers).
    idle_ticks: Mutex<u32>,
    /// Optional hook: user callback invoked after each tick, while the
    /// state lock is held. See [`Shard::set_on_tick`].
    on_tick: Mutex<Option<Box<dyn Fn(&S, u64) + Send + Sync>>>,
    /// Optional hook: called with every input just before it is applied,
    /// with its tick number. See [`crate::ReplayLog::attach`].
    input_recorder: Mutex<Option<InputRecorder<S::Input>>>,
    /// Ticks the tick loop skipped because it fell too far behind.
    overrun_ticks: std::sync::atomic::AtomicU64,
    /// Interest management state, when the sim turns it on. Only the tick
    /// (under the state lock) touches it.
    interest: Mutex<Option<InterestManager<u64>>>,
    entity_scratch: Mutex<Vec<EntityPos>>,
    /// Per-subscription replication baselines. Only the tick touches it.
    replicator: Mutex<Replicator>,
    /// Per subscriber id with a live connection: its connection
    /// generation, new each time the id goes from no connection to one.
    /// Lock order: inputs, subscribers, generations, acks.
    generations: Mutex<HashMap<SubscriberId, u64>>,
    next_generation: std::sync::atomic::AtomicU64,
    /// Per-tick numbers for operators. A leaf lock: nothing else is taken
    /// while it is held.
    stats: Mutex<StatsRecorder>,
}

/// One subscriber's snapshot this tick: its own, or one shared with every
/// subscriber that sees the same entities.
enum TickSnapshot<T> {
    Own(T),
    Shared(usize),
    /// An entity replication frame, built for this subscription (empty for
    /// a datagram subscription with nothing on its stream this tick), for a
    /// delta the dropped-frame count its baseline assumed, and the
    /// subscription's datagrams.
    Replication(Arc<[u8]>, Option<u64>, Vec<Arc<[u8]>>),
}

impl<S: SimState> Shard<S> {
    /// Create a new shard with an initial simulation state.
    pub fn new(id: impl Into<String>, initial: S, config: ShardConfig) -> Arc<Self> {
        let now = Instant::now();
        Arc::new(Self {
            id: id.into(),
            config,
            state: Mutex::new(initial),
            inputs: Mutex::new(InputQueue {
                queue: VecDeque::new(),
                per_subscriber: HashMap::new(),
            }),
            subscribers: Mutex::new(Vec::new()),
            departed: Mutex::new(Departed::default()),
            transferring: Mutex::new(std::collections::HashSet::new()),
            messages: Mutex::new(VecDeque::new()),
            call_results: Mutex::new(VecDeque::new()),
            moved: Mutex::new(HashMap::new()),
            running: AtomicBool::new(true),
            paused: AtomicBool::new(false),
            #[cfg(test)]
            tick_at_state_lock: Mutex::new(None),
            #[cfg(test)]
            waits_on_tick: Mutex::new(None),
            tick_no: Mutex::new(0),
            input_seq: Mutex::new(0),
            acks: Mutex::new(HashMap::new()),
            created_at: now,
            last_input_at: Mutex::new(now),
            last_tick_at: Mutex::new(None),
            idle_ticks: Mutex::new(0),
            on_tick: Mutex::new(None),
            input_recorder: Mutex::new(None),
            overrun_ticks: std::sync::atomic::AtomicU64::new(0),
            interest: Mutex::new(None),
            entity_scratch: Mutex::new(Vec::new()),
            replicator: Mutex::new(Replicator::new()),
            generations: Mutex::new(HashMap::new()),
            next_generation: std::sync::atomic::AtomicU64::new(1),
            stats: Mutex::new(StatsRecorder::new()),
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn config(&self) -> &ShardConfig {
        &self.config
    }

    /// Register a callback that runs after every tick with the state and the
    /// tick number.
    ///
    /// It runs on the tick thread while the state lock is held, so it must
    /// not do I/O or anything else that can wait: the whole shard stops for
    /// as long as it runs. To save state, use
    /// [`crate::persist_every_ticks`], which copies the state here and
    /// writes it from a separate thread.
    pub fn set_on_tick(&self, callback: impl Fn(&S, u64) + Send + Sync + 'static) {
        *self.on_tick.lock().unwrap() = Some(Box::new(callback));
    }

    /// Call `record` with each input, its subscriber, and the tick it is
    /// applied on, just before it is applied. Runs under the state lock, so
    /// it must only copy the input. [`crate::ReplayLog::attach`] uses it.
    pub fn set_input_recorder(
        &self,
        record: impl Fn(u64, &SubscriberId, &S::Input) + Send + Sync + 'static,
    ) {
        *self.input_recorder.lock().unwrap() = Some(Box::new(record));
    }

    /// Ticks skipped so far because the tick loop fell more than
    /// `max_catch_up_ticks` behind.
    pub fn overrun_ticks(&self) -> u64 {
        self.overrun_ticks.load(Ordering::Relaxed)
    }

    pub(crate) fn record_overrun(&self, skipped: u64, lag: crate::tick::Lag) {
        let total = self.overrun_ticks.fetch_add(skipped, Ordering::Relaxed) + skipped;
        tracing::warn!(
            "[realtime] shard {} fell behind and skipped {skipped} tick(s) ({total} so far): \
             the loop woke {} ms late and the tick took {} ms",
            self.id,
            lag.woke_late.as_millis(),
            lag.tick_took.as_millis()
        );
    }

    #[cfg(test)]
    pub(crate) fn state_for_test(&self) -> std::sync::MutexGuard<'_, S> {
        self.state.lock().unwrap()
    }

    /// The `dt` passed to `SimState::tick` under `fixed_timestep`.
    pub fn fixed_dt(&self) -> Option<Duration> {
        (self.config.fixed_timestep && self.config.tick_rate_hz > 0)
            .then(|| Duration::from_nanos(1_000_000_000 / self.config.tick_rate_hz as u64))
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// Stop the shard: no more ticks, and every subscriber's queue closes so
    /// its transport disconnects and drops the shard. A tick already running
    /// finishes; see [`Shard::stop_and_wait`].
    pub fn stop(&self) {
        self.end();
    }

    /// [`Shard::stop`], then wait until a tick that was running has left the
    /// state. After this returns the state never changes again, so a save
    /// taken now is the last one.
    /// Stop ticking and wait for a tick in progress, with every connection
    /// left open: the state holds still (for a final save before the shard
    /// moves to another machine), and inputs still queue. Ends only with a
    /// stop.
    pub fn pause(&self) {
        self.paused.store(true, Ordering::Release);
        drop(self.state.lock().unwrap());
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    /// Wait for a tick in progress, with its `on_tick` hook, to finish.
    pub fn wait_for_tick(&self) {
        #[cfg(test)]
        {
            let busy = matches!(
                self.state.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            );
            if busy {
                if let Some(tx) = self.waits_on_tick.lock().unwrap().as_ref() {
                    let _ = tx.send(());
                }
            }
        }
        drop(self.state.lock().unwrap());
    }

    pub fn stop_and_wait(&self) {
        self.end();
        drop(self.state.lock().unwrap());
    }

    fn end(&self) {
        // Flip `running` under the subscriber lock: `add_subscriber` checks
        // it under the same lock, so no subscription is added after the
        // queues below are collected. Close them after releasing the lock
        // (a queue's notifier wakes a transport).
        let queues: Vec<Arc<OutboundQueue>> = {
            let subs = self.subscribers.lock().unwrap();
            self.running.store(false, Ordering::Release);
            subs.iter().filter_map(|s| s.queue().cloned()).collect()
        };
        for q in queues {
            q.close();
        }
    }

    /// After a hook refused, stop the shard if the state reports it is
    /// finished (a WebAssembly module that trapped in the hook reports so),
    /// instead of waiting for a tick that an idle event-driven shard may
    /// never run.
    fn end_if_finished(&self, state: &S) -> bool {
        state.is_finished()
    }

    pub fn created_at(&self) -> Instant {
        self.created_at
    }

    pub fn tick_number(&self) -> u64 {
        *self.tick_no.lock().unwrap()
    }

    /// Read a snapshot of the current state. Useful for tests and admin UIs.
    /// In hot paths, prefer pushing a snapshot through the broadcast/subscriber
    /// channel rather than calling this on every read.
    pub fn snapshot(&self) -> S::Snapshot {
        self.state.lock().unwrap().snapshot()
    }

    /// Run `f` with the simulation state. Holds the state lock, so a tick
    /// waits until `f` returns.
    pub fn with_state<R>(&self, f: impl FnOnce(&S) -> R) -> R {
        f(&self.state.lock().unwrap())
    }

    pub fn subscriber_count(&self) -> usize {
        self.subscribers.lock().unwrap().len()
    }

    /// The highest `client_seq` processed for a subscriber (0 = none).
    pub fn ack(&self, id: &SubscriberId) -> u64 {
        self.acks.lock().unwrap().get(id).copied().unwrap_or(0)
    }

    /// True when a tick has something to apply: inputs, messages, or call
    /// results. An event-driven shard ticks only then.
    pub fn has_pending_work(&self) -> bool {
        self.input_queue_len() > 0
            || !self.messages.lock().unwrap().is_empty()
            || !self.call_results.lock().unwrap().is_empty()
    }

    pub fn input_queue_len(&self) -> usize {
        self.inputs.lock().unwrap().queue.len()
    }

    /// Tick timings, bytes sent, and drops (see [`crate::stats`]).
    pub fn stats(&self) -> ShardStats {
        // Copy under the lock; sort outside it, off the tick's path.
        let recorder = self.stats.lock().unwrap().clone();
        let mut stats = recorder.snapshot();
        stats.overruns = self.overrun_ticks();
        stats.subscribers = self.subscriber_count();
        stats.input_queue = self.input_queue_len();
        stats
    }

    /// Each subscriber id with its number of live connections, sorted.
    pub fn subscriber_ids(&self) -> Vec<(SubscriberId, usize)> {
        let mut counts: HashMap<SubscriberId, usize> = HashMap::new();
        for sub in self.subscribers.lock().unwrap().iter() {
            *counts.entry(sub.id().clone()).or_default() += 1;
        }
        let mut out: Vec<(SubscriberId, usize)> = counts.into_iter().collect();
        out.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
        out
    }

    // -----------------------------------------------------------------------
    // Subscribers
    // -----------------------------------------------------------------------

    /// Unauthenticated subscribe. **Do not expose this over the network.**
    ///
    /// This adds a subscriber with no `authorize_subscribe` hook call — every
    /// transport that accepts connections from clients should use
    /// [`add_subscriber_authorized`] instead. The non-authorized variant
    /// exists for tests, in-process fan-in, and trusted server-side code.
    ///
    /// If a future transport grows up that doesn't use the authorized path
    /// by accident, this becomes an auth bypass on shard state.
    #[doc(hidden)]
    pub fn add_subscriber(&self, sub: Subscriber<S::Snapshot>) -> Result<(), ShardError> {
        if sub.id().as_str().is_empty() {
            return Err(ShardError::Unauthorized(
                "the empty subscriber id is the server's".into(),
            ));
        }
        let mut subs = self.subscribers.lock().unwrap();
        // Under the lock `end` flips `running` in; see there.
        if !self.is_running() {
            return Err(ShardError::Stopped);
        }
        if self.config.max_subscribers > 0 && subs.len() >= self.config.max_subscribers {
            return Err(ShardError::Full);
        }
        if !subs.iter().any(|s| s.id() == sub.id()) {
            // The id's first live connection: a new generation, and no ack
            // carried over from an earlier connection.
            let generation = self.next_generation.fetch_add(1, Ordering::Relaxed);
            self.generations
                .lock()
                .unwrap()
                .insert(sub.id().clone(), generation);
            self.acks.lock().unwrap().remove(sub.id());
        }
        subs.push(Arc::new(sub));
        Ok(())
    }

    /// Add a subscriber after running the user's authorization hook.
    ///
    /// A ticket in `auth` must name this shard and this subscriber id and
    /// must not have expired; otherwise the subscribe fails before the hook
    /// runs.
    pub fn add_subscriber_authorized(
        &self,
        mut sub: Subscriber<S::Snapshot>,
        auth: &ShardAuth,
    ) -> Result<(), ShardError> {
        self.authorize_only(sub.id(), auth)?;
        sub.set_auth(auth.clone());
        self.add_subscriber(sub)
    }

    /// A ticket admits one subscriber id to one shard, until it expires.
    fn check_ticket(
        &self,
        ticket: &crate::ShardTicket,
        id: &SubscriberId,
    ) -> Result<(), ShardError> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if ticket.shard != self.id {
            return Err(ShardError::Unauthorized(format!(
                "ticket is for shard \"{}\"",
                ticket.shard
            )));
        }
        if ticket.sid != id.as_str() {
            return Err(ShardError::Unauthorized(format!(
                "ticket is for subscriber \"{}\"",
                ticket.sid
            )));
        }
        if ticket.is_expired(now) {
            return Err(ShardError::Unauthorized("ticket has expired".into()));
        }
        Ok(())
    }

    /// Whether a request that names subscriber `id` may act as it. A
    /// connection is authorized once, when it subscribes; a request on its
    /// own (the HTTP input route) proves who sends it each time:
    ///
    /// - an admin,
    /// - a ticket for this shard and `id`, or
    /// - the user the connection belongs to: their user id is `id`, or they
    ///   opened it. A subscriber that joined with a ticket needs the ticket,
    ///   because `authorize_input` can depend on its claims.
    pub fn authorize_sender(&self, id: &SubscriberId, auth: &ShardAuth) -> Result<(), ShardError> {
        if let Some(ticket) = &auth.ticket {
            return self.check_ticket(ticket, id);
        }
        if auth.is_admin {
            return Ok(());
        }
        let joined = self.connected_auths(id);
        if joined.iter().any(|joined| joined.ticket.is_some()) {
            return Err(ShardError::Unauthorized(
                "this subscriber joined with a ticket; send the ticket with the input".into(),
            ));
        }
        let own = auth.user_id.as_deref().is_some_and(|user| {
            user == id.as_str() || joined.iter().any(|j| j.user_id.as_deref() == Some(user))
        });
        if own {
            Ok(())
        } else {
            Err(ShardError::Unauthorized(
                "you can send inputs only as your own subscriber".into(),
            ))
        }
    }

    /// The checks of [`Shard::add_subscriber_authorized`], without adding.
    fn authorize_only(&self, id: &SubscriberId, auth: &ShardAuth) -> Result<(), ShardError> {
        if id.as_str().is_empty() {
            return Err(ShardError::Unauthorized(
                "the empty subscriber id is the server's".into(),
            ));
        }
        if let Some(ticket) = &auth.ticket {
            self.check_ticket(ticket, id)?;
        }
        {
            let state = self.state.lock().unwrap();
            if let Err(reason) = state.authorize_subscribe(id, auth) {
                let finished = self.end_if_finished(&state);
                drop(state);
                if finished {
                    self.end();
                }
                return Err(ShardError::Unauthorized(reason));
            }
        }
        Ok(())
    }

    /// The auth of each connection of `id`, oldest first.
    fn connected_auths(&self, id: &SubscriberId) -> Vec<ShardAuth> {
        self.subscribers
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.id() == id)
            .filter_map(|s| s.auth().cloned())
            .collect()
    }

    /// The auth that holds subscriber `id`, among its connections and the
    /// remembered holder of the ones that ended (see [`crate::holder`]). The
    /// player keeps the id while its connection is down, also when another
    /// caller is connected under it. Between equal claims a connection wins.
    pub fn subscriber_auth(&self, id: &SubscriberId) -> Option<ShardAuth> {
        // Connections first: one that ends in between is then in `departed`.
        let connected = self.connected_auths(id);
        let departed = self.departed.lock().unwrap().get(id).cloned();
        holder_among(id, departed.iter().chain(connected.iter())).cloned()
    }

    /// Start moving subscriber `id` to another shard: its queued inputs are
    /// dropped and new ones refused until [`Shard::hand_off`] or
    /// [`Shard::cancel_hand_off`].
    pub fn begin_hand_off(&self, id: &SubscriberId) {
        let mut inputs = self.inputs.lock().unwrap();
        self.transferring.lock().unwrap().insert(id.clone());
        inputs.queue.retain(|p| &p.subscriber_id != id);
        if let Some(entry) = inputs.per_subscriber.get_mut(id) {
            entry.queued = 0;
        }
    }

    /// Repeat `notice` to connections of `holder` that subscribe as `id`
    /// within `remember` with a ticket issued before `at` (seconds since the
    /// Unix epoch), or with none: they missed the move. A ticket issued after
    /// it is a new join and subscribes as usual, and so does another caller.
    pub fn remember_move(
        &self,
        id: &SubscriberId,
        holder: Option<&Holder>,
        notice: &crate::wire::TransferNotice,
        remember: Duration,
        at: u64,
    ) {
        let now = Instant::now();
        let mut moved = self.moved.lock().unwrap();
        moved.retain(|_, m| m.until > now);
        moved.insert(
            id.clone(),
            Moved {
                notice: notice.clone(),
                holder: holder.cloned(),
                until: now + remember,
                at,
            },
        );
    }

    /// Queue `message` for the next tick. False (and dropped) when the shard
    /// is stopped or already holds [`MAX_QUEUED_MESSAGES`].
    pub fn push_message(&self, message: ShardMessage) -> bool {
        if !self.is_running() {
            return false;
        }
        let mut queue = self.messages.lock().unwrap();
        if queue.len() >= MAX_QUEUED_MESSAGES {
            return false;
        }
        queue.push_back(message);
        true
    }

    /// Queue a call's result for the next tick. False (and dropped) when the
    /// shard is stopped or already holds [`MAX_QUEUED_CALL_RESULTS`]; the
    /// shard then sends the call again and gets the same result.
    pub fn push_call_result(&self, result: CallResult) -> bool {
        if !self.is_running() {
            return false;
        }
        let mut queue = self.call_results.lock().unwrap();
        if queue.len() >= MAX_QUEUED_CALL_RESULTS {
            return false;
        }
        queue.push_back(result);
        true
    }

    /// Subscriber `id` came (back) into this shard: stop repeating an
    /// earlier move to its new connections.
    pub fn forget_move(&self, id: &SubscriberId) {
        self.moved.lock().unwrap().remove(id);
    }

    /// The move did not happen: subscriber `id`'s inputs are accepted again.
    pub fn cancel_hand_off(&self, id: &SubscriberId) {
        self.transferring.lock().unwrap().remove(id);
    }

    /// Subscriber `id` moved to another shard: send each connection of
    /// `holder` (see [`Holder::admits`]) `notice` as its last frame, then
    /// remove the subscriber. Connections of other callers close with no
    /// notice. One of `holder` that subscribes as `id` within `remember` gets
    /// `notice` too. True when it was connected.
    pub fn hand_off(
        &self,
        id: &SubscriberId,
        holder: Option<&Holder>,
        notice: &crate::wire::TransferNotice,
        remember: Duration,
    ) -> bool {
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.remember_move(id, holder, notice, remember, at);
        self.close_with_notice(id, |auth| {
            Holder::admits(holder, id, auth).then(|| notice.clone())
        })
    }

    /// Remove subscriber `id`. Each connection gets, as its last frame, the
    /// notice `notice_for` returns for the caller it was authorized as; with
    /// none, it closes. True when it was connected.
    pub fn close_with_notice(
        &self,
        id: &SubscriberId,
        notice_for: impl Fn(&ShardAuth) -> Option<crate::wire::TransferNotice>,
    ) -> bool {
        let tick = self.tick_number();
        let ack = self.acks.lock().unwrap().get(id).copied().unwrap_or(0);
        let gone = self.take_connections(id);
        for sub in &gone {
            let Some(q) = sub.queue() else { continue };
            match sub.auth().and_then(&notice_for) {
                Some(notice) => {
                    let bytes = serde_json::to_vec(&notice).unwrap_or_default();
                    q.push_transfer_and_close(tick, ack, Arc::from(bytes));
                }
                None => q.close(),
            }
        }
        self.departed.lock().unwrap().remove(id);
        self.transferring.lock().unwrap().remove(id);
        !gone.is_empty()
    }

    /// Add a subscriber that receives frames through a new outbound queue,
    /// sized from the shard config, after the authorization hook. The
    /// transport drains the returned queue.
    pub fn add_queued_subscriber_authorized(
        &self,
        id: SubscriberId,
        auth: &ShardAuth,
    ) -> Result<Arc<OutboundQueue>, ShardError> {
        self.add_queued_subscriber_with(id, auth, None)
    }

    /// [`Shard::add_queued_subscriber_authorized`], with the queue in
    /// datagram mode (`OutboundQueue::set_datagram_max`) from the start
    /// when `datagram_max` is set.
    pub fn add_queued_subscriber_with(
        &self,
        id: SubscriberId,
        auth: &ShardAuth,
        datagram_max: Option<usize>,
    ) -> Result<Arc<OutboundQueue>, ShardError> {
        let queue = OutboundQueue::new(self.config.outbound());
        if let Some(max) = datagram_max {
            queue.set_datagram_max(max);
        }
        let moved = self
            .moved
            .lock()
            .unwrap()
            .get(&id)
            .filter(|m| m.until > Instant::now())
            // A ticket issued after the move is a new join.
            .filter(|m| {
                auth.ticket
                    .as_ref()
                    .is_none_or(|t| t.iat < m.at || t.iat == 0)
            })
            .filter(|m| Holder::admits(m.holder.as_ref(), &id, auth))
            .map(|m| m.notice.clone());
        if let Some(notice) = moved {
            // Moved while this connection was down: repeat the notice, after
            // the same checks a subscribe gets.
            self.authorize_only(&id, auth)?;
            let bytes: Arc<[u8]> = Arc::from(serde_json::to_vec(&notice).unwrap_or_default());
            queue.push_transfer_and_close(self.tick_number(), 0, bytes);
            return Ok(queue);
        }
        self.add_subscriber_authorized(Subscriber::with_queue(id, Arc::clone(&queue)), auth)?;
        Ok(queue)
    }

    /// Remove the one subscription that delivers into `queue` (a transport
    /// removing its own connection). Other connections with the same
    /// subscriber id stay.
    pub fn remove_queued_subscriber(&self, queue: &Arc<OutboundQueue>) -> bool {
        // Lock order: inputs, then subscribers (as `drain_inputs`), then
        // acks. Holding both while checking for other connections and
        // forgetting the id keeps a join with the same id from landing in
        // between and losing its ack and rate-limit state.
        let removed = {
            let mut inputs = self.inputs.lock().unwrap();
            let mut subs = self.subscribers.lock().unwrap();
            let idx = subs
                .iter()
                .position(|s| s.queue().is_some_and(|q| Arc::ptr_eq(q, queue)));
            match idx {
                Some(i) => {
                    let sub = subs.remove(i);
                    let id = sub.id();
                    self.note_departed(std::slice::from_ref(&sub));
                    if !subs.iter().any(|s| s.id() == id) {
                        self.forget_locked(&mut inputs, id);
                    }
                    true
                }
                None => false,
            }
        };
        queue.close();
        removed
    }

    /// Remove every subscription with this subscriber id.
    pub fn remove_subscriber(&self, id: &SubscriberId) -> bool {
        let gone = self.take_connections(id);
        self.note_departed(&gone);
        // Wake the transports' writers so they end too.
        for q in gone.iter().filter_map(|s| s.queue()) {
            q.close();
        }
        !gone.is_empty()
    }

    /// Take every connection of `id` out of the shard, oldest first.
    fn take_connections(&self, id: &SubscriberId) -> Vec<Arc<Subscriber<S::Snapshot>>> {
        let mut inputs = self.inputs.lock().unwrap();
        let mut subs = self.subscribers.lock().unwrap();
        let mut gone = Vec::new();
        subs.retain(|s| {
            let stays = s.id() != id;
            if !stays {
                gone.push(Arc::clone(s));
            }
            stays
        });
        if !gone.is_empty() {
            self.forget_locked(&mut inputs, id);
        }
        gone
    }

    /// Remember who held the ids of connections that ended.
    fn note_departed(&self, gone: &[Arc<Subscriber<S::Snapshot>>]) {
        let mut departed = self.departed.lock().unwrap();
        for sub in gone {
            if let Some(auth) = sub.auth() {
                departed.insert(sub.id(), auth);
            }
        }
    }

    /// Drop per-id state once no connection uses the id. The caller holds
    /// the inputs and subscribers locks.
    fn forget_locked(&self, inputs: &mut InputQueue<S::Input>, id: &SubscriberId) {
        self.generations.lock().unwrap().remove(id);
        self.acks.lock().unwrap().remove(id);
        // Keep the entry while inputs from this subscriber are still
        // queued; the tick removes it once they drain.
        if inputs.per_subscriber.get(id).is_some_and(|e| e.queued == 0) {
            inputs.per_subscriber.remove(id);
        }
    }

    // -----------------------------------------------------------------------
    // Input queue
    // -----------------------------------------------------------------------

    /// Queue an input from a subscriber. Returns the assigned server-side
    /// sequence number, which clients use for reconciliation.
    ///
    /// **Unauthenticated.** This does not verify that `subscriber_id` matches
    /// an attached subscriber or that the caller is allowed to act as that
    /// subscriber. Transports that accept inputs from clients must use
    /// [`push_input_authorized`] instead. The non-authorized variant is for
    /// tests, simulation harnesses, and trusted server-side fan-in.
    #[doc(hidden)]
    pub fn push_input(
        &self,
        subscriber_id: SubscriberId,
        input: S::Input,
        client_seq: Option<u64>,
    ) -> Result<u64, ShardError> {
        self.push_input_at(subscriber_id, input, client_seq, None)
    }

    /// [`push_input`](Self::push_input) with the tick the client was drawing
    /// (see [`crate::rewind`]). **Unauthenticated**, like `push_input`.
    #[doc(hidden)]
    pub fn push_input_at(
        &self,
        subscriber_id: SubscriberId,
        input: S::Input,
        client_seq: Option<u64>,
        view_tick: Option<f64>,
    ) -> Result<u64, ShardError> {
        if !self.is_running() {
            return Err(ShardError::Stopped);
        }
        let now = Instant::now();
        self.take_input_token(&subscriber_id, now)?;
        self.queue_input(subscriber_id, input, client_seq, view_tick, now)
    }

    /// Count an input against its subscriber's limits, before any work is
    /// done for it.
    fn take_input_token(
        &self,
        subscriber_id: &SubscriberId,
        now: Instant,
    ) -> Result<(), ShardError> {
        {
            let mut q = self.inputs.lock().unwrap();
            // Under the inputs lock, which `begin_hand_off` also takes: an
            // input is refused, or queued before the hand-off drops it.
            if self.transferring.lock().unwrap().contains(subscriber_id) {
                return Err(ShardError::Transferring);
            }
            let cfg = &self.config;
            let entry = q
                .per_subscriber
                .entry(subscriber_id.clone())
                .or_insert_with(|| SubscriberInputs::new(cfg, now));

            // This subscriber's limits first, so one client flooding the
            // shard only loses its own inputs. The server's inputs (the
            // empty id, see `push_server_input`) have only the queue's.
            let server = subscriber_id.as_str().is_empty();
            let mut limited = !server
                && cfg.max_queued_inputs_per_subscriber > 0
                && entry.queued >= cfg.max_queued_inputs_per_subscriber;
            if !limited && !server && cfg.input_rate_per_subscriber > 0.0 {
                let burst = cfg.input_burst_per_subscriber.max(1.0);
                let elapsed = now.duration_since(entry.last_refill).as_secs_f64();
                entry.tokens = (entry.tokens + elapsed * cfg.input_rate_per_subscriber).min(burst);
                entry.last_refill = now;
                if entry.tokens >= 1.0 {
                    entry.tokens -= 1.0;
                } else {
                    limited = true;
                }
            }
            if limited {
                entry.dropped_since_log += 1;
                if entry
                    .last_log
                    .is_none_or(|t| now.duration_since(t) >= DROP_LOG_INTERVAL)
                {
                    tracing::warn!(
                        "[realtime] shard {}: dropped {} input(s) from subscriber {} over its input limit",
                        self.id,
                        entry.dropped_since_log,
                        subscriber_id
                    );
                    entry.dropped_since_log = 0;
                    entry.last_log = Some(now);
                }
                self.stats.lock().unwrap().input_rate_limited();
                return Err(ShardError::InputRateLimited);
            }
        }
        Ok(())
    }

    fn queue_input(
        &self,
        subscriber_id: SubscriberId,
        input: S::Input,
        client_seq: Option<u64>,
        view_tick: Option<f64>,
        now: Instant,
    ) -> Result<u64, ShardError> {
        {
            let mut q = self.inputs.lock().unwrap();
            if self.transferring.lock().unwrap().contains(&subscriber_id) {
                return Err(ShardError::Transferring);
            }
            let cfg = &self.config;
            if cfg.max_input_queue > 0 && q.queue.len() >= cfg.max_input_queue {
                self.stats.lock().unwrap().input_queue_full();
                return Err(ShardError::InputQueueFull);
            }
            q.per_subscriber
                .entry(subscriber_id.clone())
                .or_insert_with(|| SubscriberInputs::new(cfg, now))
                .queued += 1;
            // 0 for an id with no live connection: its ack is never recorded.
            let generation = self
                .generations
                .lock()
                .unwrap()
                .get(&subscriber_id)
                .copied()
                .unwrap_or(0);
            q.queue.push_back(PendingInput {
                subscriber_id,
                generation,
                input,
                seq: client_seq,
                view_tick,
                received_at: now,
            });
        }
        *self.last_input_at.lock().unwrap() = now;

        let mut seq_guard = self.input_seq.lock().unwrap();
        *seq_guard += 1;
        Ok(*seq_guard)
    }

    /// Queue an input from the server (a function's `ctx.shards.send`). The
    /// simulation gets it with the empty subscriber id, which no connection
    /// can have. Only the input queue's limit applies.
    pub fn push_server_input(&self, input: S::Input) -> Result<u64, ShardError> {
        self.push_input(SubscriberId::new(""), input, None)
    }

    /// Queue an input after running the user's authorization hook.
    ///
    /// Also verifies that `subscriber_id` matches an attached subscriber.
    /// Without this check a caller could push inputs on behalf of any
    /// subscriber id the server has seen — the authorize_input hook only
    /// gets the id, not whether it corresponds to an active connection.
    pub fn push_input_authorized(
        &self,
        subscriber_id: SubscriberId,
        input: S::Input,
        client_seq: Option<u64>,
        auth: &ShardAuth,
    ) -> Result<u64, ShardError> {
        self.push_input_authorized_at(subscriber_id, input, client_seq, None, auth)
    }

    /// [`push_input_authorized`](Self::push_input_authorized) with the tick
    /// the client was drawing (see [`crate::rewind`]).
    pub fn push_input_authorized_at(
        &self,
        subscriber_id: SubscriberId,
        input: S::Input,
        client_seq: Option<u64>,
        view_tick: Option<f64>,
        auth: &ShardAuth,
    ) -> Result<u64, ShardError> {
        // Confirm the id is actually attached to this shard. A missing
        // subscriber means either the client disconnected between opening
        // a channel and sending their input, or the caller is forging.
        {
            let subs = self.subscribers.lock().unwrap();
            if !subs.iter().any(|s| s.id() == &subscriber_id) {
                return Err(ShardError::Unauthorized(format!(
                    "subscriber {subscriber_id:?} is not attached to this shard"
                )));
            }
        }
        if !self.is_running() {
            return Err(ShardError::Stopped);
        }
        let now = Instant::now();
        // Before the authorize hook, which runs under the state lock: a
        // refused input costs its sender a token too.
        self.take_input_token(&subscriber_id, now)?;
        {
            let state = self.state.lock().unwrap();
            if let Err(reason) = state.authorize_input(&subscriber_id, auth, &input) {
                let finished = self.end_if_finished(&state);
                drop(state);
                if finished {
                    self.end();
                }
                return Err(ShardError::Unauthorized(reason));
            }
        }
        if !self.is_running() {
            return Err(ShardError::Stopped);
        }
        self.queue_input(subscriber_id, input, client_seq, view_tick, now)
    }

    // -----------------------------------------------------------------------
    // Tick — the heart of the shard
    // -----------------------------------------------------------------------

    /// Advance the shard by one tick:
    /// 1. Drain the input queue, applying each input to state (at most
    ///    `max_inputs_per_subscriber_per_tick` per subscriber; the rest wait
    ///    for the next tick). When the simulation has a time budget
    ///    ([`SimState::tick_time`]), one subscriber's inputs use at most a
    ///    tenth of it and all inputs half; the rest wait too.
    /// 2. Advance simulation time by `dt`.
    /// 3. Run the user's `on_tick` hook if set.
    /// 4. Take a per-subscriber snapshot.
    /// 5. Release the state lock, then encode and deliver the snapshots.
    /// 6. Check finish / idle-shutdown conditions.
    ///
    /// Only steps 1-4 hold the state lock. Delivery never waits on a client:
    /// a queued subscriber's frame goes into its outbound queue, and a
    /// subscriber whose queue closed is removed.
    /// Each subscription's replication frame this tick. Runs under the
    /// state lock.
    fn replication_frames(
        &self,
        state: &S,
        store: &crate::Replicated,
        subs: &[Arc<Subscriber<S::Snapshot>>],
        tick: u64,
        frames_time: &mut Duration,
    ) -> Vec<TickSnapshot<S::Snapshot>> {
        let config = state.replication_config();
        // Each subscriber's input ack, for its datagrams. Lock order: state,
        // acks (as the tick takes them), then the replicator.
        let input_acks = self.acks.lock().unwrap().clone();
        let mut replicator = self.replicator.lock().unwrap();
        let live: std::collections::HashSet<u64> = subs.iter().map(|s| s.instance()).collect();
        replicator.retain(|k| live.contains(&k));
        replicator.begin_tick(store);

        let mut interest = self.interest.lock().unwrap();
        let manager = match state.interest_config() {
            Some(icfg) => {
                let m = interest.get_or_insert_with(|| InterestManager::new(icfg));
                if m.config() != icfg {
                    m.set_config(icfg);
                }
                let mut entities = self.entity_scratch.lock().unwrap();
                entities.clear();
                entity_positions(store, config.plane, &mut entities);
                m.rebuild(&entities);
                m.retain(|k| live.contains(k));
                Some(m)
            }
            None => None,
        };
        let all: Vec<EntityId> = match manager {
            Some(_) => Vec::new(),
            None => store.iter().map(|(id, _)| id).collect(),
        };
        let mut manager = manager;

        let mut out = Vec::with_capacity(subs.len());
        let mut ids: Vec<EntityId> = Vec::new();
        for sub in subs {
            let id = sub.id();
            let area = state.interest_area(id);
            ids.clear();
            match manager.as_deref_mut() {
                Some(m) => {
                    let view = m.update(&sub.instance(), area, |v| state.filter_visible(id, v));
                    ids.extend_from_slice(&view.visible);
                }
                None => {
                    ids.extend_from_slice(&all);
                    state.filter_visible(id, &mut ids);
                    if !ids.windows(2).all(|w| w[0] < w[1]) {
                        ids.sort_unstable();
                        ids.dedup();
                    }
                }
            }
            let (dropped, queue_full) = sub
                .queue()
                .map_or((0, false), |q| (q.dropped_snapshots(), q.is_full()));
            let started = Instant::now();
            let datagram = match sub.queue().and_then(|q| q.datagram_max().map(|m| (q, m))) {
                Some((q, max_size)) => {
                    let acks = q.take_datagram_acks();
                    if !acks.is_empty() {
                        replicator.ack_datagrams(sub.instance(), &acks);
                    }
                    Some(DatagramInput {
                        max_size,
                        input_ack: input_acks.get(id).copied().unwrap_or(0),
                    })
                }
                None => None,
            };
            let frame = replicator.frame(
                store,
                &config,
                tick,
                FrameInput {
                    key: sub.instance(),
                    visible: Some(&ids),
                    area,
                    dropped,
                    queue_full,
                    datagram,
                },
            );
            *frames_time += started.elapsed();
            out.push(TickSnapshot::Replication(
                Arc::from(frame.bytes),
                frame.delta_of,
                frame.datagrams.into_iter().map(Arc::from).collect(),
            ));
        }
        out
    }

    /// A full replication frame for one subscription, rebuilt after the
    /// queue refused a delta. Uses the view computed this tick.
    fn full_replication_frame(&self, sub: &Subscriber<S::Snapshot>, tick: u64) -> Option<Vec<u8>> {
        let state = self.state.lock().unwrap();
        let store = state.replicated()?;
        let config = state.replication_config();
        let id = sub.id();
        let area = state.interest_area(id);
        let interest = self.interest.lock().unwrap();
        let mut ids: Vec<EntityId> = match (state.interest_config(), interest.as_ref()) {
            (Some(_), Some(m)) => m
                .view(&sub.instance())
                .map(|v| v.visible.clone())
                .unwrap_or_default(),
            _ => {
                let mut all: Vec<EntityId> = store.iter().map(|(id, _)| id).collect();
                state.filter_visible(id, &mut all);
                all.sort_unstable();
                all.dedup();
                all
            }
        };
        ids.retain(|e| store.contains(*e));
        let dropped = sub.queue().map_or(0, |q| q.dropped_snapshots());
        let input_ack = self.acks.lock().unwrap().get(id).copied().unwrap_or(0);
        let datagram = sub
            .queue()
            .and_then(|q| q.datagram_max())
            .map(|max_size| DatagramInput {
                max_size,
                input_ack,
            });
        let mut replicator = self.replicator.lock().unwrap();
        // A full frame: every entity in view spawns; there are no updates,
        // so no datagrams.
        let out = replicator.frame(
            &store,
            &config,
            tick,
            FrameInput {
                key: sub.instance(),
                visible: Some(&ids),
                area,
                dropped,
                queue_full: true,
                datagram,
            },
        );
        Some(out.bytes)
    }

    /// Each subscriber's snapshot this tick, plus the snapshots shared by
    /// subscribers with the same view. Runs under the state lock.
    fn take_snapshots(
        &self,
        state: &S,
        subs: &[Arc<Subscriber<S::Snapshot>>],
        tick: u64,
        frames_time: &mut Duration,
    ) -> (Vec<TickSnapshot<S::Snapshot>>, Vec<S::Snapshot>) {
        if let Some(store) = state.replicated() {
            return (
                self.replication_frames(state, &store, subs, tick, frames_time),
                Vec::new(),
            );
        }
        let Some(config) = state.interest_config() else {
            let own = subs
                .iter()
                .map(|sub| TickSnapshot::Own(state.snapshot_for(sub.id())))
                .collect();
            return (own, Vec::new());
        };
        let mut guard = self.interest.lock().unwrap();
        let manager = guard.get_or_insert_with(|| InterestManager::new(config));
        if manager.config() != config {
            manager.set_config(config);
        }
        let mut entities = self.entity_scratch.lock().unwrap();
        entities.clear();
        state.entities(&mut entities);
        manager.rebuild(&entities);
        drop(entities);
        // Views are per subscription: a reconnect or a second connection
        // with the same id starts from an empty view.
        let live: std::collections::HashSet<u64> = subs.iter().map(|s| s.instance()).collect();
        manager.retain(|k| live.contains(k));

        let share = state.shares_visible_snapshots();
        let mut shared: Vec<S::Snapshot> = Vec::new();
        let mut groups: HashMap<Vec<EntityId>, usize> = HashMap::new();
        let mut out = Vec::with_capacity(subs.len());
        for sub in subs {
            let id = sub.id();
            let view = manager.update(&sub.instance(), state.interest_area(id), |ids| {
                state.filter_visible(id, ids)
            });
            if share && !sub.is_delta_mode() {
                let next = shared.len();
                let slot = *groups.entry(view.visible.clone()).or_insert(next);
                if slot == next {
                    shared.push(state.snapshot_visible(id, view));
                }
                out.push(TickSnapshot::Shared(slot));
            } else {
                out.push(TickSnapshot::Own(state.snapshot_visible(id, view)));
            }
        }
        (out, shared)
    }

    pub fn run_tick(&self) {
        if !self.is_running() || self.paused.load(Ordering::Acquire) {
            return;
        }

        let now = Instant::now();
        let tick_started = now;
        let measured = self
            .last_tick_at
            .lock()
            .unwrap()
            .map(|prev| now.duration_since(prev))
            .unwrap_or_default();
        let dt = self.fixed_dt().unwrap_or(measured);

        // Counted once the tick runs (below, under the state lock): a tick
        // that finds the shard stopped or paused is not a tick.
        let tick_number: u64;
        let had_inputs: bool;
        // Clone the list so delivery below runs without the subscribers
        // lock: a transport can add or remove subscribers meanwhile.
        let subs: Vec<Arc<Subscriber<S::Snapshot>>> = self.subscribers.lock().unwrap().clone();
        let sub_count = subs.len();

        let mut failed: Vec<(SubscriberId, InputRejection)> = Vec::new();
        let mut phases = Phases::default();
        let (snapshots, shared, finished) = {
            #[cfg(test)]
            if let Some(tx) = self.tick_at_state_lock.lock().unwrap().as_ref() {
                let _ = tx.send(());
            }
            let mut state = self.state.lock().unwrap();
            // Stopped or paused while this tick waited for the state: it
            // never runs.
            if !self.is_running() || self.paused.load(Ordering::Acquire) {
                return;
            }
            *self.last_tick_at.lock().unwrap() = Some(now);
            tick_number = {
                let mut tick_no = self.tick_no.lock().unwrap();
                *tick_no += 1;
                *tick_no
            };
            // Inputs are taken under the state lock: a hand-off (which drops
            // a subscriber's queued inputs, then takes its entity out under
            // this lock) never races an input this tick took before it.
            let drained = self.drain_inputs();
            had_inputs = !drained.is_empty();
            let started = Instant::now();
            // Call results and messages first: they arrived before this
            // tick's inputs were applied. Results are few (the host bounds
            // the calls in flight) and each is small, so all apply at once.
            let results: Vec<CallResult> = self.call_results.lock().unwrap().drain(..).collect();
            for result in &results {
                state.on_call_result(result);
            }
            let messages: Vec<ShardMessage> = {
                let mut queue = self.messages.lock().unwrap();
                let n = queue.len().min(MAX_MESSAGES_PER_TICK);
                queue.drain(..n).collect()
            };
            for message in &messages {
                state.on_message(message);
            }
            let generations = self.generations.lock().unwrap();
            let mut acks = self.acks.lock().unwrap();
            let recorder = self.input_recorder.lock().unwrap();
            // Lag compensation: each input's view of what its subscriber was
            // sent. The replicator is locked after the state, as in
            // `replication_frames`, and released before it runs.
            let lag = if state.replicated().is_some() {
                state.lag_compensation()
            } else {
                None
            };
            let mut replicator = self.replicator.lock().unwrap();
            replicator.set_history_ticks(lag.map_or(0, |l| l.history_ticks));
            // The nominal tick, not this tick's measured one: the round-trip
            // bound is in ticks of the shard's rate.
            let tick_ms = if self.config.tick_rate_hz > 0 {
                1000.0 / self.config.tick_rate_hz as f64
            } else {
                dt.as_secs_f64() * 1000.0
            };
            let mut input_time = InputTime::default();
            let mut waiting: Vec<PendingInput<S::Input>> = Vec::new();
            for pending in drained {
                if input_time.is_used_up(&pending.subscriber_id) {
                    waiting.push(pending);
                    continue;
                }
                let applying = pending.subscriber_id.clone();
                let used_before = state.tick_time().map_or(Duration::ZERO, |t| t.used);
                if let Some(record) = &*recorder {
                    record(tick_number, &pending.subscriber_id, &pending.input);
                }
                if let Some(seq) = pending.seq {
                    // Only for the connection generation that sent it.
                    if generations.get(&pending.subscriber_id) == Some(&pending.generation) {
                        let ack = acks.entry(pending.subscriber_id.clone()).or_insert(0);
                        *ack = (*ack).max(seq);
                    }
                }
                let view = match (lag, pending.view_tick) {
                    (Some(lag), Some(view_tick)) => {
                        // The newest connection under the id: its frames are
                        // what the client drew.
                        let sub = subs.iter().rev().find(|s| s.id() == &pending.subscriber_id);
                        let rtt = sub.and_then(|s| s.queue()).and_then(|q| q.rtt());
                        // The newest frames went out for the previous tick.
                        clamp_view_tick(view_tick, tick_number - 1, &lag, rtt, tick_ms).map(|t| {
                            Rewind::new(
                                t,
                                tick_number as f64,
                                sub.and_then(|s| replicator.view_shared(s.instance())),
                            )
                        })
                    }
                    _ => None,
                };
                if let Err(e) = state.apply_input_at(
                    &pending.subscriber_id,
                    pending.input,
                    pending.received_at,
                    view.as_ref(),
                ) {
                    tracing::warn!("[realtime] apply_input error in shard {}: {e}", self.id);
                    failed.push((
                        pending.subscriber_id,
                        InputRejection {
                            client_seq: pending.seq,
                            code: "apply_failed".into(),
                            message: e.to_string(),
                        },
                    ));
                }
                if let Some(time) = state.tick_time() {
                    input_time.count(applying, used_before, time);
                }
            }
            drop(replicator);
            drop(acks);
            drop(generations);
            drop(recorder);
            if !waiting.is_empty() {
                self.put_back_inputs(waiting, now);
            }
            let applied = Instant::now();
            phases.inputs = applied - started;

            state.tick(dt);

            if let Some(cb) = &*self.on_tick.lock().unwrap() {
                cb(&state, tick_number);
            }
            let ticked = Instant::now();
            phases.tick = ticked - applied;

            let mut frames = Duration::ZERO;
            let (snapshots, shared) = self.take_snapshots(&state, &subs, tick_number, &mut frames);
            phases.frames = frames;
            phases.interest = ticked.elapsed().saturating_sub(frames);
            (snapshots, shared, state.is_finished())
        };
        let delivering = Instant::now();

        // Encode and deliver outside the state lock. Rejections go first so
        // the client learns about a failed input before the snapshot that
        // acks it.
        let acks = self.acks.lock().unwrap().clone();
        let ack_of = |id: &SubscriberId| acks.get(id).copied().unwrap_or(0);
        for (id, rejection) in &failed {
            if let Some(sub) = subs.iter().find(|s| s.id() == id) {
                sub.reject(
                    tick_number,
                    ack_of(id),
                    rejection,
                    self.config.snapshot_format,
                );
            }
        }
        let mut closed = false;
        // A shared snapshot is encoded once, on first use.
        let mut shared_bytes: Vec<Option<Option<Arc<[u8]>>>> = vec![None; shared.len()];
        for (sub, snap) in subs.iter().zip(snapshots.iter()) {
            let ack = ack_of(sub.id());
            match snap {
                TickSnapshot::Own(snap) => {
                    sub.send(tick_number, snap, self.config.snapshot_format, ack)
                }
                TickSnapshot::Replication(bytes, delta_of, datagrams) => {
                    let mut rebased = false;
                    if !bytes.is_empty() {
                        let outcome =
                            sub.send_replication(tick_number, Arc::clone(bytes), ack, *delta_of);
                        if outcome == crate::outbound::PushOutcome::NeedsBaseline {
                            // The queue filled or dropped frames since this
                            // delta's baseline was chosen: send a full frame.
                            if let Some(full) = self.full_replication_frame(sub, tick_number) {
                                sub.send_replication(tick_number, Arc::from(full), ack, None);
                            }
                            rebased = true;
                        }
                    }
                    // A full frame replaced this tick's baseline; datagrams
                    // built against the old one would be skipped anyway.
                    if !rebased {
                        for d in datagrams {
                            sub.send_datagram(tick_number, Arc::clone(d));
                        }
                    }
                }
                TickSnapshot::Shared(i) => {
                    let bytes = shared_bytes[*i].get_or_insert_with(|| {
                        match shared[*i].encode_as(self.config.snapshot_format) {
                            Ok(b) => Some(Arc::from(b)),
                            Err(e) => {
                                tracing::warn!(
                                    "[realtime] shard {}: snapshot encode failed: {e}",
                                    self.id
                                );
                                None
                            }
                        }
                    });
                    if let Some(bytes) = bytes {
                        sub.send_encoded(tick_number, Arc::clone(bytes), ack);
                    }
                }
            }
            closed |= sub.is_closed();
        }
        phases.encode = delivering.elapsed();
        let mut sample = TickSample {
            whole: Duration::ZERO,
            phases,
            subscriber_bytes: Vec::with_capacity(subs.len()),
            dropped_frames: 0,
        };
        for sub in &subs {
            let (bytes, dropped) = sub.take_tick_counts();
            sample.subscriber_bytes.push(bytes);
            sample.dropped_frames += dropped;
        }
        if closed {
            // The same cleanup as an explicit removal, in the same lock order.
            let mut inputs = self.inputs.lock().unwrap();
            let mut all = self.subscribers.lock().unwrap();
            let mut gone = Vec::new();
            all.retain(|s| {
                if s.is_closed() {
                    tracing::warn!(
                        "[realtime] shard {}: disconnecting subscriber {} (outbound queue closed)",
                        self.id,
                        s.id()
                    );
                    gone.push(Arc::clone(s));
                    false
                } else {
                    true
                }
            });
            self.note_departed(&gone);
            for id in gone.iter().map(|s| s.id()) {
                if !all.iter().any(|s| s.id() == id) {
                    self.forget_locked(&mut inputs, id);
                }
            }
        }
        sample.whole = tick_started.elapsed();
        self.stats.lock().unwrap().record(sample);

        if finished {
            self.end();
            return;
        }

        // Idle tracking.
        let mut idle = self.idle_ticks.lock().unwrap();
        if had_inputs || sub_count > 0 {
            *idle = 0;
        } else {
            *idle += 1;
            if self.config.idle_ticks_before_shutdown > 0
                && *idle >= self.config.idle_ticks_before_shutdown
            {
                drop(idle);
                self.end();
            }
        }
    }

    /// Put inputs that this tick took but did not apply back at the front of
    /// the queue, in order. Called under the state lock.
    fn put_back_inputs(&self, waiting: Vec<PendingInput<S::Input>>, now: Instant) {
        let mut q = self.inputs.lock().unwrap();
        // A subscriber that moves to another shard meanwhile loses its
        // queued inputs (see `begin_hand_off`).
        let transferring = self.transferring.lock().unwrap();
        for pending in waiting.into_iter().rev() {
            if transferring.contains(&pending.subscriber_id) {
                continue;
            }
            q.per_subscriber
                .entry(pending.subscriber_id.clone())
                .or_insert_with(|| SubscriberInputs::new(&self.config, now))
                .queued += 1;
            q.queue.push_front(pending);
        }
    }

    /// Take this tick's inputs off the queue: all of them, except that a
    /// subscriber over `max_inputs_per_subscriber_per_tick` keeps the rest
    /// queued, in order, for the next tick.
    fn drain_inputs(&self) -> Vec<PendingInput<S::Input>> {
        let limit = self.config.max_inputs_per_subscriber_per_tick;
        let mut q = self.inputs.lock().unwrap();
        let InputQueue {
            queue,
            per_subscriber,
        } = &mut *q;
        let mut taken = Vec::with_capacity(queue.len());
        if limit == 0 {
            taken.extend(queue.drain(..));
        } else {
            let mut this_tick: HashMap<SubscriberId, usize> = HashMap::new();
            let mut carry = VecDeque::new();
            for pending in queue.drain(..) {
                let n = this_tick.entry(pending.subscriber_id.clone()).or_insert(0);
                if *n < limit {
                    *n += 1;
                    taken.push(pending);
                } else {
                    carry.push_back(pending);
                }
            }
            *queue = carry;
        }
        for pending in &taken {
            if let Some(e) = per_subscriber.get_mut(&pending.subscriber_id) {
                e.queued = e.queued.saturating_sub(1);
            }
        }
        // Forget subscribers that left and have nothing queued. An attached
        // subscriber keeps its entry (and its token bucket).
        if !taken.is_empty() {
            let attached = self.subscribers.lock().unwrap();
            per_subscriber.retain(|id, e| e.queued > 0 || attached.iter().any(|s| s.id() == id));
        }
        taken
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subscriber::{Subscriber, SubscriberId};
    use std::sync::atomic::{AtomicU64, Ordering};

    // A trivial counter simulation for testing.
    struct Counter {
        value: u64,
        finished: bool,
    }

    impl SimState for Counter {
        type Input = i64;
        type Snapshot = u64;
        type Error = String;

        fn apply_input(
            &mut self,
            _sub: &SubscriberId,
            input: Self::Input,
            _now: Instant,
        ) -> Result<(), Self::Error> {
            if input >= 0 {
                self.value += input as u64;
            } else {
                let abs = (-input) as u64;
                self.value = self.value.saturating_sub(abs);
            }
            Ok(())
        }

        fn tick(&mut self, _dt: Duration) {}
        fn snapshot(&self) -> Self::Snapshot {
            self.value
        }
        fn is_finished(&self) -> bool {
            self.finished
        }
    }

    /// Counts ticks. With a gate, each tick reports that it started and
    /// then waits until the test lets it finish.
    struct Gated {
        ticks: Arc<AtomicU64>,
        gate: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
    }

    impl SimState for Gated {
        type Input = i64;
        type Snapshot = u64;
        type Error = String;

        fn apply_input(&mut self, _: &SubscriberId, _: i64, _: Instant) -> Result<(), String> {
            Ok(())
        }
        fn tick(&mut self, _dt: Duration) {
            if let Some((entered, open)) = &self.gate {
                entered.send(()).unwrap();
                open.recv().unwrap();
            }
            self.ticks.fetch_add(1, Ordering::SeqCst);
        }
        fn snapshot(&self) -> u64 {
            self.ticks.load(Ordering::SeqCst)
        }
    }

    /// A set of players; "join" (1) adds the subscriber, "leave" is the
    /// hand-off taking it out.
    #[derive(Default)]
    struct Roster {
        players: Mutex<std::collections::BTreeSet<String>>,
    }

    impl SimState for Roster {
        type Input = i64;
        type Snapshot = u64;
        type Error = String;

        fn apply_input(&mut self, id: &SubscriberId, _: i64, _: Instant) -> Result<(), String> {
            self.players.lock().unwrap().insert(id.as_str().to_string());
            Ok(())
        }
        fn tick(&mut self, _dt: Duration) {}
        fn snapshot(&self) -> u64 {
            self.players.lock().unwrap().len() as u64
        }
    }

    /// A tick waiting for the state while a hand-off takes the player out
    /// does not apply an input queued before the hand-off.
    #[test]
    fn a_tick_waiting_for_the_state_does_not_bring_back_a_moved_player() {
        let shard = Arc::new(Shard::new(
            "west",
            Roster::default(),
            ShardConfig::default(),
        ));
        let p1 = SubscriberId::new("p1");
        shard.push_input(p1.clone(), 1, None).unwrap();
        let (reached, at_lock) = std::sync::mpsc::channel();
        *shard.tick_at_state_lock.lock().unwrap() = Some(reached);
        shard
            .with_state(|roster| {
                let ticking = Arc::clone(&shard);
                let tick = std::thread::spawn(move || ticking.run_tick());
                // The tick is at the state lock this closure holds; a little
                // longer, so it is blocked on it.
                at_lock.recv_timeout(Duration::from_secs(5)).unwrap();
                std::thread::sleep(Duration::from_millis(50));
                shard.begin_hand_off(&p1);
                roster.players.lock().unwrap().remove("p1");
                tick
            })
            .join()
            .unwrap();
        shard.with_state(|roster| assert!(roster.players.lock().unwrap().is_empty()));
    }

    /// A tick that waited for the state while the shard stopped does not
    /// run and is not counted: a replay runs as many ticks as the shard
    /// reports, and a counted tick that never ran put it one tick ahead.
    #[test]
    fn a_tick_that_finds_the_shard_stopped_is_not_counted() {
        let shard = Arc::new(Shard::new(
            "west",
            Counter {
                value: 0,
                finished: false,
            },
            ShardConfig::default(),
        ));
        let (reached, at_lock) = std::sync::mpsc::channel();
        *shard.tick_at_state_lock.lock().unwrap() = Some(reached);
        shard
            .with_state(|_| {
                let ticking = Arc::clone(&shard);
                let tick = std::thread::spawn(move || ticking.run_tick());
                at_lock.recv_timeout(Duration::from_secs(5)).unwrap();
                std::thread::sleep(Duration::from_millis(50));
                shard.stop();
                tick
            })
            .join()
            .unwrap();
        assert_eq!(shard.tick_number(), 0);
    }

    #[test]
    fn a_moved_subscriber_gets_the_notice_again_unless_its_ticket_is_newer() {
        let shard = Shard::new(
            "west",
            Counter {
                value: 0,
                finished: false,
            },
            ShardConfig::default(),
        );
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let auth = |iat: u64| ShardAuth {
            user_id: Some("u_1".into()),
            ticket: Some(ShardTicket {
                origin: Default::default(),
                shard: "west".into(),
                sid: "p1".into(),
                user_id: Some("u_1".into()),
                exp: now + 600,
                iat,
                claims: serde_json::Value::Null,
            }),
            ..Default::default()
        };
        let p1 = SubscriberId::new("p1");
        let notice = crate::wire::TransferNotice {
            shard: "east".into(),
            ticket: "for-east".into(),
        };
        let holder = Holder::of(&auth(now));
        shard.remember_move(&p1, Some(&holder), &notice, Duration::from_secs(60), now);

        // Its old ticket (issued before the move): the notice, then close.
        let q = shard
            .add_queued_subscriber_authorized(p1.clone(), &auth(now - 30))
            .unwrap();
        let f = q.pop().expect("a frame");
        assert_eq!(f.kind, crate::outbound::FrameKind::Transfer);
        let got: crate::wire::TransferNotice = serde_json::from_slice(&f.bytes).unwrap();
        assert_eq!(got, notice);
        assert!(q.is_closed());
        assert_eq!(shard.subscriber_count(), 0);

        // A ticket issued after the move is a new join: it subscribes.
        let q = shard
            .add_queued_subscriber_authorized(p1.clone(), &auth(now + 1))
            .unwrap();
        assert!(!q.is_closed());
        assert_eq!(shard.subscriber_count(), 1);

        // Another user the hook admits under the id gets no notice: it
        // carries the player's ticket.
        shard.remove_subscriber(&p1);
        let q = shard
            .add_queued_subscriber_authorized(
                p1.clone(),
                &ShardAuth {
                    user_id: Some("u_2".into()),
                    is_admin: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(q
            .pop()
            .is_none_or(|f| f.kind != crate::outbound::FrameKind::Transfer));
        assert!(!q.is_closed());

        // Once the player arrives here again, no notice for anyone.
        shard.forget_move(&p1);
        let q = shard
            .add_queued_subscriber_authorized(SubscriberId::new("p1"), &auth(now - 30))
            .unwrap();
        assert!(!q.is_closed());
    }

    /// Two callers share a subscriber id: the player's notice goes to the
    /// player's connections only, whoever connected last.
    #[test]
    fn a_hand_off_reaches_only_the_player_s_own_connections() {
        for player_first in [true, false] {
            let shard = Shard::new("west", Roster::default(), ShardConfig::default());
            let p1 = SubscriberId::new("p1");
            let player = ShardAuth {
                user_id: Some("p1".into()),
                ..Default::default()
            };
            // Admitted under the id by the hook, as another user.
            let other = ShardAuth {
                user_id: Some("mallory".into()),
                is_admin: true,
                ..Default::default()
            };
            let join = |auth: &ShardAuth| {
                shard
                    .add_queued_subscriber_authorized(p1.clone(), auth)
                    .unwrap()
            };
            let (own, foreign) = if player_first {
                let own = join(&player);
                (own, join(&other))
            } else {
                let foreign = join(&other);
                (join(&player), foreign)
            };
            let holder = shard.subscriber_auth(&p1).map(|a| Holder::of(&a));
            assert_eq!(holder.as_ref().unwrap().user_id.as_deref(), Some("p1"));
            let notice = crate::wire::TransferNotice {
                shard: "east".into(),
                ticket: "for-p1".into(),
            };
            assert!(shard.hand_off(&p1, holder.as_ref(), &notice, Duration::from_secs(60)));
            let kinds = |q: &OutboundQueue| {
                std::iter::from_fn(|| q.pop().map(|f| f.kind)).collect::<Vec<_>>()
            };
            assert_eq!(kinds(&own), vec![crate::outbound::FrameKind::Transfer]);
            assert_eq!(kinds(&foreign), vec![]);
            assert!(own.is_closed() && foreign.is_closed());
            // The same holds for connections that come back later.
            assert!(join(&player).is_closed());
            assert!(!join(&other).is_closed());
        }
    }

    /// A player whose connection is down when it moves still gets the
    /// notice, and another caller that used the id does not.
    #[test]
    fn the_holder_of_an_id_is_known_after_its_connection_ends() {
        let shard = Shard::new("west", Roster::default(), ShardConfig::default());
        let p1 = SubscriberId::new("p1");
        let admin = ShardAuth::admin();
        let q = shard
            .add_queued_subscriber_authorized(p1.clone(), &admin)
            .unwrap();
        shard.remove_queued_subscriber(&q);
        assert!(shard.subscriber_auth(&p1).is_some_and(|a| a.is_admin));
    }

    /// A spectator that stays connected under the id does not take it over
    /// from a player whose connection is down.
    #[test]
    fn a_connected_spectator_does_not_hold_the_id_of_a_departed_player() {
        let p1 = SubscriberId::new("p1");
        let session = ShardAuth {
            user_id: Some("p1".into()),
            ..Default::default()
        };
        let ticket = ShardAuth {
            ticket: Some(crate::ShardTicket {
                origin: Default::default(),
                shard: "west".into(),
                sid: "p1".into(),
                user_id: Some("alice".into()),
                exp: u64::MAX,
                iat: 0,
                claims: serde_json::Value::Null,
            }),
            ..Default::default()
        };
        let spectator = ShardAuth {
            user_id: Some("mallory".into()),
            is_admin: true,
            ..Default::default()
        };
        for (player, user) in [(&session, "p1"), (&ticket, "alice")] {
            for player_first in [true, false] {
                let shard = Shard::new("west", Roster::default(), ShardConfig::default());
                let join = |auth: &ShardAuth| {
                    shard
                        .add_queued_subscriber_authorized(p1.clone(), auth)
                        .unwrap()
                };
                let (own, foreign) = if player_first {
                    let own = join(player);
                    (own, join(&spectator))
                } else {
                    let foreign = join(&spectator);
                    (join(player), foreign)
                };
                shard.remove_queued_subscriber(&own);
                let holder = shard.subscriber_auth(&p1).map(|a| Holder::of(&a));
                assert_eq!(holder.as_ref().unwrap().user_id.as_deref(), Some(user));
                let notice = crate::wire::TransferNotice {
                    shard: "east".into(),
                    ticket: "for-p1".into(),
                };
                shard.hand_off(&p1, holder.as_ref(), &notice, Duration::from_secs(60));
                assert!(foreign.pop().is_none(), "the spectator got the ticket");
                // The player reconnects and gets the notice.
                assert!(join(player).is_closed());
            }
        }
    }

    /// Records what reached it, in order.
    struct Log {
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl SimState for Log {
        type Input = i64;
        type Snapshot = u64;
        type Error = String;

        fn apply_input(&mut self, _: &SubscriberId, input: i64, _: Instant) -> Result<(), String> {
            self.seen.lock().unwrap().push(format!("input {input}"));
            Ok(())
        }
        fn tick(&mut self, _dt: Duration) {}
        fn snapshot(&self) -> u64 {
            0
        }
        fn on_message(&mut self, message: &ShardMessage) {
            self.seen.lock().unwrap().push(format!(
                "{} from {}: {}",
                message.topic,
                message.from,
                String::from_utf8_lossy(&message.data)
            ));
        }
    }

    #[test]
    fn a_message_reaches_the_next_tick_before_its_inputs() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let shard = Shard::new(
            "zone",
            Log {
                seen: Arc::clone(&seen),
            },
            ShardConfig::default(),
        );
        shard.push_input(SubscriberId::new("p1"), 7, None).unwrap();
        assert!(shard.push_message(ShardMessage {
            from: "west".into(),
            topic: "relic".into(),
            data: Arc::from(&b"taken"[..]),
        }));
        assert!(seen.lock().unwrap().is_empty(), "applied before a tick");
        shard.run_tick();
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["relic from west: taken".to_string(), "input 7".to_string()]
        );

        // At most MAX_MESSAGES_PER_TICK a tick; the rest wait.
        seen.lock().unwrap().clear();
        for i in 0..MAX_MESSAGES_PER_TICK + 6 {
            assert!(shard.push_message(ShardMessage {
                from: String::new(),
                topic: format!("m{i}"),
                data: Arc::from(&b""[..]),
            }));
        }
        shard.run_tick();
        assert_eq!(seen.lock().unwrap().len(), MAX_MESSAGES_PER_TICK);
        shard.run_tick();
        assert_eq!(seen.lock().unwrap().len(), MAX_MESSAGES_PER_TICK + 6);

        // Bounded: past the limit, messages are dropped.
        for _ in 0..MAX_QUEUED_MESSAGES {
            assert!(shard.push_message(ShardMessage {
                from: String::new(),
                topic: "x".into(),
                data: Arc::from(&b""[..]),
            }));
        }
        assert!(!shard.push_message(ShardMessage {
            from: String::new(),
            topic: "x".into(),
            data: Arc::from(&b""[..]),
        }));
        shard.stop();
        assert!(!shard.push_message(ShardMessage {
            from: String::new(),
            topic: "x".into(),
            data: Arc::from(&b""[..]),
        }));
    }

    #[test]
    fn stop_and_wait_returns_only_after_the_running_tick() {
        let ticks = Arc::new(AtomicU64::new(0));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (open_tx, open_rx) = std::sync::mpsc::channel();
        let shard = Shard::new(
            "gated",
            Gated {
                ticks: Arc::clone(&ticks),
                gate: Some((entered_tx, open_rx)),
            },
            ShardConfig::default(),
        );
        let tick = {
            let shard = Arc::clone(&shard);
            std::thread::spawn(move || shard.run_tick())
        };
        entered_rx.recv().unwrap();
        let stopper = {
            let shard = Arc::clone(&shard);
            std::thread::spawn(move || shard.stop_and_wait())
        };
        // The tick is held at the gate: stop_and_wait cannot have returned.
        std::thread::sleep(Duration::from_millis(100));
        assert!(!stopper.is_finished(), "returned while a tick was running");
        assert!(!shard.is_running());
        open_tx.send(()).unwrap();
        stopper.join().unwrap();
        assert_eq!(ticks.load(Ordering::SeqCst), 1, "the running tick finished");
        tick.join().unwrap();
        shard.run_tick();
        assert_eq!(ticks.load(Ordering::SeqCst), 1, "no tick after the stop");
    }

    #[test]
    fn a_tick_that_waited_for_the_state_does_not_run_after_a_stop() {
        let ticks = Arc::new(AtomicU64::new(0));
        let shard = Shard::new(
            "waiting",
            Gated {
                ticks: Arc::clone(&ticks),
                gate: None,
            },
            ShardConfig::default(),
        );
        // Hold the state while a tick starts, then stop. Whether the tick
        // got past its first check or not, it must not run.
        let waiting = shard.with_state(|_| {
            let waiting = {
                let shard = Arc::clone(&shard);
                std::thread::spawn(move || shard.run_tick())
            };
            std::thread::sleep(Duration::from_millis(100));
            shard.stop();
            waiting
        });
        waiting.join().unwrap();
        assert_eq!(ticks.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn stats_count_ticks_bytes_drops_and_refused_inputs() {
        let shard = Shard::new(
            "stats",
            Counter {
                value: 0,
                finished: false,
            },
            ShardConfig {
                max_input_queue: 2,
                outbound_queue_frames: 2,
                ..ShardConfig::default()
            },
        );
        let reader = shard
            .add_queued_subscriber_authorized(SubscriberId::new("reader"), &ShardAuth::admin())
            .unwrap();
        let _stalled = shard
            .add_queued_subscriber_authorized(SubscriberId::new("stalled"), &ShardAuth::admin())
            .unwrap();
        for i in 0..4 {
            let _ = shard.push_input(SubscriberId::new("reader"), i, None);
        }
        for _ in 0..5 {
            shard.run_tick();
            while reader.pop().is_some() {}
        }
        let s = shard.stats();
        assert_eq!(s.ticks, 5);
        assert_eq!(s.subscribers, 2);
        assert_eq!(s.dropped_inputs_total.queue_full, 2);
        // The stalled queue holds 2 frames. Ticks 3 and 5 find it full and
        // drop the 2 it holds.
        assert_eq!(s.dropped_frames_total, 4);
        // Two subscribers, five ticks, one small JSON snapshot each.
        assert!(s.bytes_total >= 10, "{}", s.bytes_total);
        assert!(s.bytes_per_subscriber.p50 >= 1.0);
        assert_eq!(s.bytes_per_tick.p50, 2.0 * s.bytes_per_subscriber.p50);
        assert!(s.tick_ms.max >= s.encode_ms.max);
        assert_eq!(
            shard.subscriber_ids(),
            vec![
                (SubscriberId::new("reader"), 1),
                (SubscriberId::new("stalled"), 1)
            ]
        );
    }

    #[test]
    fn shard_applies_inputs_on_tick() {
        let shard = Shard::new(
            "test",
            Counter {
                value: 0,
                finished: false,
            },
            ShardConfig::default(),
        );

        let sub_id = SubscriberId::new("p1");
        let seq1 = shard.push_input(sub_id.clone(), 5, None).unwrap();
        let seq2 = shard.push_input(sub_id.clone(), 3, None).unwrap();
        assert_eq!(seq1, 1);
        assert_eq!(seq2, 2);

        shard.run_tick();

        assert_eq!(shard.state.lock().unwrap().value, 8);
        assert_eq!(shard.tick_number(), 1);
    }

    #[test]
    fn shard_stops_when_finished() {
        let shard = Shard::new(
            "test",
            Counter {
                value: 0,
                finished: true,
            },
            ShardConfig::default(),
        );

        shard.run_tick();
        assert!(!shard.is_running());
    }

    #[test]
    fn shard_respects_max_subscribers() {
        let config = ShardConfig {
            max_subscribers: 2,
            ..Default::default()
        };
        let shard: Arc<Shard<Counter>> = Shard::new(
            "t",
            Counter {
                value: 0,
                finished: false,
            },
            config,
        );

        let counter = Arc::new(AtomicU64::new(0));
        let make_sub = |i: u32| -> Subscriber<u64> {
            let c = Arc::clone(&counter);
            Subscriber::new(
                SubscriberId::new(format!("s{i}")),
                Box::new(move |_tick, _bytes| {
                    c.fetch_add(1, Ordering::Relaxed);
                }),
            )
        };

        shard.add_subscriber(make_sub(1)).unwrap();
        shard.add_subscriber(make_sub(2)).unwrap();
        assert!(matches!(
            shard.add_subscriber(make_sub(3)),
            Err(ShardError::Full)
        ));
    }

    #[test]
    fn shard_broadcasts_snapshot_to_subscribers() {
        let shard: Arc<Shard<Counter>> = Shard::new(
            "t",
            Counter {
                value: 0,
                finished: false,
            },
            ShardConfig::default(),
        );

        let received = Arc::new(Mutex::new(Vec::<(u64, Vec<u8>)>::new()));
        let received_clone = Arc::clone(&received);
        let sub = Subscriber::new(
            SubscriberId::new("p1"),
            Box::new(move |tick, bytes| {
                received_clone.lock().unwrap().push((tick, bytes.to_vec()));
            }),
        );
        shard.add_subscriber(sub).unwrap();

        shard.push_input(SubscriberId::new("p1"), 42, None).unwrap();
        shard.run_tick();

        let r = received.lock().unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, 1);
        // JSON format by default: snapshot is "42"
        assert_eq!(r[0].1, b"42");
    }

    #[test]
    fn default_authorize_subscribe_requires_matching_user_id() {
        // The default hook requires the auth user_id to match the subscriber
        // id, so Alice cannot subscribe to Bob's sid.
        let shard: Arc<Shard<Counter>> = Shard::new(
            "t",
            Counter {
                value: 0,
                finished: false,
            },
            ShardConfig::default(),
        );
        let sub = Subscriber::new(SubscriberId::new("bob"), Box::new(|_tick, _bytes| {}));
        let alice = ShardAuth {
            user_id: Some("alice".into()),
            ..Default::default()
        };
        let err = shard.add_subscriber_authorized(sub, &alice);
        assert!(matches!(err, Err(ShardError::Unauthorized(_))));
    }

    #[test]
    fn default_authorize_subscribe_allows_matching_user_id() {
        let shard: Arc<Shard<Counter>> = Shard::new(
            "t",
            Counter {
                value: 0,
                finished: false,
            },
            ShardConfig::default(),
        );
        let sub = Subscriber::new(SubscriberId::new("alice"), Box::new(|_tick, _bytes| {}));
        let alice = ShardAuth {
            user_id: Some("alice".into()),
            ..Default::default()
        };
        shard.add_subscriber_authorized(sub, &alice).unwrap();
    }

    #[test]
    fn default_authorize_subscribe_admin_passes() {
        let shard: Arc<Shard<Counter>> = Shard::new(
            "t",
            Counter {
                value: 0,
                finished: false,
            },
            ShardConfig::default(),
        );
        let sub = Subscriber::new(SubscriberId::new("whoever"), Box::new(|_tick, _bytes| {}));
        let admin = ShardAuth::admin();
        shard.add_subscriber_authorized(sub, &admin).unwrap();
    }

    fn counter() -> Counter {
        Counter {
            value: 0,
            finished: false,
        }
    }

    #[test]
    fn one_flooding_subscriber_does_not_crowd_out_another() {
        let shard: Arc<Shard<Counter>> = Shard::new("t", counter(), ShardConfig::default());
        let a = SubscriberId::new("a");
        let b = SubscriberId::new("b");
        let mut a_rejected = 0;
        for _ in 0..50_000 {
            if shard.push_input(a.clone(), 1, None).is_err() {
                a_rejected += 1;
            }
        }
        assert!(
            a_rejected > 49_000,
            "a's flood was limited ({a_rejected} rejected)"
        );
        shard.push_input(b.clone(), 1_000_000, None).unwrap();

        shard.run_tick();
        let value = shard.state.lock().unwrap().value;
        assert!(
            value >= 1_000_000,
            "b's input was applied on this tick (value {value})"
        );
    }

    #[test]
    fn inputs_over_the_per_tick_limit_wait_for_the_next_tick_in_order() {
        let config = ShardConfig {
            max_inputs_per_subscriber_per_tick: 3,
            ..Default::default()
        };
        let shard: Arc<Shard<Counter>> = Shard::new("t", counter(), config);
        let a = SubscriberId::new("a");
        for i in 0..5 {
            shard.push_input(a.clone(), 10_i64.pow(i), None).unwrap();
        }
        shard
            .push_input(SubscriberId::new("b"), 100_000, None)
            .unwrap();
        shard.run_tick();
        // a: 1 + 10 + 100; b: 100000. a's 1000 and 10000 wait.
        assert_eq!(shard.state.lock().unwrap().value, 100_111);
        assert_eq!(shard.input_queue_len(), 2);
        shard.run_tick();
        assert_eq!(shard.state.lock().unwrap().value, 111_111);
        assert_eq!(shard.input_queue_len(), 0);
    }

    /// A simulation with a 100 ms budget, where an input is the time it
    /// takes in milliseconds. It refuses negative inputs.
    struct Costly {
        used: Duration,
        applied: Vec<(String, i64)>,
        authorized: Arc<AtomicU64>,
    }

    impl SimState for Costly {
        type Input = i64;
        type Snapshot = u64;
        type Error = String;

        fn apply_input(&mut self, id: &SubscriberId, ms: i64, _: Instant) -> Result<(), String> {
            self.used += Duration::from_millis(ms as u64);
            self.applied.push((id.as_str().to_string(), ms));
            Ok(())
        }
        fn tick(&mut self, _: Duration) {}
        fn tick_time(&self) -> Option<TickTime> {
            Some(TickTime {
                used: self.used,
                budget: Duration::from_millis(100),
            })
        }
        fn authorize_input(&self, _: &SubscriberId, _: &ShardAuth, ms: &i64) -> Result<(), String> {
            self.authorized.fetch_add(1, Ordering::Relaxed);
            if *ms < 0 {
                return Err("no".into());
            }
            Ok(())
        }
        fn snapshot(&self) -> u64 {
            0
        }
    }

    fn costly(config: ShardConfig) -> (Arc<Shard<Costly>>, Arc<AtomicU64>) {
        let authorized = Arc::new(AtomicU64::new(0));
        let state = Costly {
            used: Duration::ZERO,
            applied: Vec::new(),
            authorized: Arc::clone(&authorized),
        };
        (Shard::new("t", state, config), authorized)
    }

    #[test]
    fn inputs_do_not_use_up_a_ticks_time() {
        let (shard, _) = costly(ShardConfig {
            max_inputs_per_subscriber_per_tick: 0,
            ..Default::default()
        });
        let tick = || {
            shard.state.lock().unwrap().applied.clear();
            shard.run_tick();
            shard.state.lock().unwrap().applied.clone()
        };
        let of = |id: &str, inputs: &[i64]| -> Vec<(String, i64)> {
            inputs.iter().map(|ms| (id.to_string(), *ms)).collect()
        };
        let a = SubscriberId::new("a");
        for ms in [4, 5, 6, 7] {
            shard.push_input(a.clone(), ms, None).unwrap();
        }
        shard.push_input(SubscriberId::new("b"), 1, None).unwrap();
        // `a` has used 15 ms after three inputs; `b` is not held up.
        assert_eq!(tick(), [of("a", &[4, 5, 6]), of("b", &[1])].concat());
        assert_eq!(shard.input_queue_len(), 1);
        shard.push_input(a.clone(), 8, None).unwrap();
        // The input that waited goes first.
        assert_eq!(tick(), of("a", &[7, 8]));

        // All inputs together stop at half of the budget.
        for i in 0..8 {
            shard
                .push_input(SubscriberId::new(format!("p{i}")), 12, None)
                .unwrap();
        }
        assert_eq!(tick().len(), 5);
        assert_eq!(tick().len(), 3);

        // The server's inputs have no share of their own.
        for _ in 0..3 {
            shard.push_server_input(12).unwrap();
        }
        assert_eq!(tick().len(), 3);
    }

    #[test]
    fn a_refused_input_costs_a_token_and_a_limited_one_is_not_authorized() {
        let (shard, authorized) = costly(ShardConfig {
            input_rate_per_subscriber: 0.001,
            input_burst_per_subscriber: 5.0,
            ..Default::default()
        });
        let id = SubscriberId::new("admin");
        shard
            .add_queued_subscriber_authorized(id.clone(), &ShardAuth::admin())
            .unwrap();
        for i in 0..20 {
            let refused = shard
                .push_input_authorized(id.clone(), -1, None, &ShardAuth::admin())
                .unwrap_err();
            assert_eq!(
                matches!(refused, ShardError::InputRateLimited),
                i >= 5,
                "{refused}"
            );
        }
        assert_eq!(authorized.load(Ordering::Relaxed), 5);
    }

    #[test]
    fn the_token_bucket_refills_over_time() {
        let config = ShardConfig {
            input_rate_per_subscriber: 1000.0,
            input_burst_per_subscriber: 5.0,
            max_queued_inputs_per_subscriber: 0,
            ..Default::default()
        };
        let shard: Arc<Shard<Counter>> = Shard::new("t", counter(), config);
        let a = SubscriberId::new("a");
        let accepted = (0..20)
            .filter(|_| shard.push_input(a.clone(), 1, None).is_ok())
            .count();
        assert_eq!(accepted, 5, "the burst allows 5");
        assert!(matches!(
            shard.push_input(a.clone(), 1, None),
            Err(ShardError::InputRateLimited)
        ));
        std::thread::sleep(Duration::from_millis(10)); // ~10 tokens at 1000/s
        assert!(shard.push_input(a, 1, None).is_ok());
    }

    #[test]
    fn a_stalled_client_does_not_slow_the_tick_or_other_subscribers() {
        use crate::outbound::OutboundQueue;
        let shard: Arc<Shard<Counter>> = Shard::new("t", counter(), ShardConfig::default());

        // A queued subscriber whose writer takes 2 s per frame.
        let slow = OutboundQueue::new(shard.config().outbound());
        let slow_writer = Arc::clone(&slow);
        std::thread::spawn(move || {
            while slow_writer.pop_blocking(Duration::from_secs(5)).is_some() {
                std::thread::sleep(Duration::from_secs(2));
            }
        });
        shard
            .add_subscriber(Subscriber::with_queue(
                SubscriberId::new("slow"),
                Arc::clone(&slow),
            ))
            .unwrap();

        // A healthy direct subscriber counts the frames it gets.
        let got = Arc::new(AtomicU64::new(0));
        let g = Arc::clone(&got);
        shard
            .add_subscriber(Subscriber::new(
                SubscriberId::new("ok"),
                Box::new(move |_t, _b| {
                    g.fetch_add(1, Ordering::Relaxed);
                }),
            ))
            .unwrap();

        let mut worst = Duration::ZERO;
        for _ in 0..100 {
            let start = Instant::now();
            shard.run_tick();
            worst = worst.max(start.elapsed());
        }
        assert!(worst < Duration::from_millis(5), "a tick took {worst:?}");
        assert_eq!(
            got.load(Ordering::Relaxed),
            100,
            "the healthy subscriber got every tick"
        );
        // The slow queue is at its cap with only the newest snapshots.
        assert!(slow.len() <= shard.config().outbound_queue_frames);
        assert!(slow.dropped_snapshots() > 0);
    }

    #[test]
    fn a_subscriber_whose_queue_closes_is_removed() {
        use crate::outbound::OutboundQueue;
        let config = ShardConfig {
            outbound_queue_frames: 2,
            slow_subscriber_timeout: Duration::from_millis(20),
            ..Default::default()
        };
        let shard: Arc<Shard<Counter>> = Shard::new("t", counter(), config);
        let queue: Arc<OutboundQueue> = shard
            .add_queued_subscriber_authorized(SubscriberId::new("admin"), &ShardAuth::admin())
            .unwrap();
        // Nobody drains the queue.
        for _ in 0..3 {
            shard.run_tick();
        }
        assert_eq!(shard.subscriber_count(), 1);
        std::thread::sleep(Duration::from_millis(30));
        shard.run_tick();
        assert!(queue.is_closed());
        assert_eq!(shard.subscriber_count(), 0);
    }

    #[test]
    fn remove_subscriber_closes_its_queue() {
        let shard: Arc<Shard<Counter>> = Shard::new("t", counter(), ShardConfig::default());
        let admin = ShardAuth::admin();
        let q = shard
            .add_queued_subscriber_authorized(SubscriberId::new("x"), &admin)
            .unwrap();
        assert!(shard.remove_subscriber(&SubscriberId::new("x")));
        assert!(q.is_closed());
    }

    fn admin() -> ShardAuth {
        ShardAuth::admin()
    }

    #[test]
    fn each_snapshot_carries_the_subscribers_own_ack() {
        let shard: Arc<Shard<Counter>> = Shard::new("t", counter(), ShardConfig::default());
        let qa = shard
            .add_queued_subscriber_authorized(SubscriberId::new("a"), &admin())
            .unwrap();
        let qb = shard
            .add_queued_subscriber_authorized(SubscriberId::new("b"), &admin())
            .unwrap();
        for seq in 1..=5 {
            shard
                .push_input(SubscriberId::new("a"), 1, Some(seq))
                .unwrap();
        }
        shard
            .push_input(SubscriberId::new("b"), 1, Some(42))
            .unwrap();
        shard.run_tick();

        let fa = qa.pop().unwrap();
        let fb = qb.pop().unwrap();
        assert_eq!((fa.kind, fa.ack), (crate::outbound::FrameKind::Snapshot, 5));
        assert_eq!(fb.ack, 42);
        // The ack persists on later ticks with no new input.
        shard.run_tick();
        assert_eq!(qa.pop().unwrap().ack, 5);
    }

    #[test]
    fn a_failed_apply_sends_a_rejection_before_the_snapshot() {
        struct Picky;
        impl SimState for Picky {
            type Input = i64;
            type Snapshot = u64;
            type Error = String;
            fn apply_input(
                &mut self,
                _s: &SubscriberId,
                i: i64,
                _n: Instant,
            ) -> Result<(), String> {
                if i < 0 {
                    Err("negative".into())
                } else {
                    Ok(())
                }
            }
            fn tick(&mut self, _dt: Duration) {}
            fn snapshot(&self) -> u64 {
                0
            }
        }
        let shard: Arc<Shard<Picky>> = Shard::new("t", Picky, ShardConfig::default());
        let q = shard
            .add_queued_subscriber_authorized(SubscriberId::new("a"), &admin())
            .unwrap();
        shard
            .push_input(SubscriberId::new("a"), -1, Some(7))
            .unwrap();
        shard.run_tick();

        let rej = q.pop().unwrap();
        assert_eq!(rej.kind, crate::outbound::FrameKind::InputRejected);
        let body: crate::wire::InputRejection = serde_json::from_slice(&rej.bytes).unwrap();
        assert_eq!(body.client_seq, Some(7));
        assert_eq!(body.code, "apply_failed");
        // The shard's own text, not its Debug form ("\"negative\"").
        assert_eq!(body.message, "negative");
        // The failed input still counts as processed.
        assert_eq!(q.pop().unwrap().ack, 7);
    }

    /// Admits only tickets whose `realm` claim is "north".
    struct Realm;
    impl SimState for Realm {
        type Input = i64;
        type Snapshot = u64;
        type Error = String;
        fn apply_input(&mut self, _s: &SubscriberId, _i: i64, _n: Instant) -> Result<(), String> {
            Ok(())
        }
        fn tick(&mut self, _dt: Duration) {}
        fn snapshot(&self) -> u64 {
            0
        }
        fn authorize_subscribe(&self, _sid: &SubscriberId, auth: &ShardAuth) -> Result<(), String> {
            match auth.claim("realm").and_then(|v| v.as_str()) {
                Some("north") => Ok(()),
                other => Err(format!("realm {other:?} may not enter")),
            }
        }
    }

    fn with_ticket(shard: &str, sid: &str, exp: u64, realm: &str) -> ShardAuth {
        ShardAuth {
            user_id: Some("u_1".into()),
            ticket: Some(ShardTicket {
                origin: Default::default(),
                shard: shard.into(),
                sid: sid.into(),
                user_id: Some("u_1".into()),
                exp,
                iat: 0,
                claims: serde_json::json!({ "realm": realm }),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn tickets_are_checked_against_the_shard_subscriber_and_clock() {
        let shard: Arc<Shard<Realm>> = Shard::new("zone-3", Realm, ShardConfig::default());
        let later = 4_000_000_000; // 2096
        let sub = |sid: &str| Subscriber::new(SubscriberId::new(sid), Box::new(|_t, _b| {}));
        let unauthorized =
            |r: Result<(), ShardError>| matches!(r, Err(ShardError::Unauthorized(_)));

        // Another shard, another subscriber, expired: refused before the hook.
        assert!(unauthorized(shard.add_subscriber_authorized(
            sub("char_12"),
            &with_ticket("zone-9", "char_12", later, "north")
        )));
        assert!(unauthorized(shard.add_subscriber_authorized(
            sub("char_99"),
            &with_ticket("zone-3", "char_12", later, "north")
        )));
        assert!(unauthorized(shard.add_subscriber_authorized(
            sub("char_12"),
            &with_ticket("zone-3", "char_12", 1, "north")
        )));
        // The game's hook reads the claims: wrong realm refused.
        assert!(unauthorized(shard.add_subscriber_authorized(
            sub("char_12"),
            &with_ticket("zone-3", "char_12", later, "south")
        )));
        // A valid ticket admits a character id that is not the user id.
        shard
            .add_subscriber_authorized(
                sub("char_12"),
                &with_ticket("zone-3", "char_12", later, "north"),
            )
            .unwrap();
        assert_eq!(shard.subscriber_count(), 1);
    }

    #[test]
    fn shard_idle_shutdown() {
        let config = ShardConfig {
            idle_ticks_before_shutdown: 3,
            tick_rate_hz: 0,
            ..Default::default()
        };
        let shard: Arc<Shard<Counter>> = Shard::new(
            "t",
            Counter {
                value: 0,
                finished: false,
            },
            config,
        );

        shard.run_tick();
        shard.run_tick();
        shard.run_tick();
        assert!(!shard.is_running());
    }
}
