//! The app's platform ("tenant") domains.
//!
//! A Pylon Cloud app can attach a custom domain for each of its own
//! end-customers (`ctx.domains` → the control plane's `provisionTenantDomain`).
//! A background thread pulls the list of the app's domains from the control
//! plane (`listProjectTrustedHosts`, Bearer `PYLON_DOMAINS_TOKEN`), so a new
//! domain works within one refresh interval, without a restart. Three things
//! use the list:
//!
//!   - The origin checks (CORS, CSRF, the WebSocket and SSE cookie checks):
//!     [`tenant_origin`]. A tenant domain is trusted only for requests to
//!     itself.
//!   - Redirect targets and the SSR origin: [`is_trusted_origin`],
//!     [`is_trusted_host`].
//!   - Sessions: one made on a tenant domain works only there, and ends when
//!     the domain leaves the list (see `pylon_auth::session_host`).
//!
//! The response is `{"hosts": [...], "tenants": {"<host>": "<attachment>"}}`.
//! `hosts` has every ready domain, the app's own ones too. `tenants` names the
//! tenant ones, each with an id that is new when the domain is attached
//! again. Without `tenants`, a listed host that the app's configuration does
//! not name (see [`OwnHosts`]) counts as a tenant host.
//!
//! A host that is neither on the list nor one of the app's own can be a tenant
//! domain that the next refresh lists. A session made there is bound to it, and
//! gets the attachment when a list names one. If no list ever does (the app's
//! `<app>.fly.dev` address, an own domain that is not ready yet), the session
//! stays, and works on that host only.
//!
//! With no list (self-host, or `PYLON_CLOUD_URL` / `PYLON_DOMAINS_TOKEN`
//! unset), no host is trusted here. A failed refresh keeps the last list and
//! ends no session. Hosts match exactly (no wildcards).

use std::collections::{HashMap, HashSet};
use std::env;
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::thread;
use std::time::Duration;

use pylon_auth::session_handoff::normalize_host;
use pylon_auth::{CookieConfig, HostBinding, SessionStore, TenantHost};
use pylon_router::public_url::{configured_hosts, is_loopback_host, PublicOriginConfig};

/// How often the background thread re-pulls the list. Tenant provisioning
/// (DNS propagation + cert issuance) already takes minutes, so a ≤30s delay is
/// negligible — and a fixed interval avoids any unknown-Host-triggered refresh
/// amplification.
const REFRESH_INTERVAL: Duration = Duration::from_secs(30);
/// The wait after a failed refresh. A control plane that is down at boot
/// would otherwise leave every tenant host untrusted for a full interval.
const RETRY_INTERVAL: Duration = Duration::from_secs(2);
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
/// A session younger than this when a refresh starts is left for the next
/// refresh: the clocks of two servers can differ.
const CLOCK_MARGIN_SECS: u64 = 5;

/// The hosts that the app's configuration names as its own.
#[derive(Debug, Default)]
pub struct OwnHosts {
    /// Lowercase, no port.
    hosts: HashSet<String>,
    /// The host of `PYLON_PUBLIC_URL`, or of `PYLON_CANONICAL_HOST`.
    public_host: Option<String>,
    /// `PYLON_COOKIE_DOMAIN`.
    cookies: Option<CookieConfig>,
}

impl OwnHosts {
    /// `trusted_origins` is `auth.trustedOrigins` of the manifest and
    /// `PYLON_TRUSTED_ORIGINS`. `PYLON_CORS_ORIGIN` does not count: it can
    /// name tenant domains.
    pub fn new(
        config: &PublicOriginConfig,
        trusted_origins: &[String],
        cookies: &CookieConfig,
    ) -> Self {
        let public_host = config.canonical_origin().and_then(|o| host_name(&o));
        let hosts = [&config.public_url, &config.canonical_host]
            .into_iter()
            .chain(&config.trusted_hosts)
            .chain(trusted_origins)
            .flat_map(|value| configured_hosts(value))
            .map(|host| normalize_host(&host))
            .collect();
        Self {
            hosts,
            public_host,
            cookies: cookies.domain.is_some().then(|| cookies.clone()),
        }
    }

