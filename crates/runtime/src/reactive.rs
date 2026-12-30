//! Reactive query subscriptions — Convex-style auto-rerunning handlers.
//!
//! A `query()` handler that's mounted via `useReactiveQuery(fnName, args)`
//! on the client gets registered here. During the handler's first run
//! the function runner records every entity (and row id, when known)
//! it touched via `ctx.db.*`. We store that dep set alongside the
//! subscription. On every subsequent change event, we look up which
//! subscriptions depend on the touched entity / row, re-run their
//! handlers under the original subscriber's auth, hash the result,
//! and push it to the subscribed client if the hash changed.
//!
//! ## Why this lives in the runtime
//!
//! Subscriptions need three things to compose:
//!  - `FnOps` to re-invoke the handler.
//!  - `WsHub` to push the new result to the right client.
//!  - The change-event stream (already routed through `WsSseNotifier`).
//! All three live in the runtime, so this module bridges them.
//!
//! ## Auth isolation across re-runs
//!
//! Re-runs use the auth context captured at subscription time, NOT
//! the auth of whoever wrote the mutation that triggered the re-run.
//! That's the only way the handler can run the same policy + tenant
//! gates it ran originally. A Stripe webhook updating an Org row
//! must NOT cause re-evaluation under the webhook's elevated admin
//! auth — the subscriber's view is the subscriber's auth.
//!
//! ## Client-scoped subscription keys
//!
//! `sub_id` is client-minted. Two clients picking the same id
//! (browser back-button, two tabs, app bugs) would collide if we
//! keyed `subs` by sub_id alone — the second register overwrites
//! the first; the first client's re-runs push to the second client's
//! socket; data leaks across sessions. Internal keys are
//! `(client_id, sub_id)` tuples; the protocol still exposes sub_id
//! to the client.
//!
//! ## Bounded worker pool with per-subscription serialization
//!
//! Both initial subscribe runs and change-driven re-runs execute on a
//! bounded worker pool (`PYLON_REACTIVE_WORKERS`, defaulting to
//! `available_parallelism().clamp(2, 8)`). The WS reader thread NEVER
//! blocks on `fn_ops.call`, and one slow handler cannot head-of-line
//! block unrelated subscribers. At most one worker runs a given
//! `(client_id, sub_id)` at a time (concurrent invalidations coalesce
//! into `rerun_on_finish`), preserving strict push ordering per
//! subscription.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use pylon_functions::deps::DepSet;
use pylon_functions::protocol::AuthInfo;
use pylon_sync::{ChangeEvent, ChangeKind};

use crate::ws::WsHub;

/// Internal key. Client-scoped so two clients picking the same
/// `sub_id` don't collide. The protocol still exposes just `sub_id`
/// to the client; we tuple it with `client_id` here.
pub type SubKey = (u64, String);

/// Cap on outstanding subscriptions per client. A buggy client that
/// loops `subscribeReactive` with new sub_ids could otherwise leak
/// registry slots until disconnect. Beyond this cap, new subscribes
/// are refused with a REACTIVE_LIMIT error.
const PER_CLIENT_SUB_CAP: usize = 256;

/// Default cap on the subscriptions of one identity across its connections.
/// `PYLON_REACTIVE_MAX_SUBSCRIPTIONS` changes it.
const DEFAULT_IDENTITY_SUBS: usize = 5_000;

/// Default cap on the bytes of the subscriptions of one identity: ids,
/// function names and args. `PYLON_REACTIVE_MAX_BYTES` changes it.
const DEFAULT_IDENTITY_BYTES: usize = 16 * 1024 * 1024;

/// Default cap on the bytes of one subscription.
/// `PYLON_REACTIVE_MAX_ARGS_BYTES` changes it.
const DEFAULT_SUB_BYTES: usize = 64 * 1024;

/// How many times [`DEFAULT_SUBSCRIBES_PER_MIN`] an identity may re-send
/// subscriptions after reconnects. A page that reconnects every few seconds
/// stays below it.
const REPLAYS_PER_SUBSCRIBE: u32 = 10;

/// Cap on the dirty queue length. Prevents an explosive
/// change-event burst (1k mutations in a tick) from holding
/// megabytes of pending work indefinitely. Once exceeded we drop
/// the OLDEST entries — they'll get rescheduled on the next event
/// touching the sub anyway. Bounded staleness rather than
/// unbounded memory.
const DIRTY_QUEUE_CAP: usize = 10_000;

/// Default cap on new reactive subscriptions per identity (user id, else
/// client IP) per minute. `PYLON_REACTIVE_SUBSCRIBE_PER_MIN` changes it.
/// Separate from the function call limit (`PYLON_FN_RATE_LIMIT_MAX`, 120 a
/// minute by default): one page mounts dozens of subscriptions at once.
const DEFAULT_SUBSCRIBES_PER_MIN: u32 = 600;

/// Default upper/lower bounds for the reactive worker pool when
/// `PYLON_REACTIVE_WORKERS` is unset.
const DEFAULT_MIN_WORKERS: usize = 2;
const DEFAULT_MAX_WORKERS: usize = 8;
const MAX_CONFIGURED_WORKERS: usize = 64;

/// How long a subscription's (identity, function, sub_id, args) stays
/// known, so the client re-sending it after a reconnect is not counted.
const REPLAY_TTL: Duration = Duration::from_secs(10 * 60);

/// Bound on remembered subscriptions. Past it, the expired ones go; if
/// that is not enough, all do (replays are counted again until re-learned).
const REPLAY_CAP: usize = 100_000;

/// A subscription as the client asked for it, for recognizing a replay.
/// The identity, and a hash of the function, `sub_id` and args.
type ReplayKey = (String, u64);

/// One reactive subscription. Cheap to clone (Arc'd at the registry
/// layer, not here) but we keep ownership simple by storing by value.
#[derive(Clone)]
struct Subscription {
    sub_id: String,
    fn_name: String,
    args: serde_json::Value,
    auth: AuthInfo,
    /// WsHub client id of the subscriber. Used by the re-runner to
    /// push the new result back to the right socket.
    client_id: u64,
    /// Whose share this counts toward: the user id, else the client IP.
    identity: Arc<str>,
    /// The size of `sub_id`, `fn_name` and `args`.
    bytes: usize,
    deps: DepSet,
    /// Hash of the last result we sent. `None` means "never sent" —
    /// the next run pushes regardless of hash. Distinguishes "first
    /// push pending" from "value happens to hash to 0".
    last_hash: Option<u64>,
    /// The client had no room for the last result. The next run sends its
    /// result, changed or not.
    unsent: bool,
    /// Monotonic version bumped on every `register_pending` for this
    /// (client_id, sub_id) pair and when its identity changes. The runner
    /// snapshots this with the sub before invoking the handler and re-checks before pushing /
    /// updating state — if the sub was unsubscribed and re-registered
    /// during the run, the old run's result MUST NOT push to the new
    /// logical sub (it would carry stale deps + stale args + a result
    /// computed for a different question). Without versioning, a
    /// rapid resubscribe (React StrictMode double-effect, hook arg
    /// flip during a slow handler) silently delivers the wrong value.
    version: u64,
}

impl Subscription {
    fn key(&self) -> SubKey {
        (self.client_id, self.sub_id.clone())
    }
}

/// Per-subscription state + indexes for fast change-event matching.
/// All mutations go through the single `inner` mutex — never held
/// across `fn_ops.call` or socket I/O.
pub struct ReactiveRegistry {
    inner: Mutex<RegistryInner>,
    /// Wake the re-runner thread when the dirty set transitions
    /// from empty → non-empty. The thread blocks on this condvar
    /// when there's no work — no busy-loop.
    dirty_notify: Condvar,
    fn_ops: Mutex<Option<Arc<dyn pylon_router::FnOps>>>,
    ws_hub: Arc<WsHub>,
    runner_started: AtomicBool,
    /// Cap on new subscriptions per identity. See
    /// [`DEFAULT_SUBSCRIBES_PER_MIN`].
    subscribe_limiter: Mutex<crate::rate_limit::RateLimiter>,
    /// Counts the re-sends that `subscribe_limiter` does not.
    replay_limiter: Mutex<crate::rate_limit::RateLimiter>,
    limits: Limits,
    /// Handlers that may run at once for one identity: half the workers.
    runs_per_identity: AtomicUsize,
    /// Subscriptions admitted recently: key → (client id it was admitted
    /// on, when). A client that reconnects re-sends every subscription;
    /// the first re-send of each on a new connection is not counted.
    replays: Mutex<HashMap<ReplayKey, (u64, std::time::Instant)>>,
    /// When the limiter and `replays` were last pruned.
    last_prune: Mutex<std::time::Instant>,
    /// `FnOps::definitions_generation` when the subscriptions were last
    /// checked against the function definitions. Workers compare it on
    /// wake and at most one worker re-checks subscriptions per reload.
    checked_generation: AtomicU64,
    /// Signals worker threads to exit cleanly when set.
    shutdown: AtomicBool,
}

struct RegistryInner {
    subs: HashMap<SubKey, Subscription>,
    by_entity: HashMap<String, HashSet<SubKey>>,
    by_entity_read: HashMap<String, HashSet<SubKey>>,
    by_row: HashMap<(String, String), HashSet<SubKey>>,
    by_client: HashMap<u64, HashSet<SubKey>>,
    /// Sub keys waiting to be run (initial or re-run). Disjoint from `running` so two workers
    /// never execute the same `(client_id, sub_id)` concurrently.
    dirty: FairQueue,
    /// Handlers that run now, per identity.
    runs: HashMap<Arc<str>, usize>,
    /// Subscriptions and their bytes, per identity.
    usage: HashMap<Arc<str>, Usage>,
    /// Dedup the dirty queue: a sub that's already pending doesn't
    /// get enqueued twice in the same tick.
    pending: HashSet<SubKey>,
    /// Subs whose handler is CURRENTLY executing (or pushing its
    /// result) on a worker thread. Indexed deps for these subs may be
    /// stale (the run is computing fresh deps right now). `on_change`
    /// MUST mark any sub in here for rerun regardless of dep match —
    /// without that, a write that lands between "handler reads" and
    /// "deps get indexed" is invisible to the sub forever.
    running: HashSet<SubKey>,
    /// Subs invalidated (or re-registered) while present in `running`.
    /// Coalesces any number of concurrent writes into a single follow-up
    /// enqueue when the active worker finishes and releases `running`,
    /// preserving strict per-subscription push ordering.
    rerun_on_finish: HashSet<SubKey>,
    /// What waits for room in the queue of each client.
    unsent: HashMap<u64, Unsent>,
}

#[derive(Default)]
struct Unsent {
    /// The `sub_id`s with an unsent result. They run again one at a time as
    /// the client reads, so no result is kept in memory.
    results: VecDeque<String>,
    /// The error frames that wait, by `sub_id`: at most
    /// [`PER_CLIENT_SUB_CAP`].
    errors: VecDeque<(String, String)>,
}

impl RegistryInner {
    /// Forget the waiting error of a subscription: it has a newer answer, or
    /// the client no longer asks.
    fn drop_error(&mut self, client_id: u64, sub_id: &str) {
        if let Some(unsent) = self.unsent.get_mut(&client_id) {
            unsent.errors.retain(|(id, _)| id != sub_id);
        }
    }
}

/// Result of running a reactive handler. Captured by the re-runner;
/// the registry consumes deps + hash for state updates and pushes
/// `value` to the client.
pub struct ReactiveOutcome {
    pub value: serde_json::Value,
    pub deps: DepSet,
    pub hash: u64,
}

/// Outcome of `register_pending` — exposed so the WS handler can
/// surface back-pressure to the client.
#[derive(Debug, PartialEq, Eq)]
pub enum RegisterOutcome {
    /// Sub registered; initial run is queued on the re-runner.
    Queued,
    /// A cap is reached. The text for the client names it.
    OverLimit(String),
}

#[derive(Default, Clone, Copy)]
struct Usage {
    subs: usize,
    bytes: usize,
}

/// The caps on what subscriptions hold in memory.
struct Limits {
    identity_subs: usize,
    identity_bytes: usize,
    sub_bytes: usize,
}

impl Limits {
    fn from_env() -> Self {
        let read = |name: &str, default: usize| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
                .filter(|v| *v > 0)
                .unwrap_or(default)
        };
        Self {
            identity_subs: read("PYLON_REACTIVE_MAX_SUBSCRIPTIONS", DEFAULT_IDENTITY_SUBS),
            identity_bytes: read("PYLON_REACTIVE_MAX_BYTES", DEFAULT_IDENTITY_BYTES),
            sub_bytes: read("PYLON_REACTIVE_MAX_ARGS_BYTES", DEFAULT_SUB_BYTES),
        }
    }
}

/// Waiting subscriptions. Identities take turns, and the subscriptions of one
/// identity run in the order they were added.
#[derive(Default)]
struct FairQueue {
    waiting: HashMap<Arc<str>, VecDeque<SubKey>>,
    /// Every identity with an entry in `waiting`, once.
    turns: VecDeque<Arc<str>>,
    len: usize,
}

