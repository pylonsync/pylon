//! Ending long-lived connections when the credential they opened with ends.
//!
//! A connection resolves its identity once, when it opens. After that the
//! user can sign out, an admin can revoke the session or an API key, a JWT
//! can expire, and a member can lose their org or role. [`LiveConnections`]
//! is told about each of those and checks the connections that are open:
//!
//! - when sessions end on this server (`SessionStore::on_session_end`),
//! - when another server reports that a user's sessions changed (the
//!   cluster bus),
//! - on a timer, for what no event reports.
//!
//! The sync WebSocket hub checks its own clients (it can also move a socket
//! to a newly selected org). Every other stream registers itself with
//! [`AuthResolver::watch`]: the SSE port, shard connections, and resumable
//! function streams.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use pylon_auth::{AuthContext, SessionStore};

use crate::reactive::ReactiveRegistry;
use crate::request_auth::{AuthResolver, Surface};
use crate::ws::WsHub;

/// What a connection opened with.
#[derive(Clone)]
pub struct Credential {
    token: String,
    /// The session behind `token`, when it is a session token. A refresh
    /// gives the session a new token; the connection stays open.
    session_id: Option<String>,
    surface: Surface,
    /// The identity the connection acts as.
    identity: AuthContext,
    ends_with: EndsWith,
}

/// What ends a connection.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EndsWith {
    /// Any change of the identity: the session, the active org or the role.
    /// For a connection that keeps acting as the caller.
    Identity,
    /// Only the end of the caller's access as this user. For the output of a
    /// call that was authorized when it started.
    User,
}

impl Credential {
    /// `None` when there is nothing that can end: the caller is anonymous,
    /// or has no token.
    fn new(
        sessions: &SessionStore,
        token: Option<&str>,
        surface: Surface,
        identity: &AuthContext,
        ends_with: EndsWith,
    ) -> Option<Self> {
        let token = token.filter(|_| identity.user_id.is_some() || identity.is_admin)?;
        Some(Self {
            token: token.to_string(),
            session_id: sessions.get(token).map(|s| s.id),
            surface,
            identity: identity.clone(),
            ends_with,
        })
    }

    /// Whether the credential no longer stands for the same identity.
    fn has_ended(&self, auth: &AuthResolver) -> bool {
        let token = self.refreshed_token(auth);
        let token = token.as_deref().unwrap_or(&self.token);
        auth.has_ended(token, || self.resolves_to_same_identity(auth, token))
    }

    fn refreshed_token(&self, auth: &AuthResolver) -> Option<String> {
        let id = self.session_id.as_deref()?;
        let user_id = self.identity.user_id.as_deref()?;
        auth.sessions
            .get_by_id(user_id, id)
            .map(|session| session.token)
            .filter(|token| *token != self.token)
    }

    fn resolves_to_same_identity(&self, auth: &AuthResolver, token: &str) -> bool {
        auth.current_identity(token, self.surface)
            .is_ok_and(|mut now| {
                if self.ends_with == EndsWith::User {
                    return now.user_id == self.identity.user_id
                        && now.is_admin == self.identity.is_admin;
                }
                // Not part of who the caller is.
                now.is_trusted_device = self.identity.is_trusted_device;
                now == self.identity
            })
    }
}

type OnEnd = Box<dyn Fn() + Send + Sync>;

struct Watched {
    credential: Credential,
    on_end: OnEnd,
}

/// Connections to end when their credential ends.
#[derive(Default)]
pub struct CredentialWatch {
    entries: Mutex<(u64, HashMap<u64, Arc<Watched>>)>,
}

/// Keeps a connection registered. Drop it when the connection closes.
#[must_use = "the connection is watched only while this is held"]
pub struct WatchGuard {
    watch: Weak<CredentialWatch>,
    id: u64,
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        if let Some(watch) = self.watch.upgrade() {
            watch.entries.lock().unwrap().1.remove(&self.id);
        }
    }
}

impl CredentialWatch {
    fn register(self: &Arc<Self>, credential: Credential, on_end: OnEnd) -> WatchGuard {
        let mut entries = self.entries.lock().unwrap();
        entries.0 += 1;
        let id = entries.0;
        entries
            .1
            .insert(id, Arc::new(Watched { credential, on_end }));
        WatchGuard {
            watch: Arc::downgrade(self),
            id,
        }
    }

    /// Check the connections of `users`, or every connection, and end those
    /// whose credential no longer holds.
    fn revalidate(&self, users: Option<&[String]>, auth: &AuthResolver) {
        let watched: Vec<Arc<Watched>> = {
            let entries = self.entries.lock().unwrap();
            entries
                .1
                .values()
                .filter(|w| {
                    users.is_none_or(|users| {
                        w.credential
                            .identity
                            .user_id
                            .as_ref()
                            .is_some_and(|u| users.contains(u))
                    })
                })
                .cloned()
                .collect()
        };
        for w in watched {
            if w.credential.has_ended(auth) {
                (w.on_end)();
            }
        }
    }
}

impl AuthResolver {
    /// Watch a connection that was opened with `token` and acts as
    /// `identity`: call `on_end` when the token stops standing for that
    /// identity. `on_end` can run more than once, on any thread, and must not
    /// block. `None` when the connection has no credential that can end.
    ///
    /// Reads the session, so an async caller runs it on a blocking thread.
    pub fn watch(
        &self,
        token: Option<&str>,
        surface: Surface,
        identity: &AuthContext,
        ends_with: EndsWith,
        on_end: impl Fn() + Send + Sync + 'static,
    ) -> Option<WatchGuard> {
        let credential = Credential::new(&self.sessions, token, surface, identity, ends_with)?;
        Some(self.watched.register(credential, Box::new(on_end)))
    }
}

