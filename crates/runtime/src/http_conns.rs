//! The open HTTP connections of one server, and the pace of request bodies.
//!
//! The table caps the connections. At the cap, the connection that has been
//! idle longest closes, so idle connections cannot keep new clients out.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::ip_limit::{IpConnCounter, IpConnGuard};

/// The limits of a server's connections.
#[derive(Debug, Clone)]
pub(crate) struct ConnLimits {
    /// All open connections.
    pub(crate) max: usize,
    /// Connections from one address. A proxy's address has no such cap.
    pub(crate) per_peer: u32,
    /// How long a connection stays open with no request on it.
    pub(crate) idle: Duration,
    /// How long a client may accept no bytes of a response.
    pub(crate) write_stall: Duration,
    /// How often the two times above are checked.
    pub(crate) check_every: Duration,
}

impl Default for ConnLimits {
    fn default() -> Self {
        let max = std::env::var("PYLON_HTTP_MAX_CONNECTIONS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .filter(|n| *n > 0)
            .unwrap_or_else(|| default_max(descriptor_limit()));
        Self {
            max,
            per_peer: 512,
            idle: Duration::from_secs(120),
            write_stall: WRITE_STALL_TIMEOUT,
            check_every: Duration::from_secs(10),
        }
    }
}

/// How long a client may accept no bytes of a response before the server
/// gives up on it. A slow download that moves at all is not cut.
pub(crate) const WRITE_STALL_TIMEOUT: Duration = Duration::from_secs(120);

/// Half of the descriptors: files, the database and WebSockets use the rest.
fn default_max(descriptors: usize) -> usize {
    (descriptors / 2).clamp(128, 10_000)
}

/// The number of files and sockets this process may have open.
fn descriptor_limit() -> usize {
    #[cfg(unix)]
    {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `limit` is a valid rlimit for the call to fill.
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0 {
            return usize::try_from(limit.rlim_cur).unwrap_or(usize::MAX);
        }
    }
    20_000
}

pub(crate) struct ConnTable {
    pub(crate) limits: ConnLimits,
    per_peer: Arc<IpConnCounter>,
    open: Mutex<Open>,
}

#[derive(Default)]
struct Open {
    next_id: u64,
    conns: HashMap<u64, Arc<ConnState>>,
}

struct ConnState {
    in_use: Mutex<InUse>,
    evict: tokio::sync::Notify,
}

/// Under one lock, so a request starts or the connection closes, never both.
struct InUse {
    /// Requests whose response has not ended.
    active: usize,
    idle_since: Instant,
    evicted: bool,
}

impl InUse {
    fn idle_for(&self) -> Option<Duration> {
        (self.active == 0).then(|| self.idle_since.elapsed())
    }
}

impl ConnState {
    fn in_use(&self) -> std::sync::MutexGuard<'_, InUse> {
        self.in_use.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Close the connection, unless it has a request.
    fn evict_idle(&self) -> bool {
        let mut in_use = self.in_use();
        if in_use.active > 0 {
            return false;
        }
        in_use.evicted = true;
        self.evict.notify_one();
        true
    }
}

/// One admitted connection. Dropping it frees its place.
pub(crate) struct Conn {
    id: u64,
    state: Arc<ConnState>,
    table: Arc<ConnTable>,
    _peer: IpConnGuard,
}

/// One request on a connection, until its response ends.
pub(crate) struct ActiveRequest(Arc<ConnState>);

impl ConnTable {
    pub(crate) fn new(limits: ConnLimits) -> Arc<Self> {
        Arc::new(Self {
            per_peer: Arc::new(IpConnCounter::for_clients(limits.per_peer)),
            limits,
            open: Mutex::new(Open::default()),
        })
    }

