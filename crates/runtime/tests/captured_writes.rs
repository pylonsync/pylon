//! Writes made on the runtime itself (auth routes, the org store, admin
//! promotion) after `Runtime::capture_changes`: each commits with its
//! change-log rows and is numbered, published and broadcast once.

use std::sync::{Arc, Mutex};

use pylon_http::DataStore;
use pylon_kernel::AppManifest;
use pylon_runtime::Runtime;
use pylon_sync::{ChangeEvent, ChangeKind, ChangeLog, SyncCursor};
use serde_json::json;

#[derive(Default)]
struct Recorder(Mutex<Vec<ChangeEvent>>);

impl pylon_router::ChangeNotifier for Recorder {
    fn notify(&self, event: &ChangeEvent) {
        self.0.lock().unwrap().push(event.clone());
    }
    fn notify_presence(&self, _json: &str) {}
}

impl Recorder {
    fn take(&self) -> Vec<ChangeEvent> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

fn manifest() -> AppManifest {
    serde_json::from_value(json!({
        "manifest_version": 1,
        "name": "captured_writes",
        "version": "1",
        "entities": [
            {
                "name": "Doc",
                "fields": [{ "name": "title", "type": "string", "optional": false, "unique": false }],
                "indexes": [],
                "crdt": false
            },
            {
                "name": "Member",
                "fields": [{ "name": "role", "type": "string", "optional": false, "unique": false }],
                "indexes": [],
                "crdt": false,
                "sync": false
            },
            {
                "name": "Note",
                "fields": [{ "name": "title", "type": "string", "optional": false, "unique": false }],
                "indexes": []
            },
            {
                "name": "Bare",
                "fields": [{ "name": "note", "type": "string", "optional": true, "unique": false }],
                "indexes": [],
                "crdt": false
            },
            {
                "name": "Org",
                "fields": [
                    { "name": "name", "type": "string", "optional": false, "unique": false },
                    { "name": "createdBy", "type": "string", "optional": false, "unique": false },
                    { "name": "createdAt", "type": "string", "optional": false, "unique": false }
                ],
                "indexes": [],
                "crdt": false
            },
            {
                "name": "OrgMember",
                "fields": [
                    { "name": "orgId", "type": "string", "optional": false, "unique": false },
                    { "name": "userId", "type": "string", "optional": false, "unique": false },
                    { "name": "role", "type": "string", "optional": false, "unique": false },
                    { "name": "joinedAt", "type": "datetime", "optional": false, "unique": false }
                ],
                "indexes": [],
                "crdt": false
            },
            {
                "name": "SeatMember",
                "fields": [
                    { "name": "orgId", "type": "string", "optional": false, "unique": false },
                    { "name": "userId", "type": "string", "optional": false, "unique": false },
                    { "name": "role", "type": "string", "optional": false, "unique": false },
                    { "name": "joinedAt", "type": "datetime", "optional": false, "unique": false },
                    { "name": "seat", "type": "string", "optional": false, "unique": false }
                ],
                "indexes": [],
                "crdt": false
            },
            {
                "name": "OrgInvite",
                "fields": [
                    { "name": "orgId", "type": "string", "optional": false, "unique": false },
                    { "name": "email", "type": "string", "optional": false, "unique": false },
                    { "name": "role", "type": "string", "optional": false, "unique": false },
                    { "name": "invitedBy", "type": "string", "optional": false, "unique": false },
                    { "name": "tokenHash", "type": "string", "optional": false, "unique": false },
                    { "name": "tokenPrefix", "type": "string", "optional": false, "unique": false },
                    { "name": "createdAt", "type": "string", "optional": false, "unique": false },
                    { "name": "expiresAt", "type": "datetime", "optional": false, "unique": false },
                    { "name": "acceptedAt", "type": "datetime", "optional": true, "unique": false },
                    { "name": "acceptedByUserId", "type": "string", "optional": true, "unique": false }
                ],
                "indexes": [],
                "crdt": false
            },
            {
                "name": "_Draft",
                "fields": [{ "name": "title", "type": "string", "optional": false, "unique": false }],
                "indexes": []
            },
            {
                "name": "_Scratch",
                "fields": [{ "name": "note", "type": "string", "optional": false, "unique": false }],
                "indexes": [],
                "crdt": false
            }
        ],
        "routes": [],
        "queries": [],
        "actions": [],
        "policies": []
    }))
    .expect("manifest")
}

struct Server {
    rt: Arc<Runtime>,
    log: Arc<ChangeLog>,
    notifier: Arc<Recorder>,
    /// Kept alive here, as the server context keeps its notifier.
    _held: Arc<dyn pylon_router::ChangeNotifier>,
    start: u64,
    /// Events in the in-memory ring after the last check; `pull` can fall
    /// back to the durable log, so the ring is counted on its own.
    ring: std::cell::Cell<usize>,
}

impl Server {
    fn start(rt: Arc<Runtime>, postgres: bool) -> Self {
        let head = rt.bootstrap_change_log().unwrap();
        let store: Arc<dyn pylon_sync::ChangeLogStore> = if postgres {
            Arc::new(pylon_runtime::change_log_store::PgChangeLogStore::new(
                Arc::clone(&rt),
            ))
        } else {
            Arc::new(pylon_runtime::change_log_store::SqliteChangeLogStore::new(
                Arc::clone(&rt),
            ))
        };
        let log = Arc::new(
            ChangeLog::new()
                .with_initial_seq(head.seq)
                .with_gap_floor(head.gap_floor)
                .with_store(store),
        );
        let notifier = Arc::new(Recorder::default());
        let held: Arc<dyn pylon_router::ChangeNotifier> = notifier.clone();
        rt.capture_changes(&log, &held);
        let ring = std::cell::Cell::new(log.len());
        Self {
            rt,
            log,
            notifier,
            _held: held,
            start: head.seq,
            ring,
        }
    }

