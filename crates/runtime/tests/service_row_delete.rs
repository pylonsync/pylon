//! Deleting a row of an entity that a service with `per` names deletes the
//! row's instance: the delete queues it in its own transaction, and the
//! queue's worker calls `destroy` until it succeeds. SQLite always; Postgres when
//! `PYLON_TEST_PG_URL` is set.

use std::sync::{Arc, Mutex};

use pylon_kernel::*;
use pylon_runtime::service_rows::run_due;
use pylon_runtime::services::{Backend, Instance, OpError, Services};
use pylon_runtime::Runtime;

fn manifest() -> AppManifest {
    AppManifest {
        manifest_version: MANIFEST_VERSION,
        name: "service-row-delete".into(),
        version: "0.1.0".into(),
        entities: vec![ManifestEntity {
            name: "Film".into(),
            fields: vec![ManifestField {
                name: "title".into(),
                field_type: "string".into(),
                optional: false,
                ..Default::default()
            }],
            ..Default::default()
        }],
        services: serde_json::from_value(serde_json::json!([
            { "name": "editor", "dir": "services/editor", "start": "run", "per": "Film", "maxInstances": 5 }
        ]))
        .unwrap(),
        ..Default::default()
    }
}

/// Records the destroy calls. Fails each one while `failing` is set.
#[derive(Default)]
struct Recorder {
    destroyed: Mutex<Vec<(String, String)>>,
    failing: Mutex<bool>,
}

impl Backend for Recorder {
    fn ensure(&self, _service: &ManifestService, _key: &str) -> Result<Instance, OpError> {
        Ok(Instance {
            url: "https://instance.test".into(),
            token: "t".into(),
        })
    }
    fn destroy(&self, service_name: &str, key: &str) -> Result<bool, OpError> {
        if *self.failing.lock().unwrap() {
            return Err(("SERVICES_BACKEND_ERROR".into(), "Cloud is down".into()));
        }
        self.destroyed
            .lock()
            .unwrap()
            .push((service_name.to_string(), key.to_string()));
        Ok(true)
    }
}

