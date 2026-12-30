//! Run against an isolated database with TEST_POSTGRES_URL.
use postgres::{Client, NoTls};
use pylon_kernel::AppManifest;
use pylon_runtime::Runtime;
use pylon_sync::{ChangeEvent, ChangeKind};
use serde_json::{json, Value};

fn event(i: u64) -> ChangeEvent {
    ChangeEvent {
        seq: 0,
        entity: "ChangeLogPayloadTest".into(),
        row_id: format!("row-{i}"),
        kind: match i % 3 {
            0 => ChangeKind::Insert,
            1 => ChangeKind::Update,
            _ => ChangeKind::Delete,
        },
        data: match i % 3 {
            0 => None,
            1 => Some(Value::Null),
            _ => Some(json!({"title":"quote ' and unicode λ", "i":i})),
        },
        prev_data: match i % 3 {
            0 => Some(json!({"owner":"before"})),
            1 => None,
            _ => Some(Value::Null),
        },
        timestamp: "2026-10-09T00:00:00Z".into(),
    }
}

/// Events logged in one transaction get contiguous numbers and read back
/// as written: SQL NULL and JSON null stay apart, and large payloads
/// round-trip. A batch whose insert fails rolls back whole and uses no
/// number.
#[test]
fn postgres_logged_events_keep_payloads_and_a_failed_batch_uses_no_number() {
    use pylon_http::DataStore;
    let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
        return;
    };
    let runtime = Runtime::open_postgres(&url, AppManifest::default()).unwrap();
    let mut client = Client::connect(&url, NoTls).unwrap();

    let mut events: Vec<_> = (1..=600).map(event).collect();
    events[0].data = Some(json!({"text": "\u{0001}".repeat(200_000)}));
    events[1].prev_data = Some(json!({"text": "large".repeat(40_000)}));
    runtime
        .in_transaction(&mut |tx| tx.log_changes(&mut events))
        .unwrap();
    let first = events[0].seq;
    assert!(first > 0);
    for (i, e) in events.iter().enumerate() {
        assert_eq!(e.seq, first + i as u64, "numbers are contiguous");
    }
    let loaded: Vec<_> = runtime
        .pg_change_log_pull_range(first - 1, 600)
        .unwrap()
        .into_iter()
        .filter(|e| e.entity == "ChangeLogPayloadTest")
        .collect();
    assert_eq!(loaded, events);
    let changed: Vec<_> = runtime
        .pg_change_log_changed_rows(first - 1, 600)
        .unwrap()
        .into_iter()
        .filter(|c| c.entity == "ChangeLogPayloadTest")
        .map(|c| (c.seq, c.row_id))
        .collect();
    let logged: Vec<_> = events.iter().map(|e| (e.seq, e.row_id.clone())).collect();
    assert_eq!(changed, logged);
    // A page of large rows ends early, with at least one event.
    let mut large: Vec<_> = (1..=3).map(event).collect();
    for e in &mut large {
        // Random text, which the database cannot compress.
        let text: String = (0..160_000)
            .map(|_| format!("{:032x}", rand::random::<u128>()))
            .collect();
        e.data = Some(json!({ "text": text }));
        e.prev_data = None;
    }
    runtime
        .in_transaction(&mut |tx| tx.log_changes(&mut large))
        .unwrap();
    let page = runtime
        .pg_change_log_pull_range(large[0].seq - 1, 3)
        .unwrap();
    assert_eq!(page, large[..1]);

    let nulls = client
        .query(
            "SELECT data IS NULL, data = 'null'::jsonb FROM pylon_change_log \
             WHERE seq IN ($1, $2) ORDER BY seq",
            &[&((first + 1) as i64), &((first + 2) as i64)],
        )
        .unwrap();
    // events[1] is i = 2 (a JSON object); events[2] is i = 3 (no data).
    assert!(!nulls[0].get::<_, bool>(0));
    assert!(nulls[1].get::<_, bool>(0));

    let head_before: i64 = client
        .query_one("SELECT seq FROM pylon_change_head WHERE id = 1", &[])
        .unwrap()
        .get(0);
    let mut invalid: Vec<_> = (1..=300).map(event).collect();
    invalid.last_mut().unwrap().entity = String::new();
    client
        .batch_execute(
            "ALTER TABLE pylon_change_log DROP CONSTRAINT IF EXISTS reject_test_event;
             ALTER TABLE pylon_change_log ADD CONSTRAINT reject_test_event CHECK (entity <> '') NOT VALID",
        )
        .unwrap();
    let failed = runtime.in_transaction(&mut |tx| tx.log_changes(&mut invalid));
    client
        .batch_execute("ALTER TABLE pylon_change_log DROP CONSTRAINT reject_test_event")
        .unwrap();
    assert!(failed.is_err());
    let head_after: i64 = client
        .query_one("SELECT seq FROM pylon_change_head WHERE id = 1", &[])
        .unwrap()
        .get(0);
    // Other tests share the database and may log meanwhile; none of the
    // failed batch's rows may exist.
    assert!(head_after >= head_before);
    let leaked: i64 = client
        .query_one(
            "SELECT count(*) FROM pylon_change_log WHERE entity = 'ChangeLogPayloadTest' AND seq > $1",
            &[&head_before],
        )
        .unwrap()
        .get(0);
    assert_eq!(leaked, 0, "a failed batch leaves no rows");
}

