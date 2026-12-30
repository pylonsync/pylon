//! A policy `exists(...)` that the database cannot answer must not look like
//! a row the caller may not see: a client removes such rows from its replica.
//! Every read of a replica then ends early or fails, and gives the whole
//! answer once the database answers again.
//!
//! Runs on SQLite, and on Postgres when `PYLON_TEST_PG_URL` is set (run with
//! --test-threads=1). The lookups fail because the member table is gone on
//! SQLite, and because it is locked past the statement timeout on Postgres.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_kernel::{AppManifest, ManifestEntity, ManifestField, ManifestPolicy};
use pylon_runtime::Runtime;
use serde_json::{json, Value};

const MEMBER: &str = "exists(LookMember where userId == auth.userId)";

fn manifest(entity: &str, rule: &str, sync_limit: Option<usize>) -> AppManifest {
    let field = |name: &str, field_type: &str| ManifestField {
        name: name.into(),
        field_type: field_type.into(),
        optional: true,
        ..Default::default()
    };
    let rows = |name: &str| ManifestEntity {
        name: name.into(),
        fields: vec![field("open", "bool"), field("title", "string")],
        crdt: false,
        sync: true,
        ..Default::default()
    };
    let policy = |entity: &str, read: &str| ManifestPolicy {
        name: format!("{entity}_read"),
        entity: Some(entity.into()),
        allow: "true".into(),
        allow_read: Some(read.into()),
        ..Default::default()
    };
    AppManifest {
        manifest_version: 1,
        name: "policy-lookup-failure".into(),
        version: "0.1.0".into(),
        entities: vec![
            ManifestEntity {
                name: "User".into(),
                fields: vec![field("email", "string")],
                sync: false,
                ..Default::default()
            },
            ManifestEntity {
                name: "LookMember".into(),
                fields: vec![field("userId", "string")],
                sync: false,
                crdt: false,
                ..Default::default()
            },
            rows("LookOpen"),
            ManifestEntity {
                sync_limit,
                ..rows(entity)
            },
        ],
        policies: vec![policy("LookOpen", "true"), policy(entity, rule)],
        ..Default::default()
    }
}

