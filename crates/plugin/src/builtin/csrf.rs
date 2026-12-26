use crate::PluginError;

/// CSRF protection plugin.
///
/// Validates the `Origin` or `Referer` header on state-changing requests
/// (POST, PATCH, DELETE, PUT) against a list of allowed origins. This is
/// complementary to CORS: CORS controls which origins can *read* responses,
/// while CSRF protection ensures that state-changing requests originate from
/// trusted sources.
pub struct CsrfPlugin {
    allowed_origins: Vec<String>,
}

impl CsrfPlugin {
    /// Create a CSRF plugin with explicit allowed origins.
    pub fn new(allowed_origins: Vec<String>) -> Self {
        Self { allowed_origins }
    }

    /// Convenience constructor for local development. Allows both `localhost`
    /// and `127.0.0.1` on the given port.
    pub fn with_localhost(port: u16) -> Self {
        Self::new(vec![
            format!("http://localhost:{port}"),
            format!("http://127.0.0.1:{port}"),
        ])
    }

    /// Safe (read-only) methods that do not require origin validation.
    pub fn is_safe_method(method: &str) -> bool {
        matches!(method, "GET" | "HEAD" | "OPTIONS")
    }

    /// Check whether `origin` is in the allowlist. A wildcard entry (`"*"`)
    /// matches every origin. Loopback (`http://localhost`, `127.0.0.1`,
    /// `[::1]`, any port) is always trusted so `pylon dev` works without
    /// any allowlist config — see `pylon_auth::is_localhost_origin` for
    /// the rationale.
    fn is_allowed_origin(&self, origin: &str) -> bool {
        if pylon_auth::is_localhost_origin(origin) {
            return true;
        }
        self.allowed_origins.iter().any(|o| o == origin || o == "*")
    }

    /// True when `origin` (`scheme://host[:port]`) names the same
    /// `host[:port]` as the `Host` header value `host`.
    fn is_same_origin(origin: &str, host: &str) -> bool {
        let Some(authority) = origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
        else {
            return false;
        };
        !authority.is_empty() && authority.eq_ignore_ascii_case(host.trim())
    }

    /// The origin a request came from: its `Origin`, else the origin of its
    /// `Referer`.
    pub fn effective_origin(origin: Option<&str>, referer: Option<&str>) -> Option<String> {
        origin
            .map(String::from)
            .or_else(|| referer.and_then(Self::origin_from_referer))
    }

    /// The error for a request from an origin that is not trusted.
    pub fn rejected(origin: &str) -> PluginError {
        PluginError {
            code: "CSRF_REJECTED".into(),
            message: format!(
                "CSRF gate rejected origin {origin:?} — add it to \
                 manifest.auth.trustedOrigins (or PYLON_CSRF_ORIGINS)"
            ),
            status: 403,
        }
    }

    /// Extract the origin portion (`scheme://host[:port]`) from a full URL
    /// such as a `Referer` header value.
    ///
    /// ```text
    /// "http://example.com/path?q=1" -> Some("http://example.com")
    /// "https://a.b:8080/x"          -> Some("https://a.b:8080")
    /// "garbage"                      -> None
    /// ```
    fn origin_from_referer(referer: &str) -> Option<String> {
        // Split on '/' keeping at most 4 parts:
        //   "http:" "" "example.com" "path..."
        let parts: Vec<&str> = referer.splitn(4, '/').collect();
        if parts.len() >= 3 && !parts[2].is_empty() {
            Some(format!("{}//{}", parts[0], parts[2]))
        } else {
            None
        }
    }