    /// The durable rows logged after `since`.
    fn logged(&self, since: u64, postgres: bool) -> Vec<ChangeEvent> {
        if postgres {
            self.rt.pg_change_log_pull_range(since, 100).unwrap()
        } else {
            self.rt.sqlite_change_log_pull_range(since, 100).unwrap()
        }
    }

    /// Checks that the writes since `since` produced exactly `kinds`, each
    /// once in the durable log, in the ring and in the notifications.
    /// Returns the new high-water mark.
    fn expect(&self, since: u64, postgres: bool, kinds: &[(&str, ChangeKind)]) -> u64 {
        let logged = self.logged(since, postgres);
        let summary = |events: &[ChangeEvent]| -> Vec<(String, ChangeKind)> {
            events
                .iter()
                .map(|e| (e.entity.clone(), e.kind.clone()))
                .collect()
        };
        let want: Vec<(String, ChangeKind)> = kinds
            .iter()
            .map(|(entity, kind)| (entity.to_string(), kind.clone()))
            .collect();
        assert_eq!(summary(&logged), want, "durable rows");
        let seqs: Vec<u64> = logged.iter().map(|e| e.seq).collect();

        let notified = self.notifier.take();
        assert_eq!(summary(&notified), want, "notifications");
        assert_eq!(
            notified.iter().map(|e| e.seq).collect::<Vec<_>>(),
            seqs,
            "notified numbers"
        );

        assert_eq!(self.log.len(), self.ring.get() + seqs.len(), "ring length");
        let page = self.log.pull(&SyncCursor { last_seq: since }, 100).unwrap();
        assert_eq!(
            page.changes.iter().map(|e| e.seq).collect::<Vec<_>>(),
            seqs,
            "pulled"
        );
        // The pull can refill the ring from the durable log.
        self.ring.set(self.log.len());
        assert_eq!(self.log.current_seq(), *seqs.last().unwrap_or(&since));
        *seqs.last().unwrap_or(&since)
    }
}

/// Returns the last change number.
fn run(server: &Server, postgres: bool) -> u64 {
    let rt = &server.rt;
    let mut at = server.start;

    // Inherent and DataStore writes.
    let doc = rt.insert("Doc", &json!({ "title": "a" })).unwrap();
    at = server.expect(at, postgres, &[("Doc", ChangeKind::Insert)]);
    assert!(DataStore::update(rt.as_ref(), "Doc", &doc, &json!({ "title": "b" })).unwrap());
    at = server.expect(at, postgres, &[("Doc", ChangeKind::Update)]);

    // A conditional update that does not match writes and logs nothing.
    let stale = json!({ "title": "a" });
    assert!(!rt
        .update_if_matches("Doc", &doc, &stale, &json!({ "title": "c" }))
        .unwrap());
    at = server.expect(at, postgres, &[]);
    assert_eq!(rt.get_by_id("Doc", &doc).unwrap().unwrap()["title"], "b");
    let current = json!({ "title": "b" });
    assert!(rt
        .update_if_matches("Doc", &doc, &current, &json!({ "title": "c" }))
        .unwrap());
    at = server.expect(at, postgres, &[("Doc", ChangeKind::Update)]);

    // An entity that does not replicate to clients is still logged:
    // access rules can depend on it.
    let member = rt.insert("Member", &json!({ "role": "admin" })).unwrap();
    assert!(rt.delete("Member", &member).unwrap());
    at = server.expect(
        at,
        postgres,
        &[
            ("Member", ChangeKind::Insert),
            ("Member", ChangeKind::Delete),
        ],
    );

    // A write to a missing row logs nothing, on a CRDT entity too.
    assert!(!rt
        .update("Doc", "missing", &json!({ "title": "x" }))
        .unwrap());
    assert!(!rt
        .update("Note", "missing", &json!({ "title": "x" }))
        .unwrap());
    at = server.expect(at, postgres, &[]);

    // An internal entity's writes commit with the transaction but are
    // not logged or delivered.
    let (committed, _) = DataStore::transact(
        rt.as_ref(),
        &[
            json!({ "op": "insert", "entity": "_Scratch", "data": { "note": "internal" } }),
            json!({ "op": "insert", "entity": "Doc", "data": { "title": "public" } }),
        ],
    )
    .unwrap();
    assert!(committed);
    at = server.expect(at, postgres, &[("Doc", ChangeKind::Insert)]);
    assert_eq!(rt.list("_Scratch").unwrap().len(), 1);

    // An insert without data inserts an empty row (defaults apply).
    let (committed, _) =
        DataStore::transact(rt.as_ref(), &[json!({ "op": "insert", "entity": "Bare" })]).unwrap();
    assert!(committed);
    at = server.expect(at, postgres, &[("Bare", ChangeKind::Insert)]);

    // A CRDT merge of an internal entity takes no change number.
    let draft = rt.insert("_Draft", &json!({ "title": "d" })).unwrap();
    let update = rt.crdt_snapshot("_Draft", &draft).unwrap().unwrap();
    DataStore::crdt_apply_update(rt.as_ref(), "_Draft", &draft, &update, &|_| Ok(())).unwrap();
    at = server.expect(at, postgres, &[]);

    // transact: one transaction, one event per row.
    let (committed, _) = DataStore::transact(
        rt.as_ref(),
        &[
            json!({ "op": "insert", "entity": "Doc", "data": { "title": "t1" } }),
            json!({ "op": "update", "entity": "Doc", "id": doc, "data": { "title": "t2" } }),
        ],
    )
    .unwrap();
    assert!(committed);
    at = server.expect(
        at,
        postgres,
        &[("Doc", ChangeKind::Insert), ("Doc", ChangeKind::Update)],
    );

    // A write through a transaction store is logged by whoever opened
    // the transaction, and only once.
    let (_, events) = pylon_router::write_logged(rt.as_ref(), &server.log, |tx| {
        tx.insert("Doc", &json!({ "title": "in a transaction" }))
    })
    .unwrap();
    assert_eq!(events.len(), 1);
    let logged = server.logged(at, postgres);
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(server.log.len(), server.ring.get() + 1, "ring length");
    assert!(server.notifier.take().is_empty());
    server.ring.set(server.log.len());
    logged[0].seq
}

#[test]
fn sqlite_runtime_writes_are_logged_and_broadcast_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("captured.db");
    let rt = Arc::new(Runtime::open(path.to_str().unwrap(), manifest()).unwrap());
    let server = Server::start(rt, false);
    let at = run(&server, false);
    orgs(&server, false, at);
}