    /// Whether the configuration names `host` (no port), or `host` shares its
    /// session cookie with the app's own host.
    fn has(&self, host: &str) -> bool {
        is_loopback_host(host) || self.hosts.contains(host) || self.shares_cookies(host, None)
    }

    /// Whether the session cookie reaches both `host` and the app's public
    /// host. `tenants` names tenant hosts: a public host among them does not
    /// count.
    fn shares_cookies(&self, host: &str, tenants: Option<&HashMap<String, String>>) -> bool {
        let covers = |host: &str| {
            self.cookies
                .as_ref()
                .is_some_and(|c| c.for_request_host(Some(host)).domain.is_some())
        };
        let public_is_own = self
            .public_host
            .as_deref()
            .is_none_or(|p| covers(p) && !tenants.is_some_and(|t| t.contains_key(p)));
        public_is_own && covers(host)
    }
}

/// One answer of the control plane. Hosts are lowercase, without a port.
#[derive(Debug, Default, Clone)]
struct HostList {
    hosts: HashSet<String>,
    tenants: Option<HashMap<String, String>>,
}

impl HostList {
    fn parse(body: &str) -> Result<Self, serde_json::Error> {
        #[derive(serde::Deserialize)]
        struct Out {
            hosts: Vec<String>,
            #[serde(default)]
            tenants: Option<HashMap<String, String>>,
        }
        let out: Out = serde_json::from_str(body)?;
        let tenants: Option<HashMap<String, String>> = out.tenants.map(|t| {
            t.into_iter()
                .map(|(host, id)| (normalize_host(&host), id))
                .collect()
        });
        let hosts = out
            .hosts
            .iter()
            .map(|h| normalize_host(h))
            .chain(tenants.iter().flat_map(|t| t.keys().cloned()))
            .collect();
        Ok(Self { hosts, tenants })
    }

    /// Every host on the list, as [`HostBinding::change`] takes them.
    fn attached(&self, own: &OwnHosts) -> Vec<HostBinding> {
        self.hosts
            .iter()
            .map(|host| match &self.tenants {
                Some(tenants) => match tenants.get(host) {
                    Some(id) => HostBinding::new(host, Some(id.clone())),
                    None => HostBinding::unlisted(host),
                },
                None if own.has(host) => HostBinding::unlisted(host),
                None => HostBinding::new(host, None),
            })
            .collect()
    }
}

/// The list and the app's own hosts, together: which hosts are tenant hosts.
struct Known {
    /// `None` until the first list has loaded.
    list: RwLock<Option<HostList>>,
    own: OwnHosts,
}

impl Known {
    fn new(own: OwnHosts) -> Self {
        Self {
            list: RwLock::new(None),
            own,
        }
    }

    fn list(&self) -> std::sync::RwLockReadGuard<'_, Option<HostList>> {
        self.list
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The tenant host that `host` (lowercase, no port) is, or can be: a host
    /// that is neither on the list nor an own host is an unlisted one. `None`
    /// for an own host.
    fn tenant_host(&self, host: &str) -> Option<TenantHost> {
        let list = self.list();
        let tenants = list.as_ref().and_then(|l| l.tenants.as_ref());
        if let Some(id) = tenants.and_then(|t| t.get(host)) {
            return (!self.own.shares_cookies(host, tenants)).then(|| TenantHost {
                binding: HostBinding::new(host, Some(id.clone())),
                listed: true,
            });
        }
        if self.own.has(host) || !can_be_a_domain(host) {
            return None;
        }
        let on_list = list.as_ref().is_some_and(|l| l.hosts.contains(host));
        if on_list && tenants.is_some() {
            return None;
        }
        Some(TenantHost {
            binding: if on_list {
                HostBinding::new(host, None)
            } else {
                HostBinding::unlisted(host)
            },
            listed: on_list,
        })
    }

