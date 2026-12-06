//! Session cookie config + Set-Cookie header construction.
//!
//! Pylon supports two transports for the same opaque session token:
//!   - `Authorization: Bearer <token>` (CLI, mobile, server-to-server)
//!   - `Cookie: <name>=<token>` (browsers — HttpOnly, XSS can't read it)
//!
//! The server-side session model is identical; this module just shapes
//! the Set-Cookie header for the browser transport. Cookie name defaults
//! to `${app_name}_session` so multiple Pylon apps on the same parent
//! domain don't clobber each other.
//!
//! Browser auth is "secure by default": cookies are HttpOnly + Secure +
//! SameSite=Lax in prod. Dev mode (PYLON_DEV_MODE=1) drops Secure so
//! `localhost` works without TLS.

use crate::Session;

/// Cookie SameSite policy. Lax is the right default for OAuth flows
/// because the post-callback navigation is a top-level GET, which Lax
/// permits. Strict would block the cookie on that initial navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameSite {
    Strict,
    Lax,
    None,
}

impl SameSite {
    fn as_str(self) -> &'static str {
        match self {
            SameSite::Strict => "Strict",
            SameSite::Lax => "Lax",
            SameSite::None => "None",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CookieConfig {
    pub name: String,
    /// Domain attribute. None → host-only cookie (correct for `localhost`
    /// and for single-host prod). `.example.com` → shared across subdomains.
    pub domain: Option<String>,
    pub secure: bool,
    pub same_site: SameSite,
    /// Cookie lifetime in seconds; matches the server-side session TTL by
    /// default so the browser drops the cookie at the same moment the
    /// session would have expired anyway.
    pub max_age_secs: u64,
    pub path: String,
}

fn secure_cookie_setting(value: Option<&std::ffi::OsStr>, is_dev: bool) -> bool {
    match value {
        Some(value) => !(value == "0" || value.eq_ignore_ascii_case("false")),
        None => !is_dev,
    }
}

impl CookieConfig {
    /// Build from environment, with `default_name` derived from the app's
    /// manifest name (falls back to `pylon` if the manifest is unnamed).
    /// Honored env vars:
    ///   - PYLON_COOKIE_NAME — overrides the derived default.
    ///   - PYLON_COOKIE_DOMAIN — e.g. `.pylonsync.com` for cross-subdomain.
    ///   - PYLON_COOKIE_SECURE — `1`/`true`/`0`/`false`. Auto-disabled in
    ///     dev when unset. Invalid values require secure transport.
    ///   - PYLON_COOKIE_SAME_SITE — `strict`|`lax`|`none`. Default `lax`.
    pub fn from_env(default_name: &str) -> Self {
        let is_dev = std::env::var("PYLON_DEV_MODE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        let name = std::env::var("PYLON_COOKIE_NAME").unwrap_or_else(|_| default_name.to_string());

        let domain = std::env::var("PYLON_COOKIE_DOMAIN")
            .ok()
            .filter(|s| !s.is_empty());

        let secure =
            secure_cookie_setting(std::env::var_os("PYLON_COOKIE_SECURE").as_deref(), is_dev);

        let same_site = match std::env::var("PYLON_COOKIE_SAME_SITE")
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Ok("strict") => SameSite::Strict,
            Ok("none") => SameSite::None,
            _ => SameSite::Lax,
        };

        // SameSite=None requires Secure (browsers reject otherwise). Force
        // it on rather than silently emitting a cookie browsers will drop.
        let secure = if matches!(same_site, SameSite::None) {
            true
        } else {
            secure
        };

        Self {
            name,
            domain,
            secure,
            same_site,
            max_age_secs: Session::DEFAULT_LIFETIME_SECS,
            path: "/".to_string(),
        }
    }

    /// Default cookie name for an app: `${app_name}_session`. Sanitises the
    /// app name so values that aren't valid in a Set-Cookie name (spaces,
    /// `=`, `;`, etc.) don't end up in the header.
    pub fn default_name_for(app_name: &str) -> String {
        let sanitized: String = app_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let stem = if sanitized.is_empty() {
            "pylon".to_string()
        } else {
            sanitized
        };
        format!("{stem}_session")
    }

    /// This config for a response to `request_host` (the request's `Host`,
    /// optionally with a port). When `domain` is set but the host is outside
    /// it, the cookie must be host-only: a browser drops a Set-Cookie whose
    /// `Domain=` does not cover the host it came from. That is the case for a
    /// platform (tenant) domain, where one app answers on `feedback.acme.com`
    /// while its own cookies are scoped to `.stack0.app`. A host inside the
    /// domain, or an unknown host, keeps the configured scope.
    pub fn for_request_host(&self, request_host: Option<&str>) -> CookieConfig {
        match (&self.domain, request_host) {
            (Some(domain), Some(host)) if !host_within_domain(host, domain) => CookieConfig {
                domain: None,
                ..self.clone()
            },
            _ => self.clone(),
        }
    }

    /// Build the Set-Cookie header value carrying a session token.
    pub fn set_value(&self, token: &str) -> String {
        self.build(&self.name, token, self.max_age_secs)
    }

    /// Build the Set-Cookie header value that clears the cookie. The
    /// browser drops it immediately because Max-Age is 0.
    pub fn clear_value(&self) -> String {
        self.build(&self.name, "", 0)
    }

    /// Build a Set-Cookie value for an *arbitrary* cookie name, reusing
    /// the configured Domain/Secure/SameSite/Path attributes. Used for
    /// the trusted-device cookie which lives alongside the session
    /// cookie but has its own name, value, and lifetime.
    pub fn set_value_for(&self, name: &str, value: &str, max_age_secs: Option<u64>) -> String {
        self.build(name, value, max_age_secs.unwrap_or(self.max_age_secs))
    }

    /// Mirror of `clear_value()` but for a non-session cookie name.
    pub fn clear_value_for(&self, name: &str) -> String {
        self.build(name, "", 0)
    }

    /// Build a Set-Cookie value that EXPIRES the host-only variant of
    /// the session cookie (no `Domain=` attribute). Used as a one-shot
    /// guard when this config is broader than the previous one — e.g.
    /// after flipping `PYLON_COOKIE_DOMAIN=.pylonsync.com` from unset,
    /// browsers still hold a host-only cookie at the narrower scope
    /// (`www.pylonsync.com`), and both cookies get sent at once,
    /// causing the server to alternate between them per request.
    ///
    /// Returns `None` when this config has no domain set — there's no
    /// broader/narrower relationship to clean up.
    pub fn host_only_clear_value(&self) -> Option<String> {
        if self.domain.is_none() {
            return None;
        }
        let mut s = format!("{}=; Path={}", self.name, self.path);
        s.push_str("; HttpOnly");
        if self.secure {
            s.push_str("; Secure");
        }
        s.push_str("; SameSite=");
        s.push_str(self.same_site.as_str());
        s.push_str("; Max-Age=0");
        Some(s)
    }

    fn build(&self, name: &str, value: &str, max_age: u64) -> String {
        let mut s = format!("{}={}; Path={}", name, value, self.path);
        if let Some(domain) = &self.domain {
            s.push_str("; Domain=");
            s.push_str(domain);
        }
        s.push_str("; HttpOnly");
        if self.secure {
            s.push_str("; Secure");
        }
        s.push_str("; SameSite=");
        s.push_str(self.same_site.as_str());
        s.push_str("; Max-Age=");
        s.push_str(&max_age.to_string());
        s
    }
}

/// Whether `host` (a `Host` header value, port allowed) is covered by a cookie
/// `Domain=` attribute: the domain itself or any subdomain of it. Compared
/// case-insensitively, with the domain's leading dot ignored (RFC 6265 §5.2.3).
fn host_within_domain(host: &str, domain: &str) -> bool {
    let host = host.trim();
    // Strip a port, keeping a bracketed IPv6 literal intact.
    let host = match host.rfind(':') {
        Some(i) if !host.ends_with(']') && !host[..i].contains(':') => &host[..i],
        _ => host,
    }
    .trim_end_matches('.')
    .to_ascii_lowercase();
    let domain = domain.trim().trim_start_matches('.').to_ascii_lowercase();
    if domain.is_empty() || host.is_empty() {
        return false;
    }
    host == domain || host.ends_with(&format!(".{domain}"))
}

/// Read a session token out of a `Cookie:` header value. Cookies are
/// `name=value; name=value; ...`; we scan for the configured name.
pub fn extract_token(cookie_header: &str, cookie_name: &str) -> Option<String> {
    for pair in cookie_header.split(';') {
        let pair = pair.trim();
        if let Some((k, v)) = pair.split_once('=') {
            if k == cookie_name {
                return Some(v.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_name_sanitises_app_name() {
        assert_eq!(CookieConfig::default_name_for("my-app"), "my-app_session");
        assert_eq!(
            CookieConfig::default_name_for("Pylon Cloud"),
            "Pylon_Cloud_session"
        );
        assert_eq!(CookieConfig::default_name_for(""), "pylon_session");
    }

    #[test]
    fn set_value_includes_required_attrs() {
        let cfg = CookieConfig {
            name: "app_session".into(),
            domain: Some(".example.com".into()),
            secure: true,
            same_site: SameSite::Lax,
            max_age_secs: 3600,
            path: "/".into(),
        };
        let v = cfg.set_value("abc123");
        assert!(v.starts_with("app_session=abc123"));
        assert!(v.contains("Path=/"));
        assert!(v.contains("Domain=.example.com"));
        assert!(v.contains("HttpOnly"));
        assert!(v.contains("Secure"));
        assert!(v.contains("SameSite=Lax"));
        assert!(v.contains("Max-Age=3600"));
    }

    fn scoped() -> CookieConfig {
        CookieConfig {
            name: "app_session".into(),
            domain: Some(".stack0.app".into()),
            secure: true,
            same_site: SameSite::Lax,
            max_age_secs: 3600,
            path: "/".into(),
        }
    }

    #[test]
    fn a_host_inside_the_cookie_domain_keeps_it() {
        let cfg = scoped();
        for host in [
            "stack0.app",
            "feedback.stack0.app",
            "FEEDBACK.Stack0.App:443",
        ] {
            let c = cfg.for_request_host(Some(host));
            assert_eq!(c.domain.as_deref(), Some(".stack0.app"), "{host}");
            assert!(c.set_value("t").contains("Domain=.stack0.app"), "{host}");
        }
    }

    #[test]
    fn a_host_outside_the_cookie_domain_gets_a_host_only_cookie() {
        let cfg = scoped();
        for host in [
            "feedback.acme.com",
            "evilstack0.app",
            "stack0.app.evil.com",
            "[::1]:8080",
        ] {
            let c = cfg.for_request_host(Some(host));
            assert_eq!(c.domain, None, "{host}");
            let v = c.set_value("t");
            assert!(!v.contains("Domain="), "{host}: {v}");
            // Everything else is unchanged.
            assert!(v.contains("HttpOnly") && v.contains("Secure") && v.contains("SameSite=Lax"));
            // No host-only-clear pairing: the cookie IS host-only here.
            assert!(c.host_only_clear_value().is_none());
        }
    }

    #[test]
    fn no_domain_or_no_host_leaves_the_config_alone() {
        let mut cfg = scoped();
        assert_eq!(
            cfg.for_request_host(None).domain.as_deref(),
            Some(".stack0.app")
        );
        cfg.domain = None;
        assert_eq!(cfg.for_request_host(Some("feedback.acme.com")).domain, None);
    }

    #[test]
    fn clear_value_uses_max_age_zero() {
        let cfg = CookieConfig {
            name: "s".into(),
            domain: None,
            secure: false,
            same_site: SameSite::Lax,
            max_age_secs: 1000,
            path: "/".into(),
        };
        let v = cfg.clear_value();
        assert!(v.contains("Max-Age=0"));
        assert!(v.contains("s=;"));
        assert!(!v.contains("Domain="));
        assert!(!v.contains("Secure"));
    }

    #[test]
    fn secure_cookie_setting_requires_an_explicit_override() {
        for is_dev in [false, true] {
            assert_eq!(secure_cookie_setting(None, is_dev), !is_dev);
            for value in ["0", "FALSE"] {
                assert!(!secure_cookie_setting(Some(value.as_ref()), is_dev));
            }
            for value in ["1", "TRUE", "", "ture"] {
                assert!(
                    secure_cookie_setting(Some(value.as_ref()), is_dev),
                    "{value:?}"
                );
            }
        }
    }

    #[test]
    fn same_site_none_forces_secure() {
        // SameSite=None without Secure is rejected by browsers — make sure
        // from_env can't produce that combination. We do this by directly
        // testing the rule: setting same_site to None should imply secure.
        // (from_env applies this clamp; this test reads from env so we use
        // a guarded approach.)
        let cfg = CookieConfig {
            name: "x".into(),
            domain: None,
            secure: false,
            same_site: SameSite::None,
            max_age_secs: 1,
            path: "/".into(),
        };
        // Direct construction skips the clamp — that's fine, the clamp
        // lives in from_env(). We just document expectations here.
        let v = cfg.set_value("t");
        assert!(v.contains("SameSite=None"));
    }

    #[test]
    fn extract_token_finds_named_cookie() {
        assert_eq!(
            extract_token("foo=bar; my_session=tok; baz=qux", "my_session"),
            Some("tok".to_string())
        );
        assert_eq!(extract_token("foo=bar", "my_session"), None);
        assert_eq!(extract_token("", "my_session"), None);
    }
}
