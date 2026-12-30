//! The public URL of a request, as the client addressed it.
//!
//! A reverse proxy (Fly, Cloudflare, nginx) sits between the client and
//! Pylon, so the socket never sees the client's scheme, and the `Host`
//! header is whatever the last hop sent. Webhook providers that sign the
//! full URL (Twilio's `X-Twilio-Signature`) need the URL the provider
//! called, so this module rebuilds it under the same host-trust rules the
//! SSR origin resolver uses (`resolveOrigin` in
//! packages/functions/src/ssr-runtime.ts, `ssr_cache_host_bucket` in the
//! runtime's frontend).
//!
//! A request host is trusted when it is the host of `PYLON_PUBLIC_URL`,
//! `PYLON_CANONICAL_HOST`, a `PYLON_TRUSTED_HOSTS` entry, or a platform
//! (tenant) domain of the app. In dev mode a loopback host is trusted too.

/// Operator configuration that decides which request hosts are trusted and
/// what the canonical origin is. Read from the environment with
/// [`PublicOriginConfig::from_env`]; tests build it directly.
#[derive(Debug, Clone, Default)]
pub struct PublicOriginConfig {
    /// `PYLON_PUBLIC_URL`, trailing slashes trimmed. Empty when unset.
    pub public_url: String,
    /// `PYLON_CANONICAL_HOST`. Empty when unset.
    pub canonical_host: String,
    /// `PYLON_TRUSTED_HOSTS`, split on commas.
    pub trusted_hosts: Vec<String>,
}

impl PublicOriginConfig {
    pub fn from_env() -> Self {
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        Self {
            public_url: var("PYLON_PUBLIC_URL")
                .trim()
                .trim_end_matches('/')
                .to_string(),
            canonical_host: var("PYLON_CANONICAL_HOST").trim().to_string(),
            trusted_hosts: var("PYLON_TRUSTED_HOSTS")
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
        }
    }

    /// True when `host` (lowercase authority, as [`host_of`] returns) is in
    /// the operator allowlist: the `PYLON_PUBLIC_URL` host,
    /// `PYLON_CANONICAL_HOST`, or a `PYLON_TRUSTED_HOSTS` entry.
    pub fn allows_host(&self, host: &str) -> bool {
        if host.is_empty() {
            return false;
        }
        std::iter::once(self.public_url.as_str())
            .chain(std::iter::once(self.canonical_host.as_str()))
            .chain(self.trusted_hosts.iter().map(String::as_str))
            .flat_map(configured_hosts)
            .any(|h| h == host)
    }

    /// True when `host` is in the operator allowlist, accepted by
    /// `tenant_host` (the app's platform domains), or loopback in dev mode.
    pub fn trusts_host(
        &self,
        host: &str,
        is_dev: bool,
        tenant_host: impl Fn(&str) -> bool,
    ) -> bool {
        !host.is_empty()
            && ((is_dev && is_loopback_host(host)) || self.allows_host(host) || tenant_host(host))
    }

    /// A warning for a server that knows none of its own hosts.
    pub fn missing_origin_warning(&self) -> Option<&'static str> {
        let known = self.canonical_origin().is_some()
            || self
                .trusted_hosts
                .iter()
                .any(|h| !configured_host(h).is_empty());
        (!known).then_some(
            "PYLON_PUBLIC_URL is not set, so ctx.request.url holds only the path of a request. \
             Set it to the public address of this app, for example https://app.example.com",
        )
    }

    /// The canonical origin (`scheme://authority`): the origin of
    /// `PYLON_PUBLIC_URL`, else `https://` + `PYLON_CANONICAL_HOST`. `None`
    /// when neither is set.
    pub fn canonical_origin(&self) -> Option<String> {
        if let Some((scheme, rest)) = self.public_url.split_once("://") {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            if !authority.is_empty() {
                return Some(format!(
                    "{}://{}",
                    scheme.to_ascii_lowercase(),
                    authority.to_ascii_lowercase()
                ));
            }
        }
        let canon = configured_host(&self.canonical_host);
        (!canon.is_empty()).then(|| format!("https://{canon}"))
    }
}

