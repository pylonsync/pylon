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

fn run(server: &Server, postgres: bool) {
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
}

#[test]
fn sqlite_runtime_writes_are_logged_and_broadcast_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("captured.db");
    let rt = Arc::new(Runtime::open(path.to_str().unwrap(), manifest()).unwrap());
    let server = Server::start(rt, false);
    run(&server, false);
}

#[test]
fn postgres_runtime_writes_are_logged_and_broadcast_once() {
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        return;
    };
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    for table in ["Doc", "Member", "Note", "Bare", "_Draft", "_Scratch"] {
        adapter
            .exec_raw(&format!("DROP TABLE IF EXISTS \"{table}\" CASCADE"))
            .unwrap();
    }
    let plan = adapter.plan_from_live(&manifest()).unwrap();
    adapter.apply_plan(&plan).unwrap();
    let rt = Arc::new(Runtime::open_postgres(&url, manifest()).unwrap());
    let server = Server::start(rt, true);
    run(&server, true);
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
