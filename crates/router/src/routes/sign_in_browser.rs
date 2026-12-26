//! Ties a redirect sign-in (OAuth, org SSO, SAML) to the browser that
//! started it.
//!
//! The start endpoint sets a random HttpOnly cookie and keeps its hash with
//! the pending sign-in. The callback signs in only a browser that presents
//! the cookie. Without this check, a person who starts a sign-in with their
//! own provider account can hand the callback URL to somebody else and sign
//! that browser in to their account.
//!
//! The cookie is always host-only, so the start has to run on the host the
//! provider returns to ([`CallbackSite::start_there`]). A browser keeps one
//! value for all its pending sign-ins, so sign-ins in several tabs each
//! finish.

use crate::{public_url, url_encode, RouterContext};
use pylon_auth::session_handoff::{
    binding_matches, client_binding, client_binding_hash, new_binding, normalize_host,
    reuse_binding, BINDING_COOKIE_MAX_AGE_SECS,
};
use std::collections::HashMap;

/// Query parameter of a start URL that already points at the callback's
/// host. A proxy may rewrite `Host`, so the server cannot always see that the
/// browser arrived there; this stops a second redirect.
const ON_CALLBACK_HOST: &str = "on_callback_host";

/// Error code and text for a callback in a browser that did not start the
/// sign-in.
pub(super) const OTHER_BROWSER_CODE: &str = "SIGN_IN_OTHER_BROWSER";
pub(super) const OTHER_BROWSER_MESSAGE: &str =
    "This browser did not start the sign-in. Sign in again here, with cookies on.";

/// The site a provider returns the browser to: where the cookie is set and
/// checked.
pub(super) struct CallbackSite {
    https: bool,
    loopback: bool,
    /// Lowercase, without a port.
    host: String,
}

impl CallbackSite {
    /// The site of an absolute http(s) URL. A provider can also return to an
    /// app's own scheme (`myapp://`); then it is the site of this request.
    pub(super) fn of(ctx: &RouterContext, url: &str) -> Self {
        let parsed = url::Url::parse(url)
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https"));
        let (https, host) = match &parsed {
            Some(u) => (u.scheme() == "https", u.host_str().unwrap_or("")),
            None => (ctx.cookie_config.secure, ctx.request_host().unwrap_or("")),
        };
        let host = normalize_host(host);
        Self {
            https,
            loopback: public_url::is_loopback_host(&host),
            host,
        }
    }

    /// A platform (tenant) host. These are always https.
    pub(super) fn tenant(host: &str) -> Self {
        Self {
            https: true,
            loopback: false,
            host: normalize_host(host),
        }
    }

    /// The cookie names this site sets and reads.
    ///
    /// Apple and SAML return with a cross-site POST, which carries only a
    /// `SameSite=None; Secure` cookie. On https that is the one cookie, and
    /// its `__Host-` prefix keeps a sibling subdomain from planting it. Plain
    /// http cannot set `Secure`, except that Chrome and Firefox accept it on
    /// localhost, so there the site also uses a cookie without attributes,
    /// which Safari accepts and sends on a cross-site POST.
    fn cookie_names(&self, ctx: &RouterContext) -> Vec<(String, bool)> {
        let plain = format!("{}_signin", ctx.cookie_config.name);
        let secure = format!("__Host-{plain}");
        match (self.https, self.loopback) {
            (true, _) => vec![(secure, true)],
            (false, true) => vec![(plain, false), (secure, true)],
            (false, false) => vec![(plain, false)],
        }
    }

    fn presented(&self, ctx: &RouterContext) -> Vec<String> {
        let headers = ctx
            .request_headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("cookie"));
        let names = self.cookie_names(ctx);
        headers
            .flat_map(|(_, v)| {
                names
                    .iter()
                    .filter_map(move |(name, _)| pylon_auth::extract_session_cookie(v, name))
            })
            .filter(|v| !v.is_empty())
            .collect()
    }

    /// The browser's cookie value, to hand to the session handoff.
    pub(super) fn cookie(&self, ctx: &RouterContext) -> Option<String> {
        self.presented(ctx).into_iter().next()
    }

    /// Set the cookie on this response and return its value and hash.
    pub(super) fn bind(&self, ctx: &RouterContext) -> (String, String) {
        let (value, hash) = self
            .presented(ctx)
            .iter()
            .find_map(|v| reuse_binding(v))
            .unwrap_or_else(new_binding);
        for (name, secure) in self.cookie_names(ctx) {
            let attributes = if secure {
                "; Secure; SameSite=None"
            } else {
                ""
            };
            ctx.add_response_header(
                "Set-Cookie",
                format!(
                    "{name}={value}; Path=/; HttpOnly{attributes}; Max-Age={BINDING_COOKIE_MAX_AGE_SECS}"
                ),
            );
        }
        ctx.add_response_header("Cache-Control", "no-store");
        (value, hash)
    }

    /// Whether this request comes from the browser that `hash` was kept for.
    /// `None` (a sign-in with no recorded browser) matches nothing.
    pub(super) fn is_bound(&self, ctx: &RouterContext, hash: Option<&str>) -> bool {
        hash.is_some_and(|hash| self.presented(ctx).iter().any(|v| binding_matches(v, hash)))
    }

    /// Whether the start should first send the browser to `self.host`.
    pub(super) fn start_there(
        &self,
        ctx: &RouterContext,
        params: &HashMap<String, String>,
    ) -> bool {
        !params.contains_key(ON_CALLBACK_HOST)
            && ctx
                .request_host()
                .is_some_and(|host| normalize_host(host) != self.host)
    }

    /// Whether this request may finish an OAuth sign-in that was started as
    /// JSON: it has the cookie set with that answer, or `value` is the
    /// `binding` the answer carried.
    fn is_client(&self, ctx: &RouterContext, hash: Option<&str>, value: Option<&str>) -> bool {
        let Some(hash) = hash else { return false };
        value.is_some_and(|v| binding_matches(v, hash))
            || self
                .presented(ctx)
                .iter()
                .any(|cookie| binding_matches(&client_binding(cookie), hash))
    }
}

