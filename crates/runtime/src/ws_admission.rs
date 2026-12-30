//! How many live-sync connections a server accepts.
//!
//! The WebSockets on the main port and on the dedicated port share one cap.
//! Server-sent event streams have a cap of the same size.

use std::net::{IpAddr, Ipv6Addr};
use std::sync::Arc;

use crate::ip_limit::{is_shared_address, ConnSlot, ConnSlots, IpConnCounter, SlotRefused};
use crate::rate_limit::RateLimiter;

/// Memory of one idle WebSocket: about 142 KB on Linux (two threads, their
/// buffers and the socket), with room for the allocator.
const BYTES_PER_CONNECTION: u64 = 150 * 1024;

/// Connections from one client address: an office of 200 people with two
/// browsers each.
const DEFAULT_PER_IP: u32 = 500;

/// Handshakes that are not finished, on a dedicated port.
const MAX_PENDING: usize = 256;
const MAX_PENDING_PER_IP: u32 = 64;

/// WebSocket handshakes from one client address in a minute.
const OPENS_PER_MINUTE: u32 = 1_200;

const MAX_CONNECTIONS_ENV: &str = "PYLON_WS_MAX_CONNECTIONS";
const PER_IP_ENV: &str = "PYLON_WS_MAX_PER_IP";

/// Connections that use at most half of `memory` bytes.
fn default_max(memory: u64) -> usize {
    ((memory / 2 / BYTES_PER_CONNECTION) as usize).clamp(256, 20_000)
}

fn env_number(name: &str) -> Option<u32> {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .filter(|n| *n > 0)
}

/// Why a connection was refused, and what the client should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refused {
    pub(crate) status: u16,
    pub(crate) code: &'static str,
    pub(crate) message: String,
    pub(crate) retry_after: u64,
}

pub(crate) struct Admission {
    slots: Arc<ConnSlots>,
    max: usize,
    per_ip: u32,
    opens: RateLimiter,
    pending: Arc<ConnSlots>,
}

impl Admission {
    /// The limits of this machine, or of the environment.
    pub(crate) fn from_env() -> Self {
        Self::new(
            env_number(MAX_CONNECTIONS_ENV)
                .map(|n| n as usize)
                .unwrap_or_else(|| default_max(crate::memory::limit_bytes())),
            env_number(PER_IP_ENV),
        )
    }

    /// `per_ip`: the operator's cap, which applies to every address.
    pub(crate) fn new(max: usize, per_ip: Option<u32>) -> Self {
        let counter = match per_ip {
            Some(cap) => IpConnCounter::new(cap),
            None => IpConnCounter::for_clients(DEFAULT_PER_IP),
        };
        Self {
            slots: ConnSlots::new(max, counter),
            max,
            per_ip: per_ip.unwrap_or(DEFAULT_PER_IP),
            opens: RateLimiter::new(OPENS_PER_MINUTE, 60),
            pending: ConnSlots::new(MAX_PENDING, IpConnCounter::for_clients(MAX_PENDING_PER_IP)),
        }
    }

    /// A place for a connection whose handshake is not finished. `peer` is
    /// the socket's address.
    pub(crate) fn begin(&self, peer: IpAddr) -> Option<ConnSlot> {
        self.pending.acquire(peer).ok()
    }

    /// A place for the connection of the client at `client_ip`, held until
    /// the connection ends. An address that is not known has no cap of its
    /// own.
    pub(crate) fn admit(&self, client_ip: &str) -> Result<ConnSlot, Refused> {
        let ip = client_ip
            .parse::<IpAddr>()
            .unwrap_or(IpAddr::V6(Ipv6Addr::UNSPECIFIED));
        if !is_shared_address(ip) {
            let key = crate::ip_limit::client_key(ip).to_string();
            if let Err(retry_after) = self.opens.check(&key) {
                return Err(Refused {
                    status: 429,
                    code: "RATE_LIMITED",
                    message: "Your network address opens connections too fast.".into(),
                    retry_after,
                });
            }
        }
        self.slots.acquire(ip).map_err(|refused| match refused {
            SlotRefused::PerAddress => Refused {
                status: 429,
                code: "TOO_MANY_CONNECTIONS",
                message: format!(
                    "Your network address has {} live connections, which is the limit. \
                     The server setting {PER_IP_ENV} changes it.",
                    self.per_ip
                ),
                retry_after: 10,
            },
            SlotRefused::Total => Refused {
                status: 503,
                code: "TOO_MANY_CONNECTIONS",
                message: format!(
                    "The server has {} live connections, which is its limit. \
                     The setting {MAX_CONNECTIONS_ENV} changes it.",
                    self.max
                ),
                retry_after: 10,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_cap_follows_the_memory() {
        let mib = 1024 * 1024;
        assert_eq!(default_max(256 * mib), 873);
        assert_eq!(default_max(512 * mib), 1_747);
        assert_eq!(default_max(64 * mib), 256);
        assert_eq!(default_max(1 << 40), 20_000);
    }

    #[test]
    fn an_office_behind_one_address_fits_and_one_address_cannot_take_all() {
        let limits = Admission::new(873, None);
        let office: Vec<_> = (0..400)
            .map(|_| limits.admit("203.0.113.7").unwrap())
            .collect();
        let rest: Vec<_> = (0..200)
            .map_while(|_| limits.admit("203.0.113.7").ok())
            .collect();
        assert_eq!(rest.len(), 100);
        let refused = limits.admit("203.0.113.7").err().unwrap();
        assert_eq!(
            (refused.status, refused.code),
            (429, "TOO_MANY_CONNECTIONS")
        );
        assert!(refused.message.contains("PYLON_WS_MAX_PER_IP"));
        assert!(limits.admit("203.0.113.8").is_ok());
        drop(office);
        assert!(limits.admit("203.0.113.7").is_ok());
    }

    #[test]
    fn a_proxy_address_is_not_one_client() {
        let limits = Admission::new(1_000, None);
        for proxy in ["172.16.0.1", "127.0.0.1", "not an address"] {
            let held: Vec<_> = (0..1_000).map(|_| limits.admit(proxy).unwrap()).collect();
            let refused = limits.admit(proxy).err().unwrap();
            assert_eq!(refused.status, 503);
            assert!(refused.message.contains("PYLON_WS_MAX_CONNECTIONS"));
            drop(held);
        }
        // The operator's own cap applies to every address.
        let limits = Admission::new(1_000, Some(1));
        let _one = limits.admit("127.0.0.1").unwrap();
        assert_eq!(limits.admit("127.0.0.1").err().unwrap().status, 429);
    }

    #[test]
    fn one_address_cannot_open_connections_without_end() {
        let limits = Admission::new(1_000, None);
        for _ in 0..OPENS_PER_MINUTE {
            limits.admit("203.0.113.7").unwrap();
        }
        let refused = limits.admit("203.0.113.7").err().unwrap();
        assert_eq!(refused.code, "RATE_LIMITED");
        assert!(refused.retry_after >= 1);
        assert!(limits.admit("203.0.113.8").is_ok());
    }
}