    /// A place for a connection from `peer`, or None to close it.
    pub(crate) fn admit(self: &Arc<Self>, peer: IpAddr) -> Option<Conn> {
        let peer = self.per_peer.acquire(peer)?;
        let mut open = self.open.lock().unwrap_or_else(|p| p.into_inner());
        while open.conns.len() >= self.limits.max {
            let (&id, _) = open
                .conns
                .iter()
                .filter_map(|(id, state)| Some((id, state.in_use().idle_for()?)))
                .max_by_key(|(_, idle)| *idle)?;
            // It can have started a request since; then look again.
            if open.conns[&id].evict_idle() {
                open.conns.remove(&id);
            }
        }
        let id = open.next_id;
        open.next_id += 1;
        let state = Arc::new(ConnState {
            in_use: Mutex::new(InUse {
                active: 0,
                idle_since: Instant::now(),
                evicted: false,
            }),
            evict: tokio::sync::Notify::new(),
        });
        open.conns.insert(id, Arc::clone(&state));
        Some(Conn {
            id,
            state,
            table: Arc::clone(self),
            _peer: peer,
        })
    }

    #[cfg(test)]
    pub(crate) fn open(&self) -> usize {
        self.open.lock().unwrap().conns.len()
    }
}

impl Conn {
    #[cfg(test)]
    pub(crate) fn active(&self) -> usize {
        self.state.in_use().active
    }

    pub(crate) fn request(&self) -> RequestCounter {
        RequestCounter(Arc::clone(&self.state))
    }

    pub(crate) fn limits(&self) -> ConnLimits {
        self.table.limits.clone()
    }

    /// Whether no request has been open for the idle limit.
    pub(crate) fn is_idle_too_long(&self) -> bool {
        self.state
            .in_use()
            .idle_for()
            .is_some_and(|idle| idle >= self.table.limits.idle)
    }

    /// Resolves when another connection takes this one's place.
    pub(crate) async fn evicted(&self) {
        let evicted = self.state.in_use().evicted;
        if !evicted {
            self.state.evict.notified().await;
        }
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.table
            .open
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .conns
            .remove(&self.id);
    }
}

/// Counts the requests of one connection.
#[derive(Clone)]
pub(crate) struct RequestCounter(Arc<ConnState>);

impl RequestCounter {
    /// None when the connection is closing for another one: the request must
    /// not run.
    pub(crate) fn start(&self) -> Option<ActiveRequest> {
        let mut in_use = self.0.in_use();
        if in_use.evicted {
            return None;
        }
        in_use.active += 1;
        Some(ActiveRequest(Arc::clone(&self.0)))
    }
}

impl Drop for ActiveRequest {
    fn drop(&mut self) {
        let mut in_use = self.0.in_use();
        in_use.idle_since = Instant::now();
        in_use.active -= 1;
    }
}

/// Request bodies read before their request reaches a worker, in bytes held
/// at once by the whole process: a sixteenth of memory.
pub(crate) fn body_budget() -> &'static Arc<tokio::sync::Semaphore> {
    static BUDGET: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
    BUDGET.get_or_init(|| {
        const MIB: u64 = 1024 * 1024;
        let bytes = (crate::memory::limit_bytes() / 16).clamp(4 * MIB, 256 * MIB);
        Arc::new(tokio::sync::Semaphore::new(bytes as usize))
    })
}

/// The slowest average a request body may arrive at, in bytes a second. It is
/// far under a poor mobile link, so it ends only bodies that barely move.
const BODY_MIN_RATE: u64 = 1024;
/// The time before [`BODY_MIN_RATE`] applies, and the longest pause.
const BODY_GRACE: Duration = Duration::from_secs(30);

/// Measures how fast a request body arrives. Only time spent waiting for the
/// client counts.
#[derive(Default)]
pub(crate) struct BodyPace {
    waited: Duration,
    received: u64,
}

impl BodyPace {
    /// The longest wait for the next part.
    pub(crate) const PAUSE: Duration = BODY_GRACE;

