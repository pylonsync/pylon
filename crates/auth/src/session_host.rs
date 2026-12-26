//! Sessions that work on one host only.
//!
//! An app can serve its customers on their own (tenant) domains. The customer
//! controls such a domain: they can point it at another server, and they keep
//! it after the app detaches it. So a session made on a tenant domain records
//! that host, is accepted only on requests to it, and ends when the domain is
//! detached.
//!
//! The rules:
//!   - A session created on a tenant host is bound to it. So is a token that
//!     a refresh issues there, and a session cookie that arrives there
//!     without a recorded host: a cookie on a tenant host was set there.
//!   - A session created on a host the runtime does not know is bound to it
//!     too: a new tenant domain can get requests before the runtime learns of
//!     it. When the host turns out to be a tenant host, the binding gets its
//!     attachment, and the session ends with it. Until then it does not end
//!     because the host is not on the list.
//!   - A session made on the app's own hosts has no binding and works on
//!     every host.
//!   - A second session or a JWT that comes from a bound session has the same
//!     binding. A JWT names its session, so the session decides.
//!   - A binding is never removed or moved to another host.
//!
//! Which hosts are tenant hosts is the runtime's knowledge; it installs a
//! lookup with [`SessionStore::set_tenant_host_lookup`]. Without one, no
//! session is bound.

use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::session_handoff::normalize_host;
use crate::{AuthContext, Session, SessionEnd, SessionStore};

/// The tenant host a session works on.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HostBinding {
    /// Lowercase, without a port.
    pub host: String,
    /// Names one attachment of the host to the app. A host that is detached
    /// and attached again has another one. `None` when the host is attached
    /// and the name is not known. [`HostBinding::UNLISTED`] when the host is
    /// not known to be a tenant host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment: Option<String>,
}

impl HostBinding {
    pub fn new(host: &str, attachment: Option<String>) -> Self {
        Self {
            host: normalize_host(host),
            attachment,
        }
    }

    /// The attachment of a host that is not known to be a tenant host.
    pub const UNLISTED: &'static str = "unlisted";

    /// A binding to a host that is not known to be a tenant host.
    pub fn unlisted(host: &str) -> Self {
        Self::new(host, Some(Self::UNLISTED.into()))
    }

    /// The attachment, when it is known.
    fn named(&self) -> Option<&str> {
        self.attachment.as_deref().filter(|a| *a != Self::UNLISTED)
    }

    /// Whether both can be the same attachment of the same host. An unknown
    /// attachment matches every one.
    fn matches(&self, other: &HostBinding) -> bool {
        let differs = matches!((self.named(), other.named()), (Some(a), Some(b)) if a != b);
        self.host == other.host && !differs
    }
}

/// A list of hosts, with the attachment of each. An own host of the app is
/// [`HostBinding::unlisted`] in it.
#[derive(Debug, Clone, Default)]
pub struct AttachedHosts(HashMap<String, Option<String>>);

impl FromIterator<HostBinding> for AttachedHosts {
    /// The first entry of a host counts.
    fn from_iter<I: IntoIterator<Item = HostBinding>>(hosts: I) -> Self {
        let mut by_host = HashMap::new();
        for HostBinding { host, attachment } in hosts {
            by_host.entry(host).or_insert(attachment);
        }
        Self(by_host)
    }
}

impl AttachedHosts {
    /// What this list means for a session that is bound to `bound`. One
    /// lookup, however long the list is.
    pub fn change(&self, bound: &HostBinding) -> HostChange {
        let Some(now) = self.0.get(&bound.host) else {
            return match bound.attachment.as_deref() {
                Some(HostBinding::UNLISTED) => HostChange::Keep,
                _ => HostChange::End,
            };
        };
        match bound.named() {
            _ if *now == bound.attachment => HostChange::Keep,
            None => HostChange::Attach(now.clone()),
            // The list names no attachments.
            Some(_) if now.is_none() => HostChange::Keep,
            Some(_) => HostChange::End,
        }
    }
}

/// See [`AttachedHosts::change`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostChange {
    Keep,
    /// The binding gets this attachment.
    Attach(Option<String>),
    /// The host was detached: the session ends.
    End,
}

/// What the runtime knows about a tenant host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantHost {
    pub binding: HostBinding,
    /// The host is on the current list of tenant hosts. `false` for a host
    /// that is neither on the list nor one of the app's own.
    pub listed: bool,
}

