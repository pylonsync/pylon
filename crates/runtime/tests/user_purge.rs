//! `DELETE /api/admin/users/:id/purge` over HTTP: every row of the user goes,
//! and the change log keeps the events but not the rows. On SQLite, and on
//! Postgres when `PYLON_TEST_PG_URL` is set, where a second server shares the
//! database.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_kernel::AppManifest;
use pylon_runtime::change_log_store::{PgChangeLogStore, SqliteChangeLogStore};
use pylon_runtime::Runtime;
use pylon_sync::{ChangeEvent, ChangeKind, ChangeLog, ChangeLogStore, SyncCursor};
use serde_json::{json, Value};

const ADMIN: &str = "purge-test-admin";
const SECRET: &str = "private-words";

fn manifest() -> AppManifest {
    let text =
        |name: &str| json!({ "name": name, "type": "string", "optional": true, "unique": false });
    let own = "auth.userId == data.userId || auth.userId == data.authorId";
    serde_json::from_value(json!({
        "manifest_version": 1, "name": "purge", "version": "1",
        "entities": [
            { "name": "User", "indexes": [], "crdt": false, "fields": [text("email")] },
            { "name": "PurgeNote", "indexes": [], "crdt": false,
              "fields": [text("userId"), text("authorId"), text("createdBy"), text("body")] },
            { "name": "PurgeOrg", "indexes": [], "crdt": false,
              "fields": [text("name"), text("createdBy")] },
            { "name": "PurgeOrgMember", "indexes": [], "crdt": false,
              "fields": [text("orgId"), text("userId"), text("role")] },
        ],
        "auth": { "org": { "entity": "PurgeOrg", "member_entity": "PurgeOrgMember" } },
        "routes": [], "queries": [], "actions": [],
        "policies": [
            { "name": "user", "entity": "User", "allow": "auth.userId == data.id" },
            { "name": "note", "entity": "PurgeNote", "allow": own },
        ],
    }))
    .unwrap()
}

fn http(port: u16, method: &str, path: &str, token: &str, body: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text.split(' ').nth(1).unwrap().parse().unwrap();
    let start = text.find('{').unwrap_or(text.len());
    let end = text.rfind('}').map_or(start, |i| i + 1);
    (
        status,
        serde_json::from_str(&text[start..end]).unwrap_or(Value::String(text)),
    )
}

