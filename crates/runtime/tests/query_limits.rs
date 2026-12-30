//! One client query has limits on its rows, groups, includes and time. Over
//! a limit it fails; it never returns a cut result as if it were complete.
//! Runs on SQLite, and on Postgres when `PYLON_TEST_PG_URL` is set.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use pylon_kernel::*;
use pylon_runtime::Runtime;
use serde_json::{json, Value};

const ADMIN_TOKEN: &str = "query_limits_admin";

/// The limits of this test binary. They are read once per process.
fn set_limits() {
    static ENV: Once = Once::new();
    ENV.call_once(|| {
        // SAFETY: once per binary, before the first runtime exists.
        unsafe {
            std::env::set_var("PYLON_QUERY_MAX_LIMIT", "100");
            std::env::set_var("PYLON_QUERY_TIMEOUT_MS", "300");
            std::env::set_var("PYLON_GRAPH_MAX_MB", "1");
            std::env::set_var("PYLON_ADMIN_TOKEN", ADMIN_TOKEN);
            std::env::set_var("PYLON_DEV_MODE", "1");
        }
    });
}

fn field(name: &str, field_type: &str) -> ManifestField {
    ManifestField {
        name: name.into(),
        field_type: field_type.into(),
        optional: true,
        ..Default::default()
    }
}

fn relation(name: &str, target: &str, field: &str, many: bool) -> ManifestRelation {
    ManifestRelation {
        name: name.into(),
        target: target.into(),
        field: field.into(),
        many,
    }
}