/// `start_url` with the redirect targets of a sign-in, marked as being on the
/// callback's host.
pub(super) fn start_url_on_callback_host(
    start_url: &str,
    callback: &str,
    error_callback: &str,
) -> String {
    format!(
        "{start_url}?callback={}&error_callback={}&redirect=1&{ON_CALLBACK_HOST}=1",
        url_encode(callback),
        url_encode(error_callback),
    )
}

/// The start endpoint next to the callback the provider returns to
/// (`https://app/api/auth/callback/github` gives
/// `https://app/api/auth/login/github`). `None` when the provider returns to
/// a page of the app, which posts the code itself.
pub(super) fn oauth_start_url(redirect_uri: &str, provider: &str) -> Option<String> {
    let base = redirect_uri.strip_suffix(&format!("/api/auth/callback/{provider}"))?;
    Some(format!("{base}/api/auth/login/{provider}"))
}

/// The binding of a start answered as JSON: the value for the client, and the
/// hash to store.
pub(super) fn bind_client(ctx: &RouterContext, site: &CallbackSite) -> (String, String) {
    let (cookie, _) = site.bind(ctx);
    let value = client_binding(&cookie);
    let hash = client_binding_hash(&value);
    (value, hash)
}

/// What a browser OAuth callback does.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum BrowserCallback {
    /// This browser started the sign-in: finish it.
    Finish,
    /// The start was answered as JSON, so the browser that opened the
    /// provider was not known then. Sign in again from this browser, where
    /// the callback can recognize it. The code in this request is not used,
    /// so a callback URL made by somebody else signs nobody in.
    Restart,
    /// Another browser started it.
    Refuse,
}

pub(super) fn browser_callback(
    ctx: &RouterContext,
    site: &CallbackSite,
    state: &pylon_auth::OAuthState,
) -> BrowserCallback {
    match state.handoff_binding.as_deref() {
        Some(hash) if site.is_bound(ctx, Some(hash)) => BrowserCallback::Finish,
        Some(_) => BrowserCallback::Refuse,
        None if site.is_client(ctx, state.client_binding.as_deref(), None) => {
            BrowserCallback::Finish
        }
        None => BrowserCallback::Restart,
    }
}

/// What a JSON OAuth callback (`POST` with `{code, state}`) does.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ClientCallback {
    /// The caller started the sign-in: answer with the token, and set the
    /// session cookie for a browser.
    Finish,
    /// A native app, which has no cookie of this site. Answer with the token
    /// only; never set a session cookie.
    TokenOnly,
    /// A web page that did not start the sign-in.
    Refuse,
}

pub(super) fn client_callback(
    ctx: &RouterContext,
    site: &CallbackSite,
    state: &pylon_auth::OAuthState,
    binding: Option<&str>,
) -> ClientCallback {
    if site.is_bound(ctx, state.handoff_binding.as_deref())
        || site.is_client(ctx, state.client_binding.as_deref(), binding)
    {
        ClientCallback::Finish
    } else if from_web_page(ctx) {
        ClientCallback::Refuse
    } else {
        ClientCallback::TokenOnly
    }
}

/// Whether a page on a website sent this request. A browser puts `Origin` on
/// every POST. Native HTTP clients send none, and the web view of a packaged
/// app has a scheme of its own (`capacitor://localhost`, `tauri://localhost`)
/// or a localhost origin.
fn from_web_page(ctx: &RouterContext) -> bool {
    let Some(origin) = ctx.request_origin() else {
        return false;
    };
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let host = url.host_str().unwrap_or("");
    !(public_url::is_loopback_host(host) || host.ends_with(".localhost"))
}
