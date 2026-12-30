//! Per-IP concurrent connection limiter used by every streaming endpoint
//! (WS notifier, SSE, shard WS). A single misbehaving peer should not be
//! able to exhaust the server's thread budget or per-client mutex pool by
//! opening hundreds of long-lived sockets.
//!
//! The limiter is cheap: one mutex, one HashMap entry per active IP. An
//! RAII guard released on disconnect decrements the count — callers cannot
//! leak a slot by forgetting to release it, even on panic.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Default cap on concurrent streaming connections per client IP. Generous
/// enough for normal browser tabs, chatty mobile apps, or shared NATs, but
/// stingy enough that one attacker can't open 10k sockets. Each endpoint
/// can override by constructing the counter with a different cap.
pub const DEFAULT_MAX_CONNECTIONS_PER_IP: u32 = 64;

/// Tracks how many concurrent streaming connections each client address
/// holds. An IPv6 client is its /64: one subscriber can use any address in
/// it.
pub struct IpConnCounter {
    counts: Mutex<HashMap<IpAddr, u32>>,
    cap: u32,
    /// Whether [`is_shared_address`] addresses have no cap.
    skip_shared: bool,
}

/// A cap for one client must not apply to an address that many share.
pub(crate) use pylon_auth::rate_limit::is_shared_address;

/// The address that stands for a client: IPv4, or the /64 of an IPv6
/// address.
pub(crate) fn client_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
        v4 => v4,
    }
}

impl Default for IpConnCounter {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_CONNECTIONS_PER_IP)
    }
}

impl IpConnCounter {
    pub fn new(cap: u32) -> Self {
        Self {
            counts: Mutex::new(HashMap::new()),
            cap,
            skip_shared: false,
        }
    }

    /// Like [`new`](Self::new), with no cap for an address that many users
    /// share (a proxy).
    pub fn for_clients(cap: u32) -> Self {
        Self {
            skip_shared: true,
            ..Self::new(cap)
        }
    }

    /// Increment the counter for `ip` if it hasn't hit the cap. Returns a
    /// guard that decrements on drop.
    pub fn acquire(self: &Arc<Self>, ip: IpAddr) -> Option<IpConnGuard> {
        let cap = if self.skip_shared && is_shared_address(ip) {
            u32::MAX
        } else {
            self.cap
        };
        let ip = client_key(ip);
        let mut map = self.counts.lock().unwrap();
        let held = map.get(&ip).copied().unwrap_or(0);
        if held >= cap {
            return None;
        }
        map.insert(ip, held + 1);
        Some(IpConnGuard {
            counter: Arc::clone(self),
            ip,
        })
    }

    #[cfg(test)]
    pub(crate) fn get(&self, ip: IpAddr) -> u32 {
        self.counts
            .lock()
            .unwrap()
            .get(&client_key(ip))
            .copied()
            .unwrap_or(0)
    }
}

/// RAII guard: decrements the IP's connection count when dropped. Hold it
/// for the full lifetime of the connection (thread, task) so the slot is
/// only released on actual disconnect.
pub struct IpConnGuard {
    counter: Arc<IpConnCounter>,
    ip: IpAddr,
}

impl Drop for IpConnGuard {
    fn drop(&mut self) {
        let mut map = self.counter.counts.lock().unwrap();
        if let Some(count) = map.get_mut(&self.ip) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                map.remove(&self.ip);
            }
        }
    }
}

/// A cap on all connections of one kind, and a cap for each client address.
pub(crate) struct ConnSlots {
    open: AtomicUsize,
    max: usize,
    per_ip: Arc<IpConnCounter>,
}

/// Which cap refused a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SlotRefused {
    Total,
    PerAddress,
}

/// One connection. Dropping it frees the slot.
pub(crate) struct ConnSlot {
    slots: Arc<ConnSlots>,
    _ip: IpConnGuard,
}

impl ConnSlots {
    pub(crate) fn new(max: usize, per_ip: IpConnCounter) -> Arc<Self> {
        Arc::new(Self {
            open: AtomicUsize::new(0),
            max,
            per_ip: Arc::new(per_ip),
        })
    }