/// The queue: (service, key, attempts, next_at).
fn queued(rt: &Runtime) -> Vec<(String, String, i64, i64)> {
    const SQL: &str =
        "SELECT service, key, attempts, next_at FROM _pylon_service_destroy ORDER BY key";
    if let Some(pg) = rt.pg_data_store_pub() {
        return pg
            .with_client(|c| -> Result<Vec<_>, pylon_http::DataError> {
                Ok(c.query(SQL, &[])
                    .unwrap()
                    .iter()
                    .map(|r| (r.get(0), r.get(1), r.get::<_, i32>(2) as i64, r.get(3)))
                    .collect())
            })
            .unwrap();
    }
    let conn = rt.lock_conn_pub().unwrap();
    let mut stmt = conn.prepare(SQL).unwrap();
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    rows
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn exercise(rt: &Arc<Runtime>) {
    let recorder = Arc::new(Recorder::default());
    let services = Services::new(rt.manifest(), Some(recorder.clone())).unwrap();
    services.refuse_queued_keys(rt);

    let kept = rt
        .insert("Film", &serde_json::json!({ "title": "Dune" }))
        .unwrap();
    let gone = rt
        .insert("Film", &serde_json::json!({ "title": "Heat" }))
        .unwrap();
    rt.update("Film", &kept, &serde_json::json!({ "title": "Dune 2" }))
        .unwrap();
    assert!(queued(rt).is_empty(), "a row that exists is not queued");

    assert!(rt.delete("Film", &gone).unwrap());
    let queue = queued(rt);
    assert_eq!(queue.len(), 1, "{queue:?}");
    assert_eq!(
        (queue[0].0.as_str(), queue[0].1.as_str(), queue[0].2),
        ("editor", gone.as_str(), 0)
    );

    // A new row with the deleted row's id does not take the entry back, and
    // gets no instance while the old one may still exist.
    rt.insert(
        "Film",
        &serde_json::json!({ "id": gone, "title": "Another Heat" }),
    )
    .unwrap();
    assert_eq!(queued(rt).len(), 1);
    let refused = services.ensure("editor", &gone).unwrap_err();
    assert_eq!(refused.0, "SERVICE_INSTANCE_DELETING");
    services.ensure("editor", &kept).unwrap();

    // A destroy that fails stays queued, with a later next try.
    *recorder.failing.lock().unwrap() = true;
    let t = now();
    assert_eq!(run_due(rt, &services, t).unwrap(), 0);
    let queue = queued(rt);
    assert_eq!(queue[0].2, 1, "one failed attempt: {queue:?}");
    assert_eq!(queue[0].3, t + 10, "next try in 10 seconds: {queue:?}");
    // Not due yet: nothing is tried.
    *recorder.failing.lock().unwrap() = false;
    assert_eq!(run_due(rt, &services, t + 5).unwrap(), 0);
    assert!(recorder.destroyed.lock().unwrap().is_empty());

    // Due again: the instance is destroyed and the row leaves the queue.
    assert_eq!(run_due(rt, &services, t + 10).unwrap(), 1);
    assert_eq!(
        *recorder.destroyed.lock().unwrap(),
        vec![("editor".to_string(), gone.clone())]
    );
    assert!(queued(rt).is_empty());
    assert_eq!(run_due(rt, &services, t + 10_000).unwrap(), 0);
    assert!(rt.get_by_id("Film", &kept).unwrap().is_some());
    services.ensure("editor", &gone).unwrap();

    // A delete inside a mutation's transaction queues it too.
    delete_in_transaction(rt, &kept);
    assert_eq!(queued(rt)[0].1, kept);
    let refused = services.ensure("editor", &kept).unwrap_err();
    assert_eq!(refused.0, "SERVICE_INSTANCE_DELETING", "not from the cache");
    assert_eq!(run_due(rt, &services, now()).unwrap(), 1);

    // An older runtime noted the deleted row in the afterEdit outbox only.
    let there = rt
        .insert("Film", &serde_json::json!({ "title": "Ran" }))
        .unwrap();
    for id in [&kept, &there] {
        note_in_outbox(rt, id);
    }
    pylon_runtime::after_edit::dispatch_due(rt, &pylon_runtime::jobs::JobQueue::new(10)).unwrap();
    let queue = queued(rt);
    assert_eq!(queue.len(), 1, "{queue:?}");
    assert_eq!(queue[0].1, kept);
}

#[test]
fn an_outbox_of_an_older_runtime_gets_the_new_column() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE _pylon_after_edit (entity TEXT NOT NULL, row_id TEXT NOT NULL,
             due_at INTEGER NOT NULL, gen INTEGER NOT NULL, PRIMARY KEY (entity, row_id, due_at));
         INSERT INTO _pylon_after_edit VALUES ('Film', 'f1', 1, 1);",
    )
    .unwrap();
    for _ in 0..2 {
        pylon_runtime::after_edit::ensure_table_sqlite(&conn).unwrap();
    }
    let marked: Option<i64> = conn
        .query_row("SELECT deletes_queued FROM _pylon_after_edit", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(marked, None);
}

fn note_in_outbox(rt: &Runtime, id: &str) {
    let sql = format!(
        "INSERT INTO _pylon_after_edit (entity, row_id, due_at, gen) VALUES ('Film', '{id}', 1, 1)"
    );
    if let Some(pg) = rt.pg_data_store_pub() {
        pg.with_client(|c| -> Result<(), pylon_http::DataError> {
            c.batch_execute(&sql).unwrap();
            Ok(())
        })
        .unwrap();
        return;
    }
    rt.lock_conn_pub().unwrap().execute_batch(&sql).unwrap();
}

fn delete_in_transaction(rt: &Runtime, id: &str) {
    if let Some(pg) = rt.pg_data_store_pub() {
        pg.with_transaction_raw(|tx| -> Result<(), pylon_http::DataError> {
            assert!(pylon_storage::pg_tx_store::tx_delete(
                tx,
                rt.manifest(),
                "Film",
                id
            )?);
            Ok(())
        })
        .unwrap();
        return;
    }
    let conn = rt.lock_conn_pub().unwrap();
    assert!(rt.delete_with_conn(&conn, "Film", id).unwrap());
}

#[test]
fn sqlite_deleted_row_deletes_its_instance() {
    exercise(&Arc::new(Runtime::in_memory(manifest()).unwrap()));
}

#[test]
fn postgres_deleted_row_deletes_its_instance() {
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        eprintln!("skipping: PYLON_TEST_PG_URL not set");
        return;
    };
    let manifest = manifest();
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    for t in ["\"Film\"", "_pylon_after_edit", "_pylon_service_destroy"] {
        let _ = adapter.exec_raw(&format!("DROP TABLE IF EXISTS {t} CASCADE"));
    }
    let plan = adapter.plan_from_live(&manifest).unwrap();
    adapter.apply_plan(&plan).unwrap();
    let rt = Runtime::open_postgres(&url, manifest).unwrap();
    exercise(&Arc::new(rt));
}
