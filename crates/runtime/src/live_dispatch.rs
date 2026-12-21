//! Ordered live delivery of change events, one dispatcher per server.
//!
//! Writes publish their numbered events to the change log's ring in the
//! order their transactions finish, which is not always number order: a
//! transaction can commit number 10, pause, and let another commit and
//! publish 11 first. Peer events from the cluster bus arrive in any
//! order too. The dispatcher reads the ring after the last number it
//! delivered and hands each event to the hubs in number order, before
//! any per-client policy filter, so a client that sees number 11 has been
//! offered 10.
//!
//! A missing number gets [`GRACE`] to arrive (a late local publication or
//! bus delivery). Then the dispatcher reads it from the durable log. When
//! the log cannot be read, delivery pauses and retries. When the log does
//! not have it (pruned, or no durable log), every connection is closed
//! with "resync required" before any later event goes out, and delivery
//! starts again at the committed head.
//!
//! The dispatcher is the only caller of the hubs' `broadcast` for numbered
//! changes. CRDT frames, presence and room messages go to the hubs
//! directly.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use pylon_sync::{ChangeEvent, ChangeLog, Fill};

use crate::sse::SseHub;
use crate::ws::WsHub;

/// How long a missing number may take to reach the ring before the
/// dispatcher reads it from the durable log.
pub const GRACE: Duration = Duration::from_millis(20);

/// Events read from the ring or the durable log at a time.
const PAGE: usize = 256;

/// Retry delays for a durable log that cannot be read.
const RETRY_FIRST: Duration = Duration::from_millis(50);
const RETRY_MAX: Duration = Duration::from_secs(2);

/// Where the dispatcher sends events.
pub trait LiveTarget: Send + Sync {
    /// Offer one event to every live connection, in number order.
    fn deliver(&self, event: &ChangeEvent);
    /// Close every live connection: delivery is about to skip events.
    /// Each connection must be out of the fan-out when this returns.
    fn invalidate_all(&self);
}

/// The server's WebSocket and SSE hubs, and its session store.
pub struct Hubs {
    pub ws: Weak<WsHub>,
    pub sse: Weak<SseHub>,
    /// Sessions of a user whose row is deleted are revoked here. The
    /// dispatcher gets every numbered change, from this machine and from
    /// peers, so a delete through any write path on any machine ends the
    /// sessions every machine holds.
    pub sessions: Weak<pylon_auth::SessionStore>,
    /// The entity that holds the app's users (`auth.user.entity`).
    pub user_entity: String,
    /// Runs when delivery skips events. A skipped event can be a User
    /// delete, so this revokes the sessions of users whose row is gone
    /// (see [`revoke_sessions_of_deleted_users`]).
    pub on_gap: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// User ids checked per query in [`revoke_sessions_of_deleted_users`].
const EXISTS_BATCH: usize = 200;

/// Revoke the sessions of signed-in users who have no row in
/// `user_entity`. Deleting a User row revokes its sessions when the delete
/// event is delivered; this covers a delete whose event was never
/// delivered here (the server stopped first, or the event was pruned).
///
/// Guest and operator sessions have no User row and are kept. A lookup
/// error keeps the session: a database problem must not sign everyone
/// out. Returns the number of users whose sessions were revoked.
pub fn revoke_sessions_of_deleted_users(
    runtime: &crate::Runtime,
    sessions: &pylon_auth::SessionStore,
    user_entity: &str,
) -> usize {
    let ids: Vec<String> = sessions
        .signed_in_user_ids()
        .into_iter()
        .filter(|id| !pylon_auth::operator::is_operator_user_id(id))
        .collect();
    let mut users = 0;
    for batch in ids.chunks(EXISTS_BATCH) {
        // One count per batch: in the usual case every user exists. Both
        // calls return a read error as an error on both backends, and a
        // failed read revokes nothing.
        let all = serde_json::json!({ "id": { "$in": batch } });
        match runtime.count_matching(user_entity, &all) {
            Ok(n) if n as usize == batch.len() => continue,
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(
                    target: "pylon::auth",
                    "[auth] could not check that {} users exist; kept their sessions: {}",
                    batch.len(),
                    e.message
                );
                continue;
            }
        }
        for user_id in batch {
            match runtime.exists_matching(user_entity, &serde_json::json!({ "id": user_id })) {
                Ok(false) => {
                    sessions.revoke_all_for_user(user_id);
                    users += 1;
                }
                Ok(true) => {}
                Err(e) => tracing::warn!(
                    target: "pylon::auth",
                    "[auth] could not check that user {user_id} exists; kept the sessions: {}",
                    e.message
                ),
            }
        }
    }
    if users > 0 {
        tracing::info!(
            target: "pylon::auth",
            users,
            "[auth] revoked the sessions of deleted users"
        );
    }
    users
}