/// `host -> the tenant host it is`, or `None` for one of the app's own hosts.
/// The argument is normalized (lowercase, no port).
pub type TenantHostLookup = Arc<dyn Fn(&str) -> Option<TenantHost> + Send + Sync>;

/// How a session token was presented. The host is the request's `Host`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionUse<'a> {
    /// In the session cookie.
    Cookie { host: Option<&'a str> },
    /// As an explicit token (`Authorization`, a WebSocket subprotocol, a
    /// token in a request body).
    Token { host: Option<&'a str> },
    /// By a connection or flow that was accepted when it started. The host
    /// was checked then, and a binding does not change.
    Accepted,
}

impl<'a> SessionUse<'a> {
    fn host(self) -> Option<&'a str> {
        match self {
            Self::Cookie { host } | Self::Token { host } => host,
            Self::Accepted => None,
        }
    }
}

impl SessionStore {
    /// Install the lookup that says which hosts are tenant hosts.
    pub fn set_tenant_host_lookup(&self, lookup: TenantHostLookup) {
        *self.tenant_hosts.write().unwrap() = Some(lookup);
    }

    /// The tenant host that `host` (a `Host` header value) names.
    pub fn tenant_host(&self, host: Option<&str>) -> Option<TenantHost> {
        let host = normalize_host(host?);
        let lookup = self.tenant_hosts.read().unwrap().clone()?;
        lookup(&host)
    }

    /// Create a session for a sign-in that a request to `host` completed.
    pub fn create_on(
        &self,
        host: Option<&str>,
        user_id: String,
        device: Option<String>,
    ) -> Session {
        let mut session = Session::with_lifetime(user_id, self.default_lifetime_secs);
        session.device = device;
        session.bound_host = self.tenant_host(host).map(|t| t.binding);
        self.store_new(session)
    }

    /// Create a guest session for a request to `host`.
    pub fn create_guest_on(&self, host: Option<&str>) -> Session {
        let mut session = self.new_guest();
        session.bound_host = self.tenant_host(host).map(|t| t.binding);
        self.store_new(session)
    }

    /// Whether `session` works for this use.
    pub fn accepts(&self, session: &Session, used: SessionUse) -> bool {
        let Some(bound) = &session.bound_host else {
            return true;
        };
        if used == SessionUse::Accepted {
            return true;
        }
        let Some(host) = used.host() else {
            return false;
        };
        // The host can be attached again before its old sessions are removed.
        normalize_host(host) == bound.host
            && self
                .tenant_host(Some(host))
                .is_none_or(|now| now.binding.matches(bound))
    }

    /// [`SessionStore::get`] for a token that a request presented.
    pub fn get_for(&self, token: &str, used: SessionUse) -> Option<Session> {
        let session = self.get(token)?;
        if !self.accepts(&session, used) {
            return None;
        }
        let SessionUse::Cookie { host } = used else {
            return Some(session);
        };
        if session.bound_host.is_some() {
            return Some(session);
        }
        match self.tenant_host(host) {
            Some(tenant) if tenant.listed => self.bind(session, tenant.binding),
            _ => Some(session),
        }
    }

    /// Resolve a token that a request presented. Anonymous when there is no
    /// token, no such session, or the session is bound to another host.
    pub fn resolve_for(&self, token: Option<&str>, used: SessionUse) -> AuthContext {
        token
            .and_then(|t| self.get_for(t, used))
            .map(|session| session.to_auth_context())
            .unwrap_or_else(AuthContext::anonymous)
    }

    /// [`SessionStore::refresh`] for a request to `host`. `Ok(None)` also
    /// when the session is bound to another host. A token issued on a tenant
    /// host is bound to it.
    pub fn refresh_on(&self, token: &str, host: Option<&str>) -> Result<Option<Session>, String> {
        self.refresh_for(token, SessionUse::Token { host })
    }

    /// The binding a session without a host gets when this use of it is
    /// stored.
    pub(crate) fn binding_for(&self, used: SessionUse) -> Option<HostBinding> {
        let tenant = self.tenant_host(used.host()).filter(|t| t.listed);
        tenant.map(|t| t.binding)
    }

    /// [`SessionStore::get_current`] for a token that a request presented:
    /// the stored session can have a host that memory does not know yet.
    pub fn get_current_for(&self, token: &str, used: SessionUse) -> Option<Session> {
        self.get_current(token)
            .filter(|session| self.accepts(session, used))
    }