fn http(port: u16, method: &str, path: &str, token: Option<&str>, body: &str) -> (u16, Value) {
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    // HTTP/1.0: the answer comes whole, not chunked.
    let req = format!(
        "{method} {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).ok();
    let status = raw.split(' ').nth(1).and_then(|s| s.parse().ok());
    let body = raw.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    (
        status.unwrap_or(0),
        serde_json::from_str(body).unwrap_or(Value::Null),
    )
}

/// Allows the test sign-in, and makes Postgres give up on a locked table.
fn set_env() {
    static SET: std::sync::Once = std::sync::Once::new();
    // SAFETY: once, before a server thread starts.
    SET.call_once(|| unsafe {
        std::env::set_var("PYLON_DEV_MODE", "1");
        std::env::set_var("PYLON_PG_STATEMENT_TIMEOUT_MS", "500");
    });
}

/// Starts the server on `rt` and signs in as "rep": (port, token).
fn serve(rt: Arc<Runtime>) -> (u16, String) {
    let port = (0..200)
        .map(|_| 28_000 + rand::random::<u16>() % 2_000)
        .find(|base| (0..4).all(|o| pylon_runtime::listen::port_is_free(base + o)))
        .expect("no free port block");
    std::thread::spawn(move || {
        let _ = pylon_runtime::server::start(rt, port);
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            let sign_in = r#"{"user_id":"rep"}"#;
            let (status, body) = http(port, "POST", "/api/auth/session", None, sign_in);
            if status == 201 {
                return (port, body["token"].as_str().unwrap().to_string());
            }
        }
        assert!(Instant::now() < deadline, "the server did not start");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn id(row: &str) -> String {
    format!("{row:0<40}")
}

/// The rows a client holds after it applies `changes`.
fn apply(replica: &mut BTreeSet<String>, changes: &Value) {
    for change in changes.as_array().unwrap() {
        let id = change["row_id"].as_str().unwrap().to_string();
        if change["kind"] == "delete" {
            replica.remove(&id);
        } else {
            replica.insert(id);
        }
    }
}

/// Reads one entity under `rule`. `fail` makes the member lookups fail until
/// its result is dropped.
fn check(
    rt: Runtime,
    entity: &str,
    // Whether the entity's rule passes the check that needs no row.
    per_row: bool,
    fail: &dyn Fn() -> Box<dyn std::any::Any>,
) {
    rt.insert("LookMember", &json!({ "userId": "rep" }))
        .unwrap();
    rt.insert("LookOpen", &json!({ "id": id("b1"), "title": "t" }))
        .unwrap();
    for (row, open) in [("a1", true), ("a2", false), ("a3", true), ("a4", false)] {
        rt.insert(
            entity,
            &json!({ "id": id(row), "open": open, "title": "t" }),
        )
        .unwrap();
    }
    let all: BTreeSet<String> = ["a1", "a2", "a3", "a4", "b1"].map(id).into();
    let (port, token) = serve(Arc::new(rt));
    let get = |path: &str| http(port, "GET", path, Some(&token), "");
    let snapshot = |after: Option<&str>| match after {
        Some(after) => get(&format!("/api/sync/pull?since=0&snapshot_after={after}")),
        None => get("/api/sync/pull?since=0"),
    };

    let (status, whole) = snapshot(None);
    assert_eq!(status, 200, "{whole}");
    let mut replica = BTreeSet::new();
    apply(&mut replica, &whole["changes"]);
    assert_eq!(replica, all);
    assert_eq!(whole["has_more"], false);
    let since = whole["cursor"]["last_seq"].as_u64().unwrap();
    for row in ["a2", "a3"] {
        let path = format!("/api/entities/{entity}/{}", id(row));
        let (status, body) = http(port, "PATCH", &path, Some(&token), r#"{"title":"new"}"#);
        assert_eq!(status, 200, "{body}");
    }

    let mut resumed = BTreeSet::new();
    let after;
    {
        let _failing = fail();
        // The first page has the rows before the failure, and says there is
        // more. The next one has none, and is an error.
        let (status, first) = snapshot(None);
        assert_eq!(status, 200, "{first}");
        assert_eq!(first["has_more"], true, "{first}");
        assert_eq!(first["cursor"]["last_seq"], 0, "{first}");
        assert!(first.get("snapshot_entities").is_none(), "{first}");
        apply(&mut resumed, &first["changes"]);
        assert!(resumed.contains(&id("b1")) && resumed.len() < all.len());
        let (status, second) = snapshot(first["snapshot_after"].as_str());
        assert_eq!(status, 503, "{second}");
        assert_eq!(second["error"]["code"], "SNAPSHOT_PAGE_FAILED");
        after = second["error"]["snapshot_after"]
            .as_str()
            .unwrap()
            .to_string();

        let (status, delta) = get(&format!("/api/sync/pull?since={since}"));
        assert_eq!(status, 503, "{delta}");
        assert_eq!(delta["error"]["code"], "DELTA_PAGE_FAILED");

        let mut reads = vec![
            get(&format!("/api/entities/{entity}/cursor?limit=50&sync=1")),
            get(&format!("/api/entities/{entity}/cursor?limit=50")),
            http(
                port,
                "POST",
                &format!("/api/query/{entity}"),
                Some(&token),
                "{}",
            ),
        ];
        if per_row {
            reads.push(get(&format!("/api/entities/{entity}")));
            reads.push(get(&format!("/api/entities/{entity}?page=1")));
        }
        for (i, (status, body)) in reads.into_iter().enumerate() {
            assert_eq!(status, 503, "{entity} read {i}: {body}");
            assert_eq!(body["error"]["code"], "POLICY_CHECK_FAILED", "{body}");
        }
    }

    let (status, rest) = snapshot(Some(&after));
    assert_eq!(status, 200, "{rest}");
    apply(&mut resumed, &rest["changes"]);
    assert_eq!((resumed, &rest["has_more"]), (all.clone(), &json!(false)));
    let (status, delta) = get(&format!("/api/sync/pull?since={since}"));
    assert_eq!(status, 200, "{delta}");
    assert_eq!(delta["changes"].as_array().unwrap().len(), 2, "{delta}");
    apply(&mut replica, &delta["changes"]);
    assert_eq!(replica, all);
    let (status, page) = get(&format!("/api/entities/{entity}/cursor?limit=50&sync=1"));
    assert_eq!((status, page["data"].as_array().unwrap().len()), (200, 4));
}

/// Makes the test's tables, empty, in the Postgres database.
fn create_tables(url: &str, entity: &str, manifest: &AppManifest) {
    let mut client = postgres::Client::connect(url, postgres::NoTls).unwrap();
    client
        .batch_execute(&format!(
            "DROP TABLE IF EXISTS \"LookMember\", \"LookOpen\", \"{entity}\" CASCADE"
        ))
        .unwrap();
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(url).unwrap();
    let plan = adapter.plan_from_live(manifest).unwrap();
    adapter.apply_plan(&plan).unwrap();
}

/// (entity, read rule, sync limit): a rule asked once per read, one asked for
/// each row, and one asked for each row of a table read newest first.
fn cases() -> [(&'static str, String, Option<usize>); 3] {
    let per_row = format!("data.open == true || {MEMBER}");
    [
        ("LookGate", MEMBER.into(), None),
        ("LookDoc", per_row.clone(), None),
        ("LookFeed", per_row, Some(100)),
    ]
}

#[test]
fn a_failed_policy_lookup_does_not_hide_rows_on_sqlite() {
    set_env();
    for (entity, rule, limit) in cases() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let path = path.to_str().unwrap().to_string();
        let rt = Runtime::open(&path, manifest(entity, &rule, limit)).unwrap();
        let rename = move |path: &str, from: &str, to: &str| {
            let conn = rusqlite::Connection::open(path).unwrap();
            conn.busy_timeout(Duration::from_secs(5)).unwrap();
            conn.execute_batch(&format!("ALTER TABLE \"{from}\" RENAME TO \"{to}\""))
                .unwrap();
        };
        struct Back<F: Fn()>(F);
        impl<F: Fn()> Drop for Back<F> {
            fn drop(&mut self) {
                (self.0)();
            }
        }
        check(rt, entity, limit.is_some() || entity == "LookDoc", &|| {
            rename(&path, "LookMember", "Gone");
            let path = path.clone();
            Box::new(Back(move || rename(&path, "Gone", "LookMember")))
        });
    }
}

#[test]
fn a_failed_policy_lookup_does_not_hide_rows_on_postgres() {
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        eprintln!("PYLON_TEST_PG_URL not set, skipping");
        return;
    };
    set_env();
    for (entity, rule, limit) in cases() {
        create_tables(&url, entity, &manifest(entity, &rule, limit));
        let rt = Runtime::open_postgres(&url, manifest(entity, &rule, limit)).unwrap();
        check(rt, entity, limit.is_some() || entity == "LookDoc", &|| {
            // Closing the connection ends its transaction and the lock.
            let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
            client
                .batch_execute("BEGIN; LOCK TABLE \"LookMember\" IN ACCESS EXCLUSIVE MODE")
                .unwrap();
            Box::new(client)
        });
    }
}

/// A write that waits too long for a lock did not happen, and can pass later.
/// A client keeps it, whichever lock it was: the change log's head, the
/// document of a collaborative row, or the list of private documents.
#[test]
fn a_write_that_meets_a_lock_can_be_sent_again() {
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        eprintln!("PYLON_TEST_PG_URL not set, skipping");
        return;
    };
    set_env();
    let mut manifest = manifest("LockDoc", "true", None);
    manifest.entities.last_mut().unwrap().crdt = true;
    create_tables(&url, "LockDoc", &manifest);
    let rt = Runtime::open_postgres(&url, manifest).unwrap();
    for (entity, row) in [("LockDoc", "a1"), ("LookOpen", "b1")] {
        rt.insert(entity, &json!({ "id": id(row), "title": "t" }))
            .unwrap();
    }
    let (port, token) = serve(Arc::new(rt));
    let push = |entity: &str, row: &str, kind: &str| {
        let mut change = json!({ "op_id": format!("{entity}{row}{kind}"), "entity": entity,
            "row_id": id(row), "kind": kind, "data": { "title": "new" } });
        if kind == "insert" {
            change["data"]["id"] = id(row).into();
        }
        let body = json!({ "changes": [change] }).to_string();
        let (status, body) = http(port, "POST", "/api/sync/push", Some(&token), &body);
        assert_eq!(status, 200, "{body}");
        body["results"][0].clone()
    };
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();

    let mut lock = client.transaction().unwrap();
    lock.execute("SELECT 1 FROM pylon_change_head FOR UPDATE", &[])
        .unwrap();
    let result = push("LookOpen", "b1", "update");
    assert_eq!(result["status"], "pending", "{result}");
    assert!(result["retry_after_ms"].is_number(), "{result}");
    lock.rollback().unwrap();
    assert_eq!(push("LookOpen", "b1", "update")["status"], "applied");

    for (row, kind) in [("a1", "update"), ("a2", "insert"), ("a1", "delete")] {
        let mut lock = client.transaction().unwrap();
        pylon_storage::pg_tx_store::lock_crdt_row(&mut lock, "LockDoc", &id(row)).unwrap();
        let result = push("LockDoc", row, kind);
        assert_eq!(result["status"], "pending", "{kind}: {result}");
        lock.rollback().unwrap();
        if kind != "delete" {
            assert_eq!(push("LockDoc", row, kind)["status"], "applied");
        }
    }

    let mut lock = client.transaction().unwrap();
    lock.batch_execute("LOCK TABLE _pylon_crdt_private_entities IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    let path = format!("/api/crdt/LockDoc/{}", id("a1"));
    let (status, body) = http(port, "POST", &path, Some(&token), r#"{"update":"00"}"#);
    assert_eq!(status, 503, "{body}");
    lock.rollback().unwrap();
}

/// A rule that names a column that does not exist never has an answer. It
/// denies its own entity and does not stop the replication of the others.
#[test]
fn a_rule_that_can_never_be_answered_only_denies_its_entity() {
    set_env();
    let manifest = |entity| {
        let rule = "data.open == true || exists(LookMember where nope == auth.userId)";
        manifest(entity, rule, None)
    };
    let mut runtimes = vec![Runtime::in_memory(manifest("LookTypo")).unwrap()];
    if let Ok(url) = std::env::var("PYLON_TEST_PG_URL") {
        create_tables(&url, "LookTypo", &manifest("LookTypo"));
        runtimes.push(Runtime::open_postgres(&url, manifest("LookTypo")).unwrap());
    }
    for rt in runtimes {
        for (entity, row, open) in [
            ("LookOpen", "b1", false),
            ("LookTypo", "a1", true),
            ("LookTypo", "a2", false),
        ] {
            rt.insert(
                entity,
                &json!({ "id": id(row), "open": open, "title": "t" }),
            )
            .unwrap();
        }
        let (port, token) = serve(Arc::new(rt));
        let (status, page) = http(port, "GET", "/api/sync/pull?since=0", Some(&token), "");
        assert_eq!((status, &page["has_more"]), (200, &json!(false)), "{page}");
        let mut replica = BTreeSet::new();
        apply(&mut replica, &page["changes"]);
        assert_eq!(replica, ["a1", "b1"].map(id).into());
    }
}
