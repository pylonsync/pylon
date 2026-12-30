//! Reverse-proxy and Cloudflare-aware client IP resolution.

// ---------------------------------------------------------------------------
// Security headers
// ---------------------------------------------------------------------------

/// Resolve the real client IP behind `trust_proxy_hops` reverse
/// proxies. Returns an owned String; empty when no IP can be
/// determined (callers fall back to "anon" identity downstream).
///
/// `trust_proxy_hops == 0` is the safe default: we ignore XFF
/// entirely and use the socket address. Set to N when N trusted
/// proxies sit in front of Pylon — we take the Nth-from-the-right
/// XFF entry, which is the address the closest trusted proxy
/// observed. Honoring the leftmost (or just trusting the whole
/// header) lets any caller spoof their source IP by sending an
/// `X-Forwarded-For: 1.2.3.4` header themselves.
/// Priority list of client-IP headers (`PYLON_CLIENT_IP_HEADER`, comma-
/// separated, e.g. `cf-connecting-ip,fly-client-ip`). `resolve_client_ip`
/// returns the first one present + valid on the request, so an app reachable
/// BOTH through CloudFlare (real client in `CF-Connecting-IP`) AND directly
/// via Fly (real client in `Fly-Client-IP`) keys per-real-client on either
/// path — a single header can't.
///
/// Default when unset:
///  - On Fly (`FLY_APP_NAME` / `FLY_MACHINE_ID` present): `["fly-client-ip"]`.
///    Fly's proxy is always the last hop and stamps the connecting client
///    there; a client can't forge it, so it's safe with no origin lockdown.
///    This alone turns the rate-limiter from ONE global bucket (the Fly proxy
///    IP every request shares) into per-client. CloudFlare-fronted deploys
///    should prepend `cf-connecting-ip` (Pylon Cloud sets the full chain).
///  - Otherwise: empty → fall through to the X-Forwarded-For + trust-hops
///    logic below (self-hosted behavior unchanged).
///
/// SECURITY: Cloudflare's headers (`cf-connecting-ip`, `cf-connecting-ipv6`)
/// count only when the connecting address is a Cloudflare edge address (see
/// `resolve_client_ip_with`), so a request that reached the origin directly
/// cannot set them. Any other configured header (for example
/// `true-client-ip` from Akamai or a Cloudflare Enterprise zone) is used as
/// sent: it is safe only when the origin is reachable through that edge
/// alone (an IP allowlist or authenticated origin pulls).
pub(crate) fn client_ip_headers() -> &'static [String] {
    static H: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    H.get_or_init(|| {
        let on_fly = std::env::var_os("FLY_APP_NAME").is_some()
            || std::env::var_os("FLY_MACHINE_ID").is_some();
        parse_client_ip_headers(
            std::env::var("PYLON_CLIENT_IP_HEADER").ok().as_deref(),
            on_fly,
        )
    })
}

/// Pure parse of the client-IP-header chain (split out so it's testable
/// without touching process env). Explicit config always wins; otherwise a
/// Fly deploy defaults to the unspoofable `fly-client-ip`.
pub(super) fn parse_client_ip_headers(raw: Option<&str>, on_fly: bool) -> Vec<String> {
    let explicit: Vec<String> = raw
        .unwrap_or("")
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if !explicit.is_empty() {
        return explicit;
    }
    if on_fly {
        return vec!["fly-client-ip".to_string()];
    }
    Vec::new()
}

#[cfg(test)]
mod client_ip_header_tests {
    use super::parse_client_ip_headers;

    #[test]
    fn explicit_single_header_lowercased() {
        assert_eq!(
            parse_client_ip_headers(Some("CF-Connecting-IP"), false),
            vec!["cf-connecting-ip"]
        );
    }

    #[test]
    fn explicit_chain_preserves_priority_order_trims_blanks() {
        assert_eq!(
            parse_client_ip_headers(Some(" CF-Connecting-IP , , Fly-Client-IP "), true),
            vec!["cf-connecting-ip", "fly-client-ip"]
        );
    }

    #[test]
    fn explicit_overrides_the_fly_default() {
        // Operator pinned a single header — Fly default must NOT be appended.
        assert_eq!(
            parse_client_ip_headers(Some("true-client-ip"), true),
            vec!["true-client-ip"]
        );
    }