/// The lowercase authority (`host[:port]`) of a configured URL or bare host
/// (`PYLON_PUBLIC_URL`, `PYLON_CANONICAL_HOST`, `PYLON_TRUSTED_HOSTS`). A full
/// URL goes through a URL parser, like `new URL(v).host` in `hostOf`
/// (packages/functions/src/ssr-runtime.ts): the host is lowercased and the
/// scheme's default port dropped. `https://App.example.com:8443/base` →
/// `app.example.com:8443`; `https://docs.example.com:443` →
/// `docs.example.com`. Unparseable → "".
pub fn configured_host(value: &str) -> String {
    let t = value.trim();
    if t.is_empty() {
        return String::new();
    }
    if !t.contains("://") {
        return t.trim_matches('/').to_ascii_lowercase();
    }
    match url::Url::parse(t) {
        Ok(u) => match (u.host_str(), u.port()) {
            (Some(h), Some(p)) => format!("{h}:{p}").to_ascii_lowercase(),
            (Some(h), None) => h.to_ascii_lowercase(),
            (None, _) => String::new(),
        },
        Err(_) => String::new(),
    }
}

/// The request hosts a configured value trusts: its parsed host
/// ([`configured_host`]), and, when the value spells out the scheme's default
/// port, that host with the port (`http://hooks.example.com:80` also trusts
/// `hooks.example.com:80`). Both use the parser's normalized host, so a raw
/// spelling such as `127.1` never reaches the allowlist. An `https:` URL with
/// no port also trusts `host:443`; browsers send either, and an off-loopback
/// origin is always rendered as https. No other default port is added: an
/// implicit `:80` would render as `https://host:80`. Mirrors
/// `configuredHosts` in packages/functions/src/ssr-runtime.ts.
pub fn configured_hosts(value: &str) -> Vec<String> {
    let host = configured_host(value);
    if host.is_empty() {
        return Vec::new();
    }
    let mut hosts = vec![host.clone()];
    let Ok(u) = url::Url::parse(value.trim()) else {
        return hosts;
    };
    if u.port().is_some() {
        // A non-default port is already part of `host`.
        return hosts;
    }
    let port =
        explicit_port(value.trim()).or_else(|| (u.scheme() == "https").then(|| "443".to_string()));
    if let Some(port) = port {
        hosts.push(format!("{host}:{port}"));
    }
    hosts
}

/// The HTTP(S) scheme of a configured URL (`http` or `https`), if it parses
/// as one. Mirrors `configuredScheme` in packages/functions/src/ssr-runtime.ts.
pub fn configured_scheme(value: &str) -> Option<&'static str> {
    let t = value.trim();
    if !t.contains("://") {
        return None;
    }
    match url::Url::parse(t).ok()?.scheme() {
        "http" => Some("http"),
        "https" => Some("https"),
        _ => None,
    }
}

/// The port a URL spells out in its authority, if any. The authority ends at
/// the first `/`, `?` or `#`; user info before `@` is skipped.
fn explicit_port(url: &str) -> Option<String> {
    let rest = &url[url.find("://")? + 3..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let after_host = match host_port.rfind(']') {
        Some(i) => &host_port[i + 1..],
        None => host_port,
    };
    let port = after_host.rsplit_once(':')?.1;
    (!port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())).then(|| port.to_string())
}

/// The lowercase authority (`host[:port]`) of a URL or bare host value, as
/// written: no URL parsing, so a default port is kept.
/// `https://App.example.com:8443/base` → `app.example.com:8443`. Request host
/// headers go through this and [`is_valid_authority`]; configured values go
/// through [`configured_host`].
pub fn host_of(value: &str) -> String {
    let t = value.trim();
    if t.is_empty() {
        return String::new();
    }
    let host = match t.find("://") {
        Some(i) => t[i + 3..].split('/').next().unwrap_or(""),
        None => t.trim_matches('/'),
    };
    host.to_ascii_lowercase()
}