    /// Bind a session that has no host. When that cannot be stored, the
    /// session is used as it is, and the next request tries again.
    fn bind(&self, session: Session, binding: HostBinding) -> Option<Session> {
        match self.try_bind(&session.token, &binding) {
            Ok(true) => Some(Session {
                bound_host: Some(binding),
                ..session
            }),
            // It ended, or another request bound it.
            Ok(false) => {
                let used = SessionUse::Token {
                    host: Some(&binding.host),
                };
                self.get_current(&session.token)
                    .filter(|s| self.accepts(s, used))
            }
            Err(e) => {
                tracing::error!("[auth] storing the host of a session failed: {e}");
                Some(session)
            }
        }
    }

    /// `Ok(false)` when the session has ended or already has a host.
    pub(crate) fn try_bind(&self, token: &str, binding: &HostBinding) -> Result<bool, String> {
        if let Some(backend) = &self.backend {
            if !backend.bind_host(token, binding)? {
                return Ok(false);
            }
        }
        let mut cache = self.sessions.lock().unwrap();
        // A read that is under way may have seen the row without the host.
        cache.removals += 1;
        Ok(match cache.by_token.get_mut(token) {
            Some(cached) if cached.session.bound_host.is_none() => {
                cached.session.bound_host = Some(binding.clone());
                true
            }
            _ => self.backend.is_some(),
        })
    }

    /// Apply a new list of hosts to the bound sessions
    /// ([`AttachedHosts::change`]): end those whose host was detached, on
    /// every server. Only sessions created before `created_before` (Unix
    /// seconds) end: `attached` may be older than a later one. Returns how
    /// many ended. `Err` when the backend keeps them; safe to call again.
    pub fn end_detached(
        &self,
        attached: &AttachedHosts,
        created_before: u64,
    ) -> Result<usize, String> {
        let mut ended: Vec<(String, String)> = match &self.backend {
            Some(backend) => backend.apply_attached(attached, created_before)?,
            None => Vec::new(),
        };
        let mut detached = Vec::new();
        {
            let mut cache = self.sessions.lock().unwrap();
            for cached in cache.by_token.values_mut() {
                let session = &mut cached.session;
                let Some(bound) = &mut session.bound_host else {
                    continue;
                };
                match attached.change(bound) {
                    HostChange::Keep => {}
                    HostChange::Attach(attachment) => bound.attachment = attachment,
                    HostChange::End if session.created_at < created_before => {
                        detached.push((session.token.clone(), session.user_id.clone()));
                    }
                    HostChange::End => {}
                }
            }
            for (token, _) in ended.iter().chain(&detached) {
                cache.remove(token);
            }
        }
        ended.append(&mut detached);
        ended.sort();
        ended.dedup();
        self.sessions_ended(ended.iter().map(|(_, u)| u.as_str()), SessionEnd::Revoked);
        Ok(ended.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TENANT: &str = "feedback.acme.test";

    /// A store that knows [`TENANT`], attached as `attachment`.
    fn store(attachment: Option<&'static str>) -> SessionStore {
        let store = SessionStore::new();
        store.set_tenant_host_lookup(Arc::new(move |host| {
            (host == TENANT).then(|| TenantHost {
                binding: HostBinding::new(host, attachment.map(str::to_string)),
                listed: true,
            })
        }));
        store
    }

    fn token(host: &str) -> SessionUse<'_> {
        SessionUse::Token { host: Some(host) }
    }

    fn cookie(host: &str) -> SessionUse<'_> {
        SessionUse::Cookie { host: Some(host) }
    }

    #[test]
    fn a_session_made_on_a_tenant_host_works_only_there() {
        let store = store(None);
        let session = store.create_on(Some("Feedback.Acme.test:443"), "u".into(), None);
        assert_eq!(session.bound_host, Some(HostBinding::new(TENANT, None)));
        for used in [
            token(TENANT),
            cookie(TENANT),
            token("feedback.acme.test:8443"),
        ] {
            assert!(store.get_for(&session.token, used).is_some(), "{used:?}");
        }
        for used in [
            token("app.test"),
            cookie("app.test"),
            token("x.feedback.acme.test"),
            SessionUse::Token { host: None },
        ] {
            assert!(store.get_for(&session.token, used).is_none(), "{used:?}");
            assert_eq!(
                store.resolve_for(Some(&session.token), used),
                AuthContext::anonymous()
            );
        }
        // Without a use, the token resolves to no one.
        assert_eq!(
            store.resolve(Some(&session.token)),
            AuthContext::anonymous()
        );
    }