#[test]
fn postgres_mutation_crdt_documents_exclude_server_only_vectors() {
    use pylon_http::DataStore;
    use pylon_kernel::{ManifestEntity, ManifestField};
    let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
        return;
    };
    let mut client = Client::connect(&url, NoTls).unwrap();
    client
        .batch_execute(
            "DROP TABLE IF EXISTS \"CrdtVectorNote\";
        CREATE TABLE \"CrdtVectorNote\" (id text PRIMARY KEY, title text, embedding bytea)",
        )
        .unwrap();
    let runtime = Runtime::open_postgres(
        &url,
        AppManifest {
            entities: vec![ManifestEntity {
                name: "CrdtVectorNote".into(),
                crdt: true,
                fields: vec![
                    ManifestField {
                        name: "title".into(),
                        field_type: "string".into(),
                        ..Default::default()
                    },
                    ManifestField {
                        name: "embedding".into(),
                        field_type: "vector(3)".into(),
                        optional: true,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        },
    )
    .unwrap();
    let id = runtime
        .run_in_pg_mutation_tx_for_tests::<_, _, pylon_http::DataError>(|store| {
            store.insert(
                "CrdtVectorNote",
                &json!({"title":"first", "embedding":[1.0,2.0,3.0]}),
            )
        })
        .unwrap();
    for expected in ["first", "updated"] {
        if expected == "updated" {
            runtime
                .run_in_pg_mutation_tx_for_tests::<_, _, pylon_http::DataError>(|store| {
                    store.update(
                        "CrdtVectorNote",
                        &id,
                        &json!({"title":"updated", "embedding":[3.0,2.0,1.0]}),
                    )
                })
                .unwrap();
        }
        let snapshot = DataStore::crdt_snapshot(&runtime, "CrdtVectorNote", &id)
            .unwrap()
            .unwrap();
        let doc = pylon_crdt::loro::LoroDoc::new();
        doc.import(&snapshot).unwrap();
        let value = serde_json::to_value(doc.get_deep_value()).unwrap();
        assert_eq!(
            value[pylon_crdt::ROOT_MAP]["title"],
            expected,
            "snapshot: {value}"
        );
        assert!(
            value[pylon_crdt::ROOT_MAP].get("embedding").is_none(),
            "server-only vector leaked into CRDT snapshot: {value}"
        );
        let bytes: Vec<u8> = client
            .query_one(
                "SELECT embedding FROM \"CrdtVectorNote\" WHERE id=$1",
                &[&id],
            )
            .unwrap()
            .get(0);
        assert_eq!(bytes.len(), 12, "the database still stores the vector");
    }
    let mut public_schema = runtime.manifest().clone();
    public_schema
        .entities
        .iter_mut()
        .find(|entity| entity.name == "CrdtVectorNote")
        .unwrap()
        .fields
        .retain(|field| field.name != "embedding");
    drop(runtime);
    let reopened = Runtime::open_postgres(&url, public_schema).unwrap();
    assert!(DataStore::has_private_crdt_history(&reopened, "CrdtVectorNote").unwrap());
    assert!(pylon_router::supports_crdt_replication(
        reopened.manifest(),
        &reopened.manifest().auth.user,
        "CrdtVectorNote"
    ));
}

#[test]
fn postgres_running_instances_read_new_history_restrictions() {
    use pylon_http::DataStore;
    let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
        return;
    };
    let old = Runtime::open_postgres(&url, AppManifest::default()).unwrap();
    let name = format!(
        "PrivateHistory{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    assert!(!DataStore::has_private_crdt_history(&old, &name).unwrap());
    let mut schema = AppManifest::default();
    schema.auth.user.entity = name.clone();
    let new = Runtime::open_postgres(&url, schema).unwrap();
    assert!(DataStore::has_private_crdt_history(&new, &name).unwrap());
    assert!(DataStore::has_private_crdt_history(&old, &name).unwrap());
}

/// A server of this version does not start on a database that the old
/// `pylon_change_seq` sequence still numbers, and leaves it without a head;
/// after `pylon migrate change-log`'s cutover it starts above the old
/// numbers.
#[test]
fn a_server_refuses_a_database_before_the_cutover() {
    let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
        return;
    };
    let name = format!(
        "pylon_cutover_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let mut admin = Client::connect(&url, NoTls).unwrap();
    admin
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .unwrap();
    let (base, _) = url.rsplit_once('/').unwrap();
    let db_url = format!("{base}/{name}");
    {
        let mut db = Client::connect(&db_url, NoTls).unwrap();
        db.batch_execute(
            "CREATE SEQUENCE pylon_change_seq; SELECT setval('pylon_change_seq', 41);",
        )
        .unwrap();

        let err = Runtime::open_postgres(&db_url, AppManifest::default())
            .err()
            .expect("the server must not start");
        assert_eq!(
            err.code,
            pylon_storage::change_log::CHANGE_LOG_CUTOVER_REQUIRED
        );
        let head: bool = db
            .query_one("SELECT to_regclass('pylon_change_head') IS NOT NULL", &[])
            .unwrap()
            .get(0);
        assert!(!head, "a refused start leaves the database without a head");

        pylon_storage::change_log::pg_bootstrap(&mut db, pylon_storage::change_log::PgLegacy::Cut)
            .unwrap();
        let runtime = Runtime::open_postgres(&db_url, AppManifest::default()).unwrap();
        assert_eq!(runtime.bootstrap_change_log().unwrap().seq, 41);
    }
    admin
        .batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .unwrap();
}

/// Two servers on one database, with no cluster bus between them. A
/// client of server B gets the event server A committed on its first pull,
/// and a cursor that A gave it is not a resync on B.
#[test]
fn a_pull_on_one_server_sees_a_commit_on_another() {
    use pylon_http::DataStore;
    let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
        return;
    };
    let a = Runtime::open_postgres(&url, AppManifest::default()).unwrap();
    let b = std::sync::Arc::new(Runtime::open_postgres(&url, AppManifest::default()).unwrap());
    let before = b.bootstrap_change_log().unwrap();
    let log_b = pylon_sync::ChangeLog::new()
        .with_initial_seq(before.seq)
        .with_gap_floor(before.gap_floor)
        .with_store(std::sync::Arc::new(
            pylon_runtime::change_log_store::PgChangeLogStore::new(std::sync::Arc::clone(&b)),
        ));

    let mut events = vec![event(0)];
    a.in_transaction(&mut |tx| tx.log_changes(&mut events))
        .unwrap();
    let seq = events[0].seq;
    assert_eq!(seq, before.seq + 1);

    let page = log_b
        .pull(
            &pylon_sync::SyncCursor {
                last_seq: before.seq,
            },
            10,
        )
        .unwrap();
    assert_eq!(
        page.changes.iter().map(|e| e.seq).collect::<Vec<_>>(),
        [seq]
    );
    assert!(!page.has_more);

    let at_a = log_b
        .pull(&pylon_sync::SyncCursor { last_seq: seq }, 10)
        .unwrap();
    assert!(at_a.changes.is_empty());
    assert_eq!(at_a.cursor.last_seq, seq);

    // A snapshot or a Studio stream on B starts at A's commit.
    let mut more = vec![event(1)];
    a.in_transaction(&mut |tx| tx.log_changes(&mut more))
        .unwrap();
    assert_eq!(log_b.durable_seq(), more[0].seq);
}