#[test]
fn postgres_runtime_writes_are_logged_and_broadcast_once() {
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        return;
    };
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    for table in [
        "Doc",
        "Member",
        "Note",
        "Bare",
        "Org",
        "OrgMember",
        "SeatMember",
        "OrgInvite",
        "_Draft",
        "_Scratch",
    ] {
        adapter
            .exec_raw(&format!("DROP TABLE IF EXISTS \"{table}\" CASCADE"))
            .unwrap();
    }
    let plan = adapter.plan_from_live(&manifest()).unwrap();
    adapter.apply_plan(&plan).unwrap();
    let rt = Arc::new(Runtime::open_postgres(&url, manifest()).unwrap());
    let server = Server::start(rt, true);
    let at = run(&server, true);
    orgs(&server, true, at);
}

fn org_store(rt: &Arc<Runtime>, member_entity: &str) -> pylon_auth::org::OrgStore {
    pylon_auth::org::OrgStore::new(
        Arc::clone(rt) as Arc<dyn DataStore>,
        pylon_kernel::ManifestAuthOrgConfig {
            member_entity: member_entity.into(),
            ..Default::default()
        },
    )
}

/// An org and its owner, and an accepted invite and its membership, each
/// commit together: both rows or neither, logged and broadcast once.
fn orgs(server: &Server, postgres: bool, mut at: u64) {
    use pylon_auth::org::{AcceptError, OrgRole};
    let rt = &server.rt;
    let orgs = org_store(rt, "OrgMember");
    let org = orgs.create("Acme", "u-alice").unwrap();
    at = server.expect(
        at,
        postgres,
        &[
            ("Org", ChangeKind::Insert),
            ("OrgMember", ChangeKind::Insert),
        ],
    );
    let invited = orgs
        .create_invite(&org.id, "bob@example.com", OrgRole::Member, "u-alice")
        .unwrap();
    at = server.expect(at, postgres, &[("OrgInvite", ChangeKind::Insert)]);
    orgs.accept_invite_by_id(&invited.invite.id, "u-bob", "bob@example.com")
        .unwrap();
    at = server.expect(
        at,
        postgres,
        &[
            ("OrgInvite", ChangeKind::Update),
            ("OrgMember", ChangeKind::Insert),
        ],
    );
    let again = orgs.accept_invite_by_id(&invited.invite.id, "u-bob", "bob@example.com");
    assert!(
        matches!(again, Err(AcceptError::AlreadyAccepted)),
        "{again:?}"
    );
    at = server.expect(at, postgres, &[]);

    // SeatMember requires a field the org store does not write, so each
    // membership insert fails.
    let seats = org_store(rt, "SeatMember");
    assert!(seats.create("Broken", "u-alice").is_none());
    assert_eq!(rt.list("Org").unwrap().len(), 1, "the org rolled back");
    at = server.expect(at, postgres, &[]);
    rt.insert(
        "SeatMember",
        &json!({
            "orgId": org.id, "userId": "u-alice", "role": "owner",
            "joinedAt": "2026-09-28T00:00:00Z", "seat": "1",
        }),
    )
    .unwrap();
    at = server.expect(at, postgres, &[("SeatMember", ChangeKind::Insert)]);
    let invited = seats
        .create_invite(&org.id, "carol@example.com", OrgRole::Member, "u-alice")
        .unwrap();
    at = server.expect(at, postgres, &[("OrgInvite", ChangeKind::Insert)]);
    let refused = seats.accept_invite_by_id(&invited.invite.id, "u-carol", "carol@example.com");
    assert!(refused.is_err(), "{refused:?}");
    let invite = rt
        .get_by_id("OrgInvite", &invited.invite.id)
        .unwrap()
        .unwrap();
    assert!(
        invite["acceptedAt"].is_null(),
        "the stamp rolled back: {invite}"
    );
    server.expect(at, postgres, &[]);
}