    /// See [`tenant_origin`].
    fn tenant_origin(&self, origin: &str, request_host: Option<&str>) -> Option<bool> {
        let host = host_name(origin)?;
        let named = {
            let list = self.list();
            let list = list.as_ref()?;
            if !list.hosts.contains(&host) {
                return None;
            }
            list.tenants.is_some()
        };
        let own_page = host_of_origin(origin).is_some()
            && request_host.is_some_and(|h| normalize_host(h) == host);
        // Without `tenants`, a host that the configuration names keeps the
        // trust the configuration gives it.
        let tenant = named && self.tenant_host(&host).is_some();
        (own_page || tenant).then_some(own_page)
    }
}

/// Whether `host` can be a public domain. An IP address and a private name
/// cannot, so a customer cannot attach one.
fn can_be_a_domain(host: &str) -> bool {
    let is_private = [".internal", ".flycast", ".local"]
        .iter()
        .any(|suffix| host.ends_with(suffix));
    host.contains('.')
        && !host.starts_with('[')
        && !is_private
        && host.parse::<std::net::IpAddr>().is_err()
}

struct TenantHosts {
    known: Known,
    /// The stores whose sessions end with their host.
    sessions: Mutex<Vec<Weak<SessionStore>>>,
    agent: ureq::Agent,
    /// `${PYLON_CLOUD_URL}/api/fn/listProjectTrustedHosts`
    url: String,
    /// `PYLON_DOMAINS_TOKEN`
    token: String,
}

// `None` = feature off (self-host / env unset): trusts nothing extra.
static STATE: OnceLock<Option<&'static TenantHosts>> = OnceLock::new();

impl TenantHosts {
    fn new(cloud: &str, token: String, own: OwnHosts) -> Self {
        Self {
            known: Known::new(own),
            sessions: Mutex::default(),
            agent: ureq::AgentBuilder::new().timeout(HTTP_TIMEOUT).build(),
            url: format!(
                "{}/api/fn/listProjectTrustedHosts",
                cloud.trim_end_matches('/')
            ),
            token,
        }
    }

    fn from_env(own: OwnHosts) -> Option<Self> {
        let var = |name| env::var(name).ok().filter(|s| !s.is_empty());
        let cloud = var("PYLON_CLOUD_URL")?;
        Some(Self::new(&cloud, var("PYLON_DOMAINS_TOKEN")?, own))
    }