impl FairQueue {
    fn len(&self) -> usize {
        self.len
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn push(&mut self, identity: Arc<str>, key: SubKey) {
        self.len += 1;
        match self.waiting.get_mut(&identity) {
            Some(keys) => keys.push_back(key),
            None => {
                self.turns.push_back(Arc::clone(&identity));
                self.waiting.insert(identity, VecDeque::from([key]));
            }
        }
    }

    /// The next subscription of the first identity that `may_run`.
    fn pop(&mut self, may_run: impl Fn(&str) -> bool) -> Option<SubKey> {
        let turn = self.turns.iter().position(|identity| may_run(identity))?;
        let identity = self.turns.remove(turn)?;
        let keys = self.waiting.get_mut(&identity)?;
        let key = keys.pop_front()?;
        self.len -= 1;
        if keys.is_empty() {
            self.waiting.remove(&identity);
        } else {
            self.turns.push_back(identity);
        }
        Some(key)
    }
}

impl ReactiveRegistry {
    pub fn new(ws_hub: Arc<WsHub>) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(RegistryInner {
                subs: HashMap::new(),
                by_entity: HashMap::new(),
                by_entity_read: HashMap::new(),
                by_row: HashMap::new(),
                by_client: HashMap::new(),
                dirty: FairQueue::default(),
                runs: HashMap::new(),
                usage: HashMap::new(),
                pending: HashSet::new(),
                running: HashSet::new(),
                rerun_on_finish: HashSet::new(),
                unsent: HashMap::new(),
            }),
            dirty_notify: Condvar::new(),
            fn_ops: Mutex::new(None),
            ws_hub,
            runner_started: AtomicBool::new(false),
            subscribe_limiter: Mutex::new(crate::rate_limit::RateLimiter::new(
                subscribes_per_min(),
                60,
            )),
            replay_limiter: Mutex::new(crate::rate_limit::RateLimiter::new(
                subscribes_per_min().saturating_mul(REPLAYS_PER_SUBSCRIBE),
                60,
            )),
            limits: Limits::from_env(),
            runs_per_identity: AtomicUsize::new(1),
            replays: Mutex::new(HashMap::new()),
            last_prune: Mutex::new(std::time::Instant::now()),
            checked_generation: AtomicU64::new(0),
            shutdown: AtomicBool::new(false),
        })
    }

    /// Run the subscriptions of these WebSocket clients as their identity
    /// now, and run them again. A subscription keeps the identity it was
    /// made with for its re-runs; after an org switch those results would
    /// come from the org the user left, or carry the role held there.
    pub fn update_identity(&self, clients: &[(u64, pylon_auth::AuthContext)]) -> usize {
        let mut inner = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut updated_keys: Vec<SubKey> = Vec::new();
        for (client_id, auth) in clients {
            let keys: Vec<SubKey> = inner
                .by_client
                .get(client_id)
                .map(|keys| keys.iter().cloned().collect())
                .unwrap_or_default();
            for key in keys {
                if let Some(sub) = inner.subs.get_mut(&key) {
                    sub.auth = auth_info(auth);
                    // A run under way used the old identity: its result is
                    // not sent.
                    sub.version = sub.version.wrapping_add(1);
                    updated_keys.push(key);
                }
            }
        }
        let count = updated_keys.len();
        let mut enqueued = 0usize;
        for key in updated_keys {
            if schedule_dirty_locked(&mut inner, key) {
                enqueued += 1;
            }
        }
        if enqueued == 1 {
            self.dirty_notify.notify_one();
        } else if enqueued > 1 {
            self.dirty_notify.notify_all();
        }
        count
    }

    /// Late-binding for `FnOps` — the function runtime is started
    /// after the registry (the registry feeds into the notifier which
    /// the runtime constructs). Caller wires this once at boot.
    pub fn set_fn_ops(&self, fn_ops: Arc<dyn pylon_router::FnOps>) {
        self.checked_generation
            .store(fn_ops.definitions_generation(), Ordering::SeqCst);
        *self.fn_ops.lock().unwrap() = Some(fn_ops);
    }

    fn current_fn_ops(&self) -> Option<Arc<dyn pylon_router::FnOps>> {
        self.fn_ops.lock().unwrap().as_ref().map(Arc::clone)
    }

    /// Spawn the reactive worker pool. Idempotent — calling twice does
    /// nothing. Called once from `start_server` after the registry is
    /// constructed and `set_fn_ops` is wired.
    pub fn start_runner(self: &Arc<Self>) {
        self.start_runner_with_workers(reactive_worker_count());
    }

    /// Spawn a fixed-size reactive worker pool. Idempotent.
    pub fn start_runner_with_workers(self: &Arc<Self>, workers: usize) {
        if self.runner_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let workers = workers.clamp(1, MAX_CONFIGURED_WORKERS);
        self.runs_per_identity
            .store((workers / 2).max(1), Ordering::SeqCst);
        for i in 0..workers {
            let me = Arc::clone(self);
            thread::Builder::new()
                .name(format!("pylon-reactive-worker-{i}"))
                .spawn(move || me.runner_loop(i))
                .expect("spawn reactive worker");
        }
    }

    /// Signal worker threads to exit once idle.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.dirty_notify.notify_all();
    }

    /// Register a subscription with empty deps + queue its initial
    /// run on the re-runner thread. Returns [`RegisterOutcome`] so
    /// the WS handler knows whether to surface a back-pressure
    /// error to the client.
    ///
    /// Off-thread by design: the WS reader thread MUST return to
    /// reading immediately so socket I/O (ping/pong, broadcast
    /// back-pressure) keeps flowing. Without this discipline a slow
    /// handler would hold the per-client socket mutex for the
    /// duration of the call.
    /// Whether `auth` may subscribe to `fn_name`. The same checks as
    /// `POST /api/fn/<name>`: the function exists and isn't internal
    /// (unless admin) and the caller passes its declared `auth` mode.
    /// Reactive subscriptions re-run on every change, so only `query`
    /// functions qualify. Then the subscription cap for `rate_identity`
    /// (the user id, else the client IP): see
    /// [`DEFAULT_SUBSCRIBES_PER_MIN`]. A subscription re-sent after its
    /// connection ended (the client reconnected) with the same `sub_id` and
    /// `args` has a higher cap of its own. `Err((code, message))` on refusal. With no
    /// function runtime wired yet, the check passes and the first run
    /// reports REACTIVE_UNAVAILABLE as before.
    pub fn check_subscribe(
        &self,
        fn_name: &str,
        auth: &pylon_auth::AuthContext,
        rate_identity: &str,
        client_id: u64,
        sub_id: &str,
        args: &serde_json::Value,
    ) -> Result<(), (String, String)> {
        let Some(fn_ops) = self.current_fn_ops() else {
            return Ok(());
        };
        fn_gate(fn_ops.as_ref(), fn_name, auth)?;
        let bytes = subscription_bytes(sub_id, fn_name, args);
        if bytes > self.limits.sub_bytes {
            return Err((
                "REACTIVE_LIMIT".to_string(),
                format!(
                    "The arguments of a reactive query can have {} bytes. These have {bytes}. \
                     PYLON_REACTIVE_MAX_ARGS_BYTES changes the limit.",
                    self.limits.sub_bytes
                ),
            ));
        }
        let key: ReplayKey = (
            rate_identity.to_string(),
            hash_value(&serde_json::json!([fn_name, sub_id, args])),
        );
        let now = std::time::Instant::now();
        let mut replays = self.replays.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((admitted_on, at)) = replays.get_mut(&key) {
            let reconnected = *admitted_on != client_id
                && now.duration_since(*at) < REPLAY_TTL
                && self.ws_hub.identity_of(*admitted_on).is_none();
            let within_cap = || {
                self.replay_limiter
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .check(rate_identity)
                    .is_ok()
            };
            if reconnected && within_cap() {
                *admitted_on = client_id;
                *at = now;
                return Ok(());
            }
        }
        let limited = self
            .subscribe_limiter
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .check(rate_identity);
        if let Err(retry_after) = limited {
            return Err((
                "RATE_LIMITED".to_string(),
                format!(
                    "Too many new reactive subscriptions; retry in {retry_after}s \
                     (PYLON_REACTIVE_SUBSCRIBE_PER_MIN)"
                ),
            ));
        }
        if replays.len() >= REPLAY_CAP {
            replays.retain(|_, (_, at)| now.duration_since(*at) < REPLAY_TTL);
            if replays.len() >= REPLAY_CAP {
                replays.clear();
            }
        }
        replays.insert(key, (client_id, now));
        Ok(())
    }

    /// Replace the subscription cap (tests).
    #[cfg(test)]
    fn set_subscribes_per_min(&self, max: u32) {
        *self
            .subscribe_limiter
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = crate::rate_limit::RateLimiter::new(max, 60);
        *self
            .replay_limiter
            .lock()
            .unwrap_or_else(|p| p.into_inner()) =
            crate::rate_limit::RateLimiter::new(max * REPLAYS_PER_SUBSCRIBE, 60);
    }

    /// Drop expired limiter windows and remembered subscriptions, at most
    /// once a minute. Called from the re-runner's idle wake.
    fn prune_limits(&self) {
        let mut last = self.last_prune.lock().unwrap_or_else(|p| p.into_inner());
        if last.elapsed() < Duration::from_secs(60) {
            return;
        }
        *last = std::time::Instant::now();
        drop(last);
        for limiter in [&self.subscribe_limiter, &self.replay_limiter] {
            limiter.lock().unwrap_or_else(|p| p.into_inner()).cleanup();
        }
        let now = std::time::Instant::now();
        self.replays
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|_, (_, at)| now.duration_since(*at) < REPLAY_TTL);
    }

    /// Re-check every subscription against the current function
    /// definitions, as at subscribe time. A reload can remove a function,
    /// make it internal, or tighten its `auth` mode; a subscription that
    /// no longer passes is removed and its client gets a `reactive-error`.
    /// Returns how many were removed.
    pub fn revalidate_all(self: &Arc<Self>) -> usize {
        let Some(fn_ops) = self.current_fn_ops() else {
            return 0;
        };
        self.checked_generation
            .store(fn_ops.definitions_generation(), Ordering::SeqCst);
        let snapshot: Vec<(SubKey, String, AuthInfo, u64, u64)> = {
            let inner = self.inner.lock().unwrap();
            inner
                .subs
                .iter()
                .map(|(k, s)| {
                    (
                        k.clone(),
                        s.fn_name.clone(),
                        s.auth.clone(),
                        s.version,
                        s.client_id,
                    )
                })
                .collect()
        };
        let mut removed = 0;
        for (key, fn_name, auth, version, client_id) in snapshot {
            let Err((code, message)) = fn_gate(fn_ops.as_ref(), &fn_name, &auth_context(&auth))
            else {
                continue;
            };
            if self.remove_if_current(&key, version) {
                removed += 1;
                self.push_error(&key.1, client_id, &code, &message);
            }
        }
        removed
    }

    /// Remove the subscription at `key` if it is still the registration
    /// `version`. Returns whether it was removed.
    ///
    /// Does NOT touch `inner.running`: only the worker actively executing
    /// `key` releases its `running` slot (via `RunGuard`), so a concurrent
    /// re-registration can never start a second overlapping execution.
    fn remove_if_current(&self, key: &SubKey, version: u64) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let current = inner.subs.get(key).is_some_and(|s| s.version == version);
        if current {
            remove_locked(&mut inner, key);
        }
        current
    }

    /// Release `key` from `running` once a worker finishes (including its
    /// outbound WS push) and promote any coalesced `rerun_on_finish` mark
    /// onto `dirty`.
    fn finish_run(&self, key: &SubKey, identity: &Arc<str>) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.running.remove(key);
        if let Some(runs) = inner.runs.get_mut(identity) {
            *runs -= 1;
            if *runs == 0 {
                inner.runs.remove(identity);
            }
        }
        if inner.rerun_on_finish.remove(key) {
            enqueue_dirty_locked(&mut inner, key.clone());
        }
        // The identity can run another of its subscriptions now.
        if !inner.dirty.is_empty() {
            self.dirty_notify.notify_one();
        }
    }

    /// Revalidate subscriptions at most once per function-definition reload
    /// across all workers in the pool.
    fn maybe_revalidate_on_reload(self: &Arc<Self>) {
        let Some(ops) = self.current_fn_ops() else {
            return;
        };
        let gen = ops.definitions_generation();
        if self.checked_generation.swap(gen, Ordering::SeqCst) != gen {
            self.revalidate_all();
        }
    }

    #[cfg(test)]
    fn register_pending(
        &self,
        sub_id: String,
        fn_name: String,
        args: serde_json::Value,
        auth: AuthInfo,
        client_id: u64,
    ) -> RegisterOutcome {
        let identity = format!("client:{client_id}");
        self.register(&identity, sub_id, fn_name, args, auth, client_id)
    }

    /// Add a subscription and queue its first run. It runs as the identity
    /// the connection has now; `auth` is used only when the hub does not
    /// hold the client. It counts toward the share of `rate_identity`, as in
    /// [`Self::check_subscribe`].
    pub fn register(
        &self,
        rate_identity: &str,
        sub_id: String,
        fn_name: String,
        args: serde_json::Value,
        auth: AuthInfo,
        client_id: u64,
    ) -> RegisterOutcome {
        let key: SubKey = (client_id, sub_id.clone());
        let mut inner = self.inner.lock().unwrap();
        // Read under the lock. An identity change sets the connection's
        // identity first and calls `update_identity` after, so either this
        // read finds the new one or that call finds this subscription.
        let auth = self
            .ws_hub
            .identity_of(client_id)
            .map_or(auth, |now| auth_info(&now));
        // Per-client cap: bounded by PER_CLIENT_SUB_CAP. Replacing an
        // existing sub doesn't count toward the cap (idempotent
        // re-register). Genuine new subs above the cap get refused.
        if !inner.subs.contains_key(&key) {
            let existing = inner
                .by_client
                .get(&client_id)
                .map(|s| s.len())
                .unwrap_or(0);
            if existing >= PER_CLIENT_SUB_CAP {
                return RegisterOutcome::OverLimit(format!(
                    "One connection can have {PER_CLIENT_SUB_CAP} reactive queries."
                ));
            }
        }
        let identity: Arc<str> = Arc::from(rate_identity);
        let bytes = subscription_bytes(&sub_id, &fn_name, &args);
        let mut usage = inner.usage.get(&identity).copied().unwrap_or_default();
        if let Some(replaced) = inner.subs.get(&key).filter(|s| s.identity == identity) {
            usage.subs -= 1;
            usage.bytes -= replaced.bytes;
        }
        if usage.subs >= self.limits.identity_subs {
            return RegisterOutcome::OverLimit(format!(
                "One user or address can have {} reactive queries. \
                 PYLON_REACTIVE_MAX_SUBSCRIPTIONS changes the limit.",
                self.limits.identity_subs
            ));
        }
        if usage.bytes + bytes > self.limits.identity_bytes {
            return RegisterOutcome::OverLimit(format!(
                "The reactive queries of one user or address can have {} bytes of arguments. \
                 PYLON_REACTIVE_MAX_BYTES changes the limit.",
                self.limits.identity_bytes
            ));
        }
        // Bump version on every register so any in-flight run for
        // the old logical sub is detected + discarded before its
        // result lands. Without this, a rapid resubscribe (React
        // arg-flip during a slow handler) silently delivers the
        // OLD sub's result to the NEW sub's React subscriber.
        let prev_version = inner.subs.get(&key).map(|s| s.version).unwrap_or(0);
        if inner.subs.contains_key(&key) {
            remove_locked(&mut inner, &key);
        }
        let sub = Subscription {
            sub_id,
            fn_name,
            args,
            auth,
            client_id,
            identity,
            bytes,
            deps: DepSet::new(),
            last_hash: None,
            unsent: false,
            version: prev_version.wrapping_add(1),
        };
        inner.drop_error(client_id, &key.1);
        // by_entity / by_row stay empty until the first run captures deps.
        insert_locked(&mut inner, sub);
        if schedule_dirty_locked(&mut inner, key) {
            self.dirty_notify.notify_one();
        }
        RegisterOutcome::Queued
    }

    pub fn unsubscribe(self: &Arc<Self>, client_id: u64, sub_id: &str) {
        let mut inner = self.inner.lock().unwrap();
        remove_locked(&mut inner, &(client_id, sub_id.to_string()));
        inner.drop_error(client_id, sub_id);
        drop(inner);
        // This can have been the run that starts the next one.
        self.continue_unsent(client_id);
    }

    /// Tear down every subscription owned by `client_id`. Called from
    /// the WS handler when the connection closes — without this,
    /// re-runs would keep firing for a socket nobody reads. Call it after
    /// the hub has removed the client, so nothing waits for it again.
    pub fn disconnect_client(&self, client_id: u64) {
        let mut inner = self.inner.lock().unwrap();
        inner.unsent.remove(&client_id);
        let keys: Vec<SubKey> = inner
            .by_client
            .get(&client_id)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default();
        for k in keys {
            remove_locked(&mut inner, &k);
        }
    }

    /// Called by `WsSseNotifier::notify` on every change event. Finds
    /// subs whose deps overlap and marks them dirty for re-run.
    ///
    /// Special case: any sub currently in `running` is dirtied
    /// REGARDLESS of dep match. While the handler is executing, its
    /// deps haven't been indexed yet — a write landing in that
    /// window would be invisible to the dep-based match path and
    /// never trigger a re-run. Marking running subs dirty
    /// unconditionally is the conservative fix: at worst it causes
    /// a redundant re-run when the write didn't actually affect the
    /// handler's reads; the alternative is the silent-staleness bug
    /// codex P1.1 caught against the previous design.
    pub fn on_change(&self, event: &ChangeEvent) {
        let mut inner = self.inner.lock().unwrap();
        let mut to_mark: Vec<SubKey> = Vec::new();

        // Row-level matches: exact (entity, row_id) intersection.
        if let Some(row_subs) = inner
            .by_row
            .get(&(event.entity.clone(), event.row_id.clone()))
        {
            for k in row_subs {
                to_mark.push(k.clone());
            }
        }

        // List/query reads depend on every row in their entity, including
        // when the handler also reads individual rows. Deletes retain the
        // conservative invalidation of all subscriptions for the entity.
        let entity_index = if matches!(event.kind, ChangeKind::Delete) {
            &inner.by_entity
        } else {
            &inner.by_entity_read
        };
        if let Some(entity_subs) = entity_index.get(&event.entity) {
            to_mark.extend(entity_subs.iter().cloned());
        }

        // In-flight runs: any sub whose handler is currently
        // executing gets dirtied. The runner hasn't committed deps
        // yet, so by_entity/by_row don't reflect what the handler is
        // reading. Conservatively re-queue every running sub on
        // every change.
        for k in inner.running.iter() {
            to_mark.push(k.clone());
        }

        if to_mark.is_empty() {
            return;
        }
        let mut newly_dirty = 0usize;
        for k in to_mark {
            if schedule_dirty_locked(&mut inner, k) {
                newly_dirty += 1;
            }
        }
        if newly_dirty == 1 {
            self.dirty_notify.notify_one();
        } else if newly_dirty > 1 {
            self.dirty_notify.notify_all();
        }
    }

    /// Worker thread body. Sleeps on the condvar until something goes dirty,
    /// then pops a subscription that is not currently running on any other
    /// worker, runs it, commits fresh deps/hash, pushes any changed result,
    /// and releases the `running` slot via `RunGuard`.
    fn runner_loop(self: Arc<Self>, worker_id: usize) {
        loop {
            // Leave queued subscriptions pending until their handler starts.
            // Only active handlers need the concurrent-change guard.
            let sub = {
                let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                let limit = self.runs_per_identity.load(Ordering::SeqCst);
                loop {
                    let next = {
                        let RegistryInner { dirty, runs, .. } = &mut *inner;
                        dirty.pop(|identity| runs.get(identity).map_or(true, |n| *n < limit))
                    };
                    let Some(key) = next else {
                        if self.shutdown.load(Ordering::SeqCst) {
                            return;
                        }
                        inner = self
                            .dirty_notify
                            .wait_timeout(inner, Duration::from_secs(5))
                            .unwrap_or_else(|p| p.into_inner())
                            .0;
                        if self.shutdown.load(Ordering::SeqCst) && inner.dirty.is_empty() {
                            return;
                        }
                        if worker_id == 0 {
                            drop(inner);
                            self.maybe_revalidate_on_reload();
                            self.prune_limits();
                            inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                        }
                        continue;
                    };
                    // Unsubscribe leaves stale queue entries. A later
                    // registration can reuse the same key, so consume it
                    // only while pending to avoid a duplicate run.
                    if !inner.pending.remove(&key) {
                        continue;
                    }
                    // Defensive guard: if another worker somehow holds `key`,
                    // defer to `rerun_on_finish` rather than running concurrently.
                    if inner.running.contains(&key) {
                        inner.rerun_on_finish.insert(key);
                        continue;
                    }
                    if let Some(sub) = inner.subs.get(&key).cloned() {
                        inner.running.insert(key);
                        *inner.runs.entry(Arc::clone(&sub.identity)).or_default() += 1;
                        break sub;
                    }
                }
            };

            let key = sub.key();
            let _run_guard = RunGuard {
                registry: &self,
                key: key.clone(),
                identity: Arc::clone(&sub.identity),
            };
            // Every run passes the subscribe-time gate again: a reload
            // may have removed the function or tightened its `auth`
            // mode since the subscription was checked.
            if let Some(fn_ops) = self.current_fn_ops() {
                if let Err((code, message)) =
                    fn_gate(fn_ops.as_ref(), &sub.fn_name, &auth_context(&sub.auth))
                {
                    if self.remove_if_current(&key, sub.version) {
                        self.push_error(&sub.sub_id, sub.client_id, &code, &message);
                    }
                    continue;
                }
            }
            let outcome = self.run_handler(&sub.fn_name, sub.args.clone(), sub.auth.clone());
            match outcome {
                HandlerResult::Ok(outcome) => {
                    // Re-check that the sub still exists AND has
                    // the same version we ran against. A stale
                    // run (unsubscribed mid-run, or re-registered
                    // with new args mid-run) must NOT push its
                    // result — it would deliver the OLD answer
                    // to either nobody or, worse, to the NEW
                    // logical sub. Codex P1.2.
                    let should_push = {
                        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                        let current = inner.subs.get(&key).filter(|s| s.version == sub.version);
                        if let Some(current) = current {
                            let changed = current.unsent || sub.last_hash != Some(outcome.hash);
                            // Update state INSIDE the lock so the new
                            // deps are visible to the next on_change.
                            update_deps_and_hash_locked(&mut inner, &key, &outcome);
                            // An unchanged result sends no frame, so an
                            // error that waits is still the last answer.
                            if changed {
                                inner.drop_error(key.0, &key.1);
                            }
                            changed
                        } else {
                            false
                        }
                    };
                    if should_push {
                        self.push_result(&key, &outcome.value);
                    }
                }
                HandlerResult::Err { code, message } => {
                    // Same version + currency check before
                    // pushing an error frame — don't surface a
                    // stale error to a freshly re-registered sub.
                    let still_current = {
                        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                        inner
                            .subs
                            .get(&key)
                            .map(|s| s.version == sub.version)
                            .unwrap_or(false)
                    };
                    if !still_current {
                        continue;
                    }
                    // Initial-run errors get surfaced as a
                    // reactive-error frame so the React hook can
                    // stop spinning. Re-run errors (where we'd
                    // already pushed a successful result) get
                    // logged + dropped — the client keeps showing
                    // the last good value rather than flipping to
                    // an error state on a transient handler glitch.
                    if sub.last_hash.is_none() || sub.unsent {
                        self.push_error(&sub.sub_id, sub.client_id, &code, &message);
                    }
                }
                HandlerResult::RuntimeUnavailable => {
                    let still_current = {
                        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                        inner
                            .subs
                            .get(&key)
                            .map(|s| s.version == sub.version)
                            .unwrap_or(false)
                    };
                    if !still_current {
                        continue;
                    }
                    if sub.last_hash.is_none() || sub.unsent {
                        self.push_error(
                            &sub.sub_id,
                            sub.client_id,
                            "REACTIVE_UNAVAILABLE",
                            "function runtime not configured",
                        );
                    }
                }
            }
        }
    }

    fn run_handler(&self, fn_name: &str, args: serde_json::Value, auth: AuthInfo) -> HandlerResult {
        let fn_ops = {
            let guard = self.fn_ops.lock().unwrap();
            guard.as_ref().map(Arc::clone)
        };
        let Some(fn_ops) = fn_ops else {
            return HandlerResult::RuntimeUnavailable;
        };
        let guard = pylon_functions::deps::enter();
        let result = fn_ops.call(fn_name, args, auth, None, None, None);
        let deps = guard.take();
        match result {
            Ok((value, _trace)) => {
                let hash = hash_value(&value);
                HandlerResult::Ok(ReactiveOutcome { value, deps, hash })
            }
            Err(e) => {
                tracing::warn!(
                    "[reactive] handler {fn_name} failed: {} {}",
                    e.code,
                    e.message
                );
                HandlerResult::Err {
                    code: e.code,
                    message: e.message,
                }
            }
        }
    }

    fn push_result(&self, key: &SubKey, value: &serde_json::Value) {
        let (client_id, sub_id) = key;
        if self
            .ws_hub
            .offer_text_to(*client_id, &result_frame(sub_id, value))
        {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(sub) = inner.subs.get_mut(key) else {
            return;
        };
        sub.unsent = true;
        let results = &mut inner.unsent.entry(*client_id).or_default().results;
        if !results.contains(sub_id) {
            results.push_back(sub_id.clone());
        }
    }

    /// When something waits for the client, go on as soon as its queue has
    /// room. Every finished run and every removed subscription calls this, so
    /// a scheduled run that never starts does not stop the ones after it.
    fn continue_unsent(self: &Arc<Self>, client_id: u64) {
        let waits = |inner: &RegistryInner| inner.unsent.contains_key(&client_id);
        if !waits(&self.inner.lock().unwrap_or_else(|p| p.into_inner())) {
            return;
        }
        let registry = Arc::downgrade(self);
        self.ws_hub.when_room(client_id, move || {
            if let Some(registry) = registry.upgrade() {
                registry.run_next_unsent(client_id);
            }
        });
    }

    /// Send the errors that wait, then run the next query with an unsent
    /// result.
    fn run_next_unsent(self: &Arc<Self>, client_id: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(unsent) = inner.unsent.get_mut(&client_id) else {
            return;
        };
        while let Some((_, frame)) = unsent.errors.front() {
            if !self.ws_hub.offer_text_to(client_id, frame) {
                drop(inner);
                return self.continue_unsent(client_id);
            }
            unsent.errors.pop_front();
        }
        while let Some(sub_id) = inner
            .unsent
            .get_mut(&client_id)
            .and_then(|unsent| unsent.results.pop_front())
        {
            let key = (client_id, sub_id);
            // Another run can have sent a result since.
            if inner.subs.get(&key).is_some_and(|sub| sub.unsent) {
                if schedule_dirty_locked(&mut inner, key) {
                    self.dirty_notify.notify_one();
                }
                return;
            }
        }
        inner.unsent.remove(&client_id);
    }

    /// Send a `reactive-error`. It waits when the client has no room.
    pub(crate) fn push_error(
        self: &Arc<Self>,
        sub_id: &str,
        client_id: u64,
        code: &str,
        message: &str,
    ) {
        let frame = serde_json::json!({
            "type": "reactive-error",
            "sub_id": sub_id,
            "code": code,
            "message": message,
        })
        .to_string();
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.drop_error(client_id, sub_id);
        if !self.ws_hub.offer_text_to(client_id, &frame) {
            let errors = &mut inner.unsent.entry(client_id).or_default().errors;
            if errors.len() < PER_CLIENT_SUB_CAP {
                errors.push_back((sub_id.to_string(), frame));
            } else {
                // Ends the client: it asks for more than it reads.
                self.ws_hub.send_text_to(client_id, &frame);
            }
        }
        drop(inner);
        self.continue_unsent(client_id);
    }

    /// Count subs — diagnostic.
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().subs.len()
    }

    /// Whether anything is registered — diagnostic.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