/// Two servers on one Postgres database accept one invite at once: one
/// accept wins, and one membership is written.
#[test]
fn postgres_concurrent_accepts_on_two_servers_create_one_membership() {
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        return;
    };
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    for table in ["Org", "OrgMember", "OrgInvite"] {
        adapter
            .exec_raw(&format!("DROP TABLE IF EXISTS \"{table}\" CASCADE"))
            .unwrap();
    }
    let plan = adapter.plan_from_live(&manifest()).unwrap();
    adapter.apply_plan(&plan).unwrap();
    let servers: Vec<Server> = (0..2)
        .map(|_| {
            Server::start(
                Arc::new(Runtime::open_postgres(&url, manifest()).unwrap()),
                true,
            )
        })
        .collect();
    let first = org_store(&servers[0].rt, "OrgMember");
    let org = first.create("Acme", "u-alice").unwrap();
    let invite = first
        .create_invite(
            &org.id,
            "bob@example.com",
            pylon_auth::org::OrgRole::Member,
            "u-alice",
        )
        .unwrap()
        .invite
        .id;
    let barrier = std::sync::Barrier::new(8);
    let accepted = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let orgs = org_store(&servers[i % 2].rt, "OrgMember");
                let (barrier, invite) = (&barrier, &invite);
                scope.spawn(move || {
                    barrier.wait();
                    orgs.accept_invite_by_id(invite, "u-bob", "bob@example.com")
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(Result::is_ok)
            .count()
    });
    assert_eq!(accepted, 1);
    let bob = servers[0]
        .rt
        .query_filtered("OrgMember", &json!({ "userId": "u-bob" }))
        .unwrap();
    assert_eq!(bob.len(), 1);
}