    /// Bind the sessions of `store` to tenant hosts, and end them with their
    /// host.
    fn watch(&'static self, store: &Arc<SessionStore>) {
        store.set_tenant_host_lookup(Arc::new(|host| self.known.tenant_host(host)));
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::downgrade(store));
    }

    /// Pull the list once, and end the sessions of the hosts that left it.
    /// `now` is the time in Unix seconds. False when a part failed: the last
    /// list stays when the pull did, and the next call does the rest.
    fn refresh(&self, now: u64) -> bool {
        // listProjectTrustedHosts is a Pylon action (args: {}) → POST the
        // empty args object; auth is the Bearer domains token, not a cookie.
        let answer = self
            .agent
            .post(&self.url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Content-Type", "application/json")
            .send_string("{}");
        let body = match answer.map(ureq::Response::into_string) {
            Ok(Ok(body)) => body,
            Ok(Err(e)) => {
                tracing::warn!("[tenant-hosts] refresh failed (keeping the last list): {e}");
                return false;
            }
            Err(e) => {
                tracing::warn!("[tenant-hosts] refresh failed (keeping the last list): {e}");
                return false;
            }
        };
        let list = match HostList::parse(&body) {
            Ok(list) => list,
            Err(e) => {
                tracing::warn!(
                    "[tenant-hosts] malformed listProjectTrustedHosts response (keeping the last list): {e}"
                );
                return false;
            }
        };
        let attached = list.attached(&self.known.own);
        *self
            .known
            .list
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(list);
        let stores: Vec<Arc<SessionStore>> = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        let created_before = now.saturating_sub(CLOCK_MARGIN_SECS);
        let mut done = true;
        for store in stores {
            match store.end_detached(&attached, created_before) {
                Ok(0) => {}
                Ok(n) => tracing::info!("[tenant-hosts] ended {n} sessions of detached domains"),
                Err(e) => {
                    tracing::error!(
                        "[tenant-hosts] ending the sessions of detached domains failed: {e}"
                    );
                    done = false;
                }
            }
        }
        done
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Bind the sessions of `store` to tenant hosts, and start the refresher
/// once. A no-op on self-host / when the cloud env is absent.
pub fn start(store: &Arc<SessionStore>, own: OwnHosts) {
    let mut first = false;
    let state = STATE.get_or_init(|| {
        first = true;
        // Process-lifetime singleton; leak to hand the refresher thread a
        // 'static reference (same lifetime the gates read through).
        TenantHosts::from_env(own).map(|th| &*Box::leak(Box::new(th)))
    });
    let Some(th) = *state else {
        return;
    };
    th.watch(store);
    if first {
        let _ = thread::Builder::new()
            .name("pylon-tenant-hosts".into())
            .spawn(move || loop {
                let wait = if th.refresh(now_secs()) {
                    REFRESH_INTERVAL
                } else {
                    RETRY_INTERVAL
                };
                thread::sleep(wait);
            });
    }
}

/// Run `f` on the known tenant hosts. `None` when the feature is off.
fn with_known<R>(f: impl FnOnce(&Known) -> R) -> Option<R> {
    #[cfg(test)]
    if let Some(known) = tests::KNOWN.with(|k| k.borrow().clone()) {
        return Some(f(&known));
    }
    STATE.get().and_then(|o| *o).map(|th| f(&th.known))
}

/// Is `host` (a bare hostname, no scheme/port) one of the app's listed
/// domains? Exact match only. False when the feature is off.
pub fn is_trusted_host(host: &str) -> bool {
    with_known(|known| {
        known
            .list()
            .as_ref()
            .is_some_and(|l| l.hosts.contains(&host.to_lowercase()))
    })
    .unwrap_or(false)
}

/// Is `origin` a listed domain, as a redirect target? The domains are served
/// on https and its default port, so `http://` or another port on the same
/// host is another site, and is not trusted.
pub fn is_trusted_origin(origin: &str) -> bool {
    host_of_origin(origin).is_some_and(|h| is_trusted_host(&h))
}

/// The one rule of the CORS, CSRF, WebSocket and SSE checks for a page on a
/// tenant domain: it is trusted for a request to that same domain, over https,
/// and for no other request, whatever the configured allowlists say.
/// `request_host` is the request's `Host` header. `None` when the page is not
/// on a tenant domain: the configured allowlists decide.
pub fn tenant_origin(origin: &str, request_host: Option<&str>) -> Option<bool> {
    with_known(|known| known.tenant_origin(origin, request_host)).flatten()
}

/// The host of an `https://host` origin on the default port.
fn host_of_origin(origin: &str) -> Option<String> {
    let url = url::Url::parse(origin).ok()?;
    let plain = url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    plain.then(|| url.host_str().map(str::to_string)).flatten()
}

/// The host name of an http(s) origin, on any port.
fn host_name(origin: &str) -> Option<String> {
    let url = url::Url::parse(origin).ok()?;
    matches!(url.scheme(), "http" | "https")
        .then(|| url.host_str().map(normalize_host))
        .flatten()
}

/// `host[:port]` of an http(s) origin: the `Host` header of a request to it.
pub fn authority_of_origin(origin: &str) -> Option<String> {
    let host = host_name(origin)?;
    match url::Url::parse(origin).ok()?.port() {
        Some(port) => Some(format!("{host}:{port}")),
        None => Some(host),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io::{Read, Write};
    use std::rc::Rc;

    thread_local! {
        pub(super) static KNOWN: RefCell<Option<Rc<Known>>> = const { RefCell::new(None) };
    }

    /// Give this thread's checks the list `body` (a control-plane answer).
    pub(crate) fn set_list_for_this_test(body: &str) {
        let known = known(body, own(&[], None));
        KNOWN.with(|k| *k.borrow_mut() = Some(Rc::new(known)));
    }

    fn own(origins: &[&str], cookie_domain: Option<&str>) -> OwnHosts {
        let config = PublicOriginConfig {
            public_url: "https://app.example.com".into(),
            ..Default::default()
        };
        let origins: Vec<String> = origins.iter().map(|o| o.to_string()).collect();
        let cookies = CookieConfig {
            domain: cookie_domain.map(str::to_string),
            ..CookieConfig::from_env("app_session")
        };
        OwnHosts::new(&config, &origins, &cookies)
    }

    fn known(body: &str, own: OwnHosts) -> Known {
        let known = Known::new(own);
        *known.list.write().unwrap() = Some(HostList::parse(body).unwrap());
        known
    }

    /// A control plane that gives each request the next answer.
    fn control_plane(answers: Vec<(u16, &'static str)>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for (status, body) in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut chunk = [0u8; 1024];
                // The body is `{}`.
                while !request.ends_with(b"{}") {
                    let n = stream.read(&mut chunk).unwrap();
                    request.extend_from_slice(&chunk[..n]);
                }
                let answer = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(answer.as_bytes()).unwrap();
            }
        });
        url
    }

    #[test]
    fn only_a_listed_host_that_the_app_does_not_name_is_a_tenant_host() {
        let body = r#"{"hosts":["Feedback.Acme.com","app.example.com","slug.example.app",
            "docs.example.com","help.shared.test"]}"#;
        let list = known(
            body,
            own(&["https://docs.example.com"], Some(".shared.test")),
        );
        let tenant = list.tenant_host("feedback.acme.com").unwrap();
        assert!(tenant.listed);
        assert_eq!(tenant.binding, HostBinding::new("feedback.acme.com", None));
        for host in [
            "app.example.com",
            "docs.example.com",
            "localhost",
            "10.0.0.7",
            "[fdaa::3]",
            "web",
            "myapp.internal",
        ] {
            assert_eq!(list.tenant_host(host), None, "{host}");
        }
        let unknown = list.tenant_host("not.listed.com").unwrap();
        assert!(!unknown.listed);
        assert_eq!(unknown.binding, HostBinding::unlisted("not.listed.com"));
        // The cookie domain does not reach the app's own host.
        assert!(list.tenant_host("help.shared.test").is_some());
        let shared = known(body, own(&[], Some(".example.com")));
        assert_eq!(shared.tenant_host("docs.example.com"), None);
    }

    #[test]
    fn the_control_plane_names_the_tenant_hosts() {
        // PYLON_PUBLIC_URL and PYLON_COOKIE_DOMAIN name a tenant domain here.
        let body = r#"{"hosts":["app.example.com","b.example.com","own.example.org"],
            "tenants":{"app.example.com":"d1","b.example.com":"d2"}}"#;
        let list = known(body, own(&[], Some(".example.com")));
        for (host, id) in [("app.example.com", "d1"), ("b.example.com", "d2")] {
            let tenant = list.tenant_host(host).unwrap();
            assert_eq!(tenant.binding, HostBinding::new(host, Some(id.into())));
        }
        assert_eq!(list.tenant_host("own.example.org"), None);
    }

    #[test]
    fn a_host_is_unlisted_until_a_list_has_loaded() {
        let list = Known::new(own(&[], None));
        assert_eq!(list.tenant_host("app.example.com"), None);
        assert_eq!(list.tenant_host("localhost"), None);
        assert!(!list.tenant_host("feedback.acme.com").unwrap().listed);
        assert_eq!(
            list.tenant_origin("https://feedback.acme.com", Some("feedback.acme.com")),
            None
        );
    }

    #[test]
    fn a_tenant_origin_is_trusted_only_for_its_own_host() {
        let named = known(
            r#"{"hosts":["a.test","b.test","own.test"],"tenants":{"a.test":"1","b.test":"2"}}"#,
            own(&[], None),
        );
        for (origin, host, trusted) in [
            ("https://a.test", "a.test", Some(true)),
            ("https://A.test", "a.test:443", Some(true)),
            ("https://a.test", "app.example.com", Some(false)),
            ("https://a.test", "b.test", Some(false)),
            ("http://a.test", "a.test", Some(false)),
            ("https://a.test:8443", "a.test", Some(false)),
            // Not a tenant host: the allowlists decide.
            ("https://own.test", "app.example.com", None),
            ("https://own.test", "own.test", Some(true)),
            ("https://evil.test", "evil.test", None),
            ("null", "a.test", None),
        ] {
            assert_eq!(
                named.tenant_origin(origin, Some(host)),
                trusted,
                "{origin} {host}"
            );
        }
        assert_eq!(named.tenant_origin("https://a.test", None), Some(false));
        // Without the names, the allowlists decide for another host.
        let plain = known(r#"{"hosts":["a.test"]}"#, own(&[], None));
        assert_eq!(
            plain.tenant_origin("https://a.test", Some("a.test")),
            Some(true)
        );
        for (origin, host) in [
            ("https://a.test", "app.example.com"),
            ("http://a.test", "a.test"),
        ] {
            assert_eq!(plain.tenant_origin(origin, Some(host)), None);
        }
    }

    /// A detach ends the sessions of the host, and a second attachment does
    /// not bring them back. A failed refresh ends none.
    #[test]
    fn a_detach_ends_sessions_and_a_failed_refresh_does_not() {
        const ATTACHED: &str = r#"{"hosts":["t.test","u.test"]}"#;
        let url = control_plane(vec![
            (200, ATTACHED),
            (503, "{}"),
            (200, r#"{"error":"x"}"#),
            (200, "not json"),
            (200, ATTACHED),
            (200, r#"{"hosts":["u.test"]}"#),
            (200, r#"{"hosts":["u.test"]}"#),
            (200, ATTACHED),
        ]);
        let th: &'static TenantHosts =
            Box::leak(Box::new(TenantHosts::new(&url, "t".into(), own(&[], None))));
        let store = Arc::new(SessionStore::new());
        th.watch(&store);
        let now = now_secs();
        let live = |session: &pylon_auth::Session| store.get(&session.token).is_some();

        assert!(th.refresh(now));
        let tenant = store.create_on(Some("t.test"), "a".into(), None);
        let other = store.create_on(Some("u.test"), "b".into(), None);
        let app = store.create_on(Some("app.example.com"), "c".into(), None);
        assert_eq!(tenant.bound_host, Some(HostBinding::new("t.test", None)));
        assert_eq!(app.bound_host, None);
        let later = now + 3600;
        for _ in 0..3 {
            assert!(!th.refresh(later));
        }
        assert!(th.refresh(later));
        assert!(live(&tenant) && live(&other) && live(&app));

        // Too young for this refresh; the next one ends it.
        assert!(th.refresh(now));
        assert!(live(&tenant));
        assert!(th.refresh(later));
        assert!(!live(&tenant));
        assert!(live(&other) && live(&app));
        assert!(th.refresh(later));
        assert!(!live(&tenant));
    }

    /// A sign-in on a new domain before the list has it: the session is bound
    /// at once, and ends with the domain. A host that never gets on the list
    /// keeps its sessions.
    #[test]
    fn a_sign_in_before_the_list_names_the_host_is_bound_to_it() {
        const LISTED: &str = r#"{"hosts":["own.test","t.test"],"tenants":{"t.test":"1"}}"#;
        const EMPTY: &str = r#"{"hosts":["own.test"],"tenants":{}}"#;
        let url = control_plane(vec![
            (200, r#"{"hosts":[],"tenants":{}}"#),
            (200, LISTED),
            (200, EMPTY),
            (200, LISTED),
            (200, r#"{"hosts":[],"tenants":{}}"#),
        ]);
        let th: &'static TenantHosts =
            Box::leak(Box::new(TenantHosts::new(&url, "t".into(), own(&[], None))));
        let store = Arc::new(SessionStore::new());
        th.watch(&store);
        let sign_in = |host: &str| store.create_on(Some(host), "a".into(), None);
        let works = |s: &pylon_auth::Session, host: &str| {
            let used = pylon_auth::SessionUse::Token { host: Some(host) };
            store.get_for(&s.token, used).is_some()
        };
        let later = now_secs() + 3600;
        let before_any_list = sign_in("t.test");
        assert!(th.refresh(later));
        let tenant = sign_in("t.test");
        let owner = sign_in("own.test");
        let never = sign_in("myapp.fly.dev");
        let all = [
            (&before_any_list, "t.test"),
            (&tenant, "t.test"),
            (&owner, "own.test"),
            (&never, "myapp.fly.dev"),
        ];
        for (session, host) in all {
            assert!(works(session, host) && !works(session, "app.example.com"));
        }
        assert!(th.refresh(later));
        for (session, host) in all {
            assert!(works(session, host) && !works(session, "app.example.com"));
        }
        // The app's own domain is known now.
        assert_eq!(sign_in("own.test").bound_host, None);
        for _ in 0..3 {
            assert!(th.refresh(later));
            assert!(!works(&tenant, "t.test") && !works(&before_any_list, "t.test"));
            assert!(works(&owner, "own.test") && works(&never, "myapp.fly.dev"));
        }
    }

    /// The control plane names a new attachment: the old sessions end, even
    /// when no refresh saw the host detached.
    #[test]
    fn a_new_attachment_ends_the_sessions_of_the_old_one() {
        let url = control_plane(vec![
            (200, r#"{"hosts":["t.test"],"tenants":{"t.test":"1"}}"#),
            (200, r#"{"hosts":["t.test"],"tenants":{"t.test":"2"}}"#),
        ]);
        let th: &'static TenantHosts =
            Box::leak(Box::new(TenantHosts::new(&url, "t".into(), own(&[], None))));
        let store = Arc::new(SessionStore::new());
        th.watch(&store);
        let now = now_secs();
        assert!(th.refresh(now));
        let old = store.create_on(Some("t.test"), "a".into(), None);
        assert!(th.refresh(now + 3600));
        assert!(store.get(&old.token).is_none());
        let new = store.create_on(Some("t.test"), "a".into(), None);
        assert_eq!(new.bound_host.unwrap().attachment.as_deref(), Some("2"));
    }

    #[test]
    fn host_of_origin_takes_https_on_the_default_port_only() {
        for origin in ["https://a.example.com", "https://A.example.com:443"] {
            assert_eq!(host_of_origin(origin).as_deref(), Some("a.example.com"));
        }
        for origin in [
            "http://a.example.com",
            "https://a.example.com:8443",
            "https://other.example@a.example.com",
            "ftp://a.example.com",
            "a.example.com",
            "https://",
        ] {
            assert_eq!(host_of_origin(origin), None, "{origin}");
        }
    }

    #[test]
    fn untrusted_when_feature_off() {
        // STATE unset in the unit-test process → is_trusted_* is always false.
        assert!(!is_trusted_host("anything.example.com"));
        assert!(!is_trusted_origin("https://anything.example.com"));
    }
}