struct RunGuard<'a> {
    registry: &'a Arc<ReactiveRegistry>,
    key: SubKey,
    identity: Arc<str>,
}

impl Drop for RunGuard<'_> {
    fn drop(&mut self) {
        self.registry.finish_run(&self.key, &self.identity);
        self.registry.continue_unsent(self.key.0);
    }
}

/// The subscribe-time checks for `fn_name` under `auth`: registered, not
/// internal (unless unscoped global admin), the declared `auth` mode passes,
/// and a query.
fn fn_gate(
    fn_ops: &dyn pylon_router::FnOps,
    fn_name: &str,
    auth: &pylon_auth::AuthContext,
) -> Result<(), (String, String)> {
    let not_found = || {
        (
            "FN_NOT_FOUND".to_string(),
            format!("Function \"{fn_name}\" is not registered"),
        )
    };
    let def = match fn_ops.get_fn(fn_name) {
        Some(d) if !pylon_router::may_call_over_http(&d, auth) => return Err(not_found()),
        Some(d) => d,
        None => return Err(not_found()),
    };
    if let Some((_status, code, message)) =
        pylon_router::fn_auth_error(fn_name, pylon_router::check_fn_auth(def.auth, auth))
    {
        return Err((code.to_string(), message));
    }
    if def.fn_type != pylon_functions::protocol::FnType::Query {
        return Err((
            "NOT_A_QUERY".to_string(),
            format!("\"{fn_name}\" is not a query — only queries can be subscribed to"),
        ));
    }
    Ok(())
}