    /// Count a part that took `waited`. False when the body is too slow.
    pub(crate) fn received(&mut self, bytes: usize, waited: Duration) -> bool {
        self.waited += waited;
        self.received += bytes as u64;
        let measured = self.waited.saturating_sub(BODY_GRACE);
        self.received >= measured.as_secs() * BODY_MIN_RATE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(max: usize) -> Arc<ConnTable> {
        ConnTable::new(ConnLimits {
            max,
            per_peer: 2,
            idle: Duration::from_millis(20),
            write_stall: Duration::from_secs(1),
            check_every: Duration::from_millis(5),
        })
    }

    #[test]
    fn a_full_table_closes_the_connection_that_was_idle_longest() {
        let table = table(2);
        let proxy = "10.0.0.1".parse().unwrap();
        let busy = table.admit(proxy).unwrap();
        let _request = busy.request().start().unwrap();
        let idle = table.admit(proxy).unwrap();
        let next = table.admit(proxy).unwrap();
        assert!(idle.state.in_use().evicted);
        assert!(!busy.state.in_use().evicted);
        assert_eq!(table.open(), 2);
        let _next_request = next.request().start().unwrap();
        assert!(
            table.admit(proxy).is_none(),
            "every connection has a request"
        );
        drop(idle);
        assert_eq!(table.open(), 2, "it lost its place already");
        drop(next);
        assert_eq!(table.open(), 1);
    }

    #[test]
    fn a_connection_starts_a_request_or_closes_but_not_both() {
        let table = table(1);
        let proxy: IpAddr = "10.0.0.1".parse().unwrap();
        for _ in 0..2_000 {
            let conn = table.admit(proxy).unwrap();
            let counter = conn.request();
            let gate = std::sync::Barrier::new(2);
            let (request, other) = std::thread::scope(|s| {
                let request = s.spawn(|| {
                    gate.wait();
                    counter.start()
                });
                gate.wait();
                let other = table.admit(proxy);
                (request.join().unwrap(), other)
            });
            assert_ne!(request.is_some(), other.is_some());
            assert_eq!(conn.state.in_use().evicted, other.is_some());
        }
    }

    #[test]
    fn one_client_has_a_cap_and_a_proxy_has_none() {
        let table = table(100);
        let client: IpAddr = "203.0.113.7".parse().unwrap();
        let held: Vec<_> = (0..2).map(|_| table.admit(client).unwrap()).collect();
        assert!(table.admit(client).is_none());
        drop(held);
        assert!(table.admit(client).is_some());
        let proxy: IpAddr = "172.16.0.2".parse().unwrap();
        let through_proxy: Vec<_> = (0..50).map(|_| table.admit(proxy)).collect();
        assert!(through_proxy.iter().all(Option::is_some));
    }

    #[test]
    fn a_connection_is_idle_only_with_no_request() {
        let table = table(4);
        let conn = table.admit("10.0.0.1".parse().unwrap()).unwrap();
        let request = conn.request().start().unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert!(!conn.is_idle_too_long());
        drop(request);
        assert!(!conn.is_idle_too_long(), "the time starts now");
        std::thread::sleep(Duration::from_millis(30));
        assert!(conn.is_idle_too_long());
    }

    #[test]
    fn a_slow_body_that_moves_is_not_too_slow() {
        // 5 KB a second for an hour.
        let mut pace = BodyPace::default();
        assert!((0..3600).all(|_| pace.received(5000, Duration::from_secs(1))));
        // One byte a second.
        let mut pace = BodyPace::default();
        let accepted = (0..3600)
            .take_while(|_| pace.received(1, Duration::from_secs(1)))
            .count();
        assert!((30..40).contains(&accepted), "{accepted}");
    }

    #[test]
    fn the_default_cap_leaves_descriptors_for_the_rest() {
        assert_eq!(default_max(256), 128);
        assert_eq!(default_max(10_240), 5_120);
        assert_eq!(default_max(usize::MAX), 10_000);
    }
}
