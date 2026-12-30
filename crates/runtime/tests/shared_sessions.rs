//! Two servers that share one session database: each `SessionStore` here
//! stands for one of them. The rows decide which sessions exist, so what one
//! server does must hold on the other. Runs on SQLite, and on Postgres when
//! `PYLON_TEST_PG_URL` is set.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pylon_auth::{
    AttachedHosts, HostBinding, Session, SessionBackend, SessionEnd, SessionStore, SessionUse,
    TenantHost,
};
use pylon_runtime::session_backend::{PostgresSessionBackend, SqliteSessionBackend};
use pylon_storage::pg_datastore::PgPool;

type OpenBackend = Box<dyn Fn() -> Box<dyn SessionBackend>>;

/// Run `check` with a function that starts another server on one database.
fn on_each_database(name: &str, check: impl Fn(&dyn Fn() -> SessionStore, &str)) {
    on_each_backend(name, |open, user| {
        check(&|| SessionStore::with_backend(open()), user)
    });
}

/// Run `check` with a function that opens another connection to one database.
fn on_each_backend(name: &str, check: impl Fn(&OpenBackend, &str)) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.db");
    let path = path.to_str().unwrap().to_string();
    let mut databases: Vec<OpenBackend> = vec![Box::new(move || {
        Box::new(SqliteSessionBackend::open(&path).unwrap())
    })];
    if let Ok(url) = std::env::var("PYLON_TEST_PG_URL") {
        let pool = PgPool::connect(&url, 4, std::time::Duration::from_secs(10)).unwrap();
        databases.push(Box::new(move || {
            Box::new(PostgresSessionBackend::with_pool(Arc::clone(&pool)).unwrap())
        }));
    }
    let user = format!("{name}-{:x}", rand::random::<u64>());
    for open in &databases {
        check(open, &user);
    }
}

fn forget(server: &SessionStore, user: &str) {
    server.forget_users(&[user.to_string()]);
}

#[test]
fn a_session_works_on_a_server_that_started_before_the_sign_in() {
    on_each_database("create", |server, user| {
        let (a, b) = (server(), server());
        let session = a.create(user.into());
        assert_eq!(b.get(&session.token), Some(session.clone()));
        assert_eq!(b.get_by_id(user, &session.id), Some(session));
        assert_eq!(b.list_for_user(user).len(), 1);
    });
}

#[test]
fn a_revoked_session_ends_on_every_server() {
    on_each_database("revoke", |server, user| {
        let a = server();
        let one = a.create(user.into());
        let two = a.create(user.into());
        // B has both in memory from its start.
        let b = server();
        assert!(b.get(&one.token).is_some());
        assert_eq!(a.try_revoke(&one.token), Ok(true));
        assert_eq!(a.try_revoke_all_for_user(user), Ok(1));
        forget(&b, user);
        for session in [&one, &two] {
            assert_eq!(b.get(&session.token), None);
            assert_eq!(b.get_by_id(user, &session.id), None);
        }
        assert!(b.list_for_user(user).is_empty());
    });
}

#[test]
fn a_session_made_for_a_user_ends_with_its_issuer_on_every_server() {
    on_each_database("issued", |server, user| {
        let (a, b) = (server(), server());
        let issuer = format!("op_{user}");
        let own = a.create(user.into());
        let made = a.create_issued(None, user.into(), issuer.clone());
        let refreshed = b.refresh(&made.token).unwrap().unwrap();
        let second = a.create_from(&refreshed.token).unwrap();
        assert_eq!(server().get(&second.token), Some(second.clone()));
        assert_eq!(second.issuer, Some(issuer.clone()));

        assert_eq!(b.try_revoke_issued_by(&issuer), Ok(2));
        forget(&a, user);
        for ended in [&made, &refreshed, &second] {
            assert_eq!(a.get(&ended.token), None);
        }
        assert!(a.get(&own.token).is_some());
    });
}