    /// Validate an incoming request.
    ///
    /// For safe methods this always succeeds. For state-changing
    /// methods, the `Origin` header is checked first; if absent the
    /// origin is derived from the `Referer` header.
    ///
    /// **CSRF defense model.** Modern browsers always send `Origin`
    /// on cross-origin state-changing requests — a malicious page
    /// can't suppress it. Browsers also send `Origin` on same-site
    /// POSTs in current spec. So a request with NEITHER `Origin` nor
    /// `Referer` is by definition not a browser request — it's a
    /// server-to-server caller (Next.js SSR forwarding a session
    /// cookie, a curl script with `--cookie`, an internal admin
    /// tool, etc.). Those callers attach the cookie explicitly via
    /// the `Cookie:` header rather than relying on browser
    /// auto-attachment, so the cross-site forgery attack surface
    /// the CSRF gate exists to protect against doesn't apply.
    ///
    /// Without this allowance every Next.js dashboard route that
    /// calls a Pylon mutation server-side (`pylon.json("/api/fn/X",
    /// {method: "POST"})`) would 403 — Next.js SSR has no Origin to
    /// send. We learned this the hard way via the dashboard
    /// "Members" page returning empty after release 0.3.11.
    ///
    /// When a header IS present it must match the allowlist; an
    /// attacker can never inject one, so its presence is always
    /// trustworthy.
    pub fn check(
        &self,
        method: &str,
        origin: Option<&str>,
        referer: Option<&str>,
    ) -> Result<(), PluginError> {
        self.check_with_host(method, origin, referer, None)
    }

    /// [`Self::check`], also accepting a same-origin request: one whose
    /// origin's `host[:port]` equals `host` (the request's `Host` header).
    /// A browser only sends a matching pair when the page and the request
    /// share an origin, which is never a forgery. `pylon dev` passes the
    /// host so a page opened by LAN address (`http://192.168.1.20:4321`)
    /// can post to its own server without listing that address.
    pub fn check_with_host(
        &self,
        method: &str,
        origin: Option<&str>,
        referer: Option<&str>,
        host: Option<&str>,
    ) -> Result<(), PluginError> {
        if Self::is_safe_method(method) {
            return Ok(());
        }

        match Self::effective_origin(origin, referer) {
            Some(ref o) if self.is_allowed_origin(o) => Ok(()),
            Some(ref o) if host.is_some_and(|h| Self::is_same_origin(o, h)) => Ok(()),
            Some(ref o) => Err(Self::rejected(o)),
            // Server-to-server caller — see contract above.
            None => Ok(()),
        }
    }
}

impl crate::Plugin for CsrfPlugin {
    fn name(&self) -> &str {
        "csrf"
    }

    fn on_request(
        &self,
        _method: &str,
        _path: &str,
        _auth: &pylon_auth::AuthContext,
    ) -> Result<(), PluginError> {
        // The Plugin trait's on_request does not receive HTTP headers, so CSRF
        // validation cannot happen here automatically. Use `check()` at the
        // HTTP layer where headers are available.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn localhost_plugin() -> CsrfPlugin {
        CsrfPlugin::with_localhost(3000)
    }

    // -- Safe methods always pass --

    #[test]
    fn safe_methods_pass_without_origin() {
        let csrf = localhost_plugin();
        for method in &["GET", "HEAD", "OPTIONS"] {
            assert!(csrf.check(method, None, None).is_ok());
        }
    }

    #[test]
    fn safe_methods_pass_with_bad_origin() {
        let csrf = localhost_plugin();
        assert!(csrf.check("GET", Some("https://evil.com"), None).is_ok());
    }

    // -- Matching origin passes --

    #[test]
    fn matching_origin_passes() {
        let csrf = localhost_plugin();
        assert!(csrf
            .check("POST", Some("http://localhost:3000"), None)
            .is_ok());
        assert!(csrf
            .check("DELETE", Some("http://127.0.0.1:3000"), None)
            .is_ok());
    }

    // -- Wrong origin rejected --

    #[test]
    fn wrong_origin_rejected() {
        let csrf = localhost_plugin();
        let err = csrf
            .check("POST", Some("https://evil.com"), None)
            .unwrap_err();
        assert_eq!(err.code, "CSRF_REJECTED");
        assert_eq!(err.status, 403);
    }

    // -- Server-to-server callers (no Origin/Referer) pass --

    #[test]
    fn server_to_server_no_origin_passes() {
        // Modern browsers always send Origin on state-changing
        // requests, so absent Origin = not-a-browser = no CSRF
        // attack surface. Legitimate server-to-server callers
        // (Next.js SSR, curl --cookie, internal admin tools)
        // attach the cookie explicitly via Cookie header.
        let csrf = localhost_plugin();
        for method in &["POST", "PUT", "PATCH", "DELETE"] {
            assert!(
                csrf.check(method, None, None).is_ok(),
                "{method} with no Origin/Referer should be allowed (server-to-server)"
            );
        }
    }

