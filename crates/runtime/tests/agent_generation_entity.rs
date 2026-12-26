//! The table that records whose rights an agent run executes with, on SQLite
//! and, with `PYLON_TEST_PG_URL` set, on Postgres: a database from before the
//! table gets it on the next open, and one run has one row.

use pylon_kernel::AppManifest;
use pylon_runtime::Runtime;
use serde_json::json;

const ENTITY: &str = "_AgentGeneration";

fn manifest(entity: &str) -> AppManifest {
    serde_json::from_value(json!({
        "manifest_version": 1,
        "name": "agent-generation",
        "version": "0.1.0",
        "entities": [{
            "name": entity,
            "fields": [
                { "name": "status", "type": "string", "optional": false, "unique": false },
            ],
            "indexes": [],
            "relations": []
        }],
        "routes": [], "queries": [], "actions": [], "policies": []
    }))
    .unwrap()
}

fn check(open: impl Fn(AppManifest) -> Runtime) {
    let before = open(manifest("AgentNote"));
    assert!(before.list(ENTITY).is_err(), "only agent apps have it");
    drop(before);

    let rt = open(manifest("AgentRun"));
    let row = json!({
        "runId": "run-1", "streamId": "s1", "userId": "alice", "callerTenant": "org-1",
        "isAdmin": true, "roles": ["owner"],
    });
    let id = rt.insert(ENTITY, &row).unwrap();
    assert!(
        rt.insert(ENTITY, &row).is_err(),
        "one run has one generation"
    );

    let rows = rt
        .query_filtered(ENTITY, &json!({ "runId": "run-1" }))
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["isAdmin"], true);
    assert_eq!(rows[0]["roles"], json!(["owner"]));
    assert_eq!(rows[0]["callerTenant"], "org-1");
    drop(rt);

    // Another server on the same database reads the row.
    let rt = open(manifest("AgentRun"));
    assert_eq!(rt.list(ENTITY).unwrap().len(), 1);
    assert!(rt.delete(ENTITY, &id).unwrap());
    assert!(rt.list(ENTITY).unwrap().is_empty());
}

#[test]
fn sqlite_creates_the_table_and_keeps_the_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.db");
    check(|m| Runtime::open(path.to_str().unwrap(), m).unwrap());
}

#[test]
fn postgres_creates_the_table_and_keeps_the_rows() {
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        eprintln!("skipped: PYLON_TEST_PG_URL is not set");
        return;
    };
    let mut db = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    for table in [ENTITY, "AgentRun", "AgentNote"] {
        db.exec_raw(&format!("DROP TABLE IF EXISTS \"{table}\" CASCADE"))
            .unwrap();
    }
    check(|m| {
        let mut db = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
        let plan = db.plan_from_live(&m).unwrap();
        db.apply_plan(&plan).unwrap();
        Runtime::open_postgres(&url, m).unwrap()
    });
}
