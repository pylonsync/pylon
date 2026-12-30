//! Resumable function streams.
//!
//! Every SSE function call (`POST /api/fn/:name` with an
//! `Accept: text/event-stream` that actually streams) gets a buffered,
//! sequence-numbered stream in this hub. The producer (the Bun handler's
//! `ctx.stream.write`) appends frames here and NEVER blocks on the HTTP
//! transport; HTTP connections are just subscribers that replay from a
//! cursor and then live-tail. A client that disconnects mid-stream —
//! closed laptop, flaky mobile network, proxy idle timeout — reconnects
//! to `GET /api/fn-streams/<id>` with its last seen `id:` and catches
//! up. The terminal `result`/`error` frame is buffered too, so a client
//! that comes back after the handler finished still gets the answer.
//!
//! Scope, honestly: buffers are in-memory and bounded. Resume survives
//! any transport failure; it does not survive a server restart — the
//! producing handler wouldn't survive one either. Restart-durable
//! execution is what `ctx.workflows` is for.
//!
//! Model: per-stream ring under a per-stream mutex + condvar
//! (`Arc<StreamEntry>`), with the hub map itself under a coarse mutex
//! only for id lookup. Readers PULL frames from the ring (lossless, no
//! per-subscriber queues to overflow); appends `notify_all` waiters.
//! Byte-cap eviction drops the oldest frames and advances a truncation
//! watermark — a resume below the watermark gets `Gone`, mirroring the
//! sync change-log's 410 contract.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Default per-stream buffer cap (bytes of frame data). At ~4 bytes per
/// streamed token this holds several full LLM responses.
const DEFAULT_MAX_BYTES_PER_STREAM: usize = 4 * 1024 * 1024;
/// Default retention for completed streams.
const DEFAULT_RETAIN_SECS: u64 = 3600;
/// Default cap on concurrently buffered streams. Live SSE connections
/// are separately bounded by the StreamLimiter; this bounds memory held
/// for disconnected/completed streams.
const DEFAULT_MAX_STREAMS: usize = 2000;
/// A Live stream that has produced nothing and been read by nobody for
/// this long is considered abandoned (its call long since hit the fn
/// timeout) and is reaped by cleanup.
const ABANDONED_LIVE_SECS: u64 = 24 * 3600;
/// Per-frame bookkeeping cost added to the byte accounting: seq +
/// Option<String> event + String headers + VecDeque slot. Without
/// this, a handler writing 1-byte chunks would pin ~100x its nominal
/// budget in real memory.
const FRAME_OVERHEAD_BYTES: usize = 96;
/// The default budget for all buffered streams is an eighth of the memory,
/// within these limits. Completed streams evict oldest-first when the total
/// crosses it, and new streams are refused.
const MIN_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;
/// The most bytes and streams of one owner, as a part of the totals.
const OWNER_BYTES_PART: usize = 4;
const OWNER_STREAMS_PART: usize = 20;
/// A share below this would refuse the calls that one owner can run at once.
const MIN_OWNER_STREAMS: usize = 32;
/// The newest bytes a running stream always keeps when the budget is spent.
/// A normal AI reply fits in it.
const KEPT_LIVE_BYTES: usize = 256 * 1024;
/// A completed stream younger than this is protected from cap/budget
/// eviction — "come back for the result" must survive an attacker
/// churning new streams.
const EVICTION_GRACE_SECS: u64 = 300;