impl LiveTarget for Hubs {
    fn deliver(&self, event: &ChangeEvent) {
        if event.kind == pylon_sync::ChangeKind::Delete && event.entity == self.user_entity {
            if let Some(sessions) = self.sessions.upgrade() {
                let revoked = sessions.revoke_all_for_user(&event.row_id);
                if revoked > 0 {
                    tracing::info!(
                        target: "pylon::auth",
                        revoked,
                        "[auth] user row deleted; revoked the user's sessions"
                    );
                }
            }
        }
        if let Some(ws) = self.ws.upgrade() {
            ws.broadcast(event);
        }
        if let Some(sse) = self.sse.upgrade() {
            sse.broadcast(event);
        }
    }

    fn invalidate_all(&self) {
        if let Some(on_gap) = &self.on_gap {
            on_gap();
        }
        let ws = self.ws.upgrade().map_or(0, |ws| ws.invalidate_all());
        let sse = self.sse.upgrade().map_or(0, |sse| sse.invalidate_all());
        tracing::warn!(
            ws,
            sse,
            "[live] change events are missing from the log; closed live connections so they resync"
        );
    }
}

/// A running dispatcher. Dropping it (or [`LiveDispatcher::stop`]) ends
/// its thread; so does dropping the change log.
pub struct LiveDispatcher {
    stopped: Arc<AtomicBool>,
    /// The log's hook holds the only strong sender, so dropping the log
    /// disconnects the channel and the thread ends.
    wake: Weak<mpsc::SyncSender<()>>,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl LiveDispatcher {
    /// Start delivering the events the ring gets after the log's committed
    /// head, read now. Call before clients can connect: an event committed
    /// before the head is in a new client's catch-up pull.
    pub fn start(log: &Arc<ChangeLog>, target: Arc<dyn LiveTarget>) -> std::io::Result<Self> {
        Self::start_with(log, target, GRACE)
    }

    fn start_with(
        log: &Arc<ChangeLog>,
        target: Arc<dyn LiveTarget>,
        grace: Duration,
    ) -> std::io::Result<Self> {
        let through = log.durable_seq();
        // One slot: several wakes before the thread runs share one.
        let (wake, woken) = mpsc::sync_channel::<()>(1);
        let wake = Arc::new(wake);
        {
            let wake = Arc::clone(&wake);
            log.set_wake(Arc::new(move || {
                let _ = wake.try_send(());
            }));
        }
        let stopped = Arc::new(AtomicBool::new(false));
        let thread = {
            let log = Arc::downgrade(log);
            let stopped = Arc::clone(&stopped);
            std::thread::Builder::new()
                .name("pylon-live-dispatch".into())
                .spawn(move || {
                    Run {
                        log,
                        target,
                        through,
                        grace,
                        stopped,
                        next_try: None,
                        retry: RETRY_FIRST,
                    }
                    .run(woken)
                })?
        };
        // Events published between reading the head and installing the
        // hook have no wake of their own.
        let _ = wake.try_send(());
        Ok(Self {
            stopped,
            wake: Arc::downgrade(&wake),
            thread: std::sync::Mutex::new(Some(thread)),
        })
    }

    /// Stop the thread and wait for it.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        // Without a sender the channel is closed and the thread is ending.
        if let Some(wake) = self.wake.upgrade() {
            let _ = wake.try_send(());
        }
        let thread = self.thread.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(thread) = thread {
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }
    }
}

impl Drop for LiveDispatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Run {
    log: Weak<ChangeLog>,
    target: Arc<dyn LiveTarget>,
    /// The last number delivered.
    through: u64,
    grace: Duration,
    stopped: Arc<AtomicBool>,
    /// Set while a number is missing: when to read the durable log for
    /// it (its grace's end, or a retry after a failed read).
    next_try: Option<Instant>,
    /// The delay after the next failed read.
    retry: Duration,
}

/// What to wait for before the next pass.
enum Wait {
    /// Nothing: the dispatcher is stopping.
    Stop,
    /// The next wake.
    Wake,
    /// A wake, or the end of a missing number's grace.
    Until(Instant),
}