/// Two owners remove each other at once, each on their own server and one
/// Postgres database: one removal wins, and the org keeps an owner.
#[test]
fn postgres_owners_who_remove_each_other_on_two_servers_leave_one() {
    use pylon_auth::org::OrgRole;
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        return;
    };
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    for table in ["Org", "OrgMember", "OrgInvite"] {
        adapter
            .exec_raw(&format!("DROP TABLE IF EXISTS \"{table}\" CASCADE"))
            .unwrap();
    }
    let plan = adapter.plan_from_live(&manifest()).unwrap();
    adapter.apply_plan(&plan).unwrap();
    let servers: Vec<Server> = (0..2)
        .map(|_| {
            Server::start(
                Arc::new(Runtime::open_postgres(&url, manifest()).unwrap()),
                true,
            )
        })
        .collect();
    let first = org_store(&servers[0].rt, "OrgMember");
    for round in 0..10 {
        let org = first.create(&format!("Acme {round}"), "u-alice").unwrap();
        first
            .add_member(&org.id, "u-olive", OrgRole::Owner)
            .unwrap();
        for owner in ["u-alice", "u-olive"] {
            let invited = format!("friend-of-{owner}@example.com");
            first
                .create_invite(&org.id, &invited, OrgRole::Owner, owner)
                .unwrap();
        }
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for (i, (actor, target)) in [("u-alice", "u-olive"), ("u-olive", "u-alice")]
                .into_iter()
                .enumerate()
            {
                let orgs = org_store(&servers[i].rt, "OrgMember");
                let (barrier, org) = (&barrier, &org.id);
                scope.spawn(move || {
                    barrier.wait();
                    let _ = orgs.remove_member(org, actor, target);
                });
            }
        });
        let members = first.list_members(&org.id).unwrap();
        assert_eq!(members.len(), 1, "round {round}: {members:?}");
        assert_eq!(members[0].role, OrgRole::Owner);
        // Only the invite of the owner who stayed is left.
        let invites = first.pending_invites(&org.id).unwrap();
        assert_eq!(invites.len(), 1, "round {round}: {invites:?}");
        assert_eq!(invites[0].invited_by, members[0].user_id);
    }
}

/// When the server that set the capture is gone, a write fails instead of
/// committing without a change-log row.
#[test]
fn a_write_after_the_server_stops_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("closed.db");
    let rt = Arc::new(Runtime::open(path.to_str().unwrap(), manifest()).unwrap());
    let server = Server::start(Arc::clone(&rt), false);
    drop(server);
    let err = rt.insert("Doc", &json!({ "title": "late" })).unwrap_err();
    assert_eq!(err.code, "CHANGE_LOG_CLOSED");
    assert!(rt.list("Doc").unwrap().is_empty());
}