fn serve(runtime: Arc<Runtime>, port: u16) {
    std::thread::spawn(move || {
        let _ = pylon_runtime::server::start(runtime, port);
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < deadline, "the server did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn read_all(log: &ChangeLog) -> Vec<ChangeEvent> {
    let mut events = Vec::new();
    let mut cursor = SyncCursor { last_seq: 0 };
    loop {
        let page = log.pull(&cursor, 500).unwrap();
        events.extend(page.changes);
        cursor = page.cursor;
        if !page.has_more {
            return events;
        }
    }
}

/// `other` is a second server's view of the same database.
fn check_purge(port: u16, other: &ChangeLog) {
    let make = |entity: &str, fields: Value| {
        let (status, made) = http(
            port,
            "POST",
            &format!("/api/entities/{entity}"),
            ADMIN,
            &fields.to_string(),
        );
        assert_eq!(status, 201, "{made}");
        made["id"].as_str().unwrap().to_string()
    };
    let note = |fields: Value| make("PurgeNote", fields);
    let (status, session) = http(
        port,
        "POST",
        "/api/auth/session",
        ADMIN,
        r#"{"user_id":"bob"}"#,
    );
    assert_eq!(status, 201, "{session}");
    let bob = session["token"].as_str().unwrap().to_string();

    // More rows than one query returns, through both user fields, and one row
    // that names the user in both.
    for i in 0..12 {
        note(json!({ "userId": "alice", "body": format!("{SECRET} {i}") }));
    }
    for _ in 0..9 {
        note(json!({ "userId": "carol", "authorId": "alice", "body": SECRET }));
    }
    let shared = note(json!({ "userId": "bob", "authorId": "alice", "body": SECRET }));
    note(json!({ "userId": "alice", "authorId": "alice", "body": SECRET }));
    // Alice gave this row to Bob, so it stays, without what she wrote.
    let given = note(json!({ "userId": "alice", "body": SECRET }));
    let path = format!("/api/entities/PurgeNote/{given}");
    let (status, body) = http(
        port,
        "PATCH",
        &path,
        ADMIN,
        r#"{"userId":"bob","body":"for bob"}"#,
    );
    assert_eq!(status, 200, "{body}");
    // Alice made these for others: a row of Bob, and an org Bob is in. Her
    // own org has nobody else.
    let for_bob = note(json!({ "userId": "bob", "createdBy": "alice", "body": "task of bob" }));
    let org = |name: &str, members: &[&str]| {
        let id = make("PurgeOrg", json!({ "name": name, "createdBy": "alice" }));
        for member in members {
            make(
                "PurgeOrgMember",
                json!({ "orgId": id, "userId": member, "role": "owner" }),
            );
        }
        id
    };
    let team = org("team", &["alice", "bob"]);
    org("solo", &["alice"]);
    let kept = note(json!({ "userId": "bob", "body": "words of bob" }));

    let (status, export) = http(port, "POST", "/api/admin/users/alice/export", ADMIN, "");
    assert_eq!(status, 200, "{export}");
    assert_eq!(export["errors"], json!([]));
    let exported = export["entities"]["PurgeNote"].as_array().unwrap();
    assert_eq!(exported.len(), 24, "each row once");

    // The other server holds the events in memory from here on.
    let before = read_all(other);
    assert!(serde_json::to_string(&before).unwrap().contains(SECRET));
    let (status, page) = http(port, "GET", "/api/sync/pull?since=0", &bob, "");
    assert_eq!(status, 200, "{page}");
    let cursor = page["cursor"]["last_seq"].as_u64().unwrap();

    let (status, purged) = http(port, "DELETE", "/api/admin/users/alice/purge", ADMIN, "");
    assert_eq!(status, 200, "{purged}");
    assert_eq!(purged["errors"], json!([]));
    // 23 notes, her two memberships and her own org.
    assert_eq!(purged["rows_deleted"], 26);
    assert_eq!(
        purged["rows_kept"],
        json!([
            { "entity": "PurgeNote", "id": for_bob, "reason": "BELONGS_TO_ANOTHER_USER" },
            { "entity": "PurgeOrg", "id": team, "reason": "ORG_HAS_OTHER_MEMBERS" },
        ])
    );
    assert!(purged["log_events_redacted"].as_u64().unwrap() >= 23 * 2);

    let after = read_all(other);
    let numbers = |events: &[ChangeEvent]| events.iter().map(|e| e.seq).collect::<Vec<_>>();
    assert_eq!(numbers(&after)[..before.len()], numbers(&before));
    let text = serde_json::to_string(&after).unwrap();
    assert!(!text.contains(SECRET), "{text}");
    assert!(text.contains("words of bob"));
    let deletes = after.iter().filter(|e| e.kind == ChangeKind::Delete);
    assert_eq!(deletes.count(), 26);

    // A client that is behind still learns that the shared row is gone, and
    // keeps its own rows.
    let (status, delta) = http(
        port,
        "GET",
        &format!("/api/sync/pull?since={cursor}"),
        &bob,
        "",
    );
    assert_eq!(status, 200, "{delta}");
    let changes = delta["changes"].as_array().unwrap();
    let gone = changes.iter().find(|c| c["row_id"] == shared.as_str());
    assert_eq!(gone.unwrap()["kind"], "delete");
    assert!(changes
        .iter()
        .all(|c| c["kind"] == "delete" && c["data"].is_null()));
    assert!(changes
        .iter()
        .all(|c| c["row_id"] != kept.as_str() && c["row_id"] != given.as_str()));
    // From before the row was given away: the event has no row, and the
    // client gets the row as it is now.
    let (status, delta) = http(port, "GET", "/api/sync/pull?since=1", &bob, "");
    assert_eq!(status, 200, "{delta}");
    let changes = delta["changes"].as_array().unwrap();
    let mine = changes.iter().find(|c| c["row_id"] == given.as_str());
    assert_eq!(mine.unwrap()["data"]["body"], "for bob");

    // The log still takes and numbers changes.
    note(json!({ "userId": "bob", "body": "later" }));
    let last = read_all(other).last().unwrap().clone();
    assert_eq!(last.seq, after.last().unwrap().seq + 1);
}

/// Rows that change after the purge read them. A trigger makes the change,
/// when the purge deletes the row before: a note is given to Bob, and Bob
/// joins an org. `sql` runs a statement on the database.
fn check_changes_during_purge(port: u16, sql: &mut dyn FnMut(&str), trigger: fn(&str) -> String) {
    check_rows_added_during_purge(port, sql, trigger);
    let make = |entity: &str, id: char, fields: Value| {
        let mut fields = fields;
        fields["id"] = id.to_string().repeat(40).into();
        let path = format!("/api/entities/{entity}");
        let (status, made) = http(port, "POST", &path, ADMIN, &fields.to_string());
        assert_eq!(status, 201, "{made}");
        made["id"].as_str().unwrap().to_string()
    };
    make(
        "PurgeNote",
        '1',
        json!({ "userId": "dana", "body": "first" }),
    );
    let given = make(
        "PurgeNote",
        '2',
        json!({ "userId": "dana", "body": "second" }),
    );
    make(
        "PurgeOrg",
        '3',
        json!({ "name": "one", "createdBy": "dana" }),
    );
    let joined = make(
        "PurgeOrg",
        '4',
        json!({ "name": "two", "createdBy": "dana" }),
    );
    sql(&trigger(&format!(
        "UPDATE \"PurgeNote\" SET \"userId\" = 'bob' WHERE id = '{given}';"
    )));
    sql(&trigger(&format!(
        "INSERT INTO \"PurgeOrgMember\" (id, \"orgId\", \"userId\", role) \
         VALUES ('m', '{joined}', 'bob', 'member');"
    ))
    .replace("PurgeNoteGone", "PurgeOrgGone")
    .replace("DELETE ON \"PurgeNote\"", "DELETE ON \"PurgeOrg\""));

    let (status, purged) = http(port, "DELETE", "/api/admin/users/dana/purge", ADMIN, "");
    assert_eq!(status, 200, "{purged}");
    assert_eq!(purged["errors"], json!([]));
    assert_eq!(purged["rows_deleted"], 2, "{purged}");
    assert_eq!(
        purged["rows_kept"],
        json!([{ "entity": "PurgeOrg", "id": joined, "reason": "ORG_HAS_OTHER_MEMBERS" }])
    );
    let (status, note) = http(
        port,
        "GET",
        &format!("/api/entities/PurgeNote/{given}"),
        ADMIN,
        "",
    );
    assert_eq!((status, &note["userId"]), (200, &json!("bob")), "{note}");

    // An export that cannot read the user row says so.
    let export = || http(port, "POST", "/api/admin/users/dana/export", ADMIN, "").1;
    assert_eq!(export()["errors"], json!([]));
    sql("DROP TABLE \"User\"");
    let errors = export()["errors"].to_string();
    assert!(errors.contains("read User/dana"), "{errors}");
}

/// Each delete of a row of frank adds another one, with a higher id. The
/// purge ends and says that rows are left.
fn check_rows_added_during_purge(
    port: u16,
    sql: &mut dyn FnMut(&str),
    trigger: fn(&str) -> String,
) {
    let endless = |change: &str| trigger(change).replace("PurgeNoteGone", "PurgeNoteEndless");
    sql(&endless(
        "INSERT INTO \"PurgeNote\" (id, \"userId\") \
         SELECT 'f' || OLD.id, 'frank' WHERE OLD.\"userId\" = 'frank';",
    ));
    let add = |id: String| {
        let fields = json!({ "id": id, "userId": "frank", "body": "first" });
        let path = "/api/entities/PurgeNote";
        let (status, made) = http(port, "POST", path, ADMIN, &fields.to_string());
        assert_eq!(status, 201, "{made}");
    };
    // The second time, frank has a row above the ids of the added ones.
    for high in [false, true] {
        // As many rows as one query returns.
        for n in 0..5 {
            add(format!("{n}{}", "7".repeat(39)));
        }
        if high {
            add("f".repeat(40));
        }
        let purge = || http(port, "DELETE", "/api/admin/users/frank/purge", ADMIN, "");
        let (status, purged) = purge();
        assert_eq!(status, 200, "{purged}");
        // Five times one page, or two pages.
        assert_eq!(
            purged["rows_deleted"],
            if high { 50 } else { 25 },
            "{purged}"
        );
        let errors = purged["errors"].to_string();
        assert!(
            errors.contains("PurgeNote: new rows name the user"),
            "{errors}"
        );
        // The writer stops.
        sql(
            "UPDATE \"PurgeNote\" SET \"userId\" = NULL, \"authorId\" = 'frank' \
             WHERE \"userId\" = 'frank'",
        );
        let (_, purged) = purge();
        assert_eq!(purged["errors"], json!([]));
        assert_eq!(purged["rows_deleted"], if high { 6 } else { 5 }, "{purged}");
    }
}

fn environment() {
    static ENV: std::sync::Once = std::sync::Once::new();
    ENV.call_once(|| unsafe {
        std::env::set_var("PYLON_DEV_MODE", "1");
        std::env::set_var("PYLON_ADMIN_TOKEN", ADMIN);
        std::env::set_var("PYLON_QUERY_MAX_LIMIT", "5");
    });
}

fn log_over(store: Arc<dyn ChangeLogStore>, gap_floor: u64) -> ChangeLog {
    ChangeLog::new().with_store(store).with_gap_floor(gap_floor)
}

#[test]
fn a_purge_removes_every_row_and_its_logged_values_on_sqlite() {
    environment();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.db");
    let runtime = Arc::new(Runtime::open(path.to_str().unwrap(), manifest()).unwrap());
    let port = 27_310;
    serve(Arc::clone(&runtime), port);
    // One server owns a SQLite file, so its database is read afresh.
    let store = Arc::new(SqliteChangeLogStore::new(Arc::clone(&runtime)));
    #[derive(Debug)]
    struct Fresh(Arc<SqliteChangeLogStore>);
    impl ChangeLogStore for Fresh {
        fn load_recent(&self, _: usize, _: usize) -> Vec<ChangeEvent> {
            Vec::new()
        }
        fn pull_range(
            &self,
            since: u64,
            limit: usize,
        ) -> Result<Vec<ChangeEvent>, pylon_sync::StoreReadError> {
            self.0.pull_range(since, limit)
        }
        fn head(&self) -> pylon_sync::StoreHead {
            let newest = self.0.load_recent(1, 1).last().map_or(0, |e| e.seq);
            pylon_sync::StoreHead::At(newest)
        }
    }
    check_purge(port, &log_over(Arc::new(Fresh(store)), 0));
    check_changes_during_purge(
        port,
        &mut |sql| runtime.lock_conn_pub().unwrap().execute_batch(sql).unwrap(),
        |change| {
            format!("CREATE TRIGGER \"PurgeNoteGone\" AFTER DELETE ON \"PurgeNote\" BEGIN {change} END;")
        },
    );
}

#[test]
fn a_purge_reaches_the_memory_of_another_server_on_postgres() {
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        return;
    };
    environment();
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    adapter
        .exec_raw(
            "DROP TABLE IF EXISTS \"PurgeNote\", \"PurgeOrg\", \"PurgeOrgMember\", \"User\", pylon_change_log, \
             pylon_change_head, pylon_change_state CASCADE",
        )
        .unwrap();
    let plan = adapter.plan_from_live(&manifest()).unwrap();
    adapter.apply_plan(&plan).unwrap();
    let runtime = Arc::new(Runtime::open_postgres(&url, manifest()).unwrap());
    let port = 27_320;
    serve(runtime, port);
    let other = Arc::new(Runtime::open_postgres(&url, manifest()).unwrap());
    let head = other.bootstrap_change_log().unwrap();
    let store = Arc::new(PgChangeLogStore::new(other));
    check_purge(port, &log_over(store, head.gap_floor));
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    // A member joins while the purge runs: the join holds the org row.
    let org = json!({ "id": "5".repeat(40), "name": "busy", "createdBy": "erin" });
    let (status, org) = http(
        port,
        "POST",
        "/api/entities/PurgeOrg",
        ADMIN,
        &org.to_string(),
    );
    assert_eq!(status, 201, "{org}");
    let id = org["id"].as_str().unwrap();
    client
        .batch_execute(&format!(
            "BEGIN; SELECT 1 FROM \"PurgeOrg\" WHERE id = '{id}' FOR UPDATE; \
             INSERT INTO \"PurgeOrgMember\" (id, \"orgId\", \"userId\", role) \
             VALUES ('busy', '{id}', 'bob', 'member');"
        ))
        .unwrap();
    let purge =
        std::thread::spawn(move || http(port, "DELETE", "/api/admin/users/erin/purge", ADMIN, ""));
    std::thread::sleep(Duration::from_secs(1));
    client.batch_execute("COMMIT").unwrap();
    let (_, purged) = purge.join().unwrap();
    assert_eq!(purged["rows_kept"][0]["id"], id, "{purged}");

    check_changes_during_purge(
        port,
        &mut |sql| client.batch_execute(sql).unwrap(),
        |change| {
            format!(
                "CREATE OR REPLACE FUNCTION \"PurgeNoteGone\"() RETURNS trigger AS $$ \
                 BEGIN {change} RETURN NULL; END $$ LANGUAGE plpgsql; \
                 CREATE TRIGGER \"PurgeNoteGone\" AFTER DELETE ON \"PurgeNote\" \
                 FOR EACH ROW EXECUTE FUNCTION \"PurgeNoteGone\"();"
            )
        },
    );
}