impl Run {
    fn run(mut self, woken: mpsc::Receiver<()>) {
        loop {
            if self.stopped.load(Ordering::SeqCst) {
                return;
            }
            // Hold the log only for this pass, so dropping it ends the
            // thread.
            let wait = {
                let Some(log) = self.log.upgrade() else {
                    return;
                };
                self.pass(&log)
            };
            let woke = match wait {
                Wait::Stop => return,
                Wait::Wake => woken.recv().map_err(|_| ()),
                Wait::Until(at) => {
                    match woken.recv_timeout(at.saturating_duration_since(Instant::now())) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => Ok(()),
                        Err(mpsc::RecvTimeoutError::Disconnected) => Err(()),
                    }
                }
            };
            // The log dropped its hook: the server is gone.
            if woke.is_err() {
                return;
            }
        }
    }

    /// Deliver what the ring holds in order, and fill or skip a missing
    /// number once its grace has ended.
    fn pass(&mut self, log: &ChangeLog) -> Wait {
        loop {
            // Writes elsewhere can keep a fill going page after page.
            if self.stopped.load(Ordering::SeqCst) {
                return Wait::Stop;
            }
            let run = log.ring_run_after(self.through, PAGE);
            let full = run.events.len() == PAGE;
            if !run.events.is_empty() {
                // Past the number that was missing: a later one gets a
                // full grace and a fresh retry delay.
                self.gap_closed();
            }
            self.deliver(&run.events);
            if full {
                continue;
            }
            // Behind with nothing in the ring after `through`: the head
            // moved past it (a fill or pull read a store head above the
            // ring's events, or the ring evicted them).
            let behind = run.next.is_some() || self.through < log.current_seq();
            if !behind {
                self.gap_closed();
                return Wait::Wake;
            }
            let now = Instant::now();
            let at = *self.next_try.get_or_insert(now + self.grace);
            if now < at {
                return Wait::Until(at);
            }
            match log.fill_after(self.through, PAGE) {
                Fill::Run(events) => {
                    let full = events.len() == PAGE;
                    self.deliver(&events);
                    self.gap_closed();
                    // A full page: the durable log may have the rest, so
                    // read the next page now. A shorter page stopped at a
                    // new missing number, which gets its own grace.
                    if full {
                        self.next_try = Some(Instant::now());
                    }
                }
                Fill::Failed(error) => {
                    tracing::warn!(
                        through = self.through,
                        code = error.code(),
                        "[live] change log read failed; live delivery paused"
                    );
                    // The next read waits out the delay, also when a new
                    // event wakes the thread first.
                    let at = Instant::now() + self.retry;
                    self.next_try = Some(at);
                    self.retry = (self.retry * 2).min(RETRY_MAX);
                    return Wait::Until(at);
                }
                Fill::Missing { head } => {
                    // `head` was read before the connections close, so a
                    // client that connects after reads at least that far
                    // in its catch-up pull. A client whose cursor is below
                    // it resyncs: it may not have the skipped events.
                    log.require_resync_below(head);
                    self.target.invalidate_all();
                    self.through = self.through.max(head);
                    self.gap_closed();
                }
            }
        }
    }

    /// The missing number arrived or was skipped.
    fn gap_closed(&mut self) {
        self.next_try = None;
        self.retry = RETRY_FIRST;
    }

    fn deliver(&mut self, events: &[ChangeEvent]) {
        for event in events {
            if event.seq <= self.through {
                continue;
            }
            self.target.deliver(event);
            self.through = event.seq;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_sync::{ChangeKind, ChangeLogStore, StoreReadError};
    use std::sync::Mutex;

    fn event(seq: u64) -> ChangeEvent {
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

    /// What the dispatcher did, in order.
    #[derive(Debug, Clone, PartialEq)]
    enum Seen {
        Event(u64),
        Invalidated,
    }

    #[derive(Default)]
    struct Recorder {
        seen: Mutex<Vec<Seen>>,
    }

    impl Recorder {
        fn seen(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }
        fn events(&self) -> Vec<u64> {
            self.seen()
                .into_iter()
                .filter_map(|s| match s {
                    Seen::Event(seq) => Some(seq),
                    Seen::Invalidated => None,
                })
                .collect()
        }
        /// Wait until `done` holds for what was seen, or fail.
        fn wait_for(&self, done: impl Fn(&[Seen]) -> bool) {
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until {
                if done(&self.seen()) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            panic!("dispatcher did not get there; saw {:?}", self.seen());
        }
    }

    impl LiveTarget for Recorder {
        fn deliver(&self, event: &ChangeEvent) {
            self.seen.lock().unwrap().push(Seen::Event(event.seq));
        }
        fn invalidate_all(&self) {
            self.seen.lock().unwrap().push(Seen::Invalidated);
        }
    }

    /// A durable log with a read count, whose reads can fail.
    #[derive(Debug, Default)]
    struct Store {
        events: Mutex<Vec<ChangeEvent>>,
        reads: std::sync::atomic::AtomicUsize,
        failure: Mutex<Option<StoreReadError>>,
        /// Reads its head, as Postgres does. SQLite has no head read.
        shared: bool,
    }

    impl Store {
        fn write(&self, seq: u64) {
            self.events.lock().unwrap().push(event(seq));
        }
        fn reads(&self) -> usize {
            self.reads.load(Ordering::SeqCst)
        }
        fn fail(&self, error: Option<StoreReadError>) {
            *self.failure.lock().unwrap() = error;
        }
    }

    impl ChangeLogStore for Store {
        fn load_recent(&self, _limit: usize, _max_bytes: usize) -> Vec<ChangeEvent> {
            Vec::new()
        }
        fn pull_range(&self, since: u64, limit: usize) -> Result<Vec<ChangeEvent>, StoreReadError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            if let Some(error) = *self.failure.lock().unwrap() {
                return Err(error);
            }
            let mut events: Vec<ChangeEvent> = self
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| e.seq > since)
                .cloned()
                .collect();
            events.sort_by_key(|e| e.seq);
            events.truncate(limit);
            Ok(events)
        }
        fn head(&self) -> pylon_sync::StoreHead {
            if !self.shared {
                return pylon_sync::StoreHead::Unsupported;
            }
            let events = self.events.lock().unwrap();
            pylon_sync::StoreHead::At(events.iter().map(|e| e.seq).max().unwrap_or(0))
        }
    }

    fn start(log: &Arc<ChangeLog>, grace: Duration) -> (Arc<Recorder>, LiveDispatcher) {
        let recorder = Arc::new(Recorder::default());
        let dispatcher =
            LiveDispatcher::start_with(log, Arc::clone(&recorder) as Arc<dyn LiveTarget>, grace)
                .unwrap();
        (recorder, dispatcher)
    }

    /// A write that commits `seq` to the durable log, then publishes it.
    fn commit(log: &ChangeLog, store: &Store, seq: u64) {
        store.write(seq);
        log.append_committed(vec![event(seq)]);
    }

    #[test]
    fn events_in_order_need_no_durable_read() {
        let store = Arc::new(Store::default());
        let log =
            Arc::new(ChangeLog::new().with_store(Arc::clone(&store) as Arc<dyn ChangeLogStore>));
        let (seen, dispatcher) = start(&log, GRACE);
        for seq in 1..=50 {
            commit(&log, &store, seq);
        }
        seen.wait_for(|s| s.len() == 50);
        assert_eq!(seen.events(), (1..=50).collect::<Vec<_>>());
        assert_eq!(store.reads(), 0);
        dispatcher.stop();
    }

    #[test]
    fn a_late_publication_inside_the_grace_needs_no_durable_read() {
        let store = Arc::new(Store::default());
        let log =
            Arc::new(ChangeLog::new().with_store(Arc::clone(&store) as Arc<dyn ChangeLogStore>));
        let (seen, dispatcher) = start(&log, Duration::from_secs(2));
        // 10 commits first and publishes after 11.
        for seq in 1..=9 {
            commit(&log, &store, seq);
        }
        store.write(10);
        commit(&log, &store, 11);
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(seen.events(), (1..=9).collect::<Vec<_>>());
        log.append_committed(vec![event(10)]);
        seen.wait_for(|s| s.len() == 11);
        assert_eq!(seen.events(), (1..=11).collect::<Vec<_>>());
        assert_eq!(store.reads(), 0);
        dispatcher.stop();
    }

    #[test]
    fn a_missing_number_is_read_from_the_durable_log() {
        let store = Arc::new(Store::default());
        let log =
            Arc::new(ChangeLog::new().with_store(Arc::clone(&store) as Arc<dyn ChangeLogStore>));
        let (seen, dispatcher) = start(&log, Duration::from_millis(5));
        for seq in 1..=9 {
            commit(&log, &store, seq);
        }
        // 10 is committed but never reaches the ring.
        store.write(10);
        commit(&log, &store, 11);
        seen.wait_for(|s| s.len() == 11);
        assert_eq!(seen.events(), (1..=11).collect::<Vec<_>>());
        // A late copy of 10 and a second copy of 11 change nothing.
        log.append_committed(vec![event(10)]);
        log.append_peer(event(11));
        commit(&log, &store, 12);
        seen.wait_for(|s| s.len() == 12);
        assert_eq!(seen.events(), (1..=12).collect::<Vec<_>>());
        dispatcher.stop();
    }

    #[test]
    fn a_peer_event_before_the_local_one_goes_out_in_order() {
        let store = Arc::new(Store::default());
        let log =
            Arc::new(ChangeLog::new().with_store(Arc::clone(&store) as Arc<dyn ChangeLogStore>));
        let (seen, dispatcher) = start(&log, Duration::from_secs(2));
        commit(&log, &store, 1);
        store.write(2);
        store.write(3);
        log.append_peer(event(3));
        log.append_peer(event(3));
        log.append_committed(vec![event(2)]);
        seen.wait_for(|s| s.len() >= 3);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(seen.events(), vec![1, 2, 3]);
        dispatcher.stop();
    }

    #[test]
    fn a_log_that_cannot_be_read_holds_later_events() {
        for error in [StoreReadError::Unavailable, StoreReadError::Unreadable] {
            let store = Arc::new(Store::default());
            let log = Arc::new(
                ChangeLog::new().with_store(Arc::clone(&store) as Arc<dyn ChangeLogStore>),
            );
            let (seen, dispatcher) = start(&log, Duration::from_millis(5));
            commit(&log, &store, 1);
            store.fail(Some(error));
            store.write(2);
            commit(&log, &store, 3);
            // Several failed reads, and 3 is not delivered.
            let until = Instant::now() + Duration::from_secs(5);
            while store.reads() < 3 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(store.reads() >= 3);
            assert_eq!(seen.seen(), vec![Seen::Event(1)]);
            store.fail(None);
            seen.wait_for(|s| s.len() == 3);
            assert_eq!(
                seen.seen(),
                vec![Seen::Event(1), Seen::Event(2), Seen::Event(3)]
            );
            dispatcher.stop();
        }
    }

    #[test]
    fn new_events_do_not_cut_the_retry_delay_short() {
        let store = Arc::new(Store::default());
        let log =
            Arc::new(ChangeLog::new().with_store(Arc::clone(&store) as Arc<dyn ChangeLogStore>));
        let (seen, dispatcher) = start(&log, Duration::from_millis(1));
        commit(&log, &store, 1);
        store.fail(Some(StoreReadError::Unavailable));
        store.write(2);
        commit(&log, &store, 3);
        // 200 more events over ~200 ms, each a wake.
        let started = Instant::now();
        for seq in 4..204 {
            commit(&log, &store, seq);
            std::thread::sleep(Duration::from_millis(1));
        }
        let elapsed = started.elapsed();
        // Delays of 50, 100, 200 ms...: a few reads in that time, not one
        // per wake.
        let most = 2 + (elapsed.as_millis() / 50) as usize;
        assert!(
            store.reads() <= most,
            "{} reads in {elapsed:?}",
            store.reads()
        );
        assert_eq!(seen.seen(), vec![Seen::Event(1)]);
        store.fail(None);
        seen.wait_for(|s| s.len() == 203);
        dispatcher.stop();
    }

    #[test]
    fn a_pruned_number_closes_connections_before_any_later_event() {
        let store = Arc::new(Store::default());
        let log =
            Arc::new(ChangeLog::new().with_store(Arc::clone(&store) as Arc<dyn ChangeLogStore>));
        let (seen, dispatcher) = start(&log, Duration::from_millis(5));
        commit(&log, &store, 1);
        // 2 is not in the durable log (pruned).
        commit(&log, &store, 3);
        commit(&log, &store, 4);
        seen.wait_for(|s| s.contains(&Seen::Invalidated));
        commit(&log, &store, 5);
        seen.wait_for(|s| s.last() == Some(&Seen::Event(5)));
        // Delivery starts again at the head read when 2 was found missing:
        // 3 and 4 are in the clients' catch-up pulls.
        assert_eq!(
            seen.seen(),
            vec![Seen::Event(1), Seen::Invalidated, Seen::Event(5)]
        );
        dispatcher.stop();
    }

    #[test]
    fn without_a_durable_log_a_lasting_gap_closes_connections() {
        let log = Arc::new(ChangeLog::new());
        let (seen, dispatcher) = start(&log, Duration::from_millis(5));
        log.append_committed(vec![event(1), event(3)]);
        seen.wait_for(|s| s.contains(&Seen::Invalidated));
        // 2 arrives late; it is not delivered, and a client whose cursor
        // is below the head resyncs instead of pulling across the hole.
        log.append_committed(vec![event(2)]);
        log.append_committed(vec![event(4)]);
        seen.wait_for(|s| s.last() == Some(&Seen::Event(4)));
        assert_eq!(
            seen.seen(),
            vec![Seen::Event(1), Seen::Invalidated, Seen::Event(4)]
        );
        for cursor in [1, 2] {
            assert!(
                matches!(
                    log.pull(&pylon_sync::SyncCursor { last_seq: cursor }, 10),
                    Err(pylon_sync::PullError::ResyncRequired { .. })
                ),
                "cursor {cursor}"
            );
        }
        let page = log
            .pull(&pylon_sync::SyncCursor { last_seq: 3 }, 10)
            .unwrap();
        assert_eq!(
            page.changes.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![4]
        );
        dispatcher.stop();
    }

    #[test]
    fn repeated_peer_events_are_not_a_gap() {
        let store = Arc::new(Store::default());
        let log =
            Arc::new(ChangeLog::new().with_store(Arc::clone(&store) as Arc<dyn ChangeLogStore>));
        let (seen, dispatcher) = start(&log, Duration::from_millis(1));
        store.write(1);
        store.write(2);
        for seq in [1, 1, 2, 2] {
            log.append_peer(event(seq));
        }
        seen.wait_for(|s| s.len() >= 2);
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(seen.seen(), vec![Seen::Event(1), Seen::Event(2)]);
        assert_eq!(store.reads(), 0);
        dispatcher.stop();
    }

    #[test]
    fn a_fill_stops_at_the_head_the_ring_has_seen() {
        let store = Arc::new(Store::default());
        let log =
            Arc::new(ChangeLog::new().with_store(Arc::clone(&store) as Arc<dyn ChangeLogStore>));
        let (seen, dispatcher) = start(&log, Duration::from_millis(1));
        commit(&log, &store, 1);
        // 2 never reaches the ring; 4 is committed and not published yet.
        store.write(2);
        commit(&log, &store, 3);
        store.write(4);
        seen.wait_for(|s| s.len() >= 3);
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(seen.events(), vec![1, 2, 3]);
        // Every delivered number is a cursor the client can pull from.
        assert!(log
            .pull(&pylon_sync::SyncCursor { last_seq: 3 }, 10)
            .is_ok());
        log.append_committed(vec![event(4)]);
        seen.wait_for(|s| s.len() == 4);
        assert_eq!(seen.events(), vec![1, 2, 3, 4]);
        assert!(!seen.seen().contains(&Seen::Invalidated));
        dispatcher.stop();
    }

    #[test]
    fn a_fill_from_a_shared_log_goes_up_to_its_head() {
        let store = Arc::new(Store {
            shared: true,
            ..Default::default()
        });
        let log =
            Arc::new(ChangeLog::new().with_store(Arc::clone(&store) as Arc<dyn ChangeLogStore>));
        let (seen, dispatcher) = start(&log, Duration::from_millis(1));
        commit(&log, &store, 1);
        // Another server committed 2 and 4; the bus delivered only 3.
        for seq in 2..=4 {
            store.write(seq);
        }
        log.append_peer(event(3));
        seen.wait_for(|s| s.len() >= 4);
        assert_eq!(seen.events(), vec![1, 2, 3, 4]);
        assert!(log
            .pull(&pylon_sync::SyncCursor { last_seq: 4 }, 10)
            .is_ok());
        assert!(!seen.seen().contains(&Seen::Invalidated));
        dispatcher.stop();
    }

    #[test]
    fn a_fill_past_one_page_reaches_the_store_head() {
        let store = Arc::new(Store {
            shared: true,
            ..Default::default()
        });
        let log =
            Arc::new(ChangeLog::new().with_store(Arc::clone(&store) as Arc<dyn ChangeLogStore>));
        let (seen, dispatcher) = start(&log, Duration::from_millis(1));
        commit(&log, &store, 1);
        // Other servers committed 2..=600; the bus delivered only 3.
        for seq in 2..=600 {
            store.write(seq);
        }
        log.append_peer(event(3));
        seen.wait_for(|s| s.len() >= 600);
        assert_eq!(seen.events(), (1..=600).collect::<Vec<_>>());
        dispatcher.stop();
    }

    #[test]
    fn a_missing_number_after_a_fill_gets_its_grace() {
        let store = Arc::new(Store::default());
        let log =
            Arc::new(ChangeLog::new().with_store(Arc::clone(&store) as Arc<dyn ChangeLogStore>));
        let (seen, dispatcher) = start(&log, Duration::from_millis(1_000));
        commit(&log, &store, 1);
        // 2 and 3 never reach the ring. 4 commits and publishes late; 5
        // is on time. The fill reads 2 and 3 and stops at 4.
        store.write(2);
        store.write(3);
        commit(&log, &store, 5);
        seen.wait_for(|s| s.len() == 3);
        assert_eq!(store.reads(), 1);
        std::thread::sleep(Duration::from_millis(50));
        commit(&log, &store, 4);
        seen.wait_for(|s| s.len() == 5);
        assert_eq!(seen.events(), vec![1, 2, 3, 4, 5]);
        assert_eq!(store.reads(), 1, "4 arrived inside its grace");
        assert!(!seen.seen().contains(&Seen::Invalidated));
        dispatcher.stop();
    }

    /// A shared log that gains two pages of events from other servers on
    /// every read.
    #[derive(Debug, Default)]
    struct Growing {
        head: std::sync::atomic::AtomicU64,
    }

    impl ChangeLogStore for Growing {
        fn load_recent(&self, _limit: usize, _max_bytes: usize) -> Vec<ChangeEvent> {
            Vec::new()
        }
        fn pull_range(&self, since: u64, limit: usize) -> Result<Vec<ChangeEvent>, StoreReadError> {
            // Two pages more than were read: delivery never catches up.
            self.head.fetch_add(2 * PAGE as u64, Ordering::SeqCst);
            Ok((since + 1..=since + limit as u64).map(event).collect())
        }
        fn head(&self) -> pylon_sync::StoreHead {
            pylon_sync::StoreHead::At(self.head.load(Ordering::SeqCst))
        }
    }

    #[test]
    fn stop_ends_a_fill_that_never_catches_up() {
        let store = Arc::new(Growing::default());
        let log =
            Arc::new(ChangeLog::new().with_store(Arc::clone(&store) as Arc<dyn ChangeLogStore>));
        let (seen, dispatcher) = start(&log, Duration::from_millis(1));
        log.append_peer(event(2));
        seen.wait_for(|s| s.len() > 2 * PAGE);
        let (done, stopped) = mpsc::channel();
        std::thread::spawn(move || {
            dispatcher.stop();
            let _ = done.send(());
        });
        assert!(
            stopped.recv_timeout(Duration::from_secs(5)).is_ok(),
            "stop did not return"
        );
    }

    #[test]
    fn each_missing_number_gets_a_full_grace() {
        let log = Arc::new(ChangeLog::new());
        // Each sleep is 400 ms inside the grace it must beat, so a slow
        // machine does not run a grace out.
        let (seen, dispatcher) = start(&log, Duration::from_millis(1_000));
        log.append_committed(vec![event(1), event(3)]);
        std::thread::sleep(Duration::from_millis(600));
        // 2 arrives inside its grace; now 4 is missing.
        log.append_committed(vec![event(2), event(5)]);
        // Past the end of 2's grace, inside 4's.
        std::thread::sleep(Duration::from_millis(600));
        log.append_committed(vec![event(4)]);
        seen.wait_for(|s| s.len() >= 5);
        assert_eq!(seen.events(), vec![1, 2, 3, 4, 5]);
        assert!(!seen.seen().contains(&Seen::Invalidated));
        dispatcher.stop();
    }

    #[test]
    fn a_burst_past_the_ring_is_read_from_the_durable_log() {
        let store = Arc::new(Store::default());
        let log = Arc::new(
            ChangeLog::with_capacity(8).with_store(Arc::clone(&store) as Arc<dyn ChangeLogStore>),
        );
        let target = Arc::new(Recorder::default());
        // Commit before the dispatcher runs its first pass: the ring keeps
        // only the last 8.
        let blocked = Arc::new(Mutex::new(()));
        let hold = blocked.lock().unwrap();
        struct Slow {
            gate: Arc<Mutex<()>>,
            inner: Arc<Recorder>,
        }
        impl LiveTarget for Slow {
            fn deliver(&self, event: &ChangeEvent) {
                drop(self.gate.lock().unwrap());
                self.inner.deliver(event);
            }
            fn invalidate_all(&self) {
                self.inner.invalidate_all();
            }
        }
        let dispatcher = LiveDispatcher::start_with(
            &log,
            Arc::new(Slow {
                gate: Arc::clone(&blocked),
                inner: Arc::clone(&target),
            }),
            Duration::from_millis(5),
        )
        .unwrap();
        commit(&log, &store, 1);
        // The dispatcher is now blocked delivering 1.
        std::thread::sleep(Duration::from_millis(20));
        for seq in 2..=600 {
            commit(&log, &store, seq);
        }
        drop(hold);
        target.wait_for(|s| s.len() == 600);
        assert_eq!(target.events(), (1..=600).collect::<Vec<_>>());
        assert!(store.reads() > 0);
        dispatcher.stop();
    }

    #[test]
    fn events_before_the_start_are_not_delivered() {
        let store = Arc::new(Store::default());
        let log =
            Arc::new(ChangeLog::new().with_store(Arc::clone(&store) as Arc<dyn ChangeLogStore>));
        commit(&log, &store, 1);
        commit(&log, &store, 2);
        let (seen, dispatcher) = start(&log, GRACE);
        commit(&log, &store, 3);
        seen.wait_for(|s| !s.is_empty());
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(seen.events(), vec![3]);
        dispatcher.stop();
    }

    // ---- The real change logs: SQLite and Postgres ----

    fn message_manifest(table: &str) -> pylon_kernel::AppManifest {
        let field = |name: &str| pylon_kernel::ManifestField {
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
            nullable: false,
        };
        pylon_kernel::AppManifest {
            manifest_version: 1,
            name: "LiveDispatch".into(),
            version: "0.1.0".into(),
            entities: vec![pylon_kernel::ManifestEntity {
                name: table.into(),
                fields: vec![field("body")],
                crdt: false,
                sync: true,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    /// Commit an insert and its log row, as `write_logged` does, without
    /// publishing it. Returns the numbered event for a later publish.
    fn commit_unpublished(
        runtime: &crate::Runtime,
        log: &ChangeLog,
        table: &str,
        body: &str,
    ) -> ChangeEvent {
        use pylon_http::DataStore;
        let mut out = None;
        runtime
            .in_transaction(&mut |tx| {
                tx.insert(table, &serde_json::json!({ "body": body }))?;
                let mut events = tx.take_changes()?;
                log.prepare(&mut events);
                tx.log_changes(&mut events)?;
                out = Some(events);
                Ok(())
            })
            .unwrap();
        let mut events = out.unwrap();
        assert_eq!(events.len(), 1);
        events.remove(0)
    }

    /// A write that commits and publishes.
    fn commit_published(runtime: &crate::Runtime, log: &ChangeLog, table: &str, body: &str) -> u64 {
        let event = commit_unpublished(runtime, log, table, body);
        let seq = event.seq;
        log.publish(vec![event]);
        seq
    }

    /// Number `late` commits first; number `early` commits after it and
    /// publishes first. Delivery holds `early` until `late` is out. With
    /// `publish_late`, `late` reaches the ring inside the grace; without,
    /// the dispatcher reads it from the durable log.
    fn the_publish_race(runtime: Arc<crate::Runtime>, table: &str, publish_late: bool) {
        let log = crate::server::build_persistent_change_log(&runtime).unwrap();
        let grace = if publish_late {
            Duration::from_secs(2)
        } else {
            Duration::from_millis(5)
        };
        let (seen, dispatcher) = start(&log, grace);
        let late = commit_unpublished(&runtime, &log, table, "late");
        let early = commit_published(&runtime, &log, table, "early");
        assert!(late.seq < early);
        if publish_late {
            std::thread::sleep(Duration::from_millis(50));
            assert!(
                !seen.events().contains(&early),
                "{early} went out before {}",
                late.seq
            );
            log.publish(vec![late.clone()]);
        }
        seen.wait_for(|s| s.contains(&Seen::Event(early)));
        let events = seen.events();
        let at = |seq| events.iter().position(|&s| s == seq);
        assert!(at(late.seq).unwrap() < at(early).unwrap(), "{events:?}");
        assert!(!seen.seen().contains(&Seen::Invalidated));
        // Each number once, rising.
        assert!(events.windows(2).all(|w| w[0] < w[1]), "{events:?}");
        dispatcher.stop();
    }

    fn sqlite_runtime(dir: &tempfile::TempDir, table: &str) -> Arc<crate::Runtime> {
        let path = dir.path().join("live.sqlite");
        Arc::new(crate::Runtime::open(path.to_str().unwrap(), message_manifest(table)).unwrap())
    }

    #[test]
    fn sqlite_a_write_published_late_goes_out_in_number_order() {
        let dir = tempfile::tempdir().unwrap();
        the_publish_race(sqlite_runtime(&dir, "Message"), "Message", true);
    }

    #[test]
    fn sqlite_a_write_never_published_is_read_from_the_log() {
        let dir = tempfile::tempdir().unwrap();
        the_publish_race(sqlite_runtime(&dir, "Message"), "Message", false);
    }

    fn postgres_runtime(table: &str) -> Option<Arc<crate::Runtime>> {
        let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
            eprintln!("skipping: PYLON_TEST_PG_URL not set");
            return None;
        };
        let manifest = message_manifest(table);
        let mut adapter =
            pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
        adapter
            .exec_raw(&format!("DROP TABLE IF EXISTS \"{table}\" CASCADE"))
            .unwrap();
        let plan = adapter.plan_from_live(&manifest).unwrap();
        adapter.apply_plan(&plan).unwrap();
        Some(Arc::new(
            crate::Runtime::open_postgres(&url, manifest).unwrap(),
        ))
    }

    #[test]
    fn postgres_a_write_published_late_goes_out_in_number_order() {
        if let Some(runtime) = postgres_runtime("LiveDispatchLate") {
            the_publish_race(runtime, "LiveDispatchLate", true);
        }
    }

    #[test]
    fn postgres_a_write_never_published_is_read_from_the_log() {
        if let Some(runtime) = postgres_runtime("LiveDispatchFill") {
            the_publish_race(runtime, "LiveDispatchFill", false);
        }
    }

    #[test]
    fn dropping_the_log_or_the_dispatcher_ends_the_thread() {
        let log = Arc::new(ChangeLog::new());
        let (_seen, dispatcher) = start(&log, GRACE);
        // Idle: no event, no wake.
        std::thread::sleep(Duration::from_millis(20));
        drop(log);
        let thread = dispatcher.thread.lock().unwrap().take().unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while !thread.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(thread.is_finished());

        let log = Arc::new(ChangeLog::new());
        let (_seen, dispatcher) = start(&log, GRACE);
        drop(dispatcher);
        log.append_committed(vec![event(1)]);
    }

    #[test]
    fn sessions_of_a_user_without_a_row_are_revoked_and_the_rest_kept() {
        use pylon_kernel::{AppManifest, ManifestEntity, ManifestField, MANIFEST_VERSION};
        let manifest = AppManifest {
            manifest_version: MANIFEST_VERSION,
            name: "sessions".into(),
            version: "0.1.0".into(),
            entities: vec![ManifestEntity {
                name: "User".into(),
                fields: vec![ManifestField {
                    name: "email".into(),
                    field_type: "string".into(),
                    ..Default::default()
                }],
                crdt: false,
                ..Default::default()
            }],
            ..Default::default()
        };
        let runtime = crate::Runtime::in_memory(manifest).unwrap();
        let kept_id = runtime
            .insert("User", &serde_json::json!({ "email": "kept@x.test" }))
            .unwrap();
        let sessions = pylon_auth::SessionStore::new();
        let kept = sessions.create(kept_id.clone());
        let gone = sessions.create("user_deleted_while_down".into());
        let guest = sessions.create_guest();
        // A guest session saved before `is_guest` existed.
        let legacy_guest = sessions.create("guest_legacy".into());
        let operator = sessions.create("op_studio".into());

        let revoked = revoke_sessions_of_deleted_users(&runtime, &sessions, "User");

        assert_eq!(revoked, 1);
        assert!(sessions.get(&gone.token).is_none());
        assert!(sessions.get(&kept.token).is_some());
        assert!(sessions.get(&guest.token).is_some());
        assert!(sessions.get(&legacy_guest.token).is_some());
        assert!(sessions.get(&operator.token).is_some());
    }
}