    pub(crate) fn acquire(self: &Arc<Self>, ip: IpAddr) -> Result<ConnSlot, SlotRefused> {
        let ip = self.per_ip.acquire(ip).ok_or(SlotRefused::PerAddress)?;
        if self.open.fetch_add(1, Ordering::AcqRel) >= self.max {
            self.open.fetch_sub(1, Ordering::AcqRel);
            return Err(SlotRefused::Total);
        }
        Ok(ConnSlot {
            slots: Arc::clone(self),
            _ip: ip,
        })
    }

    pub(crate) fn open(&self) -> usize {
        self.open.load(Ordering::Acquire)
    }
}

impl Drop for ConnSlot {
    fn drop(&mut self) {
        self.slots.open.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ipv6_client_is_its_64() {
        let counter = Arc::new(IpConnCounter::new(1));
        let _a = counter.acquire("2001:db8:1:2::1".parse().unwrap()).unwrap();
        assert!(counter
            .acquire("2001:db8:1:2:ffff::9".parse().unwrap())
            .is_none());
        assert!(counter
            .acquire("2001:db8:1:3::1".parse().unwrap())
            .is_some());
        let _b = counter.acquire("192.0.2.1".parse().unwrap()).unwrap();
        assert!(counter
            .acquire("::ffff:192.0.2.1".parse().unwrap())
            .is_none());
    }

    #[test]
    fn a_shared_address_has_no_client_cap() {
        let counter = Arc::new(IpConnCounter::for_clients(1));
        for shared in ["127.0.0.1", "172.16.3.4", "fdaa::3", "172.68.1.1"] {
            let ip = shared.parse().unwrap();
            let _held: Vec<_> = (0..50).map(|_| counter.acquire(ip).unwrap()).collect();
        }
        let ip = "203.0.113.9".parse().unwrap();
        let _one = counter.acquire(ip).unwrap();
        assert!(counter.acquire(ip).is_none());
    }

    #[test]
    fn slots_have_a_total_cap() {
        let slots = ConnSlots::new(2, IpConnCounter::for_clients(1));
        let a = slots.acquire("192.0.2.1".parse().unwrap()).unwrap();
        assert_eq!(
            slots.acquire("192.0.2.1".parse().unwrap()).err(),
            Some(SlotRefused::PerAddress)
        );
        let _b = slots.acquire("192.0.2.2".parse().unwrap()).unwrap();
        assert_eq!(
            slots.acquire("192.0.2.3".parse().unwrap()).err(),
            Some(SlotRefused::Total)
        );
        drop(a);
        assert!(slots.acquire("192.0.2.3".parse().unwrap()).is_ok());
        assert_eq!(slots.open(), 1);
    }

    #[test]
    fn respects_cap() {
        let counter = Arc::new(IpConnCounter::new(3));
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let g1 = counter.acquire(ip).unwrap();
        let _g2 = counter.acquire(ip).unwrap();
        let _g3 = counter.acquire(ip).unwrap();
        assert!(counter.acquire(ip).is_none(), "at cap, next acquire fails");
        drop(g1);
        assert!(counter.acquire(ip).is_some(), "freed slot is reusable");
    }

    #[test]
    fn frees_on_drop() {
        let counter = Arc::new(IpConnCounter::new(3));
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        {
            let _g = counter.acquire(ip).unwrap();
            assert_eq!(counter.get(ip), 1);
        }
        assert_eq!(counter.get(ip), 0, "empty entries evicted");
    }

    #[test]
    fn isolates_ips() {
        let counter = Arc::new(IpConnCounter::new(2));
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        let b: IpAddr = "192.0.2.2".parse().unwrap();
        let _a1 = counter.acquire(a).unwrap();
        let _a2 = counter.acquire(a).unwrap();
        assert!(counter.acquire(a).is_none());
        assert!(counter.acquire(b).is_some(), "other IP not starved");
    }
}