    #[test]
    fn unset_on_fly_defaults_to_fly_client_ip() {
        assert_eq!(parse_client_ip_headers(None, true), vec!["fly-client-ip"]);
        assert_eq!(
            parse_client_ip_headers(Some(""), true),
            vec!["fly-client-ip"]
        );
        assert_eq!(
            parse_client_ip_headers(Some("  , "), true),
            vec!["fly-client-ip"]
        );
    }

    #[test]
    fn unset_off_fly_is_empty_preserving_xff_behavior() {
        assert!(parse_client_ip_headers(None, false).is_empty());
        assert!(parse_client_ip_headers(Some(""), false).is_empty());
    }
}

/// The boot warning for a production server that keys per-client limits
/// on the socket address: nothing says where the real client IP is, so
/// behind a reverse proxy every client shares one bucket (guest sessions,
/// sign-in attempts, function calls). `None` when a source is set or in
/// dev mode.
pub(super) fn client_ip_source_warning(
    is_dev: bool,
    trust_proxy_hops: usize,
    client_ip_headers: &[String],
) -> Option<&'static str> {
    if is_dev || trust_proxy_hops > 0 || !client_ip_headers.is_empty() {
        return None;
    }
    Some(
        "[net] no client-IP source configured (PYLON_TRUST_PROXY_HOPS, \
         PYLON_CLIENT_IP_HEADER): per-client limits (guest sessions, sign-in \
         attempts, function calls) key on the socket address. Behind a reverse \
         proxy every client then shares one bucket; set one of the two.",
    )
}

#[cfg(test)]
mod client_ip_source_warning_tests {
    use super::client_ip_source_warning;

    #[test]
    fn warns_only_in_production_with_no_source() {
        assert!(client_ip_source_warning(false, 0, &[]).is_some());
        assert!(client_ip_source_warning(true, 0, &[]).is_none());
        assert!(client_ip_source_warning(false, 1, &[]).is_none());
        assert!(client_ip_source_warning(false, 0, &["cf-connecting-ip".to_string()]).is_none());
    }
}

pub(super) fn resolve_client_ip(
    request: &crate::http_transport::Request,
    trust_proxy_hops: usize,
) -> String {
    let socket_ip = request
        .remote_addr()
        .map(|a| a.ip().to_string())
        .unwrap_or_default();
    // tiny_http stores field names as AsciiStr; cast back to &str so
    // we can do the case-insensitive compare RFC 7230 calls for.
    client_ip_from(
        socket_ip,
        |name| {
            join_header_lines(
                name,
                request
                    .headers()
                    .iter()
                    .filter(|h| h.field.as_str().eq_ignore_ascii_case(name))
                    .map(|h| h.value.as_str()),
            )
        },
        client_ip_headers(),
        trust_proxy_hops,
    )
}

/// The value of header `name` from its lines. A proxy may add its own
/// `X-Forwarded-For` line below the one the client sent, so those lines are
/// one list (RFC 9110 §5.3). Of any other header, the first line.
pub(crate) fn join_header_lines<'a>(
    name: &str,
    mut lines: impl Iterator<Item = &'a str>,
) -> Option<String> {
    let first = lines.next()?.to_string();
    if !name.eq_ignore_ascii_case("x-forwarded-for") {
        return Some(first);
    }
    Some(lines.fold(first, |list, line| list + "," + line))
}

