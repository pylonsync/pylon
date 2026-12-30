//! SSRF egress guard — classify an IP as unsafe for a server-initiated
//! outbound request, and resolve a host while dropping unsafe addresses.
//!
//! Lives in `pylon-kernel` (pure `std::net`, no deps) so every crate that
//! fetches a URL whose host is even indirectly user-influenced shares ONE
//! vetted classification predicate — the place SSRF bugs hide. The
//! ureq-specific wiring (no-follow agent, per-hop allowlist re-check)
//! stays in each consumer crate; only the predicate + resolver are shared.
//!
//! Consumers: the image optimizer (`/_pylon/image`), OIDC issuer discovery
//! (org SSO), and (planned) outbound webhooks.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};

/// Returns `true` if `ip` must NOT be the target of a server-initiated
/// outbound request. Blocks loopback, private (RFC1918), link-local
/// (incl. the 169.254.169.254 cloud-metadata range), CGNAT shared space,
/// "this-network" 0.0.0.0/8, broadcast, documentation, benchmarking,
/// protocol assignments, reserved, and multicast, plus the IPv6
/// equivalents. An IPv6 address that carries an IPv4 one (mapped,
/// compatible, NAT64 `64:ff9b::/96`, 6to4 `2002::/16`) is checked as that
/// IPv4 address, so `::ffff:169.254.169.254` is blocked and a public host
/// behind NAT64 is not.
pub fn is_blocked_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => match embedded_ipv4(v6) {
            Some(v4) => is_blocked_ipv4(&v4),
            None => is_blocked_ipv6(v6),
        },
    }
}

/// The IPv4 address that a packet to `ip` ends up at.
fn embedded_ipv4(ip: &Ipv6Addr) -> Option<Ipv4Addr> {
    let v4 = |high: u16, low: u16| {
        let ([a, b], [c, d]) = (high.to_be_bytes(), low.to_be_bytes());
        Ipv4Addr::new(a, b, c, d)
    };
    match ip.segments() {
        [0x64, 0xff9b, 0, 0, 0, 0, high, low] => Some(v4(high, low)), // NAT64
        [0x2002, high, low, ..] => Some(v4(high, low)),               // 6to4
        // ::ffff:a.b.c.d (mapped) and ::a.b.c.d (compatible), including
        // ::1 -> 0.0.0.1 and :: -> 0.0.0.0, which the v4 check rejects.
        _ => ip.to_ipv4(),
    }
}

fn is_blocked_ipv4(ip: &Ipv4Addr) -> bool {
    ip.is_loopback()            // 127.0.0.0/8
        || ip.is_private()      // 10/8, 172.16/12, 192.168/16
        || ip.is_link_local()   // 169.254.0.0/16 (incl. cloud metadata)
        || ip.is_broadcast()    // 255.255.255.255
        || ip.is_documentation()// 192.0.2/24, 198.51.100/24, 203.0.113/24
        || ip.is_unspecified()  // 0.0.0.0
        || ip.is_multicast()    // 224.0.0.0/4
        || is_shared_v4(ip)     // 100.64.0.0/10 (CGNAT, RFC6598)
        || ip.octets()[0] == 0 // 0.0.0.0/8 "this network" (RFC791)
        || ip.octets()[0] >= 240 // 240.0.0.0/4 reserved
        || ip.octets()[..3] == [192, 0, 0] // protocol assignments (RFC6890)
        || (ip.octets()[0] == 198 && ip.octets()[1] & 0xfe == 18) // 198.18.0.0/15 benchmarking
}

/// 100.64.0.0/10 — `Ipv4Addr::is_shared` is unstable, so check by hand.
fn is_shared_v4(ip: &Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (o[1] & 0xc0) == 64
}