/// Every open connection that acts as a signed-in caller.
pub struct LiveConnections {
    ws: Arc<WsHub>,
    reactive: Arc<ReactiveRegistry>,
    auth: Arc<AuthResolver>,
    ended: Mutex<EndedUsers>,
}

/// Users whose connections are still to be checked. A check can find more
/// ended sessions, which are added here and not checked inside it.
#[derive(Default)]
struct EndedUsers {
    waiting: Vec<String>,
    /// One thread is working through `waiting`.
    in_progress: bool,
}

impl LiveConnections {
    pub fn new(ws: Arc<WsHub>, reactive: Arc<ReactiveRegistry>, auth: Arc<AuthResolver>) -> Self {
        Self {
            ws,
            reactive,
            auth,
            ended: Mutex::default(),
        }
    }

    /// Sessions of these users ended on this server.
    pub fn sessions_ended(&self, users: &[String]) {
        {
            let mut ended = self.ended.lock().unwrap();
            for user in users {
                if !ended.waiting.contains(user) {
                    ended.waiting.push(user.clone());
                }
            }
            if ended.in_progress {
                return;
            }
            ended.in_progress = true;
        }
        loop {
            let users = {
                let mut ended = self.ended.lock().unwrap();
                if ended.waiting.is_empty() {
                    ended.in_progress = false;
                    return;
                }
                std::mem::take(&mut ended.waiting)
            };
            self.drop_queries(self.ws.revalidate_users(&users));
            self.auth.watched.revalidate(Some(&users), &self.auth);
        }
    }

    /// Another server ended sessions of these users.
    pub fn peer_sessions_ended(&self, users: &[String]) {
        self.auth.sessions.forget_users(users);
        self.sessions_ended(users);
    }

    /// A user's session changed (an org was selected, a sign-out), here or
    /// on another server. Moves the sockets of that session to its current
    /// org and role; other connections that act as the caller end and
    /// reconnect.
    pub fn session_changed(&self, user_id: &str) {
        let users = [user_id.to_string()];
        self.auth.sessions.forget_users(&users);
        let refreshed = self.ws.refresh_identity(user_id);
        self.reactive.update_identity(&refreshed.updated);
        self.drop_queries(refreshed.ended);
        self.auth.watched.revalidate(Some(&users), &self.auth);
    }

    /// Check every connection.
    pub fn revalidate_all(&self) {
        self.drop_queries(self.ws.revalidate_all_clients());
        self.auth.watched.revalidate(None, &self.auth);
    }

    fn drop_queries(&self, ended_clients: Vec<u64>) {
        for id in ended_clients {
            self.reactive.disconnect_client(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;
    use crate::request_auth::DatabaseProbe;

    struct Setup {
        auth: AuthResolver,
        /// The database answers. While it does not, no role is found.
        up: Arc<AtomicBool>,
        member: Arc<AtomicBool>,
    }

    fn setup() -> Setup {
        let up = Arc::new(AtomicBool::new(true));
        let member = Arc::new(AtomicBool::new(true));
        let (enrich_up, enrich_member) = (Arc::clone(&up), Arc::clone(&member));
        let probe_up = Arc::clone(&up);
        let auth = AuthResolver {
            sessions: Arc::new(SessionStore::new()),
            api_keys: Default::default(),
            admin_token: None,
            jwt_secret: None,
            jwt_issuer: None,
            accounts: None,
            enrich: Some(Arc::new(move |ctx: &mut AuthContext| {
                if enrich_up.load(Ordering::SeqCst) && enrich_member.load(Ordering::SeqCst) {
                    ctx.roles = vec!["member".into()];
                }
            })),
            watched: Arc::default(),
            database: DatabaseProbe::new(move || probe_up.load(Ordering::SeqCst)),
        };
        Setup { auth, up, member }
    }

    fn watch(setup: &Setup, token: &str, ends_with: EndsWith) -> (WatchGuard, Arc<AtomicUsize>) {
        let identity = setup.auth.current_identity(token, Surface::App).unwrap();
        let ends = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&ends);
        let guard = setup
            .auth
            .watch(Some(token), Surface::App, &identity, ends_with, move || {
                count.fetch_add(1, Ordering::SeqCst);
            })
            .expect("a session can end");
        (guard, ends)
    }

    #[test]
    fn a_database_outage_ends_no_connection_but_a_sign_out_during_it_does() {
        let setup = setup();
        let token = setup.auth.sessions.create("alice".into()).token;
        let (_guard, ends) = watch(&setup, &token, EndsWith::Identity);

        setup.up.store(false, Ordering::SeqCst);
        setup.auth.watched.revalidate(None, &setup.auth);
        assert_eq!(ends.load(Ordering::SeqCst), 0);

        setup.auth.sessions.revoke(&token);
        setup.auth.watched.revalidate(None, &setup.auth);
        assert_eq!(ends.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_lost_role_ends_a_connection_but_not_the_output_of_a_running_call() {
        let setup = setup();
        let token = setup.auth.sessions.create("alice".into()).token;
        let (_socket, socket_ends) = watch(&setup, &token, EndsWith::Identity);
        let (_stream, stream_ends) = watch(&setup, &token, EndsWith::User);

        setup.member.store(false, Ordering::SeqCst);
        setup.auth.watched.revalidate(None, &setup.auth);
        assert_eq!(socket_ends.load(Ordering::SeqCst), 1);
        assert_eq!(stream_ends.load(Ordering::SeqCst), 0);

        setup.auth.sessions.revoke(&token);
        setup.auth.watched.revalidate(None, &setup.auth);
        assert_eq!(stream_ends.load(Ordering::SeqCst), 1);
    }
}