fn manifest() -> AppManifest {
    AppManifest {
        manifest_version: MANIFEST_VERSION,
        name: "query-limits".into(),
        version: "0.1.0".into(),
        entities: vec![
            ManifestEntity {
                name: "LimitItem".into(),
                fields: vec![
                    field("team", "string"),
                    field("ownerId", "string"),
                    field("rank", "int"),
                ],
                relations: vec![
                    relation("owner", "LimitOwner", "ownerId", false),
                    relation("peers", "LimitItem", "team", true),
                    relation("typo", "LimitOwner", "team", true),
                ],
                crdt: false,
                ..Default::default()
            },
            ManifestEntity {
                name: "LimitOwner".into(),
                fields: vec![field("bio", "string")],
                crdt: false,
                ..Default::default()
            },
            ManifestEntity {
                name: "LimitDoc".into(),
                fields: vec![
                    field("title", "string"),
                    ManifestField {
                        server_only: true,
                        ..field("embedding", "vector(2)")
                    },
                ],
                crdt: false,
                ..Default::default()
            },
        ],
        policies: vec![ManifestPolicy {
            name: "docs".into(),
            entity: Some("LimitDoc".into()),
            allow_read: Some("true".into()),
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn check_limits(rt: &Runtime) {
    let small = rt.insert("LimitOwner", &json!({ "bio": "short" })).unwrap();
    let large_owner = rt
        .insert("LimitOwner", &json!({ "bio": "x".repeat(20_000) }))
        .unwrap();
    for rank in 0..100 {
        rt.insert(
            "LimitItem",
            &json!({
                "team": format!("t{}", rank / 50),
                "ownerId": if rank < 50 { &small } else { &large_owner },
                "rank": rank,
            }),
        )
        .unwrap();
    }

    // 100 groups is the limit.
    let by_rank = json!({ "count": "*", "groupBy": ["rank"] });
    let groups = rt.aggregate("LimitItem", &by_rank).unwrap();
    assert_eq!(groups["rows"].as_array().unwrap().len(), 100);
    rt.insert("LimitItem", &json!({ "rank": 100 })).unwrap();
    let err = rt.aggregate("LimitItem", &by_rank).unwrap_err();
    assert_eq!(err.code, "TOO_MANY_GROUPS");
    assert!(err.message.contains("PYLON_QUERY_MAX_LIMIT"), "{err:?}");

    // 10 parents with 50 children each fit in 1,000 rows. 50 do not.
    let peers = |limit: u32| {
        rt.query_graph(&json!({
            "LimitItem": { "where": { "team": "t0" }, "limit": limit, "include": { "peers": {} } }
        }))
    };
    let rows = peers(10).unwrap();
    assert_eq!(rows["LimitItem"][9]["peers"].as_array().unwrap().len(), 50);
    let err = peers(50).unwrap_err();
    assert_eq!(err.code, "GRAPH_TOO_LARGE");
    assert!(err.message.contains("PYLON_QUERY_MAX_LIMIT"), "{err:?}");

    // 50 copies of a 20 KB row fit in 1 MB, twice as many do not.
    let owners = |entities: Value| rt.query_graph(&entities);
    let large = json!({ "where": { "ownerId": large_owner }, "include": { "owner": {} } });
    assert!(owners(json!({ "LimitItem": large })).is_ok());
    rt.update(
        "LimitOwner",
        &large_owner,
        &json!({ "bio": "x".repeat(40_000) }),
    )
    .unwrap();
    let err = owners(json!({ "LimitItem": large })).unwrap_err();
    assert_eq!(err.code, "GRAPH_TOO_LARGE");
    assert!(err.message.contains("PYLON_GRAPH_MAX_MB"), "{err:?}");

    let like =
        |n: usize| rt.query_filtered("LimitItem", &json!({ "team": { "$like": "x".repeat(n) } }));
    assert!(like(1_000).unwrap().is_empty());
    assert_eq!(like(1_001).unwrap_err().code, "INVALID_FILTER");
}

/// An include that cannot be read fails the query: without it, the rows look
/// as if they had no related rows. `drop_owners` drops the table that the
/// include reads.
fn check_failed_include(rt: &Runtime, drop_owners: impl FnOnce(&str)) {
    let graph = |include: &str| {
        rt.query_graph(&json!({ "LimitItem": { "limit": 1, "include": { include: {} } } }))
    };
    assert!(graph("owner").unwrap()["LimitItem"][0]["owner"].is_object());
    // Declared on a column that the target does not have.
    let row = &graph("typo").unwrap()["LimitItem"][0];
    assert!(row["id"].is_string() && row.get("typo").is_none(), "{row}");
    drop_owners("DROP TABLE \"LimitOwner\"");
    let err = graph("owner").unwrap_err();
    assert!(err.message.contains("LimitOwner"), "{err:?}");
    assert!(graph("peers").is_ok());
}

#[test]
fn sqlite_queries_have_limits() {
    set_limits();
    let rt = Runtime::in_memory(manifest()).unwrap();
    check_limits(&rt);
    check_failed_include(&rt, |sql| {
        rt.lock_conn_pub().unwrap().execute_batch(sql).unwrap()
    });
}

#[test]
fn postgres_queries_have_limits() {
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        eprintln!("skipping: set PYLON_TEST_PG_URL to enable");
        return;
    };
    set_limits();
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    client
        .batch_execute(
            "DROP TABLE IF EXISTS \"LimitItem\", \"LimitOwner\", \"LimitDoc\" CASCADE;
             CREATE TABLE \"LimitItem\" (id TEXT PRIMARY KEY, team TEXT, \"ownerId\" TEXT, rank BIGINT);
             CREATE TABLE \"LimitOwner\" (id TEXT PRIMARY KEY, bio TEXT);
             CREATE TABLE \"LimitDoc\" (id TEXT PRIMARY KEY, title TEXT, embedding BYTEA);",
        )
        .unwrap();
    let rt = Runtime::open_postgres(&url, manifest()).unwrap();
    check_limits(&rt);
    check_failed_include(&rt, |sql| client.batch_execute(sql).unwrap());
}

/// A slow SQLite query ends at the time limit, and the connection serves
/// the next query.
#[test]
fn a_slow_sqlite_query_ends_at_the_time_limit() {
    set_limits();
    let path = std::env::temp_dir().join(format!("pylon-query-limits-{}.db", std::process::id()));
    let rt = Runtime::open(path.to_str().unwrap(), manifest()).unwrap();
    {
        let conn = rt.lock_conn_pub().unwrap();
        conn.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 400000)
             INSERT INTO LimitItem(id, team) SELECT 'r' || i, replace(hex(zeroblob(100)), '0', 'a') FROM n;",
        )
        .unwrap();
    }
    let slow = json!({ "team": { "$like": format!("{}b", "%a".repeat(400)) } });
    let started = Instant::now();
    let results = [
        rt.query_filtered("LimitItem", &slow).map(|_| ()),
        rt.count_filtered("LimitItem", &slow).map(|_| ()),
        rt.count_matching("LimitItem", &slow).map(|_| ()),
        rt.exists_matching("LimitItem", &slow).map(|_| ()),
    ];
    for result in results {
        let err = result.unwrap_err();
        assert_eq!(err.code, "QUERY_TIMEOUT", "{err:?}");
        assert!(err.message.contains("PYLON_QUERY_TIMEOUT_MS"), "{err:?}");
    }
    assert!(started.elapsed() < Duration::from_secs(10));
    let one = rt
        .query_filtered("LimitItem", &json!({ "id": "r1" }))
        .unwrap();
    assert_eq!(one.len(), 1);
    drop(rt);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

fn post(port: u16, path: &str, body: &Value, token: Option<&str>) -> (u16, Value) {
    let body = body.to_string();
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    write!(
        stream,
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{auth}Connection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).ok();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw.as_str(), ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

/// A client sees the order of the hits, not how near each one is.
#[test]
fn a_client_gets_vector_hits_without_scores() {
    set_limits();
    let rt = Arc::new(Runtime::in_memory(manifest()).unwrap());
    for (title, embedding) in [("near", [1.0, 0.0]), ("far", [0.0, 1.0])] {
        rt.insert(
            "LimitDoc",
            &json!({ "title": title, "embedding": embedding }),
        )
        .unwrap();
    }
    let port = loop {
        let base = 20_000 + rand::random::<u16>() % 8_000;
        if (0..4).all(|o| pylon_runtime::listen::port_is_free(base + o)) {
            break base;
        }
    };
    let server = Arc::clone(&rt);
    std::thread::spawn(move || {
        let _ = pylon_runtime::server::start(server, port);
    });
    for _ in 0..200 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let search = |metric: &str, token| {
        post(
            port,
            "/api/vector-search/LimitDoc",
            &json!({ "field": "embedding", "vector": [0.9, 0.1], "metric": metric }),
            token,
        )
    };
    for metric in ["cosine", "l2"] {
        let (status, body) = search(metric, None);
        assert_eq!(status, 200, "{body}");
        let hits = body["hits"].as_array().unwrap();
        assert_eq!(hits[0]["doc"]["title"], "near");
        assert_eq!(hits[1]["doc"]["title"], "far");
        for hit in hits {
            assert!(hit.get("score").is_none(), "{hit}");
        }
    }
    let (status, body) = search("dot", None);
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"]["code"], "INVALID_QUERY");

    let (status, body) = search("dot", Some(ADMIN_TOKEN));
    assert_eq!(status, 200, "{body}");
    assert!(body["hits"][0]["score"].is_number(), "{body}");
}