fn is_blocked_ipv6(ip: &Ipv6Addr) -> bool {
    let s = ip.segments();
    ip.is_loopback()                  // ::1
        || ip.is_unspecified()        // ::
        || ip.is_multicast()          // ff00::/8
        || (ip.segments()[0] & 0xfe00) == 0xfc00 // fc00::/7 unique-local
        || (ip.segments()[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local unicast
        || (s[0] & 0xffc0) == 0xfec0  // fec0::/10 site-local
        || s[..3] == [0x64, 0xff9b, 1] // 64:ff9b:1::/48 local NAT64
        || s[..4] == [0x100, 0, 0, 0] // 100::/64 discard
        || s[..2] == [0x2001, 0]      // 2001::/32 Teredo
        || s[..2] == [0x2001, 0xdb8] // 2001:db8::/32 documentation
}

/// Resolve `netloc` ("host:port") to socket addresses, dropping any that
/// [`is_blocked_ip`] rejects. Errors if no safe address remains.
///
/// Designed to be plugged in as a ureq custom resolver: ureq connects to
/// exactly the addresses this returns, so the resolution that validates is
/// the one used to connect — closing the DNS-rebinding TOCTOU gap (no
/// second, unvalidated lookup at connect time). A direct private-IP target
/// (`http://169.254.169.254/...`) is rejected here too.
pub fn resolve_guarded(netloc: &str) -> io::Result<Vec<SocketAddr>> {
    let safe: Vec<SocketAddr> = netloc
        .to_socket_addrs()?
        .filter(|a| !is_blocked_ip(&a.ip()))
        .collect();
    if safe.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to connect to a private/loopback/link-local address (SSRF guard)",
        ));
    }
    Ok(safe)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocked(s: &str) -> bool {
        is_blocked_ip(&s.parse::<IpAddr>().unwrap())
    }

    #[test]
    fn blocks_ipv4_internal_ranges() {
        for ip in [
            "127.0.0.1",
            "10.0.0.5",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254", // cloud metadata
            "100.64.0.1",      // CGNAT
            "0.0.0.0",
            "0.1.2.3",
            "255.255.255.255",
            "224.0.0.1",
            "192.0.0.8",
            "198.18.0.1",
            "198.19.255.255",
            "240.0.0.1",
        ] {
            assert!(blocked(ip), "{ip} must be blocked");
        }
    }

    #[test]
    fn allows_public_ipv4() {
        for ip in [
            "8.8.8.8",
            "1.1.1.1",
            "172.32.0.1",
            "93.184.216.34",
            "192.0.1.1",
            "198.20.0.1",
        ] {
            assert!(!blocked(ip), "{ip} must be allowed");
        }
    }

    #[test]
    fn blocks_ipv6_internal_and_mapped() {
        for ip in [
            "::1",                    // loopback
            "::",                     // unspecified
            "fe80::1",                // link-local
            "fc00::1",                // unique-local
            "fd12:3456::1",           // unique-local
            "ff02::1",                // multicast
            "::ffff:127.0.0.1",       // mapped loopback
            "::ffff:169.254.169.254", // mapped metadata
            "::ffff:10.0.0.1",        // mapped private
            "64:ff9b::a9fe:a9fe",     // metadata through NAT64
            "64:ff9b::7f00:1",        // loopback through NAT64
            "64:ff9b:1::a00:1",       // local NAT64
            "2002:a9fe:a9fe::1",      // metadata through 6to4
            "2002:c0a8:101::",        // private through 6to4
            "2001:0:4136:e378::1",    // Teredo
            "2001:db8::1",            // documentation
            "100::1",                 // discard
            "fec0::1",                // site-local
        ] {
            assert!(blocked(ip), "{ip} must be blocked");
        }
    }

    #[test]
    fn allows_public_ipv6() {
        for ip in [
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808", // a public host through NAT64
            "2002:808:808::1",
        ] {
            assert!(!blocked(ip), "{ip} must be allowed");
        }
    }

    #[test]
    fn resolve_guarded_rejects_loopback_literal() {
        // 127.0.0.1 resolves to itself and is blocked → error, no addrs.
        let err = resolve_guarded("127.0.0.1:80").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn resolve_guarded_allows_public_literal() {
        let addrs = resolve_guarded("8.8.8.8:443").expect("public IP must resolve");
        assert!(!addrs.is_empty());
        assert!(addrs.iter().all(|a| !is_blocked_ip(&a.ip())));
    }
}