/// Loopback host? `host` is a lowercase authority (`host[:port]`,
/// `[ipv6]:port`). True for exactly `localhost`, a dotted IPv4 address in
/// 127.0.0.0/8 without leading zeros, `::1`, or `0.0.0.0`, with an
/// optional numeric port. The
/// match is exact, so `localhost.example.com` and `127.evil.test` are not
/// loopback. Mirrors `isLoopbackHost` in packages/functions/src/ssr-runtime.ts.
pub fn is_loopback_host(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        // [ipv6] or [ipv6]:port
        let Some((inner, after)) = rest.split_once(']') else {
            return false;
        };
        if !(after.is_empty() || after.strip_prefix(':').is_some_and(is_port)) {
            return false;
        }
        inner
    } else {
        match host.split_once(':') {
            // A bare IPv6 address has several colons and no brackets.
            Some((name, port)) if !port.contains(':') => {
                if !is_port(port) {
                    return false;
                }
                name
            }
            Some(_) => host,
            None => host,
        }
    };
    if name == "localhost" {
        return true;
    }
    // IPv6 loopback only in its short textual form, so this matches the
    // TS check exactly (it does not canonicalize IPv6).
    if name == "::1" {
        return true;
    }
    match name.parse::<std::net::Ipv4Addr>() {
        Ok(ip) => ip.is_loopback() || ip.is_unspecified(),
        Err(_) => false,
    }
}

fn is_port(s: &str) -> bool {
    !s.is_empty() && s.len() <= 5 && s.bytes().all(|b| b.is_ascii_digit())
}

/// The full URL the client requested: `scheme://host` + `path_and_query`.
///
/// Host, in order of precedence:
/// 1. The first `X-Forwarded-Host` entry, when trusted.
/// 2. The `Host` header, when trusted.
/// 3. The canonical origin ([`PublicOriginConfig::canonical_origin`]). Its
///    scheme is used as is, and `X-Forwarded-Proto` is ignored.
/// 4. In dev mode, when no canonical origin is configured, the untrusted
///    `X-Forwarded-Host` or `Host` value. This covers local development
///    behind a tunnel.
///
/// Scheme for cases 1, 2, and 4: the first `X-Forwarded-Proto` entry when it
/// is `http` or `https`, else `http` for a loopback host and `https` for any
/// other host. The forwarded scheme only switches between the http and https
/// forms of the same trusted host, so a client that forges it can only make
/// a signature check fail.
///
/// `headers` are (name, value) pairs; names match case-insensitively.
/// `path_and_query` is the request target as received. With no host from this
/// list, the return value is `path_and_query` alone: a host that nobody
/// vouched for is not put into a URL.
pub fn request_public_url(
    headers: &[(String, String)],
    path_and_query: &str,
    cfg: &PublicOriginConfig,
    is_dev: bool,
    tenant_host: impl Fn(&str) -> bool,
) -> String {
    let header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    let first_entry = |v: &str| host_of(v.split(',').next().unwrap_or(""));
    let forwarded_host = header("x-forwarded-host").map(first_entry);
    let host = header("host").map(first_entry);
    let candidates: Vec<String> = [forwarded_host, host]
        .into_iter()
        .flatten()
        .filter(|h| is_valid_authority(h))
        .collect();

    let forwarded_proto = header("x-forwarded-proto")
        .and_then(|v| v.split(',').next())
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| v == "http" || v == "https");
    let scheme_for = |host: &str| {
        forwarded_proto.clone().unwrap_or_else(|| {
            if is_loopback_host(host) {
                "http".to_string()
            } else {
                "https".to_string()
            }
        })
    };

    if let Some(h) = candidates
        .iter()
        .find(|h| cfg.trusts_host(h, is_dev, &tenant_host))
    {
        return format!("{}://{h}{path_and_query}", scheme_for(h));
    }
    if let Some(origin) = cfg.canonical_origin() {
        return format!("{origin}{path_and_query}");
    }
    if let Some(h) = candidates.first().filter(|_| is_dev) {
        return format!("{}://{h}{path_and_query}", scheme_for(h));
    }
    path_and_query.to_string()
}