fn frame_cost(event: Option<&str>, data: &str) -> usize {
    data.len() + event.map(str::len).unwrap_or(0) + FRAME_OVERHEAD_BYTES
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamFrame {
    pub seq: u64,
    /// SSE event type (`ctx.stream.writeEvent`); `None` for plain data
    /// frames. Terminal frames use `"result"` / `"error"`.
    pub event: Option<String>,
    pub data: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamStatus {
    Live,
    Done,
    Failed,
}

/// Ownership snapshot for the resume endpoint's auth check.
#[derive(Debug, Clone)]
pub struct StreamMeta {
    pub fn_name: String,
    pub user_id: Option<String>,
    pub tenant_id: Option<String>,
    pub status: StreamStatus,
}

struct StreamBuf {
    frames: std::collections::VecDeque<StreamFrame>,
    /// Next seq to assign. Seqs start at 1 (0 = "from the beginning").
    next_seq: u64,
    /// Lowest seq still in the ring. A resume cursor below
    /// `oldest_seq - 1` cannot be served contiguously → Gone.
    oldest_seq: u64,
    bytes: usize,
    status: StreamStatus,
    meta: StreamMeta,
    created_at: Instant,
    completed_at: Option<Instant>,
    /// Last time a reader pulled frames — keeps an abandoned-stream
    /// reap from killing a stream someone is actively tailing.
    last_read_at: Instant,
}

pub struct StreamEntry {
    state: Mutex<StreamBuf>,
    cond: Condvar,
    owner: Option<Owner>,
}

/// Who a stream counts for, and the bytes of all streams of that owner.
#[derive(Clone)]
struct Owner {
    key: Arc<str>,
    bytes: Arc<std::sync::atomic::AtomicUsize>,
}

/// Why [`StreamHub::create`] refused a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateRefused {
    /// The owner's running streams use up the owner's share.
    OwnerFull,
    /// The hub is full.
    HubFull,
}

fn default_total_bytes(memory: u64) -> usize {
    ((memory / 8) as usize).clamp(MIN_TOTAL_BYTES, MAX_TOTAL_BYTES)
}

impl StreamEntry {
    /// Make the readers waiting in [`StreamHub::wait_frames`] look at their
    /// `stop` again.
    pub fn wake(&self) {
        let _state = self.state.lock().unwrap();
        self.cond.notify_all();
    }
}

/// Result of one blocking wait for frames past a cursor.
#[derive(Debug)]
pub enum WaitOutcome {
    /// Frames after the cursor, in order. May include the terminal
    /// frame; check `ended`.
    Frames(Vec<StreamFrame>, /* ended: */ bool),
    /// The caller's `stop` said so.
    Stopped,
    /// Timed out with nothing new and the stream still live — emit a
    /// heartbeat and wait again.
    Heartbeat,
    /// Stream is terminal and the cursor is at the tip — nothing more
    /// will come.
    Ended,
    /// The cursor points below the retention window (byte-cap eviction
    /// dropped those frames). Carries the oldest seq still served.
    Gone(u64),
}

pub struct StreamHub {
    streams: Mutex<HashMap<String, Arc<StreamEntry>>>,
    max_bytes_per_stream: usize,
    retain: Duration,
    max_streams: usize,
    /// Sum of every stream's accounted bytes. Updated under entry
    /// locks; read without.
    total_bytes: std::sync::atomic::AtomicUsize,
    max_total_bytes: usize,
    eviction_grace: Duration,
}

fn env_parse<T: std::str::FromStr>(key: &str) -> Option<T> {
    std::env::var(key).ok().and_then(|s| s.trim().parse().ok())
}

impl StreamHub {
    pub fn from_env() -> Self {
        Self {
            streams: Mutex::new(HashMap::new()),
            max_bytes_per_stream: env_parse::<usize>("PYLON_STREAM_BUFFER_MAX_BYTES")
                .filter(|n| *n > 0)
                .unwrap_or(DEFAULT_MAX_BYTES_PER_STREAM),
            retain: Duration::from_secs(
                env_parse::<u64>("PYLON_STREAM_RETAIN_SECS")
                    .filter(|n| *n > 0)
                    .unwrap_or(DEFAULT_RETAIN_SECS),
            ),
            max_streams: env_parse::<usize>("PYLON_STREAM_MAX")
                .filter(|n| *n > 0)
                .unwrap_or(DEFAULT_MAX_STREAMS),
            total_bytes: std::sync::atomic::AtomicUsize::new(0),
            max_total_bytes: env_parse::<usize>("PYLON_STREAM_TOTAL_MAX_BYTES")
                .filter(|n| *n > 0)
                .unwrap_or_else(|| default_total_bytes(crate::memory::limit_bytes())),
            eviction_grace: Duration::from_secs(EVICTION_GRACE_SECS),
        }
    }

    #[cfg(test)]
    pub fn with_caps(max_bytes_per_stream: usize, retain_secs: u64, max_streams: usize) -> Self {
        Self {
            streams: Mutex::new(HashMap::new()),
            max_bytes_per_stream,
            retain: Duration::from_secs(retain_secs),
            max_streams,
            total_bytes: std::sync::atomic::AtomicUsize::new(0),
            max_total_bytes: MAX_TOTAL_BYTES,
            eviction_grace: Duration::from_secs(EVICTION_GRACE_SECS),
        }
    }

    #[cfg(test)]
    pub fn set_eviction_grace_for_test(&mut self, secs: u64) {
        self.eviction_grace = Duration::from_secs(secs);
    }

    /// Register a new stream for `owner` (a user id or a client address).
    ///
    /// An owner over its share loses its own oldest completed stream first.
    pub fn create(
        &self,
        stream_id: String,
        owner: Option<&str>,
        fn_name: &str,
        user_id: Option<&str>,
        tenant_id: Option<&str>,
    ) -> Result<Arc<StreamEntry>, CreateRefused> {
        if self.is_over_budget() {
            self.enforce_global_budget();
            if self.is_over_budget() {
                return Err(CreateRefused::HubFull);
            }
        }
        let mut streams = self.streams.lock().unwrap();
        let owner = match owner {
            Some(key) => Some(self.make_room_for_owner(&mut streams, key)?),
            None => None,
        };
        if streams.len() >= self.max_streams {
            // A completed stream inside the grace window can hold a result
            // that nobody has read yet, so the new stream is refused instead.
            let victim = self
                .evictable(&streams)
                .into_iter()
                .next()
                .ok_or(CreateRefused::HubFull)?;
            self.drop_stream(&mut streams, &victim);
        }
        let now = Instant::now();
        let entry = Arc::new(StreamEntry {
            state: Mutex::new(StreamBuf {
                frames: std::collections::VecDeque::new(),
                next_seq: 1,
                oldest_seq: 1,
                bytes: 0,
                status: StreamStatus::Live,
                meta: StreamMeta {
                    fn_name: fn_name.to_string(),
                    user_id: user_id.map(str::to_string),
                    tenant_id: tenant_id.map(str::to_string),
                    status: StreamStatus::Live,
                },
                created_at: now,
                completed_at: None,
                last_read_at: now,
            }),
            cond: Condvar::new(),
            owner,
        });
        streams.insert(stream_id, Arc::clone(&entry));
        Ok(entry)
    }

    /// The owner's record, after its oldest completed streams made room for
    /// one more.
    fn make_room_for_owner(
        &self,
        streams: &mut HashMap<String, Arc<StreamEntry>>,
        key: &str,
    ) -> Result<Owner, CreateRefused> {
        use std::sync::atomic::Ordering;
        let max_streams = (self.max_streams / OWNER_STREAMS_PART)
            .max(MIN_OWNER_STREAMS)
            .min(self.max_streams);
        let mut owner = None;
        let mut count = 0;
        let mut completed = Vec::new();
        for (id, entry) in streams.iter() {
            let Some(o) = entry.owner.as_ref().filter(|o| &*o.key == key) else {
                continue;
            };
            owner.get_or_insert_with(|| o.clone());
            count += 1;
            if let Some(done) = entry.state.lock().unwrap().completed_at {
                completed.push((done, id.clone()));
            }
        }
        let Some(owner) = owner else {
            return Ok(Owner {
                key: key.into(),
                bytes: Arc::default(),
            });
        };
        completed.sort();
        for (_, id) in completed {
            if count < max_streams && owner.bytes.load(Ordering::Relaxed) < self.owner_bytes() {
                break;
            }
            self.drop_stream(streams, &id);
            count -= 1;
        }
        if count >= max_streams || owner.bytes.load(Ordering::Relaxed) >= self.owner_bytes() {
            return Err(CreateRefused::OwnerFull);
        }
        Ok(owner)
    }

    fn owner_bytes(&self) -> usize {
        self.max_total_bytes / OWNER_BYTES_PART
    }

    fn is_over_budget(&self) -> bool {
        self.total_bytes.load(std::sync::atomic::Ordering::Relaxed) >= self.max_total_bytes
    }

    fn add_bytes(&self, entry: &StreamEntry, bytes: usize) {
        use std::sync::atomic::Ordering;
        self.total_bytes.fetch_add(bytes, Ordering::Relaxed);
        if let Some(owner) = &entry.owner {
            owner.bytes.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    fn free_bytes(&self, entry: &StreamEntry, bytes: usize) {
        use std::sync::atomic::Ordering;
        self.total_bytes.fetch_sub(bytes, Ordering::Relaxed);
        if let Some(owner) = &entry.owner {
            owner.bytes.fetch_sub(bytes, Ordering::Relaxed);
        }
    }

    fn drop_stream(&self, streams: &mut HashMap<String, Arc<StreamEntry>>, id: &str) {
        if let Some(entry) = streams.remove(id) {
            let bytes = entry.state.lock().unwrap().bytes;
            self.free_bytes(&entry, bytes);
        }
    }

    /// The completed streams that may go, first the ones past the grace
    /// window, oldest first. Then the ones inside it whose owner uses at least
    /// half of the owner's share: one owner's results must not keep the hub
    /// full for everyone.
    fn evictable(&self, streams: &HashMap<String, Arc<StreamEntry>>) -> Vec<String> {
        use std::sync::atomic::Ordering;
        let now = Instant::now();
        let mut found: Vec<(bool, Instant, String)> = streams
            .iter()
            .filter_map(|(id, e)| {
                let done = e.state.lock().unwrap().completed_at?;
                let fresh = now.duration_since(done) < self.eviction_grace;
                let large_owner = e
                    .owner
                    .as_ref()
                    .is_some_and(|o| o.bytes.load(Ordering::Relaxed) >= self.owner_bytes() / 2);
                (!fresh || large_owner).then(|| (fresh, done, id.clone()))
            })
            .collect();
        found.sort();
        found.into_iter().map(|(_, _, id)| id).collect()
    }

    pub fn get(&self, stream_id: &str) -> Option<Arc<StreamEntry>> {
        self.streams.lock().unwrap().get(stream_id).cloned()
    }

    /// Drop a stream immediately. Used when a call turns out not to
    /// stream at all (plain-JSON answer) — nothing to resume.
    pub fn remove(&self, stream_id: &str) {
        self.drop_stream(&mut self.streams.lock().unwrap(), stream_id);
    }

    /// Evict completed streams until the byte budget is met. Never touches
    /// running streams. Lock order: map, then entry.
    pub fn enforce_global_budget(&self) {
        if !self.is_over_budget() {
            return;
        }
        let mut streams = self.streams.lock().unwrap();
        for id in self.evictable(&streams) {
            if !self.is_over_budget() {
                break;
            }
            self.drop_stream(&mut streams, &id);
        }
    }

    /// Drop completed streams past retention, and Live streams that
    /// have been abandoned (no reads, no writes) for 24h. Returns the
    /// number removed.
    pub fn cleanup_expired(&self) -> usize {
        let now = Instant::now();
        let mut streams = self.streams.lock().unwrap();
        let before = streams.len();
        streams.retain(|_, e| {
            let st = e.state.lock().unwrap();
            let keep = match st.status {
                StreamStatus::Live => {
                    let last_activity = st.last_read_at.max(st.created_at);
                    now.duration_since(last_activity) < Duration::from_secs(ABANDONED_LIVE_SECS)
                }
                _ => match st.completed_at {
                    Some(done) => now.duration_since(done) < self.retain,
                    None => true,
                },
            };
            if !keep {
                self.free_bytes(e, st.bytes);
            }
            keep
        });
        before - streams.len()
    }

    /// Buffered-stream count (metrics / tests).
    pub fn len(&self) -> usize {
        self.streams.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Append a data frame. Returns the assigned seq. Callers should
    /// follow up with [`Self::enforce_global_budget`] outside any entry
    /// lock when the append pushed the fleet total over budget.
    pub fn append(&self, entry: &StreamEntry, event: Option<&str>, data: &str) -> u64 {
        let cost = frame_cost(event, data);
        let mut st = entry.state.lock().unwrap();
        let seq = st.next_seq;
        st.next_seq += 1;
        st.bytes += cost;
        self.add_bytes(entry, cost);
        st.frames.push_back(StreamFrame {
            seq,
            event: event.map(str::to_string),
            data: data.to_string(),
        });
        self.evict_over_cap(entry, &mut st);
        drop(st);
        entry.cond.notify_all();
        seq
    }

    /// Byte-cap eviction: drop oldest, advance the truncation
    /// watermark. Never evicts the newest frame. A stream also gives up
    /// frames when its owner's share or the total is spent.
    fn evict_over_cap(&self, entry: &StreamEntry, st: &mut StreamBuf) {
        use std::sync::atomic::Ordering;
        let over_cap = |bytes: usize| {
            bytes > self.max_bytes_per_stream
                || (bytes > KEPT_LIVE_BYTES
                    && (self.is_over_budget()
                        || entry
                            .owner
                            .as_ref()
                            .is_some_and(|o| o.bytes.load(Ordering::Relaxed) > self.owner_bytes())))
        };
        while over_cap(st.bytes) && st.frames.len() > 1 {
            if let Some(dropped) = st.frames.pop_front() {
                let cost = frame_cost(dropped.event.as_deref(), &dropped.data);
                st.bytes -= cost;
                self.free_bytes(entry, cost);
                st.oldest_seq = dropped.seq + 1;
            }
        }
    }

    /// Terminal success. The result frame is buffered like any other so
    /// late resumes still receive it.
    pub fn complete(&self, entry: &StreamEntry, result_json: &str) {
        self.finish(entry, StreamStatus::Done, "result", result_json);
    }

    /// Terminal failure.
    pub fn fail(&self, entry: &StreamEntry, error_json: &str) {
        self.finish(entry, StreamStatus::Failed, "error", error_json);
    }

    fn finish(&self, entry: &StreamEntry, status: StreamStatus, event: &str, data: &str) {
        let cost = frame_cost(Some(event), data);
        let mut st = entry.state.lock().unwrap();
        if st.status != StreamStatus::Live {
            return; // already terminal — keep the first outcome
        }
        let seq = st.next_seq;
        st.next_seq += 1;
        st.bytes += cost;
        self.add_bytes(entry, cost);
        st.frames.push_back(StreamFrame {
            seq,
            event: Some(event.to_string()),
            data: data.to_string(),
        });
        // A huge return value must not bypass the per-stream cap; the
        // terminal frame itself is the back of the deque and survives.
        self.evict_over_cap(entry, &mut st);
        st.status = status;
        st.meta.status = status;
        st.completed_at = Some(Instant::now());
        drop(st);
        entry.cond.notify_all();
    }

    pub fn meta(&self, entry: &StreamEntry) -> StreamMeta {
        entry.state.lock().unwrap().meta.clone()
    }

    /// Lowest seq still served from the ring. A resume cursor must be
    /// >= this - 1 to be served contiguously; below it → 410.
    pub fn oldest_seq(&self, entry: &StreamEntry) -> u64 {
        entry.state.lock().unwrap().oldest_seq
    }

    /// Blocking wait for frames past `after_seq`. `timeout` bounds the
    /// wait so the caller can interleave heartbeats and notice dead
    /// sockets. Lossless: frames come from the ring, not a queue.
    pub fn wait_frames(
        &self,
        entry: &StreamEntry,
        after_seq: u64,
        timeout: Duration,
        stop: impl Fn() -> bool,
    ) -> WaitOutcome {
        let mut st = entry.state.lock().unwrap();
        st.last_read_at = Instant::now();
        loop {
            if stop() {
                return WaitOutcome::Stopped;
            }
            // Cursor below the retention window? (after_seq must be
            // >= oldest_seq - 1 to serve contiguously from the ring.)
            if after_seq + 1 < st.oldest_seq {
                return WaitOutcome::Gone(st.oldest_seq);
            }
            let fresh: Vec<StreamFrame> = st
                .frames
                .iter()
                .filter(|f| f.seq > after_seq)
                .cloned()
                .collect();
            if !fresh.is_empty() {
                let ended = st.status != StreamStatus::Live;
                let at_tip = fresh.last().map(|f| f.seq + 1) == Some(st.next_seq);
                return WaitOutcome::Frames(fresh, ended && at_tip);
            }
            if st.status != StreamStatus::Live {
                return WaitOutcome::Ended;
            }
            let (guard, res) = entry.cond.wait_timeout(st, timeout).unwrap();
            st = guard;
            st.last_read_at = Instant::now();
            if res.timed_out() {
                // Re-check once before signalling heartbeat: the wait
                // can time out concurrently with an append.
                let has_fresh = st.frames.iter().any(|f| f.seq > after_seq);
                let live = st.status == StreamStatus::Live;
                if !has_fresh {
                    if live {
                        return WaitOutcome::Heartbeat;
                    }
                    return WaitOutcome::Ended;
                }
                // fall through to the collect at loop top
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub() -> StreamHub {
        StreamHub::with_caps(1024, 3600, 10)
    }

    fn frames(o: WaitOutcome) -> (Vec<StreamFrame>, bool) {
        match o {
            WaitOutcome::Frames(f, ended) => (f, ended),
            other => panic!("expected frames, got {other:?}"),
        }
    }

    #[test]
    fn append_replay_and_terminal() {
        let h = hub();
        let e = h
            .create("s1".into(), None, "chat", Some("u1"), None)
            .unwrap();
        assert_eq!(h.append(&e, None, "hello"), 1);
        assert_eq!(h.append(&e, Some("tick"), "x"), 2);
        h.complete(&e, "{\"ok\":true}");

        // Full replay from 0.
        let (f, ended) = frames(h.wait_frames(&e, 0, Duration::from_millis(10), || false));
        assert_eq!(f.len(), 3);
        assert_eq!(f[0].data, "hello");
        assert_eq!(f[1].event.as_deref(), Some("tick"));
        assert_eq!(f[2].event.as_deref(), Some("result"));
        assert!(ended);

        // Mid-cursor resume.
        let (f, ended) = frames(h.wait_frames(&e, 1, Duration::from_millis(10), || false));
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].seq, 2);
        assert!(ended);

        // At-tip resume on a terminal stream.
        assert!(matches!(
            h.wait_frames(&e, 3, Duration::from_millis(10), || false),
            WaitOutcome::Ended
        ));

        // A second terminal is ignored — first outcome wins.
        h.fail(&e, "{\"code\":\"X\"}");
        let (f, _) = frames(h.wait_frames(&e, 0, Duration::from_millis(10), || false));
        assert_eq!(f.len(), 3);
        assert_eq!(h.meta(&e).status, StreamStatus::Done);
    }

    #[test]
    fn live_wait_heartbeats_then_delivers() {
        let h = Arc::new(hub());
        let e = h.create("s1".into(), None, "chat", None, None).unwrap();
        assert!(matches!(
            h.wait_frames(&e, 0, Duration::from_millis(20), || false),
            WaitOutcome::Heartbeat
        ));
        let h2 = Arc::clone(&h);
        let e2 = h.get("s1").unwrap();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            h2.append(&e2, None, "late");
        });
        let (f, ended) = frames(h.wait_frames(&e, 0, Duration::from_secs(5), || false));
        assert_eq!(f[0].data, "late");
        assert!(!ended);
        t.join().unwrap();
    }

    #[test]
    fn byte_cap_evicts_oldest_and_gones_stale_cursors() {
        let h = StreamHub::with_caps(100, 3600, 10);
        let e = h.create("s1".into(), None, "chat", None, None).unwrap();
        // 10 frames × 30 bytes overflows the 100-byte cap.
        for i in 0..10 {
            h.append(&e, None, &format!("{:030}", i));
        }
        // Cursor 0 fell off retention.
        match h.wait_frames(&e, 0, Duration::from_millis(10), || false) {
            WaitOutcome::Gone(oldest) => assert!(oldest > 1),
            other => panic!("expected Gone, got {other:?}"),
        }
        // A recent cursor still works.
        let (f, _) = frames(h.wait_frames(&e, 9, Duration::from_millis(10), || false));
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].seq, 10);
    }

    #[test]
    fn stream_cap_protects_fresh_results_then_evicts_stale_ones() {
        let mut h = StreamHub::with_caps(1024, 3600, 2);
        h.set_eviction_grace_for_test(3600);
        let a = h.create("a".into(), None, "f", None, None).unwrap();
        let _b = h.create("b".into(), None, "f", None, None).unwrap();
        // Hub full of LIVE streams — refuse (caller answers 503).
        assert!(h.create("c".into(), None, "f", None, None).is_err());
        // A FRESH completed stream is inside the eviction grace window:
        // its un-fetched result must survive an attacker churning new
        // streams, so create still refuses.
        h.complete(&a, "null");
        assert!(
            h.create("c".into(), None, "f", None, None).is_err(),
            "fresh completed streams are protected from eviction"
        );
        assert!(h.get("a").is_some());
        // Outside the grace window the stale completed stream is fair game.
        h.set_eviction_grace_for_test(0);
        std::thread::sleep(Duration::from_millis(5));
        assert!(h.create("c".into(), None, "f", None, None).is_ok());
        assert!(h.get("a").is_none(), "stale completed stream was evicted");
        assert!(h.get("b").is_some());
    }

    #[test]
    fn byte_accounting_tracks_total_and_frees_on_removal() {
        use std::sync::atomic::Ordering;
        let h = StreamHub::with_caps(1024 * 1024, 3600, 10);
        let e = h.create("s1".into(), None, "f", None, None).unwrap();
        h.append(&e, None, "0123456789");
        h.append(&e, Some("tick"), "x");
        let total = h.total_bytes.load(Ordering::Relaxed);
        // data + event bytes + per-frame overhead, both frames.
        assert_eq!(
            total,
            10 + FRAME_OVERHEAD_BYTES + 1 + 4 + FRAME_OVERHEAD_BYTES
        );
        h.complete(&e, "null");
        let with_terminal = h.total_bytes.load(Ordering::Relaxed);
        assert!(with_terminal > total);
        h.remove("s1");
        assert_eq!(
            h.total_bytes.load(Ordering::Relaxed),
            0,
            "removal frees the budget"
        );
    }

    #[test]
    fn cleanup_reaps_expired_completed_streams() {
        let h = StreamHub::with_caps(1024, 0, 10); // 0s retention
        let e = h.create("s1".into(), None, "f", None, None).unwrap();
        h.complete(&e, "null");
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(h.cleanup_expired(), 1);
        assert!(h.get("s1").is_none());
    }

    #[test]
    fn ownership_metadata_survives() {
        let h = hub();
        let e = h
            .create("s1".into(), None, "chat", Some("u9"), Some("t3"))
            .unwrap();
        let m = h.meta(&e);
        assert_eq!(m.fn_name, "chat");
        assert_eq!(m.user_id.as_deref(), Some("u9"));
        assert_eq!(m.tenant_id.as_deref(), Some("t3"));
        assert_eq!(m.status, StreamStatus::Live);
    }

    #[test]
    fn the_default_budget_follows_the_memory() {
        const MIB: u64 = 1024 * 1024;
        assert_eq!(default_total_bytes(256 * MIB), 32 << 20);
        assert_eq!(default_total_bytes(64 * MIB), 16 << 20);
        assert_eq!(default_total_bytes(64 * 1024 * MIB), 256 << 20);
    }

    #[test]
    fn an_owner_over_its_share_loses_its_own_oldest_result() {
        let mut h = StreamHub::with_caps(4096, 3600, 100);
        h.max_total_bytes = 4000;
        let other = h
            .create("other".into(), Some("bob"), "f", None, None)
            .unwrap();
        h.complete(&other, "null");
        for id in ["a1", "a2"] {
            let e = h.create(id.into(), Some("ann"), "f", None, None).unwrap();
            h.append(&e, None, &"x".repeat(500));
            h.complete(&e, "null");
        }
        assert!(h.create("a3".into(), Some("ann"), "f", None, None).is_ok());
        assert!(h.get("a1").is_none());
        assert!(h.get("a2").is_some());
        assert!(h.get("other").is_some());
    }

    #[test]
    fn an_owner_whose_running_streams_fill_its_share_is_refused_alone() {
        let mut h = StreamHub::with_caps(4096, 3600, 100);
        h.max_total_bytes = 4000;
        let e = h.create("a".into(), Some("ann"), "f", None, None).unwrap();
        h.append(&e, None, &"x".repeat(1000));
        assert_eq!(
            h.create("a2".into(), Some("ann"), "f", None, None).err(),
            Some(CreateRefused::OwnerFull)
        );
        assert!(h.create("b".into(), Some("bob"), "f", None, None).is_ok());
    }

    #[test]
    fn results_of_large_owners_do_not_keep_the_hub_full() {
        let mut h = StreamHub::with_caps(4096, 3600, 100);
        h.max_total_bytes = 4000;
        for owner in ["o1", "o2", "o3", "o4"] {
            let e = h
                .create(owner.into(), Some(owner), "f", None, None)
                .unwrap();
            h.append(&e, None, &"x".repeat(1000));
            h.complete(&e, "null");
        }
        assert!(h.create("b".into(), Some("bob"), "f", None, None).is_ok());
    }

    #[test]
    fn running_streams_give_up_old_frames_when_the_budget_is_spent() {
        let mut h = StreamHub::with_caps(4 << 20, 3600, 100);
        h.max_total_bytes = 4 << 20;
        let chunk = "x".repeat(64 * 1024);
        let streams: Vec<_> = (0..8)
            .map(|i| {
                h.create(format!("s{i}"), Some("ann"), "f", None, None)
                    .unwrap()
            })
            .collect();
        for _ in 0..40 {
            for e in &streams {
                h.append(e, None, &chunk);
            }
        }
        let total = h.total_bytes.load(std::sync::atomic::Ordering::Relaxed);
        assert!(total <= 8 * (KEPT_LIVE_BYTES + (128 << 10)), "{total}");
    }
}