/// The cluster message can be lost. The recheck interval is the bound then.
#[test]
fn a_revocation_nobody_announced_is_found_within_seconds() {
    on_each_database("quiet", |server, user| {
        let (a, b) = (server(), server());
        let session = a.create(user.into());
        assert!(b.get(&session.token).is_some());
        let ended = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&ended);
        b.on_session_end(Arc::new(move |_: &[String], how| {
            assert_eq!(how, SessionEnd::Observed);
            seen.fetch_add(1, Ordering::SeqCst);
        }));
        a.revoke(&session.token);
        std::thread::sleep(std::time::Duration::from_secs(6));
        assert_eq!(b.get(&session.token), None);
        assert_eq!(ended.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn a_sign_out_works_on_a_server_that_never_saw_the_session() {
    on_each_database("signout", |server, user| {
        let (a, b) = (server(), server());
        let session = a.create(user.into());
        assert_eq!(b.try_revoke(&session.token), Ok(true));
        assert_eq!(b.try_revoke(&session.token), Ok(false));
        forget(&a, user);
        assert_eq!(a.get(&session.token), None);
        assert!(server().get(&session.token).is_none());

        let session = a.create(user.into());
        assert_eq!(b.try_revoke_all_for_user(user), Ok(1));
        forget(&a, user);
        assert_eq!(a.get(&session.token), None);
    });
}

#[test]
fn a_change_does_not_bring_a_revoked_session_back() {
    on_each_database("change", |server, user| {
        let a = server();
        let session = a.create(user.into());
        let b = server();
        a.revoke(&session.token);
        // B still has it in memory.
        assert_eq!(
            b.try_set_tenant(&session.token, Some("org".into())),
            Ok(false)
        );
        assert!(!b.set_device(&session.token, "x".into()));
        assert_eq!(b.refresh(&session.token), Ok(None));
        assert_eq!(b.create_from(&session.token), None);
        assert!(server().list_for_user(user).is_empty());
    });
}

#[test]
fn an_org_selected_on_one_server_counts_on_the_other() {
    on_each_database("tenant", |server, user| {
        let a = server();
        let session = a.create(user.into());
        let b = server();
        assert!(a.set_tenant(&session.token, Some("org".into())));
        forget(&b, user);
        let tenant = |s: &SessionStore| s.get(&session.token).unwrap().tenant_id;
        assert_eq!(tenant(&b).as_deref(), Some("org"));
        // A later change on B keeps it.
        assert!(b.set_device(&session.token, "phone".into()));
        forget(&a, user);
        assert_eq!(tenant(&a).as_deref(), Some("org"));
    });
}

/// The host of a session is stored: every server applies it, a refresh and a
/// second session keep it, and a detach ends them on every server.
#[test]
fn a_session_of_a_tenant_host_is_bound_on_every_server() {
    on_each_database("host", |server, user| {
        let host = format!("{user}.test");
        let watching = || {
            let (store, host) = (server(), host.clone());
            store.set_tenant_host_lookup(Arc::new(move |h: &str| {
                (h == host).then(|| TenantHost {
                    binding: HostBinding::new(h, Some("1".into())),
                    listed: true,
                })
            }));
            store
        };
        let (a, b) = (watching(), watching());
        let here = SessionUse::Token { host: Some(&host) };
        let cookie = SessionUse::Cookie { host: Some(&host) };
        let elsewhere = SessionUse::Token {
            host: Some("app.test"),
        };
        let own = a.create_on(Some("app.test"), user.into(), None);
        let first = a.create_on(Some(&host), user.into(), None);
        assert_eq!(b.refresh_on(&first.token, Some("app.test")), Ok(None));
        let bound = b.refresh_on(&first.token, Some(&host)).unwrap().unwrap();
        let second = b.create_from(&bound.token).unwrap();
        // From before the host was recorded: the cookie names the host.
        let older = a.create(user.into());
        assert!(b.get_for(&older.token, elsewhere).is_some());
        assert!(b.get_for(&older.token, cookie).is_some());
        forget(&a, user);
        let restarted = watching();
        for session in [&bound, &second, &older] {
            for store in [&a, &b, &restarted] {
                assert!(store.get_for(&session.token, here).is_some());
                assert!(store.get_for(&session.token, elsewhere).is_none());
            }
        }

        // Still attached: nothing ends.
        let later = own.created_at + 3600;
        let none = AttachedHosts::default();
        let list = |host: &str, id: &str| {
            AttachedHosts::from_iter([HostBinding::new(host, Some(id.into()))])
        };
        assert_eq!(a.end_detached(&list(&host, "1"), later), Ok(0));
        assert_eq!(b.end_detached(&list(&host, "2"), later), Ok(3));
        forget(&a, user);
        for store in [&a, &b, &restarted, &watching()] {
            assert!(store.get(&own.token).is_some());
        }
        for session in [&bound, &second, &older] {
            assert!(a.get(&session.token).is_none());
            assert!(b.get(&session.token).is_none());
        }

        // A host that no list has named yet: its sessions stay, and get the
        // attachment when a list names one.
        let new_host = format!("{user}.new");
        let known = new_host.clone();
        a.set_tenant_host_lookup(Arc::new(move |h: &str| {
            (h == known).then(|| TenantHost {
                binding: HostBinding::unlisted(h),
                listed: false,
            })
        }));
        let early = a.create_on(Some(&new_host), user.into(), None);
        assert!(b.get_for(&early.token, elsewhere).is_none());
        assert_eq!(b.end_detached(&none, later), Ok(0));
        let named = HostBinding::new(&new_host, Some("7".into()));
        assert_eq!(b.end_detached(&list(&new_host, "7"), later), Ok(0));
        for store in [&b, &server()] {
            let stored = store.get_current(&early.token).unwrap();
            assert_eq!(stored.bound_host, Some(named.clone()));
        }
        assert_eq!(b.end_detached(&none, later), Ok(1));
        assert!(server().get(&early.token).is_none());

        // Many hosts: each session follows its own one.
        let on = |i: usize, id: &str| HostBinding::new(&format!("{i}.{user}"), Some(id.into()));
        let many = server();
        many.set_tenant_host_lookup(Arc::new({
            let suffix = format!(".{user}");
            move |h: &str| {
                h.ends_with(&suffix).then(|| TenantHost {
                    binding: HostBinding::new(h, Some("1".into())),
                    listed: true,
                })
            }
        }));
        let sessions: Vec<Session> = (0..40)
            .map(|i| many.create_on(Some(&on(i, "1").host), user.into(), None))
            .collect();
        // Every fourth host is detached, and every fourth attached again.
        let hosts = (0..2000).filter(|i| i % 4 != 0);
        let now = hosts.map(|i| on(i, if i % 4 == 1 { "2" } else { "1" }));
        assert_eq!(many.end_detached(&now.collect(), later), Ok(20));
        for store in [&many, &server()] {
            for (i, session) in sessions.iter().enumerate() {
                assert_eq!(store.get(&session.token).is_some(), i % 4 > 1, "host {i}");
            }
        }
        assert_eq!(many.end_detached(&none, later), Ok(20));
    });
}

/// Opens a server whose tenant hosts are `hosts`.
fn on_hosts(store: SessionStore, hosts: &[String]) -> SessionStore {
    let hosts = hosts.to_vec();
    store.set_tenant_host_lookup(Arc::new(move |h: &str| {
        hosts.iter().any(|t| t == h).then(|| TenantHost {
            binding: HostBinding::unlisted(h),
            listed: true,
        })
    }));
    store
}

/// One server has a session in memory without a host while another one binds
/// it. The first server applies the stored host: a refresh elsewhere changes
/// nothing, and the token keeps working on its host.
#[test]
fn a_binding_made_on_another_server_counts_for_a_refresh() {
    on_each_database("bound-elsewhere", |server, user| {
        let hosts = [format!("{user}.one"), format!("{user}.two")];
        let (a, b) = (on_hosts(server(), &hosts), on_hosts(server(), &hosts));
        let [one, two] = &hosts;
        let cookie = SessionUse::Cookie { host: Some(one) };
        let token = |host| SessionUse::Token { host: Some(host) };

        let session = a.create(user.into());
        // B has it in memory without a host.
        assert_eq!(b.get(&session.token).unwrap().bound_host, None);
        assert!(a.get_for(&session.token, cookie).is_some());
        for elsewhere in [Some(two.as_str()), Some("app.test"), None] {
            assert_eq!(b.refresh_on(&session.token, elsewhere), Ok(None));
        }
        assert_eq!(b.get_current_for(&session.token, token(two)), None);
        let second = b.create_from(&session.token).unwrap();
        assert!(b.get_for(&second.token, token(one)).is_some());
        assert!(b.get_for(&second.token, token(two)).is_none());
        // The token still works on its own host, on both servers.
        assert!(a.get_for(&session.token, token(one)).is_some());
        let refreshed = b.refresh_on(&session.token, Some(one)).unwrap().unwrap();
        for store in [&a, &server()] {
            let stored = store.get_current(&refreshed.token).unwrap();
            assert_eq!(stored.bound_host.unwrap().host, *one);
        }
        assert!(a.get_current(&session.token).is_none());
    });
}

/// The rotation itself checks the host: a bind that lands between the read
/// and the write leaves the row as it is.
#[test]
fn a_rotation_checks_the_stored_host() {
    on_each_backend("rotate", |open, user| {
        let backend = open();
        let one = HostBinding::unlisted("one.rotate.test");
        let two = HostBinding::unlisted("two.rotate.test");
        let old = Session::new(user.into());
        backend.insert(&old).unwrap();
        // Read without a host, then bound by another server.
        assert_eq!(backend.bind_host(&old.token, &one), Ok(true));
        let on = |host: &HostBinding| Session {
            bound_host: Some(host.clone()),
            ..Session::new(user.into())
        };
        let new = on(&two);
        for read in [None, Some("two.rotate.test")] {
            assert_eq!(backend.rotate(&old.token, read, &new), Ok(false));
        }
        assert_eq!(backend.load(&new.token), Ok(None));
        let stored = backend.load(&old.token).unwrap().unwrap();
        assert_eq!(stored.bound_host, Some(one.clone()));
        // With the stored host, the row moves and keeps its host.
        let read = Some("one.rotate.test");
        assert_eq!(backend.rotate(&old.token, read, &new), Ok(true));
        let stored = backend.load(&new.token).unwrap().unwrap();
        assert_eq!(stored.bound_host, Some(one));
        backend.remove(&new.token).unwrap();

        // A row without a host gets the one of the new session.
        let old = Session::new(user.into());
        backend.insert(&old).unwrap();
        let new = on(&two);
        assert_eq!(backend.rotate(&old.token, None, &new), Ok(true));
        let stored = backend.load(&new.token).unwrap().unwrap();
        assert_eq!(stored.bound_host, Some(two));
    });
}

/// A backend on which another server binds a session at the worst time: just
/// before the next insert or rotation.
struct BindsFirst {
    inner: Box<dyn SessionBackend>,
    next: Arc<Mutex<Option<(String, HostBinding)>>>,
}

impl BindsFirst {
    fn other_server(&self) {
        if let Some((token, host)) = self.next.lock().unwrap().take() {
            assert_eq!(self.inner.bind_host(&token, &host), Ok(true));
        }
    }
}

impl SessionBackend for BindsFirst {
    fn load_all(&self) -> Result<Vec<Session>, String> {
        self.inner.load_all()
    }
    fn load(&self, token: &str) -> Result<Option<Session>, String> {
        self.inner.load(token)
    }
    fn load_for_user(&self, user_id: &str) -> Result<Vec<Session>, String> {
        self.inner.load_for_user(user_id)
    }
    fn insert(&self, session: &Session) -> Result<(), String> {
        self.other_server();
        self.inner.insert(session)
    }
    fn update(&self, token: &str, change: &pylon_auth::SessionChange) -> Result<bool, String> {
        self.inner.update(token, change)
    }
    fn bind_host(&self, token: &str, binding: &HostBinding) -> Result<bool, String> {
        self.inner.bind_host(token, binding)
    }
    fn apply_attached(
        &self,
        attached: &AttachedHosts,
        created_before: u64,
    ) -> Result<Vec<(String, String)>, String> {
        self.inner.apply_attached(attached, created_before)
    }
    fn rotate(
        &self,
        old_token: &str,
        old_host: Option<&str>,
        new: &Session,
    ) -> Result<bool, String> {
        self.other_server();
        self.inner.rotate(old_token, old_host, new)
    }
    fn remove(&self, token: &str) -> Result<bool, String> {
        self.inner.remove(token)
    }
    fn remove_by_id(&self, user_id: &str, id: &str) -> Result<Option<String>, String> {
        self.inner.remove_by_id(user_id, id)
    }
    fn remove_for_user(&self, user_id: &str) -> Result<usize, String> {
        self.inner.remove_for_user(user_id)
    }
}

/// Another server binds the session after this one read it: a refresh and a
/// second session still follow the stored host.
#[test]
fn a_bind_during_a_refresh_or_a_second_session_counts() {
    on_each_backend("bind-first", |open, user| {
        let next = Arc::new(Mutex::new(None));
        let hosts = [format!("{user}.one"), format!("{user}.two")];
        let [one, two] = &hosts;
        let server = || {
            let backend = BindsFirst {
                inner: open(),
                next: Arc::clone(&next),
            };
            on_hosts(SessionStore::with_backend(Box::new(backend)), &hosts)
        };
        let store = server();
        let on = |host| SessionUse::Token { host: Some(host) };
        let bind_next = |session: &Session| {
            let bind = (session.token.clone(), HostBinding::unlisted(one));
            *next.lock().unwrap() = Some(bind);
        };

        // On another host: refused, and the token still works on its own.
        for elsewhere in [two.as_str(), "app.test"] {
            let session = store.create(user.into());
            bind_next(&session);
            assert_eq!(store.refresh_on(&session.token, Some(elsewhere)), Ok(None));
            for s in [&store, &server()] {
                assert!(s.get_for(&session.token, on(one)).is_some());
                assert!(s.get_for(&session.token, on(two)).is_none());
            }
        }
        // On the same host: the refresh works.
        let session = store.create(user.into());
        bind_next(&session);
        let new = store
            .refresh_on(&session.token, Some(one))
            .unwrap()
            .unwrap();
        assert_eq!(new.bound_host.unwrap().host, *one);
        assert!(server().get(&session.token).is_none());

        let session = store.create(user.into());
        bind_next(&session);
        let second = store.create_from(&session.token).unwrap();
        assert_eq!(second.bound_host.as_ref().unwrap().host, *one);
        for s in [&store, &server()] {
            assert!(s.get_for(&second.token, on(one)).is_some());
            assert!(s.get_for(&second.token, on("app.test")).is_none());
        }
    });
}

/// Refreshes and cookies race on two servers. Whoever wins, the session has
/// one host, and nobody gets a token for another one.
#[test]
fn racing_binds_and_refreshes_agree_on_one_host() {
    on_each_database("bind-race", |server, user| {
        let hosts = [format!("{user}.one"), format!("{user}.two")];
        let servers = [on_hosts(server(), &hosts), on_hosts(server(), &hosts)];
        for _ in 0..20 {
            let session = servers[0].create(user.into());
            assert!(servers[1].get(&session.token).is_some());
            let refreshed: Vec<Option<Session>> = std::thread::scope(|scope| {
                let running: Vec<_> = (0..2)
                    .map(|i| {
                        let (server, host, token) = (&servers[i], &hosts[i], &session.token);
                        scope.spawn(move || {
                            let used = SessionUse::Cookie { host: Some(host) };
                            let _ = server.get_for(token, used);
                            server.refresh_on(token, Some(host)).unwrap()
                        })
                    })
                    .collect();
                running.into_iter().map(|r| r.join().unwrap()).collect()
            });
            let won: Vec<(usize, &Session)> = refreshed
                .iter()
                .enumerate()
                .filter_map(|(i, s)| s.as_ref().map(|s| (i, s)))
                .collect();
            assert_eq!(won.len(), 1, "one refresh gets the session");
            let (i, new) = won[0];
            let stored = server().get(&new.token).unwrap();
            assert_eq!(stored.bound_host.unwrap().host, hosts[i]);
            assert!(server().get(&session.token).is_none());
        }
    });
}

#[test]
fn only_one_of_many_refreshes_gets_a_session() {
    on_each_database("refresh", |server, user| {
        let servers = [server(), server()];
        let session = servers[0].create(user.into());
        let refreshed: Vec<Session> = std::thread::scope(|scope| {
            let running: Vec<_> = (0..8)
                .map(|n| {
                    let (server, token) = (&servers[n % 2], &session.token);
                    scope.spawn(move || server.refresh(token).unwrap())
                })
                .collect();
            running
                .into_iter()
                .filter_map(|t| t.join().unwrap())
                .collect()
        });
        assert_eq!(refreshed.len(), 1);
        assert_eq!(refreshed[0].id, session.id);
        assert_eq!(server().list_for_user(user), refreshed);
    });
}

/// A sign-out everywhere that overlaps the creation of a session leaves
/// nothing behind.
#[test]
fn a_session_made_from_another_ends_with_it() {
    on_each_database("parent", |server, user| {
        let servers = [server(), server()];
        for _ in 0..500 {
            let parent = servers[0].create(user.into());
            std::thread::scope(|scope| {
                scope.spawn(|| servers[0].create_from(&parent.token));
                scope.spawn(|| servers[1].try_revoke_all_for_user(user).unwrap());
            });
            // The revocation can also win or lose the race outright.
            let left = server().list_for_user(user);
            assert!(left.is_empty(), "{left:?}");
        }
    });
}

#[test]
fn a_guest_and_an_id_survive_a_restart() {
    on_each_database("guest", |server, _| {
        let guest = server().create_guest();
        let found = server().get(&guest.token);
        assert_eq!(found.as_ref(), Some(&guest));
        assert!(found.unwrap().to_auth_context().is_guest);
        server().revoke(&guest.token);
    });
}