    #[test]
    fn a_session_of_the_app_works_on_every_host() {
        let store = store(None);
        let session = store.create_on(Some("app.test"), "u".into(), None);
        assert_eq!(session.bound_host, None);
        for host in ["app.test", TENANT] {
            assert!(store.get_for(&session.token, token(host)).is_some());
        }
        assert_eq!(store.get(&session.token).unwrap().bound_host, None);
    }

    #[test]
    fn credentials_from_a_bound_session_have_its_binding() {
        let store = store(None);
        let session = store.create_on(Some(TENANT), "u".into(), None);
        let second = store.create_from(&session.token).unwrap();
        assert_eq!(second.bound_host, session.bound_host);
        assert_eq!(
            store.refresh_on(&session.token, Some("app.test")),
            Ok(None),
            "a refresh on another host"
        );
        let refreshed = store
            .refresh_on(&session.token, Some(TENANT))
            .unwrap()
            .unwrap();
        assert_eq!(refreshed.bound_host, session.bound_host);
        assert!(store.get_for(&refreshed.token, token("app.test")).is_none());
    }

    #[test]
    fn a_session_without_a_host_is_bound_by_its_cookie_or_a_refresh() {
        let store = store(None);
        let old = store.create("u".into());
        assert!(store.get_for(&old.token, cookie(TENANT)).is_some());
        assert!(store.get_for(&old.token, cookie("app.test")).is_none());

        let old = store.create("u".into());
        let new = store.refresh_on(&old.token, Some(TENANT)).unwrap().unwrap();
        assert!(store.get_for(&new.token, token("app.test")).is_none());
    }

    #[test]
    fn detaching_a_host_ends_its_sessions_for_good() {
        let store = store(None);
        let bound = store.create_on(Some(TENANT), "u".into(), None);
        let own = store.create("u".into());
        let later = crate::now_secs() + 1;
        let attached = AttachedHosts::from_iter([HostBinding::new(TENANT, None)]);
        let none = AttachedHosts::default();
        assert_eq!(store.end_detached(&attached, later), Ok(0));
        // Created after the list was requested.
        assert_eq!(store.end_detached(&none, bound.created_at), Ok(0));
        assert_eq!(store.end_detached(&none, later), Ok(1));
        assert_eq!(store.end_detached(&attached, later), Ok(0));
        assert!(store.get(&bound.token).is_none());
        assert!(store.get(&own.token).is_some());
    }

    #[test]
    fn a_binding_to_an_unknown_host_ends_only_after_the_host_was_attached() {
        let on = |id: Option<&str>| HostBinding::new(TENANT, id.map(str::to_string));
        let unlisted = HostBinding::unlisted(TENANT);
        let (keep, end) = (HostChange::Keep, HostChange::End);
        let attach = |id: Option<&str>| HostChange::Attach(id.map(str::to_string));
        for (bound, list, change) in [
            (&unlisted, vec![], keep.clone()),
            (&unlisted, vec![unlisted.clone()], keep.clone()),
            (&unlisted, vec![on(Some("1"))], attach(Some("1"))),
            (&unlisted, vec![on(None)], attach(None)),
            (&on(None), vec![], end.clone()),
            (&on(None), vec![on(None)], keep.clone()),
            (&on(None), vec![on(Some("1"))], attach(Some("1"))),
            (&on(Some("1")), vec![], end.clone()),
            (&on(Some("1")), vec![on(Some("1"))], keep.clone()),
            (&on(Some("1")), vec![on(None)], keep),
            (&on(Some("1")), vec![on(Some("2"))], end.clone()),
            // The host is now the app's own.
            (&on(Some("1")), vec![unlisted.clone()], end),
        ] {
            let list = AttachedHosts::from_iter(list);
            assert_eq!(list.change(bound), change, "{bound:?} with {list:?}");
        }
    }

    #[test]
    fn a_host_attached_again_does_not_accept_the_old_sessions() {
        let store = store(Some("dom_2"));
        let mut old = Session::new("u".into());
        old.bound_host = Some(HostBinding::new(TENANT, Some("dom_1".into())));
        let old = store.store_new(old);
        let new = store.create_on(Some(TENANT), "u".into(), None);
        assert!(store.get_for(&old.token, token(TENANT)).is_none());
        assert!(store.get_for(&new.token, token(TENANT)).is_some());
        let now = HostBinding::new(TENANT, Some("dom_2".into()));
        let attached = AttachedHosts::from_iter([now]);
        assert_eq!(store.end_detached(&attached, crate::now_secs() + 1), Ok(1));
        assert!(store.get(&old.token).is_none());
        assert!(store.get(&new.token).is_some());
    }
}