/// The identity a subscription runs under. Carries the roles, so role-based
/// policies answer the same on a re-run as on the first run.
pub(crate) fn auth_info(auth: &pylon_auth::AuthContext) -> AuthInfo {
    AuthInfo {
        user_id: auth.user_id.clone(),
        is_admin: auth.is_admin,
        tenant_id: auth.tenant_id.clone(),
        roles: auth.roles.clone(),
        is_guest: auth.is_guest,
        elevated: false,
    }
}

/// The identity a subscription runs under, as an `AuthContext` for the
/// function gate.
fn auth_context(info: &AuthInfo) -> pylon_auth::AuthContext {
    pylon_auth::AuthContext {
        user_id: info.user_id.clone(),
        is_admin: info.is_admin,
        is_guest: info.is_guest,
        roles: info.roles.clone(),
        tenant_id: info.tenant_id.clone(),
        api_key_id: None,
        api_key_scopes: None,
        is_trusted_device: false,
        is_jwt: false,
    }
}

fn subscribes_per_min() -> u32 {
    std::env::var("PYLON_REACTIVE_SUBSCRIBE_PER_MIN")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_SUBSCRIBES_PER_MIN)
}

fn reactive_worker_count() -> usize {
    std::env::var("PYLON_REACTIVE_WORKERS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v > 0)
        .map(|v| v.min(MAX_CONFIGURED_WORKERS))
        .unwrap_or_else(|| {
            thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .clamp(DEFAULT_MIN_WORKERS, DEFAULT_MAX_WORKERS)
        })
}

enum HandlerResult {
    Ok(ReactiveOutcome),
    Err { code: String, message: String },
    RuntimeUnavailable,
}

/// Schedule `key` for execution. If `key` is already active on a worker,
/// mark it in `rerun_on_finish` so it is re-enqueued when that worker
/// finishes (preserving strict per-subscription push ordering). Returns
/// `true` iff a new entry was pushed onto `inner.dirty`.
fn schedule_dirty_locked(inner: &mut RegistryInner, key: SubKey) -> bool {
    if inner.running.contains(&key) {
        inner.rerun_on_finish.insert(key);
        return false;
    }
    enqueue_dirty_locked(inner, key)
}

fn enqueue_dirty_locked(inner: &mut RegistryInner, key: SubKey) -> bool {
    let Some(identity) = inner.subs.get(&key).map(|s| Arc::clone(&s.identity)) else {
        return false;
    };
    if !inner.pending.insert(key.clone()) {
        return false;
    }
    // Dirty queue length is naturally bounded by total subs (each
    // sub appears at most once thanks to the pending dedupe set).
    // Total subs is bounded by PER_CLIENT_SUB_CAP × max connections,
    // so even a million-client cluster would max out at ~256M dirty
    // entries — far above DIRTY_QUEUE_CAP. Hitting the cap means
    // something pathological (handler loop generating writes that
    // dirty every sub). Log loudly + accept the entry rather than
    // drop, because dropping would PERMANENTLY desync a sub whose
    // only triggering event came during the overflow window. Codex
    // P1.3: previous "drop oldest" semantic violated the "rerun on
    // every dep change" contract.
    if inner.dirty.len() >= DIRTY_QUEUE_CAP {
        tracing::warn!(
            "[reactive] dirty queue over soft cap ({DIRTY_QUEUE_CAP}) — accepting anyway to preserve re-run contract; investigate handler-induced write storms"
        );
    }
    inner.dirty.push(identity, key);
    true
}

/// Commit fresh deps + hash for `key`. Caller must hold the inner
/// mutex. Runs the standard "drop old indexes, install new" dance.
/// Preserves the version field (which only `register_pending`
/// mutates) so the runner's version check can detect mid-run
/// resubscribes.
fn update_deps_and_hash_locked(inner: &mut RegistryInner, key: &SubKey, outcome: &ReactiveOutcome) {
    let Some(sub_cloned) = inner.subs.get(key).cloned() else {
        return;
    };
    // A change during execution can already have scheduled another run.
    // Replacing dependency indexes must keep that pending / rerun work.
    let pending = inner.pending.contains(key);
    let rerun = inner.rerun_on_finish.contains(key);
    remove_locked(inner, key);
    if pending {
        inner.pending.insert(key.clone());
    }
    if rerun {
        inner.rerun_on_finish.insert(key.clone());
    }
    let new_sub = Subscription {
        deps: outcome.deps.clone(),
        last_hash: Some(outcome.hash),
        unsent: false,
        ..sub_cloned
    };
    insert_locked(inner, new_sub);
}

/// The memory a subscription takes in the registry.
fn subscription_bytes(sub_id: &str, fn_name: &str, args: &serde_json::Value) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(sub_id.len() + fn_name.len());
    serde_json::to_writer(&mut count, args).expect("counting JSON bytes cannot fail");
    count.0
}

/// Add a subscription that `inner` does not hold.
fn insert_locked(inner: &mut RegistryInner, sub: Subscription) {
    index_locked(inner, &sub);
    let usage = inner.usage.entry(Arc::clone(&sub.identity)).or_default();
    usage.subs += 1;
    usage.bytes += sub.bytes;
    inner.subs.insert(sub.key(), sub);
}

fn index_locked(inner: &mut RegistryInner, sub: &Subscription) {
    let key = sub.key();
    for entity in &sub.deps.entities {
        inner
            .by_entity
            .entry(entity.clone())
            .or_default()
            .insert(key.clone());
        if sub.deps.reads_entity(entity) {
            inner
                .by_entity_read
                .entry(entity.clone())
                .or_default()
                .insert(key.clone());
        }
    }
    for row in &sub.deps.rows {
        inner
            .by_row
            .entry(row.clone())
            .or_default()
            .insert(key.clone());
    }
    inner
        .by_client
        .entry(sub.client_id)
        .or_default()
        .insert(key);
}

fn remove_locked(inner: &mut RegistryInner, key: &SubKey) {
    let Some(sub) = inner.subs.remove(key) else {
        return;
    };
    if let Some(usage) = inner.usage.get_mut(&sub.identity) {
        usage.subs -= 1;
        usage.bytes -= sub.bytes;
        if usage.subs == 0 {
            inner.usage.remove(&sub.identity);
        }
    }
    for entity in &sub.deps.entities {
        if let Some(subs) = inner.by_entity_read.get_mut(entity) {
            subs.remove(key);
            if subs.is_empty() {
                inner.by_entity_read.remove(entity);
            }
        }
        if let Some(s) = inner.by_entity.get_mut(entity) {
            s.remove(key);
            if s.is_empty() {
                inner.by_entity.remove(entity);
            }
        }
    }
    for row in &sub.deps.rows {
        if let Some(s) = inner.by_row.get_mut(row) {
            s.remove(key);
            if s.is_empty() {
                inner.by_row.remove(row);
            }
        }
    }
    if let Some(s) = inner.by_client.get_mut(&sub.client_id) {
        s.remove(key);
        if s.is_empty() {
            inner.by_client.remove(&sub.client_id);
        }
    }
    inner.pending.remove(key);
    inner.rerun_on_finish.remove(key);
    // Leave the queue entry in place. The runner skips it when this
    // key is no longer pending.
}

