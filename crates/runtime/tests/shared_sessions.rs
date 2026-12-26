//! Two servers that share one session database: each `SessionStore` here
//! stands for one of them. The rows decide which sessions exist, so what one
//! server does must hold on the other. Runs on SQLite, and on Postgres when
//! `PYLON_TEST_PG_URL` is set.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use pylon_auth::{
    HostBinding, Session, SessionBackend, SessionEnd, SessionStore, SessionUse, TenantHost,
};
use pylon_runtime::session_backend::{PostgresSessionBackend, SqliteSessionBackend};
use pylon_storage::pg_datastore::PgPool;

type OpenBackend = Box<dyn Fn() -> Box<dyn SessionBackend>>;

/// Run `check` with a function that starts another server on one database.
fn on_each_database(name: &str, check: impl Fn(&dyn Fn() -> SessionStore, &str)) {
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
        check(&|| SessionStore::with_backend(open()), &user);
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
        let attached = |id: &str| [HostBinding::new(&host, Some(id.into()))];
        assert_eq!(a.end_detached(&attached("1"), later), Ok(0));
        assert_eq!(b.end_detached(&attached("2"), later), Ok(3));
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
        assert_eq!(b.end_detached(&[], later), Ok(0));
        let named = HostBinding::new(&new_host, Some("7".into()));
        assert_eq!(b.end_detached(std::slice::from_ref(&named), later), Ok(0));
        for store in [&b, &server()] {
            let stored = store.get_current(&early.token).unwrap();
            assert_eq!(stored.bound_host, Some(named.clone()));
        }
        assert_eq!(b.end_detached(&[], later), Ok(1));
        assert!(server().get(&early.token).is_none());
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
        for _ in 0..50 {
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