/// `PYLON_TRUST_PROXY_HOPS`: how many trusted reverse proxies sit in front
/// of the server (see [`resolve_client_ip`]). 0 when unset.
pub(crate) fn trust_proxy_hops_from_env() -> usize {
    std::env::var("PYLON_TRUST_PROXY_HOPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// The client IP of a request whose socket peer is `socket_ip`, from its
/// headers (`header(name)`, any case): the configured client-IP headers,
/// then X-Forwarded-For with `trust_proxy_hops` trusted proxies, then the
/// socket address. Shared by the HTTP server and the dedicated WebSocket
/// listener so both key per-client limits the same way.
pub(crate) fn client_ip_from(
    socket_ip: String,
    header: impl Fn(&str) -> Option<String>,
    client_ip_headers: &[String],
    trust_proxy_hops: usize,
) -> String {
    static ON_FLY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on_fly = *ON_FLY.get_or_init(|| {
        std::env::var_os("FLY_APP_NAME").is_some() || std::env::var_os("FLY_MACHINE_ID").is_some()
    });
    resolve_client_ip_with(
        socket_ip,
        header,
        client_ip_headers,
        trust_proxy_hops,
        on_fly,
    )
}

/// `ip` with an IPv4-mapped IPv6 address (`::ffff:1.2.3.4`, what a
/// dual-stack listener reports for an IPv4 client) written as IPv4, so one
/// client has one form whether it came from the socket or a header.
pub(super) fn canonical_ip(ip: String) -> String {
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => v6.to_ipv4_mapped().map(|v4| v4.to_string()).unwrap_or(ip),
        _ => ip,
    }
}

/// The client of `request`. `forwarded` is the address that the machine that
/// passed the request on signed; the socket and the headers name that machine.
pub(super) fn request_client_ip(
    request: &crate::http_transport::Request,
    forwarded: Option<&str>,
    trust_proxy_hops: usize,
) -> String {
    match forwarded {
        Some(ip) => canonical_ip(ip.to_string()),
        None => resolve_client_ip(request, trust_proxy_hops),
    }
}

/// [`client_ip_from`] with the Fly check passed in, so tests do not read the
/// process env.
///
/// `CF-Connecting-IP` (and `CF-Connecting-IPv6`) is used only when the
/// address that connected to this server is a Cloudflare address: on Fly, `Fly-Client-IP` (set by Fly's
/// proxy); elsewhere, the X-Forwarded-For entry the closest trusted proxy
/// saw, or the socket address. A request that reached the origin directly
/// can set `CF-Connecting-IP` itself; without this check it would choose
/// its own client IP.
pub(super) fn resolve_client_ip_with(
    socket_ip: String,
    header: impl Fn(&str) -> Option<String>,
    client_ip_headers: &[String],
    trust_proxy_hops: usize,
    on_fly: bool,
) -> String {
    let socket_ip = canonical_ip(socket_ip);
    let forwarded = forwarded_client_ip(&header, trust_proxy_hops);
    let edge_peer = || -> Option<std::net::IpAddr> {
        if on_fly {
            header("fly-client-ip").and_then(|v| v.trim().parse().ok())
        } else {
            forwarded
                .as_deref()
                .unwrap_or(socket_ip.as_str())
                .parse()
                .ok()
        }
    };
    // Edge client-IP header(s) take precedence, tried in priority order (e.g.
    // Cloudflare's CF-Connecting-IP, then Fly-Client-IP). Use the first one
    // present + parseable on this request; a configured header that's absent
    // (a direct hit that bypassed that edge) falls through to the next, then
    // to the X-Forwarded-For logic — never trust a missing value.
    for hdr in client_ip_headers {
        // Cloudflare sets CF-Connecting-IPv6 only with Pseudo IPv4 on.
        // Otherwise the visitor sent it, and CF-Connecting-IP has the client.
        let hdr = match header("cf-connecting-ip") {
            Some(v) if hdr == "cf-connecting-ipv6" && !is_pseudo_ipv4(&v) => "cf-connecting-ip",
            _ => hdr.as_str(),
        };
        let Some(v) = header(hdr).map(|v| v.trim().to_string()) else {
            continue;
        };
        if v.parse::<std::net::IpAddr>().is_err() {
            continue;
        }
        if is_cloudflare_header(hdr) && !edge_peer().is_some_and(is_cloudflare_ip) {
            continue;
        }
        return canonical_ip(v);
    }
    forwarded.map(canonical_ip).unwrap_or(socket_ip)
}

/// Whether `ip` is in 240.0.0.0/4, which Cloudflare's Pseudo IPv4 puts in
/// place of an IPv6 client address.
fn is_pseudo_ipv4(ip: &str) -> bool {
    ip.trim()
        .parse::<std::net::Ipv4Addr>()
        .is_ok_and(|ip| ip.octets()[0] >= 240)
}

/// Headers only Cloudflare's edge sets. Other edge headers carry no
/// address range Pylon can check.
pub(super) fn is_cloudflare_header(name: &str) -> bool {
    matches!(name, "cf-connecting-ip" | "cf-connecting-ipv6")
}

/// The X-Forwarded-For entry the closest of `trust_proxy_hops` trusted
/// proxies observed, when it is a valid IP.
pub(super) fn forwarded_client_ip(
    header: &impl Fn(&str) -> Option<String>,
    trust_proxy_hops: usize,
) -> Option<String> {
    if trust_proxy_hops == 0 {
        return None;
    }
    let xff = header("X-Forwarded-For")?;
    // XFF is "client, proxy1, proxy2" — the leftmost is whatever the
    // first hop SAID was the client (untrusted), and each subsequent
    // entry is what the next hop saw. With N trusted proxies, the
    // Nth-from-right is the IP our closest trusted proxy verified. Too
    // few entries means a request that bypassed the expected chain.
    let entries: Vec<&str> = xff.split(',').map(str::trim).collect();
    if entries.len() < trust_proxy_hops {
        return None;
    }
    let candidate = entries[entries.len() - trust_proxy_hops];
    // Validate it parses as an IP before using as a bucket key —
    // garbage-in would let attackers poison the rate-limit map.
    candidate
        .parse::<std::net::IpAddr>()
        .is_ok()
        .then(|| candidate.to_string())
}

use pylon_auth::rate_limit::is_cloudflare_ip;

#[cfg(test)]
mod client_ip_resolution_tests {
    use super::{forwarded_client_ip, is_cloudflare_ip, join_header_lines, resolve_client_ip_with};

    fn headers<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.to_string())
        }
    }

    fn cloud_chain() -> Vec<String> {
        vec!["cf-connecting-ip".into(), "fly-client-ip".into()]
    }

    #[test]
    fn cloudflare_ranges_match_and_neighbours_do_not() {
        for ip in [
            "104.16.0.1",
            "172.71.255.254",
            "2606:4700::1",
            "::ffff:162.158.1.1",
        ] {
            assert!(is_cloudflare_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["104.15.255.255", "8.8.8.8", "2606:4701::1", "10.0.0.1"] {
            assert!(!is_cloudflare_ip(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn on_fly_through_cloudflare_uses_cf_connecting_ip() {
        let h = [
            ("CF-Connecting-IP", "203.0.113.7"),
            ("Fly-Client-IP", "162.158.4.4"),
        ];
        let ip = resolve_client_ip_with("172.16.0.1".into(), headers(&h), &cloud_chain(), 0, true);
        assert_eq!(ip, "203.0.113.7");
    }

    #[test]
    fn on_fly_direct_hit_cannot_forge_cf_connecting_ip() {
        // The caller connected to Fly directly and set CF-Connecting-IP.
        let h = [
            ("CF-Connecting-IP", "1.2.3.4"),
            ("Fly-Client-IP", "198.51.100.9"),
        ];
        let ip = resolve_client_ip_with("172.16.0.1".into(), headers(&h), &cloud_chain(), 0, true);
        assert_eq!(ip, "198.51.100.9");
    }

    #[test]
    fn self_hosted_cf_header_needs_a_cloudflare_peer() {
        let chain = vec!["cf-connecting-ip".to_string()];
        let h = [("CF-Connecting-IP", "203.0.113.7")];
        // Socket peer is a Cloudflare edge: honored.
        assert_eq!(
            resolve_client_ip_with("162.158.0.9".into(), headers(&h), &chain, 0, false),
            "203.0.113.7"
        );
        // Socket peer is the caller: ignored.
        assert_eq!(
            resolve_client_ip_with("198.51.100.9".into(), headers(&h), &chain, 0, false),
            "198.51.100.9"
        );
        // Behind one trusted proxy that saw a Cloudflare edge: honored.
        let h = [
            ("CF-Connecting-IP", "203.0.113.7"),
            ("X-Forwarded-For", "203.0.113.7, 162.158.0.9"),
        ];
        assert_eq!(
            resolve_client_ip_with("10.0.0.2".into(), headers(&h), &chain, 1, false),
            "203.0.113.7"
        );
    }

    #[test]
    fn cf_connecting_ipv6_is_gated_like_cf_connecting_ip() {
        let chain = vec!["cf-connecting-ipv6".to_string()];
        let h = [("CF-Connecting-IPv6", "2001:db8::7")];
        assert_eq!(
            resolve_client_ip_with("198.51.100.9".into(), headers(&h), &chain, 0, false),
            "198.51.100.9"
        );
        assert_eq!(
            resolve_client_ip_with("2606:4700::1".into(), headers(&h), &chain, 0, false),
            "2001:db8::7"
        );
    }

    #[test]
    fn cf_connecting_ipv6_counts_only_with_pseudo_ipv4() {
        let chain = vec!["cf-connecting-ipv6".to_string()];
        let pseudo = [
            ("CF-Connecting-IP", "240.16.0.1"),
            ("CF-Connecting-IPv6", "2001:db8::7"),
        ];
        assert_eq!(
            resolve_client_ip_with("2606:4700::1".into(), headers(&pseudo), &chain, 0, false),
            "2001:db8::7"
        );
        // Pseudo IPv4 is off: the visitor sent the IPv6 header.
        let sent = [
            ("CF-Connecting-IP", "203.0.113.7"),
            ("CF-Connecting-IPv6", "2001:db8::7"),
        ];
        assert_eq!(
            resolve_client_ip_with("2606:4700::1".into(), headers(&sent), &chain, 0, false),
            "203.0.113.7"
        );
    }

    #[test]
    fn ipv4_mapped_addresses_are_written_as_ipv4() {
        assert_eq!(
            resolve_client_ip_with("::ffff:127.0.0.1".into(), headers(&[]), &[], 0, false),
            "127.0.0.1"
        );
        let chain = vec!["true-client-ip".to_string()];
        let h = [("True-Client-IP", "::ffff:203.0.113.8")];
        assert_eq!(
            resolve_client_ip_with("10.0.0.2".into(), headers(&h), &chain, 0, false),
            "203.0.113.8"
        );
        assert_eq!(
            resolve_client_ip_with("2001:db8::1".into(), headers(&[]), &[], 0, false),
            "2001:db8::1"
        );
    }

    #[test]
    fn forwarded_for_lines_are_one_list() {
        let lines = ["1.1.1.1", "203.0.113.9, 10.0.0.1"];
        let joined = join_header_lines("X-Forwarded-For", lines.into_iter());
        let header = |_: &str| joined.clone();
        assert_eq!(
            forwarded_client_ip(&header, 2).as_deref(),
            Some("203.0.113.9")
        );
        assert_eq!(
            join_header_lines("fly-client-ip", lines.into_iter()).as_deref(),
            Some("1.1.1.1")
        );
    }

    #[test]
    fn other_headers_and_xff_behave_as_before() {
        let chain = vec!["true-client-ip".to_string()];
        let h = [("True-Client-IP", "203.0.113.8")];
        assert_eq!(
            resolve_client_ip_with("10.0.0.2".into(), headers(&h), &chain, 0, false),
            "203.0.113.8"
        );
        let h = [("X-Forwarded-For", "1.2.3.4, 203.0.113.9")];
        assert_eq!(
            resolve_client_ip_with("10.0.0.2".into(), headers(&h), &[], 1, false),
            "203.0.113.9"
        );
        assert_eq!(
            resolve_client_ip_with("10.0.0.2".into(), headers(&h), &[], 0, false),
            "10.0.0.2"
        );
    }
}

#[cfg(test)]
mod forwarded_request_tests {
    use super::request_client_ip;
    use crate::http_transport::{Header, Request, TestRequest};
    use crate::shard_cluster::FORWARDED_HEADER;
    use crate::shard_route::{forwarded_client_ip, forwarded_value};

    fn request(header: &str, url: &str) -> Request {
        TestRequest::new()
            .with_path(url)
            .with_remote_addr("203.0.113.200:4000".parse().unwrap())
            .with_header(Header::from_bytes(FORWARDED_HEADER, header).unwrap())
            .into()
    }

    #[test]
    fn a_forwarded_request_counts_for_the_client_that_was_signed() {
        crate::shard_cluster::call_key_for_tests();
        let url = "/api/shards/zone/input";
        let client = |header: &str, url: &str| {
            let request = request(header, url);
            let forwarded = forwarded_client_ip(&request, Some("b"));
            request_client_ip(&request, forwarded.as_deref(), 0)
        };
        let signed = forwarded_value("198.51.100.7", "GET", url, "b").unwrap();
        assert_eq!(client(&signed, url), "198.51.100.7");

        // Without a signature for this request, the socket names the client.
        let signed = forwarded_value("198.51.100.7", "GET", url, "b").unwrap();
        assert_eq!(client(&signed, "/api/shards/zone/connect"), "203.0.113.200");
        assert_eq!(client("198.51.100.7;t=1", url), "203.0.113.200");
    }
}