    // -- Wildcard allows all --

    #[test]
    fn wildcard_allows_all() {
        let csrf = CsrfPlugin::new(vec!["*".into()]);
        assert!(csrf
            .check("POST", Some("https://anything.example.com"), None)
            .is_ok());
        assert!(csrf.check("DELETE", Some("http://evil.com"), None).is_ok());
    }

    // -- Referer extraction --

    #[test]
    fn origin_from_referer_extraction() {
        assert_eq!(
            CsrfPlugin::origin_from_referer("http://example.com/path?q=1"),
            Some("http://example.com".into())
        );
        assert_eq!(
            CsrfPlugin::origin_from_referer("https://a.b:8080/x/y"),
            Some("https://a.b:8080".into())
        );
        assert_eq!(CsrfPlugin::origin_from_referer("garbage"), None);
        assert_eq!(CsrfPlugin::origin_from_referer(""), None);
    }

    // -- Referer fallback when Origin is missing --

    #[test]
    fn referer_fallback_when_origin_missing() {
        let csrf = localhost_plugin();
        assert!(csrf
            .check("POST", None, Some("http://localhost:3000/some/path"))
            .is_ok());
    }

    #[test]
    fn referer_fallback_wrong_origin() {
        let csrf = localhost_plugin();
        let err = csrf
            .check("POST", None, Some("https://evil.com/attack"))
            .unwrap_err();
        assert_eq!(err.code, "CSRF_REJECTED");
    }

    // -- All state-changing methods validate present-but-wrong Origin --

    #[test]
    fn all_state_changing_methods_reject_wrong_origin() {
        let csrf = localhost_plugin();
        for method in &["POST", "PUT", "PATCH", "DELETE"] {
            let err = csrf
                .check(method, Some("https://evil.com"), None)
                .unwrap_err();
            assert_eq!(err.code, "CSRF_REJECTED", "{method} with bad Origin");
        }
    }

    // -- Loopback auto-trust --

    #[test]
    fn loopback_origins_always_pass_even_with_empty_allowlist() {
        // Empty allowlist — no manifest entry, no env var. Loopback
        // should still get through so `pylon dev` works out of the box.
        let csrf = CsrfPlugin::new(vec![]);
        for origin in &[
            "http://localhost",
            "http://localhost:3000",
            "http://localhost:5173",
            "http://127.0.0.1",
            "http://127.0.0.1:4321",
            "http://[::1]",
            "http://[::1]:8080",
        ] {
            assert!(
                csrf.check("POST", Some(origin), None).is_ok(),
                "{origin} should be auto-trusted as loopback"
            );
        }
    }

    #[test]
    fn https_localhost_is_not_auto_trusted() {
        // TLS-to-localhost smells like a misconfigured proxy in prod.
        // Don't sneak it in via the loopback shortcut — require an
        // explicit allowlist entry.
        let csrf = CsrfPlugin::new(vec![]);
        assert!(csrf
            .check("POST", Some("https://localhost:3000"), None)
            .is_err());
    }

    // -- Plugin trait --

    #[test]
    fn same_origin_passes_only_when_host_is_given() {
        let p = CsrfPlugin::new(vec![]);
        let lan = Some("http://192.168.1.20:4321");
        assert!(p
            .check_with_host("POST", lan, None, Some("192.168.1.20:4321"))
            .is_ok());
        // Different port or host is cross-origin.
        assert!(p
            .check_with_host("POST", lan, None, Some("192.168.1.20:4322"))
            .is_err());
        assert!(p
            .check_with_host(
                "POST",
                Some("https://evil.example"),
                None,
                Some("192.168.1.20:4321")
            )
            .is_err());
        // Without a host, same-origin is not assumed.
        assert!(p.check("POST", lan, None).is_err());
    }

    #[test]
    fn plugin_name() {
        let csrf = localhost_plugin();
        assert_eq!(crate::Plugin::name(&csrf), "csrf");
    }
}