/// A host header value safe to paste into a URL: non-empty, and only the
/// characters a `host[:port]` or `[ipv6]:port` authority can hold. Rejects
/// values carrying `/`, `@`, `?`, `#`, spaces, or control characters.
pub(crate) fn is_valid_authority(h: &str) -> bool {
    !h.is_empty()
        && h.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']' | b'_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_hosts_add_the_https_default_port_only() {
        assert_eq!(
            configured_hosts("https://docs.example.com:443/x"),
            vec!["docs.example.com", "docs.example.com:443"]
        );
        assert_eq!(
            configured_hosts("https://docs.example.com"),
            vec!["docs.example.com", "docs.example.com:443"]
        );
        // An explicit port is trusted as written; no implicit :80 is added.
        assert_eq!(
            configured_hosts("http://hooks.example.com:80"),
            vec!["hooks.example.com", "hooks.example.com:80"]
        );
        // The port ends at a query or fragment.
        assert_eq!(
            configured_hosts("http://hooks.example.com:80?tenant=a"),
            vec!["hooks.example.com", "hooks.example.com:80"]
        );
        assert_eq!(
            configured_hosts("http://hooks.example.com:80#x"),
            vec!["hooks.example.com", "hooks.example.com:80"]
        );
        // The parser's host is used: `127.1` is never trusted as spelled.
        assert_eq!(
            configured_hosts("http://127.1:80"),
            vec!["127.0.0.1", "127.0.0.1:80"]
        );
        assert_eq!(
            configured_hosts("http://hooks.example.com"),
            vec!["hooks.example.com"]
        );
        assert_eq!(
            configured_hosts("HTTPS://Docs.Example.com:8443/base"),
            vec!["docs.example.com:8443"]
        );
        assert_eq!(
            configured_hosts("http://docs.example.com"),
            vec!["docs.example.com"]
        );
        assert_eq!(
            configured_hosts("wss://docs.example.com"),
            vec!["docs.example.com"]
        );
        assert_eq!(
            configured_hosts("docs.example.com"),
            vec!["docs.example.com"]
        );
        assert_eq!(configured_host("http://[::1]:80/"), "[::1]");
        assert!(configured_hosts("https://").is_empty());
    }

    #[test]
    fn request_url_trusts_an_explicitly_configured_http_port() {
        let cfg = PublicOriginConfig {
            public_url: "https://app.example.com".into(),
            canonical_host: String::new(),
            trusted_hosts: vec!["http://hooks.example.com:80".into()],
        };
        assert_eq!(
            request_public_url(
                &hdrs(&[
                    ("host", "hooks.example.com:80"),
                    ("x-forwarded-proto", "http")
                ]),
                "/hook",
                &cfg,
                false,
                |_| false
            ),
            "http://hooks.example.com:80/hook"
        );
    }

    #[test]
    fn request_url_trusts_the_https_default_port_of_a_configured_host() {
        let cfg = PublicOriginConfig {
            public_url: "https://app.example.com".into(),
            canonical_host: String::new(),
            trusted_hosts: vec!["https://docs.example.com".into()],
        };
        assert_eq!(
            request_public_url(
                &hdrs(&[("host", "docs.example.com:443")]),
                "/hook",
                &cfg,
                false,
                |_| false
            ),
            "https://docs.example.com:443/hook"
        );
    }

    fn hdrs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn cfg(public_url: &str, trusted: &[&str]) -> PublicOriginConfig {
        PublicOriginConfig {
            public_url: public_url.to_string(),
            canonical_host: String::new(),
            trusted_hosts: trusted.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn no_tenants(_: &str) -> bool {
        false
    }

    const PATH: &str = "/api/webhooks/sms?x=1&y=%2B1";

    #[test]
    fn trusted_host_uses_forwarded_proto_and_keeps_query() {
        let h = hdrs(&[("Host", "app.example.com"), ("X-Forwarded-Proto", "https")]);
        let url = request_public_url(
            &h,
            PATH,
            &cfg("https://app.example.com", &[]),
            false,
            no_tenants,
        );
        assert_eq!(url, "https://app.example.com/api/webhooks/sms?x=1&y=%2B1");
    }

    #[test]
    fn trusted_forwarded_host_wins_over_host() {
        // A proxy that rewrites Host to the upstream name keeps the public
        // name in X-Forwarded-Host.
        let h = hdrs(&[
            ("host", "app-internal.fly.dev"),
            ("x-forwarded-host", "app.example.com"),
            ("x-forwarded-proto", "https"),
        ]);
        let url = request_public_url(&h, PATH, &cfg("", &["app.example.com"]), false, no_tenants);
        assert_eq!(url, "https://app.example.com/api/webhooks/sms?x=1&y=%2B1");
    }

    #[test]
    fn untrusted_forwarded_host_falls_back_to_trusted_host() {
        let h = hdrs(&[
            ("host", "app.example.com"),
            ("x-forwarded-host", "evil.example.net"),
        ]);
        let url = request_public_url(
            &h,
            PATH,
            &cfg("https://app.example.com", &[]),
            false,
            no_tenants,
        );
        assert_eq!(url, "https://app.example.com/api/webhooks/sms?x=1&y=%2B1");
    }

    #[test]
    fn untrusted_host_uses_public_url_origin_and_ignores_forwarded_proto() {
        let h = hdrs(&[
            ("host", "evil.example.net"),
            ("x-forwarded-host", "evil.example.net"),
            ("x-forwarded-proto", "http"),
        ]);
        let url = request_public_url(
            &h,
            PATH,
            &cfg("https://App.Example.com:8443/base/", &[]),
            false,
            no_tenants,
        );
        assert_eq!(
            url,
            "https://app.example.com:8443/api/webhooks/sms?x=1&y=%2B1"
        );
    }

    #[test]
    fn untrusted_host_uses_canonical_host_when_no_public_url() {
        let h = hdrs(&[("host", "evil.example.net")]);
        let c = PublicOriginConfig {
            canonical_host: "www.example.com".into(),
            ..Default::default()
        };
        let url = request_public_url(&h, "/p", &c, false, no_tenants);
        assert_eq!(url, "https://www.example.com/p");
    }

    #[test]
    fn only_a_dev_server_uses_a_host_that_nobody_configured() {
        // Local development behind a tunnel: nothing configured, so the
        // tunnel host is the only information there is.
        let h = hdrs(&[("host", "abc123.ngrok.app"), ("x-forwarded-proto", "https")]);
        let url = request_public_url(&h, "/p?q=1", &cfg("", &[]), true, no_tenants);
        assert_eq!(url, "https://abc123.ngrok.app/p?q=1");
        let url = request_public_url(&h, "/p?q=1", &cfg("", &[]), false, no_tenants);
        assert_eq!(url, "/p?q=1");
    }

    #[test]
    fn loopback_defaults_to_http_and_honors_forwarded_https() {
        let h = hdrs(&[("host", "localhost:4321")]);
        assert_eq!(
            request_public_url(
                &h,
                "/p",
                &cfg("https://app.example.com", &[]),
                true,
                no_tenants
            ),
            "http://localhost:4321/p"
        );
        let h = hdrs(&[("host", "127.0.0.1:4321"), ("x-forwarded-proto", "https")]);
        assert_eq!(
            request_public_url(&h, "/p", &cfg("", &[]), true, no_tenants),
            "https://127.0.0.1:4321/p"
        );
        // In production the address of the machine is not the address of the
        // app, unless it is configured.
        let c = cfg("https://app.example.com", &[]);
        assert_eq!(
            request_public_url(&h, "/p", &c, false, no_tenants),
            "https://app.example.com/p"
        );
        assert_eq!(
            request_public_url(&h, "/p", &cfg("", &[]), false, no_tenants),
            "/p"
        );
        let c = cfg("http://127.0.0.1:4321", &[]);
        assert_eq!(
            request_public_url(&h, "/p", &c, false, no_tenants),
            "https://127.0.0.1:4321/p"
        );
    }

    #[test]
    fn a_server_without_an_origin_is_warned_about() {
        assert!(cfg("", &[]).missing_origin_warning().is_some());
        assert!(cfg("", &[""]).missing_origin_warning().is_some());
        assert!(cfg("https://app.example.com", &[])
            .missing_origin_warning()
            .is_none());
        assert!(cfg("", &["app.example.com"])
            .missing_origin_warning()
            .is_none());
    }

    #[test]
    fn non_loopback_trusted_host_defaults_to_https() {
        let h = hdrs(&[("host", "app.example.com")]);
        assert_eq!(
            request_public_url(&h, "/p", &cfg("", &["app.example.com"]), false, no_tenants),
            "https://app.example.com/p"
        );
    }

    #[test]
    fn forwarded_proto_other_than_http_or_https_is_ignored() {
        let h = hdrs(&[
            ("host", "app.example.com"),
            ("x-forwarded-proto", "javascript"),
        ]);
        assert_eq!(
            request_public_url(&h, "/p", &cfg("", &["app.example.com"]), false, no_tenants),
            "https://app.example.com/p"
        );
    }

    #[test]
    fn tenant_domain_is_trusted() {
        let h = hdrs(&[
            ("host", "shop.customer.com"),
            ("x-forwarded-proto", "https"),
        ]);
        let url = request_public_url(&h, "/p", &cfg("https://app.example.com", &[]), false, |h| {
            h == "shop.customer.com"
        });
        assert_eq!(url, "https://shop.customer.com/p");
    }

    #[test]
    fn malformed_host_is_never_used() {
        // A Host carrying URL syntax must not rewrite the URL's shape.
        let h = hdrs(&[("host", "evil.com/@app.example.com")]);
        assert_eq!(
            request_public_url(
                &h,
                "/p",
                &cfg("https://app.example.com", &[]),
                false,
                no_tenants
            ),
            "https://app.example.com/p"
        );
        assert_eq!(
            request_public_url(&h, "/p", &cfg("", &[]), false, no_tenants),
            "/p"
        );
    }

    #[test]
    fn loopback_match_is_exact() {
        for h in [
            "localhost",
            "localhost:4321",
            "127.0.0.1",
            "127.1.2.3:80",
            "0.0.0.0:4321",
            "::1",
            "[::1]",
            "[::1]:4321",
        ] {
            assert!(is_loopback_host(h), "{h}");
        }
        for h in [
            "localhost.attacker.io",
            "localhost.attacker.io:443",
            "127.attacker.test",
            "0.0.0.0.attacker.net",
            "localhostx",
            "[::1].evil.com",
            "[::1]:80x",
            "localhost:80x",
            "128.0.0.1",
            "127.000.000.001",
            "0:0:0:0:0:0:0:1",
            "localhost.",
            "::2",
            "",
        ] {
            assert!(!is_loopback_host(h), "{h}");
        }
    }

    #[test]
    fn a_host_that_only_starts_like_loopback_is_not_trusted() {
        let h = hdrs(&[
            ("host", "localhost.attacker.io"),
            ("x-forwarded-proto", "https"),
        ]);
        assert_eq!(
            request_public_url(
                &h,
                "/p",
                &cfg("https://app.example.com", &[]),
                false,
                no_tenants
            ),
            "https://app.example.com/p"
        );
    }

    #[test]
    fn allowlist_matches_authority_with_port() {
        let c = cfg(
            "https://app.example.com:8443/base",
            &[" other.example.com "],
        );
        assert!(c.allows_host("app.example.com:8443"));
        assert!(!c.allows_host("app.example.com"));
        assert!(c.allows_host("other.example.com"));
        assert!(!c.allows_host(""));
    }

    #[test]
    fn configured_scheme_reads_only_http_and_https() {
        assert_eq!(configured_scheme("http://docs.example.com"), Some("http"));
        assert_eq!(
            configured_scheme("HTTP://docs.example.com:80/base"),
            Some("http")
        );
        assert_eq!(
            configured_scheme("https://docs.example.com:8443"),
            Some("https")
        );
        assert_eq!(configured_scheme("docs.example.com"), None);
        assert_eq!(configured_scheme("wss://ws.example.com"), None);
        assert_eq!(configured_scheme("not a url://"), None);
        assert_eq!(configured_scheme(""), None);
    }
}