fn hash_value(value: &serde_json::Value) -> u64 {
    use std::hash::Hasher;
    struct HashWriter(std::collections::hash_map::DefaultHasher);
    impl std::io::Write for HashWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.write(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = HashWriter(std::collections::hash_map::DefaultHasher::new());
    serde_json::to_writer(&mut writer, value).expect("JSON hashing cannot fail");
    writer.0.finish()
}

fn result_frame(sub_id: &str, value: &serde_json::Value) -> String {
    #[derive(serde::Serialize)]
    struct ResultFrame<'a> {
        result: &'a serde_json::Value,
        sub_id: &'a str,
        #[serde(rename = "type")]
        kind: &'static str,
    }
    serde_json::to_string(&ResultFrame {
        result: value,
        sub_id,
        kind: "reactive-result",
    })
    .expect("JSON result serialization cannot fail")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_policy::PolicyEngine;

    #[test]
    fn result_hash_and_frame_preserve_serialized_bytes() {
        use std::hash::Hasher;
        let values = [
            serde_json::Value::Null,
            serde_json::json!(true),
            serde_json::json!([0, -1, u64::MAX, 1.25, -0.0, 1e100]),
            serde_json::json!({"text": "\"\\\n\tこんにちは", "nested": [{"a": [], "b": {}}]}),
            serde_json::json!({"rows": (0..1024).map(|i| serde_json::json!({"id": i, "body": "x".repeat(2048)})).collect::<Vec<_>>()}),
        ];
        for value in values {
            let mut previous = std::collections::hash_map::DefaultHasher::new();
            previous.write(value.to_string().as_bytes());
            assert_eq!(hash_value(&value), previous.finish());
            let sub_id = "subscription\"\\\nα";
            let expected =
                serde_json::json!({"type": "reactive-result", "sub_id": sub_id, "result": &value})
                    .to_string();
            assert_eq!(result_frame(sub_id, &value), expected);
        }
    }

    fn make_hub() -> Arc<WsHub> {
        let manifest = pylon_kernel::AppManifest::default();
        let auth_user = manifest.auth.user.clone();
        WsHub::new(
            Arc::new(PolicyEngine::from_manifest(&manifest)),
            Arc::new(manifest),
            auth_user,
        )
    }

    fn dep_set(entities: &[&str], rows: &[(&str, &str)]) -> DepSet {
        let mut d = DepSet::new();
        for e in entities {
            d.entities.insert((*e).to_string());
        }
        for (e, r) in rows {
            d.rows.insert(((*e).to_string(), (*r).to_string()));
        }
        d
    }

    fn make_outcome(deps: DepSet, value: serde_json::Value) -> ReactiveOutcome {
        let hash = hash_value(&value);
        ReactiveOutcome { value, deps, hash }
    }

    fn make_auth() -> AuthInfo {
        AuthInfo {
            user_id: Some("u1".into()),
            is_admin: false,
            tenant_id: Some("t1".into()),
            roles: Vec::new(),
            is_guest: false,
            elevated: false,
        }
    }

    fn trace(fn_name: &str) -> pylon_functions::trace::FnTrace {
        pylon_functions::trace::FnTrace {
            call_id: "t".into(),
            fn_name: fn_name.into(),
            fn_type: pylon_functions::protocol::FnType::Query,
            user_id: None,
            started_at: 0,
            duration_ms: 0.0,
            outcome: pylon_functions::trace::FnOutcome::Ok { value: None },
            ops: vec![],
            ops_omitted: 0,
            schedules_omitted: 0,
            stream_bytes: 0,
            stream_chunks: 0,
            schedules: vec![],
            raw_response: Default::default(),
        }
    }

    fn dummy_change(entity: &str, row_id: &str, kind: ChangeKind) -> ChangeEvent {
        ChangeEvent {
            seq: 1,
            entity: entity.into(),
            row_id: row_id.into(),
            kind,
            data: None,
            prev_data: None,
            timestamp: "".into(),
        }
    }

    /// Directly install a sub at "ready" state for change-matching tests
    /// (bypasses the runner since there's no fn_ops in unit tests).
    fn install_sub_with_deps(
        reg: &Arc<ReactiveRegistry>,
        client_id: u64,
        sub_id: &str,
        deps: DepSet,
    ) {
        let mut inner = reg.inner.lock().unwrap();
        let sub = Subscription {
            sub_id: sub_id.to_string(),
            fn_name: "f".into(),
            args: serde_json::json!({}),
            auth: make_auth(),
            client_id,
            identity: Arc::from(format!("client:{client_id}")),
            bytes: 0,
            deps,
            last_hash: Some(0),
            unsent: false,
            version: 1,
        };
        insert_locked(&mut inner, sub);
    }

    /// FnOps with fixed definitions; never called by these tests.
    struct DefsOnly(Vec<pylon_functions::registry::FnDef>);

    impl pylon_router::FnOps for DefsOnly {
        fn get_fn(&self, name: &str) -> Option<pylon_functions::registry::FnDef> {
            self.0.iter().find(|d| d.name == name).cloned()
        }
        fn list_fns(&self) -> Vec<pylon_functions::registry::FnDef> {
            self.0.clone()
        }
        fn call(
            &self,
            _fn_name: &str,
            _args: serde_json::Value,
            _auth: AuthInfo,
            _on_stream: Option<pylon_functions::runner::StreamCallback>,
            _request: Option<pylon_functions::protocol::RequestInfo>,
            _stream_id: Option<String>,
        ) -> Result<
            (serde_json::Value, pylon_functions::trace::FnTrace),
            pylon_functions::runner::FnCallError,
        > {
            unreachable!("check_subscribe never runs the function")
        }
        fn recent_traces(&self, _limit: usize) -> Vec<pylon_functions::trace::FnTrace> {
            vec![]
        }
    }

    fn def(
        name: &str,
        fn_type: pylon_functions::protocol::FnType,
        auth: pylon_functions::registry::FnAuthMode,
        internal: bool,
    ) -> pylon_functions::registry::FnDef {
        pylon_functions::registry::FnDef {
            name: name.into(),
            fn_type,
            args_schema: None,
            internal,
            auth,
            timeout_secs: None,
        }
    }

    /// Prior vuln: `reactive-subscribe` over the WebSocket ran any function
    /// by name for any connection, anonymous included: no `auth` mode
    /// check, internal functions reachable, and mutations/actions run on
    /// subscribe and again on every change.
    #[test]
    fn subscribe_applies_the_function_gate() {
        use pylon_auth::AuthContext;
        use pylon_functions::protocol::FnType;
        use pylon_functions::registry::FnAuthMode;
        let reg = ReactiveRegistry::new(make_hub());
        reg.set_fn_ops(Arc::new(DefsOnly(vec![
            def("publicFeed", FnType::Query, FnAuthMode::Public, false),
            def("myInbox", FnType::Query, FnAuthMode::User, false),
            def("adminStats", FnType::Query, FnAuthMode::Admin, false),
            def("internalQuery", FnType::Query, FnAuthMode::Public, true),
            def("deleteAll", FnType::Mutation, FnAuthMode::Public, false),
            def("sendEmail", FnType::Action, FnAuthMode::Public, false),
        ])));
        let anon = AuthContext::anonymous();
        let user = AuthContext::authenticated("u1".into());
        let admin = AuthContext::admin();
        let code = |name: &str, auth: &AuthContext| {
            reg.check_subscribe(name, auth, "id", 1, name, &serde_json::json!({}))
                .err()
                .map(|(c, _)| c)
        };

        assert_eq!(code("publicFeed", &anon), None);
        assert_eq!(code("myInbox", &anon).as_deref(), Some("AUTH_REQUIRED"));
        assert_eq!(code("myInbox", &user), None);
        assert_eq!(code("adminStats", &user).as_deref(), Some("FORBIDDEN"));
        assert_eq!(code("adminStats", &admin), None);
        assert_eq!(
            code("internalQuery", &anon).as_deref(),
            Some("FN_NOT_FOUND")
        );
        assert_eq!(code("missing", &anon).as_deref(), Some("FN_NOT_FOUND"));
        assert_eq!(code("deleteAll", &anon).as_deref(), Some("NOT_A_QUERY"));
        assert_eq!(code("sendEmail", &admin).as_deref(), Some("NOT_A_QUERY"));
    }

    /// FnOps whose definitions can change under a live subscription (a
    /// dev reload, a runner respawn). Counts handler runs.
    struct ReloadableFns {
        defs: Mutex<Vec<pylon_functions::registry::FnDef>>,
        generation: std::sync::atomic::AtomicU64,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl ReloadableFns {
        fn new(defs: Vec<pylon_functions::registry::FnDef>) -> Arc<Self> {
            Arc::new(Self {
                defs: Mutex::new(defs),
                generation: std::sync::atomic::AtomicU64::new(1),
                calls: std::sync::atomic::AtomicUsize::new(0),
            })
        }

        /// Replace the definitions, as `FnRegistry::replace_all` does.
        fn reload(&self, defs: Vec<pylon_functions::registry::FnDef>) {
            *self.defs.lock().unwrap() = defs;
            self.generation.fetch_add(1, Ordering::SeqCst);
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl pylon_router::FnOps for ReloadableFns {
        fn get_fn(&self, name: &str) -> Option<pylon_functions::registry::FnDef> {
            self.defs
                .lock()
                .unwrap()
                .iter()
                .find(|d| d.name == name)
                .cloned()
        }
        fn list_fns(&self) -> Vec<pylon_functions::registry::FnDef> {
            self.defs.lock().unwrap().clone()
        }
        fn call(
            &self,
            fn_name: &str,
            _args: serde_json::Value,
            _auth: AuthInfo,
            _on_stream: Option<pylon_functions::runner::StreamCallback>,
            _request: Option<pylon_functions::protocol::RequestInfo>,
            _stream_id: Option<String>,
        ) -> Result<
            (serde_json::Value, pylon_functions::trace::FnTrace),
            pylon_functions::runner::FnCallError,
        > {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            Ok((serde_json::json!({ "run": n }), trace(fn_name)))
        }
        fn recent_traces(&self, _limit: usize) -> Vec<pylon_functions::trace::FnTrace> {
            vec![]
        }
        fn check_rate_limit(&self, _fn_name: &str, identity: &str) -> Result<(), u64> {
            if identity == "limited" {
                Err(7)
            } else {
                Ok(())
            }
        }
        fn definitions_generation(&self) -> u64 {
            self.generation.load(Ordering::SeqCst)
        }
    }

    fn anon_info() -> AuthInfo {
        AuthInfo {
            user_id: None,
            is_admin: false,
            tenant_id: None,
            roles: Vec::new(),
            is_guest: false,
            elevated: false,
        }
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "timed out: {what}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    struct BlockingFns {
        base: Arc<ReloadableFns>,
        calls: Mutex<Vec<serde_json::Value>>,
        entered: std::sync::mpsc::Sender<()>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl pylon_router::FnOps for BlockingFns {
        fn get_fn(&self, name: &str) -> Option<pylon_functions::registry::FnDef> {
            pylon_router::FnOps::get_fn(self.base.as_ref(), name)
        }

        fn list_fns(&self) -> Vec<pylon_functions::registry::FnDef> {
            pylon_router::FnOps::list_fns(self.base.as_ref())
        }

        fn call(
            &self,
            fn_name: &str,
            args: serde_json::Value,
            auth: AuthInfo,
            on_stream: Option<pylon_functions::runner::StreamCallback>,
            request: Option<pylon_functions::protocol::RequestInfo>,
            stream_id: Option<String>,
        ) -> Result<
            (serde_json::Value, pylon_functions::trace::FnTrace),
            pylon_functions::runner::FnCallError,
        > {
            let first = {
                let mut calls = self.calls.lock().unwrap();
                calls.push(args.clone());
                calls.len() == 1
            };
            if first {
                self.entered.send(()).unwrap();
                self.release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .expect("release blocked handler");
            }
            pylon_router::FnOps::call(
                self.base.as_ref(),
                fn_name,
                args,
                auth,
                on_stream,
                request,
                stream_id,
            )
        }

        fn recent_traces(&self, _limit: usize) -> Vec<pylon_functions::trace::FnTrace> {
            vec![]
        }
    }

    fn blocking_fns() -> (
        Arc<BlockingFns>,
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let fns = Arc::new(BlockingFns {
            base: ReloadableFns::new(vec![def(
                "feed",
                pylon_functions::protocol::FnType::Query,
                pylon_functions::registry::FnAuthMode::Public,
                false,
            )]),
            calls: Mutex::new(Vec::new()),
            entered: entered_tx,
            release: Mutex::new(release_rx),
        });
        (fns, entered_rx, release_tx)
    }

    fn wait_for_idle(reg: &ReactiveRegistry) {
        wait_until("reactive queue drained", || {
            let inner = reg.inner.lock().unwrap();
            inner.dirty.is_empty()
                && inner.pending.is_empty()
                && inner.running.is_empty()
                && inner.rerun_on_finish.is_empty()
        });
    }

    #[test]
    fn unrelated_change_reruns_only_the_active_handler() {
        let reg = ReactiveRegistry::new(make_hub());
        let (fns, entered, release) = blocking_fns();
        reg.set_fn_ops(fns.clone());
        for i in 0..64 {
            assert_eq!(
                reg.register_pending(
                    format!("s{i}"),
                    "feed".into(),
                    serde_json::json!(i),
                    make_auth(),
                    7,
                ),
                RegisterOutcome::Queued,
            );
        }
        reg.start_runner_with_workers(1);
        entered.recv_timeout(Duration::from_secs(10)).unwrap();
        {
            let inner = reg.inner.lock().unwrap();
            assert_eq!(inner.running.len(), 1);
            assert_eq!(inner.pending.len(), 63);
        }
        // Repeated changes must coalesce while preserving the active
        // handler's rerun, even before its first dependencies are known.
        for _ in 0..3 {
            reg.on_change(&dummy_change("Unrelated", "r1", ChangeKind::Insert));
        }
        release.send(()).unwrap();
        wait_for_idle(&reg);
        let calls = fns.calls.lock().unwrap();
        assert_eq!(calls.len(), 65);
        assert_eq!(
            &calls[..64],
            &(0..64).map(|i| serde_json::json!(i)).collect::<Vec<_>>()
        );
        assert_eq!(calls[64], serde_json::json!(0));
        reg.shutdown();
    }

    #[test]
    fn worker_pool_does_not_stall_fast_subscriptions_behind_slow_one() {
        let reg = ReactiveRegistry::new(make_hub());
        let (fns, entered, release) = blocking_fns();
        reg.set_fn_ops(fns.clone());
        for i in 0..8 {
            assert_eq!(
                reg.register_pending(
                    format!("s{i}"),
                    "feed".into(),
                    serde_json::json!(i),
                    make_auth(),
                    7,
                ),
                RegisterOutcome::Queued,
            );
        }
        reg.start_runner_with_workers(4);
        entered.recv_timeout(Duration::from_secs(10)).unwrap();

        // While the first subscription is still blocked inside `fn_ops.call`,
        // the other 3 workers must execute and finish all 7 remaining
        // subscriptions (leaving only the blocked subscription in `running`).
        wait_until(
            "fast subscriptions completed while slow sub is blocked",
            || {
                let inner = reg.inner.lock().unwrap();
                fns.calls.lock().unwrap().len() == 8
                    && inner.running.len() == 1
                    && inner.dirty.is_empty()
            },
        );

        // Invalidate the blocked subscription repeatedly while it is running;
        // it must coalesce into a single follow-up run after release, never
        // running two concurrent instances of the same key.
        for _ in 0..4 {
            reg.on_change(&dummy_change("Anything", "r1", ChangeKind::Insert));
        }
        release.send(()).unwrap();
        wait_for_idle(&reg);
        assert_eq!(fns.calls.lock().unwrap().len(), 9);
        reg.shutdown();
    }

    #[test]
    fn tenant_scoped_admin_cannot_subscribe_to_internal_query() {
        let fns = ReloadableFns::new(vec![def(
            "secret_stats",
            pylon_functions::protocol::FnType::Query,
            pylon_functions::registry::FnAuthMode::Admin,
            true,
        )]);
        let mut tenant_admin =
            pylon_auth::AuthContext::user("u1".into()).with_tenant("org-a".into());
        tenant_admin.is_admin = true;
        let err = fn_gate(fns.as_ref(), "secret_stats", &tenant_admin)
            .expect_err("tenant-scoped admin must not subscribe to internal query");
        assert_eq!(err.0, "FN_NOT_FOUND");

        let global_admin = pylon_auth::AuthContext::admin();
        assert!(fn_gate(fns.as_ref(), "secret_stats", &global_admin).is_ok());
    }

    #[test]
    fn queued_subscriptions_use_current_registration_and_skip_unsubscribed_work() {
        let reg = ReactiveRegistry::new(make_hub());
        let (fns, entered, release) = blocking_fns();
        reg.set_fn_ops(fns.clone());
        for i in 0..3 {
            reg.register_pending(
                format!("s{i}"),
                "feed".into(),
                serde_json::json!(i),
                make_auth(),
                7,
            );
        }
        reg.start_runner_with_workers(1);
        entered.recv_timeout(Duration::from_secs(10)).unwrap();
        reg.unsubscribe(7, "s1");
        reg.register_pending(
            "s2".into(),
            "feed".into(),
            serde_json::json!("replacement"),
            make_auth(),
            7,
        );
        release.send(()).unwrap();
        wait_for_idle(&reg);
        assert_eq!(
            *fns.calls.lock().unwrap(),
            vec![serde_json::json!(0), serde_json::json!("replacement")],
        );
        reg.shutdown();
    }

    /// A public query subscribed anonymously, whose function then turns
    /// `auth: "user"` in a reload.
    fn subscribed_then_tightened() -> (Arc<ReactiveRegistry>, Arc<ReloadableFns>) {
        use pylon_functions::protocol::FnType;
        use pylon_functions::registry::FnAuthMode;
        let fns = ReloadableFns::new(vec![def("feed", FnType::Query, FnAuthMode::Public, false)]);
        let reg = ReactiveRegistry::new(make_hub());
        reg.set_fn_ops(Arc::clone(&fns) as Arc<dyn pylon_router::FnOps>);
        reg.start_runner();
        let anon = pylon_auth::AuthContext::anonymous();
        assert!(reg
            .check_subscribe("feed", &anon, "1.2.3.4", 9, "s1", &serde_json::json!({}))
            .is_ok());
        reg.register_pending(
            "s1".into(),
            "feed".into(),
            serde_json::json!({}),
            anon_info(),
            9,
        );
        wait_until("the first run", || fns.calls() == 1);
        fns.reload(vec![def("feed", FnType::Query, FnAuthMode::User, false)]);
        (reg, fns)
    }

    /// Before, a subscription was authorized once: a reload that made
    /// the function `auth: "user"` left an anonymous subscription
    /// re-running it on every change. A re-run passes the gate again.
    #[test]
    fn a_rerun_checks_the_function_gate_again() {
        let (reg, fns) = subscribed_then_tightened();
        {
            let mut inner = reg.inner.lock().unwrap();
            enqueue_dirty_locked(&mut inner, (9, "s1".to_string()));
        }
        reg.dirty_notify.notify_all();
        wait_until("the subscription is dropped", || reg.is_empty());
        assert_eq!(fns.calls(), 1, "the re-run ran under the old gate");
    }

    /// A reload also drops subscriptions that no change would re-run: the
    /// re-runner notices the new definitions on its next wake.
    #[test]
    fn a_reload_revalidates_every_subscription() {
        let (reg, fns) = subscribed_then_tightened();
        assert_eq!(reg.revalidate_all(), 1);
        assert!(reg.is_empty());
        assert_eq!(fns.calls(), 1);

        // And without the explicit call, from the definitions generation.
        use pylon_functions::protocol::FnType;
        use pylon_functions::registry::FnAuthMode;
        fns.reload(vec![def("feed", FnType::Query, FnAuthMode::Public, false)]);
        reg.register_pending(
            "s2".into(),
            "feed".into(),
            serde_json::json!({}),
            anon_info(),
            9,
        );
        wait_until("the second subscription's first run", || fns.calls() == 2);
        fns.reload(vec![def("feed", FnType::Query, FnAuthMode::User, false)]);
        wait_until("the reload is noticed", || reg.is_empty());
        assert_eq!(fns.calls(), 2);
    }

    /// Before, `reactive-subscribe` skipped the function's rate limit, so
    /// subscribe/unsubscribe in a loop ran the function without limit.
    /// Subscriptions have their own cap per identity; past it, a new one
    /// is refused.
    #[test]
    fn subscribe_applies_a_subscription_cap() {
        use pylon_functions::protocol::FnType;
        use pylon_functions::registry::FnAuthMode;
        let fns = ReloadableFns::new(vec![def("feed", FnType::Query, FnAuthMode::Public, false)]);
        let reg = ReactiveRegistry::new(make_hub());
        reg.set_fn_ops(fns as Arc<dyn pylon_router::FnOps>);
        reg.set_subscribes_per_min(5);
        let anon = pylon_auth::AuthContext::anonymous();
        let args = serde_json::json!({});
        for i in 0..5 {
            let sub = format!("s{i}");
            assert!(reg
                .check_subscribe("feed", &anon, "ip", 1, &sub, &args)
                .is_ok());
        }
        let (code, message) = reg
            .check_subscribe("feed", &anon, "ip", 1, "s5", &args)
            .unwrap_err();
        assert_eq!(code, "RATE_LIMITED");
        assert!(
            message.contains("PYLON_REACTIVE_SUBSCRIBE_PER_MIN"),
            "{message}"
        );
        // Another identity has its own allowance.
        assert!(reg
            .check_subscribe("feed", &anon, "ip2", 2, "s5", &args)
            .is_ok());
    }

    /// Review P1: subscriptions shared the function call limit (30 a
    /// minute, per function and identity), so a page with 31 subscriptions
    /// to one query was refused, and every reconnect re-sent them all. A
    /// page of subscriptions fits the subscription cap, and re-sending the
    /// same subscriptions on a new connection is not counted; re-sending
    /// them on the same connection is.
    #[test]
    fn a_reconnect_replaying_its_subscriptions_is_not_counted() {
        use pylon_functions::protocol::FnType;
        use pylon_functions::registry::FnAuthMode;
        let fns = ReloadableFns::new(vec![def("item", FnType::Query, FnAuthMode::Public, false)]);
        let reg = ReactiveRegistry::new(make_hub());
        reg.set_fn_ops(fns as Arc<dyn pylon_router::FnOps>);
        let user = pylon_auth::AuthContext::authenticated("u1".into());
        let page = |client_id: u64| -> usize {
            (0..100)
                .filter(|i| {
                    let args = serde_json::json!({ "id": i });
                    reg.check_subscribe("item", &user, "u1", client_id, &format!("s{i}"), &args)
                        .is_err()
                })
                .count()
        };
        assert_eq!(page(1), 0, "a page of 100 subscriptions was refused");
        // Only the allowance the page used is left: 100 a minute, all spent.
        reg.set_subscribes_per_min(100);
        assert_eq!(page(1), 0);
        for reconnect in 2..6 {
            assert_eq!(page(reconnect), 0, "reconnect {reconnect} was counted");
        }
        // The same connection re-sending them counts.
        assert_eq!(page(5), 100);
    }

    /// A second connection that sends the subscriptions of one that is still
    /// open is not a reconnect.
    #[test]
    fn a_second_open_connection_counts_its_subscriptions() {
        use pylon_functions::protocol::FnType;
        use pylon_functions::registry::FnAuthMode;
        let fns = ReloadableFns::new(vec![def("item", FnType::Query, FnAuthMode::Public, false)]);
        let hub = make_hub();
        let reg = ReactiveRegistry::new(Arc::clone(&hub));
        reg.set_fn_ops(fns as Arc<dyn pylon_router::FnOps>);
        let user = pylon_auth::AuthContext::authenticated("u1".into());
        let _open = hub.add_test_client(1, user.clone());
        reg.set_subscribes_per_min(3);
        let args = serde_json::json!({});
        let refused = (1..=6u64)
            .filter(|client| {
                // Client 1 stays open; the others are open only now.
                let _ = reg.check_subscribe("item", &user, "u1", 1, "s", &args);
                reg.check_subscribe("item", &user, "u1", *client, "s", &args)
                    .is_err()
            })
            .count();
        assert!(refused >= 3, "{refused}");
    }

    #[test]
    fn re_sent_subscriptions_have_a_cap() {
        use pylon_functions::protocol::FnType;
        use pylon_functions::registry::FnAuthMode;
        let fns = ReloadableFns::new(vec![def("item", FnType::Query, FnAuthMode::Public, false)]);
        let reg = ReactiveRegistry::new(make_hub());
        reg.set_fn_ops(fns as Arc<dyn pylon_router::FnOps>);
        reg.set_subscribes_per_min(1);
        let user = pylon_auth::AuthContext::authenticated("u1".into());
        let allowed = (0..100u64)
            .filter(|client| {
                reg.check_subscribe("item", &user, "u1", *client, "s", &serde_json::json!({}))
                    .is_ok()
            })
            .count();
        assert_eq!(allowed, 1 + REPLAYS_PER_SUBSCRIBE as usize);
    }

    #[test]
    fn a_subscription_has_a_size_limit() {
        use pylon_functions::protocol::FnType;
        use pylon_functions::registry::FnAuthMode;
        let fns = ReloadableFns::new(vec![def("item", FnType::Query, FnAuthMode::Public, false)]);
        let reg = ReactiveRegistry::new(make_hub());
        reg.set_fn_ops(fns as Arc<dyn pylon_router::FnOps>);
        let user = pylon_auth::AuthContext::authenticated("u1".into());
        let check = |bytes: usize| {
            let args = serde_json::json!({ "a": "x".repeat(bytes) });
            reg.check_subscribe("item", &user, "u1", 1, "s", &args)
        };
        assert!(check(60 * 1024).is_ok());
        let (code, message) = check(64 * 1024).unwrap_err();
        assert_eq!(code, "REACTIVE_LIMIT");
        assert!(message.contains("PYLON_REACTIVE_MAX_ARGS_BYTES"));
    }

    #[test]
    fn an_identity_has_a_limit_across_connections() {
        let hub = make_hub();
        let mut reg = ReactiveRegistry::new(hub);
        Arc::get_mut(&mut reg).unwrap().limits = Limits {
            identity_subs: 3,
            identity_bytes: 1000,
            sub_bytes: 1000,
        };
        let register = |identity: &str, client: u64, id: &str, bytes: usize| {
            reg.register(
                identity,
                id.into(),
                "f".into(),
                serde_json::json!("x".repeat(bytes)),
                make_auth(),
                client,
            )
        };
        let over = |outcome: RegisterOutcome, setting: &str| match outcome {
            RegisterOutcome::OverLimit(text) => assert!(text.contains(setting), "{text}"),
            RegisterOutcome::Queued => panic!("not refused"),
        };
        for client in 1..=3 {
            assert_eq!(register("u1", client, "s", 10), RegisterOutcome::Queued);
        }
        over(
            register("u1", 4, "s", 10),
            "PYLON_REACTIVE_MAX_SUBSCRIPTIONS",
        );
        // A replacement takes the place of the old one.
        assert_eq!(register("u1", 3, "s", 20), RegisterOutcome::Queued);
        over(register("u1", 3, "s", 990), "PYLON_REACTIVE_MAX_BYTES");
        assert_eq!(register("u2", 4, "s", 10), RegisterOutcome::Queued);
        for client in 1..=3 {
            reg.disconnect_client(client);
        }
        assert!(!reg.inner.lock().unwrap().usage.contains_key("u1"));
        assert_eq!(register("u1", 5, "s", 10), RegisterOutcome::Queued);
    }

    #[test]
    fn identities_take_turns_in_the_queue() {
        let mut queue = FairQueue::default();
        let (a, b): (Arc<str>, Arc<str>) = (Arc::from("a"), Arc::from("b"));
        for i in 0..3 {
            queue.push(Arc::clone(&a), (1, format!("a{i}")));
        }
        queue.push(Arc::clone(&b), (2, "b0".into()));
        assert_eq!(queue.pop(|_| true).unwrap().1, "a0");
        assert_eq!(queue.pop(|_| true).unwrap().1, "b0");
        assert_eq!(queue.pop(|i| i != "a"), None);
        assert_eq!(queue.len(), 2);
        assert_eq!(queue.pop(|_| true).unwrap().1, "a1");
        assert_eq!(queue.pop(|_| true).unwrap().1, "a2");
        assert!(queue.is_empty() && queue.turns.is_empty() && queue.waiting.is_empty());
    }

    /// Each query returns 1.5 MiB and its current text.
    struct LargeFns(Mutex<String>, AtomicUsize);

    impl pylon_router::FnOps for LargeFns {
        fn get_fn(&self, name: &str) -> Option<pylon_functions::registry::FnDef> {
            Some(def(
                name,
                pylon_functions::protocol::FnType::Query,
                pylon_functions::registry::FnAuthMode::Public,
                false,
            ))
        }
        fn list_fns(&self) -> Vec<pylon_functions::registry::FnDef> {
            vec![]
        }
        fn call(
            &self,
            fn_name: &str,
            _args: serde_json::Value,
            _auth: AuthInfo,
            _on_stream: Option<pylon_functions::runner::StreamCallback>,
            _request: Option<pylon_functions::protocol::RequestInfo>,
            _stream_id: Option<String>,
        ) -> Result<
            (serde_json::Value, pylon_functions::trace::FnTrace),
            pylon_functions::runner::FnCallError,
        > {
            self.1.fetch_add(1, Ordering::SeqCst);
            let text = self.0.lock().unwrap().clone();
            let value = serde_json::json!({ "text": text, "pad": "x".repeat(3 << 19) });
            Ok((value, trace(fn_name)))
        }
        fn recent_traces(&self, _limit: usize) -> Vec<pylon_functions::trace::FnTrace> {
            vec![]
        }
    }

    #[test]
    fn a_slow_client_gets_every_large_result() {
        const QUERIES: usize = 20;
        let hub = make_hub();
        let client = hub.add_test_client(1, pylon_auth::AuthContext::anonymous());
        let rx = client.outbound_rx.lock().unwrap().take().unwrap();
        let reg = ReactiveRegistry::new(Arc::clone(&hub));
        let fns = Arc::new(LargeFns(Mutex::new("old".into()), AtomicUsize::new(0)));
        reg.set_fn_ops(fns.clone());
        reg.start_runner_with_workers(4);
        for i in 0..QUERIES {
            reg.register_pending(
                format!("s{i}"),
                "feed".into(),
                serde_json::json!({}),
                make_auth(),
                1,
            );
        }
        wait_until("the queue is full", || {
            fns.1.load(Ordering::SeqCst) >= QUERIES
        });
        wait_for_idle(&reg);
        *fns.0.lock().unwrap() = "new".into();

        let mut seen: HashMap<String, String> = HashMap::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while seen.len() < QUERIES {
            assert!(std::time::Instant::now() < deadline, "got {}", seen.len());
            assert!(client.outbound_tx.queued_bytes() <= 4 << 20);
            let Ok(crate::ws::OutboundMessage::Text(frame)) = rx.try_recv() else {
                thread::sleep(Duration::from_millis(1));
                continue;
            };
            let frame: serde_json::Value = serde_json::from_str(&frame).unwrap();
            if frame["type"] == "reactive-result" {
                let text = frame["result"]["text"].as_str().unwrap();
                seen.insert(frame["sub_id"].as_str().unwrap().into(), text.into());
            }
        }
        // The results that had to wait are the current ones.
        let old = seen.values().filter(|text| *text == "old").count();
        assert!(old <= 3, "{old} old results");
        wait_for_idle(&reg);
        assert!(rx.try_recv().is_err(), "each result comes once");
        assert!(reg.inner.lock().unwrap().unsent.is_empty());
        assert!(
            fns.1.load(Ordering::SeqCst) <= 2 * QUERIES,
            "a query that waits runs once more"
        );
        assert!(hub.identity_of(1).is_some(), "the client stays connected");
        reg.shutdown();
    }

    /// A client whose queue takes no more, not even an error.
    fn full_client(hub: &Arc<WsHub>) -> crate::ws_limits::OutboundReceiver {
        let client = hub.add_test_client(1, pylon_auth::AuthContext::anonymous());
        let rx = client.outbound_rx.lock().unwrap().take().unwrap();
        rx.try_recv().expect("the ready frame");
        let filler = Arc::from("x".repeat(5 << 20));
        client
            .outbound_tx
            .try_send(crate::ws::OutboundMessage::Text(filler))
            .unwrap();
        rx
    }

    fn next_frame(rx: &crate::ws_limits::OutboundReceiver) -> Option<serde_json::Value> {
        match rx.try_recv() {
            Ok(crate::ws::OutboundMessage::Text(text)) => {
                Some(serde_json::from_str(&text).unwrap())
            }
            Ok(other) => panic!("{other:?}"),
            Err(_) => None,
        }
    }

    #[test]
    fn an_error_waits_for_a_full_client() {
        let hub = make_hub();
        let rx = full_client(&hub);
        let reg = ReactiveRegistry::new(Arc::clone(&hub));
        // No function runtime: the first run of each query is an error.
        for sub in ["failed", "closed"] {
            let args = serde_json::json!({});
            reg.register_pending(sub.into(), "feed".into(), args, make_auth(), 1);
        }
        reg.start_runner_with_workers(2);
        wait_for_idle(&reg);
        // A refused subscription is not in the registry.
        reg.push_error("refused", 1, "FN_NOT_FOUND", "no such function");
        reg.unsubscribe(1, "closed");
        assert!(hub.identity_of(1).is_some(), "the client stays connected");

        rx.try_recv().expect("the filler");
        let mut errors = Vec::new();
        wait_until("both errors arrive", || {
            errors.extend(next_frame(&rx));
            errors.len() == 2
        });
        let mut errors: Vec<_> = errors
            .iter()
            .map(|frame| {
                assert_eq!(frame["type"], "reactive-error");
                (
                    frame["sub_id"].as_str().unwrap(),
                    frame["code"].as_str().unwrap(),
                )
            })
            .collect();
        errors.sort_unstable();
        assert_eq!(
            errors,
            [
                ("failed", "REACTIVE_UNAVAILABLE"),
                ("refused", "FN_NOT_FOUND")
            ]
        );
        assert!(next_frame(&rx).is_none());

        // Nothing stays after a disconnect.
        let rx = full_client(&hub);
        reg.push_error("refused", 1, "FN_NOT_FOUND", "no such function");
        hub.remove_client(1);
        reg.disconnect_client(1);
        drop(rx);
        assert!(reg.inner.lock().unwrap().unsent.is_empty());
        reg.shutdown();
    }

    /// The client replaces a subscription and the server refuses the new one.
    /// A run of the old one with the same result as before sends nothing.
    #[test]
    fn an_unchanged_result_does_not_replace_a_waiting_error() {
        let hub = make_hub();
        let rx = full_client(&hub);
        let reg = ReactiveRegistry::new(Arc::clone(&hub));
        let fns = ReloadableFns::new(vec![def(
            "b",
            pylon_functions::protocol::FnType::Query,
            pylon_functions::registry::FnAuthMode::Public,
            false,
        )]);
        reg.set_fn_ops(Arc::clone(&fns) as _);
        rx.try_recv().expect("the filler");
        let args = serde_json::json!({});
        reg.register_pending("b".into(), "b".into(), args, make_auth(), 1);
        reg.start_runner_with_workers(1);
        wait_for_idle(&reg);
        assert_eq!(next_frame(&rx).unwrap()["type"], "reactive-result");

        let rx = full_client(&hub);
        reg.push_error("b", 1, "RATE_LIMITED", "too many");
        // The next call gives the first result again.
        fns.calls.store(0, Ordering::SeqCst);
        schedule_dirty_locked(&mut reg.inner.lock().unwrap(), (1, "b".into()));
        reg.dirty_notify.notify_one();
        wait_for_idle(&reg);
        assert_eq!(fns.calls(), 1);

        rx.try_recv().expect("the filler");
        let mut error = None;
        wait_until("the error arrives", || {
            error = error.take().or_else(|| next_frame(&rx));
            error.is_some()
        });
        assert_eq!(error.unwrap()["code"], "RATE_LIMITED");
        reg.shutdown();
    }

    /// Two results wait. The run of the first is cancelled before a worker
    /// takes it.
    #[test]
    fn a_cancelled_run_does_not_stop_the_waiting_results() {
        for reload in [false, true] {
            let hub = make_hub();
            let rx = full_client(&hub);
            let reg = ReactiveRegistry::new(Arc::clone(&hub));
            // `a` has no function: a reload removed it.
            reg.set_fn_ops(ReloadableFns::new(vec![def(
                "b",
                pylon_functions::protocol::FnType::Query,
                pylon_functions::registry::FnAuthMode::Public,
                false,
            )]));
            for sub in ["a", "b"] {
                let args = serde_json::json!({});
                reg.register_pending(sub.into(), sub.into(), args, make_auth(), 1);
            }
            // As after a run whose result found no room.
            {
                let mut inner = reg.inner.lock().unwrap();
                inner.pending.clear();
                inner.dirty = FairQueue::default();
            }
            for sub in ["a", "b"] {
                reg.push_result(&(1, sub.into()), &serde_json::json!(1));
            }
            reg.continue_unsent(1);
            let pending = |sub: &str| {
                let key: SubKey = (1, sub.into());
                reg.inner.lock().unwrap().pending.contains(&key)
            };
            assert!(!pending("a"));
            rx.try_recv().expect("the filler");
            assert!(pending("a") && !pending("b"));

            if reload {
                assert_eq!(reg.revalidate_all(), 1);
                assert_eq!(next_frame(&rx).unwrap()["type"], "reactive-error");
            } else {
                reg.unsubscribe(1, "a");
            }
            assert!(pending("b"), "reload: {reload}");
            reg.start_runner_with_workers(1);
            wait_for_idle(&reg);
            let frame = next_frame(&rx).expect("the result of b");
            assert_eq!(frame["type"], "reactive-result");
            assert_eq!(frame["sub_id"], "b");
            reg.shutdown();
        }
    }

    /// The first handler blocks. Its identity waits with the rest of its
    /// subscriptions, and another identity runs.
    #[test]
    fn one_identity_does_not_take_every_worker() {
        let reg = ReactiveRegistry::new(make_hub());
        let (fns, entered, release) = blocking_fns();
        reg.set_fn_ops(fns.clone());
        let register = |identity: &str, client: u64| {
            reg.register(
                identity,
                "s".into(),
                "feed".into(),
                serde_json::json!(identity),
                make_auth(),
                client,
            )
        };
        for client in 1..=4 {
            register("busy", client);
        }
        reg.start_runner_with_workers(2);
        entered.recv_timeout(Duration::from_secs(10)).unwrap();
        register("other", 9);
        wait_until("the other identity ran", || {
            fns.calls.lock().unwrap().len() == 2
        });
        assert_eq!(
            *fns.calls.lock().unwrap(),
            vec![serde_json::json!("busy"), serde_json::json!("other")]
        );
        release.send(()).unwrap();
        wait_for_idle(&reg);
        assert_eq!(fns.calls.lock().unwrap().len(), 5);
        assert!(reg.inner.lock().unwrap().runs.is_empty());
        reg.shutdown();
    }

    #[test]
    fn entity_only_sub_matches_any_row_change() {
        let reg = ReactiveRegistry::new(make_hub());
        install_sub_with_deps(&reg, 42, "s1", dep_set(&["Recording"], &[]));
        reg.on_change(&dummy_change("Recording", "r_99", ChangeKind::Insert));
        let inner = reg.inner.lock().unwrap();
        assert!(inner.pending.contains(&(42, "s1".to_string())));
    }

    #[test]
    fn mixed_list_and_row_reads_match_changes_in_either_read_order() {
        for row_entity in ["A", "B"] {
            for list_first in [false, true] {
                for kind in [ChangeKind::Insert, ChangeKind::Update, ChangeKind::Delete] {
                    let reg = ReactiveRegistry::new(make_hub());
                    let mut deps = DepSet::new();
                    if list_first {
                        deps.record_read("A", None);
                    }
                    deps.record_read(row_entity, Some("1"));
                    if !list_first {
                        deps.record_read("A", None);
                    }
                    install_sub_with_deps(&reg, 42, "mixed", deps);
                    reg.on_change(&dummy_change("A", "unread-row", kind));
                    assert!(reg
                        .inner
                        .lock()
                        .unwrap()
                        .pending
                        .contains(&(42, "mixed".into())));
                }
            }
        }
    }

    #[test]
    fn replacing_dependencies_removes_old_entity_read_indexes() {
        let reg = ReactiveRegistry::new(make_hub());
        let key: SubKey = (42, "mixed".into());
        let mut deps = DepSet::new();
        deps.record_read("A", None);
        deps.record_read("B", Some("1"));
        install_sub_with_deps(&reg, key.0, &key.1, deps);
        let mut next = DepSet::new();
        next.record_read("A", Some("1"));
        next.record_read("B", None);
        update_deps_and_hash_locked(
            &mut reg.inner.lock().unwrap(),
            &key,
            &make_outcome(next, serde_json::Value::Null),
        );
        reg.on_change(&dummy_change("A", "2", ChangeKind::Update));
        assert!(!reg.inner.lock().unwrap().pending.contains(&key));
        reg.on_change(&dummy_change("B", "2", ChangeKind::Update));
        assert!(reg.inner.lock().unwrap().pending.contains(&key));
        reg.unsubscribe(key.0, &key.1);
        let inner = reg.inner.lock().unwrap();
        assert!(inner.by_entity_read.is_empty());
        assert!(inner.by_row.is_empty());
        assert!(inner.by_entity.is_empty());
    }

    #[test]
    fn precise_row_sub_skips_unrelated_row_change() {
        let reg = ReactiveRegistry::new(make_hub());
        install_sub_with_deps(
            &reg,
            42,
            "s1",
            dep_set(&["Recording"], &[("Recording", "r_1")]),
        );
        reg.on_change(&dummy_change("Recording", "r_2", ChangeKind::Update));
        let inner = reg.inner.lock().unwrap();
        assert!(!inner.pending.contains(&(42, "s1".to_string())));
    }

    #[test]
    #[ignore = "release-mode performance benchmark"]
    fn benchmark_result_serialization() {
        use std::hash::Hasher;
        use std::hint::black_box;
        for count in [1, 1000] {
            let value = serde_json::json!((0..count)
                .map(|i| serde_json::json!({"id": i, "body": "x".repeat(2048)}))
                .collect::<Vec<_>>());
            for operation in ["old hash", "hash", "old frame", "frame"] {
                let mut samples = Vec::new();
                for _ in 0..7 {
                    let start = std::time::Instant::now();
                    for _ in 0..100 {
                        match operation {
                            "old hash" => {
                                let mut h = std::collections::hash_map::DefaultHasher::new();
                                h.write(black_box(&value).to_string().as_bytes());
                                black_box(h.finish());
                            }
                            "hash" => {
                                black_box(hash_value(black_box(&value)));
                            }
                            "old frame" => {
                                black_box(serde_json::json!({"type": "reactive-result", "sub_id": "test", "result": black_box(&value)}).to_string());
                            }
                            _ => {
                                black_box(result_frame("test", black_box(&value)));
                            }
                        }
                    }
                    samples.push(start.elapsed().as_secs_f64() * 1e6 / 100.0);
                }
                samples.sort_by(f64::total_cmp);
                println!("{count} rows, {operation}: {:.3} us median", samples[3]);
            }
        }
    }

    #[test]
    #[ignore = "release-mode performance benchmark"]
    fn benchmark_unrelated_row_change() {
        use std::hint::black_box;
        for count in [100, 10_000] {
            let reg = ReactiveRegistry::new(make_hub());
            for i in 0..count {
                install_sub_with_deps(&reg, i, "row", dep_set(&["A"], &[("A", &i.to_string())]));
            }
            let event = dummy_change("A", "unrelated", ChangeKind::Update);
            for indexed in [false, true] {
                let mut samples = Vec::new();
                for _ in 0..7 {
                    let start = std::time::Instant::now();
                    for _ in 0..100 {
                        if indexed {
                            reg.on_change(black_box(&event));
                        } else {
                            // The previous entity-wide candidate scan.
                            let inner = reg.inner.lock().unwrap();
                            let candidates: Vec<_> = inner.by_entity["A"].iter().cloned().collect();
                            let matches: Vec<_> = candidates
                                .into_iter()
                                .filter(|key| inner.subs[key].deps.entity_only())
                                .collect();
                            black_box(matches);
                        }
                    }
                    samples.push(start.elapsed().as_secs_f64() * 1e6 / 100.0);
                }
                samples.sort_by(f64::total_cmp);
                println!(
                    "{count} row subscriptions, indexed={indexed}: {:.3} us/change median",
                    samples[3]
                );
            }
            assert!(reg.inner.lock().unwrap().pending.is_empty());
        }
    }

    #[test]
    fn precise_row_sub_fires_for_matching_row() {
        let reg = ReactiveRegistry::new(make_hub());
        install_sub_with_deps(
            &reg,
            42,
            "s1",
            dep_set(&["Recording"], &[("Recording", "r_1")]),
        );
        reg.on_change(&dummy_change("Recording", "r_1", ChangeKind::Update));
        let inner = reg.inner.lock().unwrap();
        assert!(inner.pending.contains(&(42, "s1".to_string())));
    }

    #[test]
    fn delete_fires_precise_sub_even_for_unread_row() {
        let reg = ReactiveRegistry::new(make_hub());
        install_sub_with_deps(
            &reg,
            42,
            "s1",
            dep_set(&["Recording"], &[("Recording", "r_a")]),
        );
        reg.on_change(&dummy_change("Recording", "r_b", ChangeKind::Delete));
        let inner = reg.inner.lock().unwrap();
        assert!(inner.pending.contains(&(42, "s1".to_string())));
    }

    #[test]
    fn unsubscribe_removes_indexes() {
        let reg = ReactiveRegistry::new(make_hub());
        install_sub_with_deps(
            &reg,
            42,
            "s1",
            dep_set(&["Recording", "Org"], &[("Recording", "r_1")]),
        );
        assert_eq!(reg.len(), 1);
        reg.unsubscribe(42, "s1");
        let inner = reg.inner.lock().unwrap();
        assert_eq!(inner.subs.len(), 0);
        assert!(inner.by_entity.is_empty());
        assert!(inner.by_row.is_empty());
        assert!(inner.by_client.is_empty());
    }

    #[test]
    fn disconnect_client_tears_down_all_their_subs() {
        let reg = ReactiveRegistry::new(make_hub());
        for i in 0..5 {
            install_sub_with_deps(&reg, 42, &format!("s{i}"), dep_set(&["R"], &[]));
        }
        install_sub_with_deps(&reg, 99, "other", dep_set(&["R"], &[]));
        assert_eq!(reg.len(), 6);
        reg.disconnect_client(42);
        assert_eq!(reg.len(), 1);
        assert!(reg
            .inner
            .lock()
            .unwrap()
            .subs
            .contains_key(&(99, "other".to_string())));
    }

    #[test]
    fn dedupe_pending_dirties_only_enqueue_once() {
        let reg = ReactiveRegistry::new(make_hub());
        install_sub_with_deps(&reg, 42, "s1", dep_set(&["Recording"], &[]));
        reg.on_change(&dummy_change("Recording", "r_1", ChangeKind::Insert));
        reg.on_change(&dummy_change("Recording", "r_2", ChangeKind::Update));
        reg.on_change(&dummy_change("Recording", "r_3", ChangeKind::Insert));
        let inner = reg.inner.lock().unwrap();
        assert_eq!(inner.dirty.len(), 1);
        assert_eq!(inner.pending.len(), 1);
    }

    /// Two clients pick the same sub_id. Without client-scoped keys
    /// they'd collide in `subs` and the second register would
    /// overwrite the first, sending re-runs for the first client's
    /// state to the second client's socket — cross-client data leak.
    #[test]
    fn same_sub_id_on_two_clients_does_not_collide() {
        let reg = ReactiveRegistry::new(make_hub());
        install_sub_with_deps(&reg, 1, "shared_id", dep_set(&["A"], &[]));
        install_sub_with_deps(&reg, 2, "shared_id", dep_set(&["B"], &[]));
        assert_eq!(reg.len(), 2);
        // Unsubscribing client 1's "shared_id" must not remove
        // client 2's "shared_id" — keys are tuples now.
        reg.unsubscribe(1, "shared_id");
        assert_eq!(reg.len(), 1);
        let inner = reg.inner.lock().unwrap();
        assert!(inner.subs.contains_key(&(2, "shared_id".to_string())));
        assert!(!inner.subs.contains_key(&(1, "shared_id".to_string())));
    }

    #[test]
    fn per_client_sub_cap_refuses_overflow() {
        let reg = ReactiveRegistry::new(make_hub());
        // Stuff a client up to the cap with installs (which bypass
        // the cap since they're test helpers). Now try a real
        // register_pending and confirm it OverLimits.
        for i in 0..PER_CLIENT_SUB_CAP {
            install_sub_with_deps(&reg, 7, &format!("s{i}"), dep_set(&["A"], &[]));
        }
        let outcome = reg.register_pending(
            "overflow".into(),
            "f".into(),
            serde_json::json!({}),
            make_auth(),
            7,
            // client_id matches the stuffed client
        );
        assert!(matches!(outcome, RegisterOutcome::OverLimit(_)));
        assert!(!reg
            .inner
            .lock()
            .unwrap()
            .subs
            .contains_key(&(7, "overflow".to_string())));
    }

    #[test]
    fn dirty_queue_over_cap_still_enqueues() {
        // Codex P1.3: previous "drop oldest" semantic silently
        // de-scheduled re-runs whose only triggering event landed
        // during overflow. The fix is to accept the entry + log a
        // warning. This test verifies no re-run is silently lost.
        let reg = ReactiveRegistry::new(make_hub());
        // Pre-fill the dirty queue past the cap WITHOUT triggering
        // dedupe (use unique sub keys).
        for i in 0..(DIRTY_QUEUE_CAP + 50) {
            install_sub_with_deps(&reg, i as u64, "s", dep_set(&["E"], &[]));
        }
        reg.on_change(&dummy_change("E", "r", ChangeKind::Insert));
        let inner = reg.inner.lock().unwrap();
        // Every sub got dirtied — no drops despite exceeding cap.
        assert_eq!(inner.pending.len(), inner.subs.len());
        assert_eq!(inner.dirty.len(), inner.subs.len());
    }

    /// Codex P1.1: a write that lands between "handler reads" and
    /// "deps get indexed" must dirty the in-flight sub. Simulated
    /// here by directly inserting into `running` and verifying
    /// on_change picks the sub up even though by_entity/by_row
    /// don't yet know about its deps.
    #[test]
    fn on_change_dirties_running_subs_regardless_of_deps() {
        let reg = ReactiveRegistry::new(make_hub());
        // Install a sub with NO deps — the dep-based match path
        // would never fire for it.
        install_sub_with_deps(&reg, 7, "s1", dep_set(&[], &[]));
        // Mark it running — handler is mid-flight, deps not yet
        // committed.
        {
            let mut inner = reg.inner.lock().unwrap();
            inner.running.insert((7, "s1".to_string()));
            // Clear what install_sub_with_deps put in by_entity/by_row
            // (it put nothing, since deps is empty). The point of
            // this test is: ZERO dep entries, yet on_change must
            // still queue.
            assert!(inner.by_entity.is_empty());
            assert!(inner.by_row.is_empty());
        }
        reg.on_change(&dummy_change("Anything", "r1", ChangeKind::Insert));
        let inner = reg.inner.lock().unwrap();
        assert!(
            inner.rerun_on_finish.contains(&(7, "s1".to_string())),
            "running sub must be marked for rerun by any change event"
        );
    }

    /// A subscribe that read the identity before an org switch and is added
    /// after it runs as the new identity. A run that started before the
    /// switch does not send its result.
    #[test]
    fn a_subscription_added_during_an_org_switch_has_the_new_identity() {
        let hub = make_hub();
        let reg = ReactiveRegistry::new(Arc::clone(&hub));
        let auth =
            |org: &str| pylon_auth::AuthContext::authenticated("u1".into()).with_tenant(org.into());
        let client = hub.add_test_client(7, auth("org-old"));
        let read_before = auth_info(&auth("org-old"));

        *client.auth.write().unwrap() = auth("org-new");
        reg.update_identity(&[(7, auth("org-new"))]);
        let _ = reg.register_pending(
            "s1".into(),
            "f".into(),
            serde_json::json!({}),
            read_before,
            7,
        );
        let key = (7, "s1".to_string());
        let version = {
            let inner = reg.inner.lock().unwrap();
            let sub = inner.subs.get(&key).unwrap();
            assert_eq!(sub.auth.tenant_id.as_deref(), Some("org-new"));
            sub.version
        };
        reg.update_identity(&[(7, auth("org-third"))]);
        let inner = reg.inner.lock().unwrap();
        assert_ne!(inner.subs.get(&key).unwrap().version, version);
    }

    /// Codex P1.2: a sub re-registered with a fresh version while
    /// a prior run is in flight must not receive the OLD run's
    /// result. The runner checks `sub.version == cloned.version`
    /// before pushing; this test confirms a version mismatch
    /// blocks the push by exercising the version-bump in
    /// register_pending.
    #[test]
    fn register_pending_bumps_version() {
        let reg = ReactiveRegistry::new(make_hub());
        let _ = reg.register_pending(
            "s1".into(),
            "f".into(),
            serde_json::json!({}),
            make_auth(),
            42,
            // first register
        );
        let v1 = {
            let inner = reg.inner.lock().unwrap();
            inner.subs.get(&(42, "s1".to_string())).unwrap().version
        };
        let _ = reg.register_pending(
            "s1".into(),
            "f".into(),
            serde_json::json!({"changed": true}),
            make_auth(),
            42,
        );
        let v2 = {
            let inner = reg.inner.lock().unwrap();
            inner.subs.get(&(42, "s1".to_string())).unwrap().version
        };
        assert!(v2 > v1, "re-register must bump version (v1={v1}, v2={v2})");
    }
}
