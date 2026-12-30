//! Live-Postgres integration tests for `Runtime::open_postgres`.
//!
//! Skipped unless `PYLON_TEST_PG_URL` is set — CI provisions a throwaway
//! database via `docker compose up postgres` and exports the URL. To run
//! locally:
//!
//! ```sh
//! docker run --rm -d -p 5544:5432 -e POSTGRES_PASSWORD=test \
//!   --name pylon-pg-test postgres:16
//! PYLON_TEST_PG_URL=postgres://postgres:test@localhost:5544/postgres \
//!   cargo test -p pylon-runtime --test postgres_backend -- --test-threads=1
//! ```
//!
//! The `--test-threads=1` is important: tests share one database and
//! truncate via DROP/CREATE between cases.

use pylon_kernel::*;
use pylon_runtime::Runtime;

fn pg_url() -> Option<String> {
    std::env::var("PYLON_TEST_PG_URL").ok()
}

fn empty_manifest() -> AppManifest {
    AppManifest {
        required_env: Vec::new(),
        build: Default::default(),
        shards: Vec::new(),
        services: Vec::new(),
        offline: None,
        manifest_version: 1,
        name: "pg_test".into(),
        version: "1".into(),
        entities: vec![],
        routes: vec![],
        queries: vec![],
        actions: vec![],
        policies: vec![],
        auth: Default::default(),
        llm: Default::default(),
        connections: vec![],
        crons: vec![],
        fonts: vec![],
    }
}

/// A small manifest with one table that has a unique column and an index —
/// enough shape for the fingerprint to have something to hash.
fn fingerprint_manifest() -> AppManifest {
    let field = |name: &str, ty: &str, uniq: bool| ManifestField {
        name: name.into(),
        field_type: ty.into(),
        optional: false,
        unique: uniq,
        crdt: None,
        server_only: false,
        readonly: false,
        default: None,
        enum_values: None,
        encrypted: false,
        sync_omit: false,
        max_length: None,
        unsearchable: false,
    };
    AppManifest {
        entities: vec![ManifestEntity {
            name: "FpProbe".into(),
            fields: vec![
                field("email", "string", true),
                field("label", "string", false),
            ],
            ..Default::default()
        }],
        ..empty_manifest()
    }
}

fn fresh_runtime(url: &str) -> Runtime {
    let manifest = AppManifest {
        entities: vec![ManifestEntity {
            name: "User".into(),
            fields: vec![
                ManifestField {
                    name: "email".into(),
                    field_type: "string".into(),
                    optional: false,
                    unique: true,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                },
                ManifestField {
                    name: "name".into(),
                    field_type: "string".into(),
                    optional: true,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                },
            ],
            indexes: vec![],
            relations: vec![],
            crdt: false,
            sync: true,
            search: None,
            ..Default::default()
        }],
        ..empty_manifest()
    };

    // Apply the schema first via the live adapter so the User table exists.
    // Runtime::open_postgres does NOT run CREATE TABLE — schema is the
    // operator's responsibility on Postgres (via pylon-storage's adapter).
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(url)
        .expect("connect to test postgres");
    // Wipe any previous test rows so cases stay isolated.
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS \"User\" CASCADE");
    let plan = adapter
        .plan_from_live(&manifest)
        .expect("plan against fresh schema");
    adapter.apply_plan(&plan).expect("apply schema");

    Runtime::open_postgres(url, manifest).expect("open postgres runtime")
}

/// Runtimes opened at the same time in one process (tests, tools) each
/// create the CRDT sidecar and `_pylon_fn_calls` tables. The cross-machine
/// boot-DDL lock is held once per process, so without the in-process guard
/// two `CREATE TABLE IF NOT EXISTS` collided in the Postgres catalog
/// (`duplicate key value violates unique constraint "pg_type_typname_nsp_index"`).
#[test]
fn concurrent_opens_in_one_process_bootstrap_without_a_catalog_race() {
    let Some(url) = pg_url() else {
        return;
    };
    for round in 0..5 {
        let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
        client
            .batch_execute(
                "DROP TABLE IF EXISTS _pylon_crdt_snapshots, _pylon_crdt_synthetic, \
                 _pylon_crdt_base, _pylon_crdt_links, _pylon_fn_calls CASCADE",
            )
            .unwrap();
        let opens: Vec<_> = (0..8)
            .map(|_| {
                let url = url.clone();
                std::thread::spawn(move || {
                    Runtime::open_postgres(&url, empty_manifest()).map(|_| ())
                })
            })
            .collect();
        for open in opens {
            if let Err(e) = open.join().unwrap() {
                panic!("round {round}: {}: {}", e.code, e.message);
            }
        }
    }
}

#[test]
fn open_postgres_dispatches_via_url_prefix() {
    let Some(url) = pg_url() else {
        eprintln!("skipping: set PYLON_TEST_PG_URL to enable");
        return;
    };
    let rt = Runtime::open(&url, empty_manifest()).expect("open via Runtime::open");
    assert!(rt.is_postgres());
    assert!(!rt.is_in_memory());
    assert!(rt.db_path().is_none());
    assert_eq!(rt.read_pool_size(), 0);
}

#[test]
fn insert_get_update_delete_roundtrip() {
    let Some(url) = pg_url() else {
        return;
    };
    let rt = fresh_runtime(&url);

    let id = rt
        .insert(
            "User",
            &serde_json::json!({"email": "a@b.com", "name": "Ada"}),
        )
        .expect("insert");
    let row = rt
        .get_by_id("User", &id)
        .expect("get_by_id")
        .expect("row exists");
    assert_eq!(row["email"], "a@b.com");
    assert_eq!(row["name"], "Ada");

    let updated = rt
        .update("User", &id, &serde_json::json!({"name": "Ada Lovelace"}))
        .expect("update");
    assert!(updated);
    let row = rt.get_by_id("User", &id).unwrap().unwrap();
    assert_eq!(row["name"], "Ada Lovelace");

    let deleted = rt.delete("User", &id).expect("delete");
    assert!(deleted);
    assert!(rt.get_by_id("User", &id).unwrap().is_none());
}

#[test]
fn list_after_paginates() {
    let Some(url) = pg_url() else {
        return;
    };
    let rt = fresh_runtime(&url);

    for i in 0..5 {
        rt.insert(
            "User",
            &serde_json::json!({"email": format!("u{i}@x.com"), "name": format!("u{i}")}),
        )
        .unwrap();
    }
    let page = rt.list_after("User", None, 3).unwrap();
    assert_eq!(page.len(), 3);
    let cursor = page.last().unwrap()["id"].as_str().unwrap().to_string();
    let next = rt.list_after("User", Some(&cursor), 10).unwrap();
    assert_eq!(next.len(), 2);
}

#[test]
fn lookup_by_unique_field() {
    let Some(url) = pg_url() else {
        return;
    };
    let rt = fresh_runtime(&url);
    rt.insert(
        "User",
        &serde_json::json!({"email": "lookup@x.com", "name": "L"}),
    )
    .unwrap();
    let row = rt
        .lookup("User", "email", "lookup@x.com")
        .expect("lookup")
        .expect("row");
    assert_eq!(row["email"], "lookup@x.com");
}

#[test]
fn crdt_paths_return_safe_defaults_in_postgres_mode() {
    let Some(url) = pg_url() else {
        return;
    };
    let rt = fresh_runtime(&url);
    use pylon_http::DataStore;

    let id = rt
        .insert(
            "User",
            &serde_json::json!({"email": "c@x.com", "name": "C"}),
        )
        .unwrap();

    // crdt_snapshot returns Ok(None) — same shape as `crdt: false` —
    // so the router degrades to JSON change events without erroring.
    assert_eq!(
        DataStore::crdt_snapshot(&rt, "User", &id).unwrap(),
        None,
        "PG runtime should report no snapshot, not an error"
    );
    // crdt_apply_update is rejected explicitly so SDKs see a clean
    // NOT_SUPPORTED instead of silently doing the wrong thing.
    let err = DataStore::crdt_apply_update(&rt, "User", &id, &[1, 2, 3], &|_| Ok(())).unwrap_err();
    assert_eq!(err.code, "NOT_SUPPORTED");
}

#[test]
fn typed_columns_roundtrip_correctly() {
    // Regression: previously the PG insert path collapsed every JSON
    // value to String, so INTEGER / BOOLEAN / TIMESTAMPTZ columns either
    // broke or stored stringified garbage, and JSON `null` became `""`.
    let Some(url) = pg_url() else {
        return;
    };

    let manifest = AppManifest {
        entities: vec![ManifestEntity {
            name: "Typed".into(),
            fields: vec![
                ManifestField {
                    name: "count".into(),
                    field_type: "int".into(),
                    optional: false,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                },
                ManifestField {
                    name: "active".into(),
                    field_type: "bool".into(),
                    optional: false,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                },
                ManifestField {
                    name: "score".into(),
                    field_type: "float".into(),
                    optional: false,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                },
                ManifestField {
                    name: "ownerId".into(),
                    field_type: "string".into(),
                    optional: true,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                },
            ],
            indexes: vec![],
            relations: vec![],
            crdt: false,
            sync: true,
            search: None,
            ..Default::default()
        }],
        ..empty_manifest()
    };

    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    adapter
        .exec_raw("DROP TABLE IF EXISTS \"Typed\" CASCADE")
        .unwrap();
    let plan = adapter.plan_from_live(&manifest).unwrap();
    adapter.apply_plan(&plan).unwrap();

    let rt = Runtime::open_postgres(&url, manifest).unwrap();
    let id = rt
        .insert(
            "Typed",
            // Magic number unrelated to PI — clippy's approximate-PI lint
            // false-positives on 3.14, but here it's just a representative
            // float. Use a value that doesn't trip the heuristic.
            &serde_json::json!({"count": 42, "active": true, "score": 2.5, "ownerId": "owner_a"}),
        )
        .expect("typed insert");
    let row = rt.get_by_id("Typed", &id).unwrap().unwrap();
    // PG returns numeric columns as JSON numbers, not strings.
    assert_eq!(row["count"], 42);
    assert_eq!(row["active"], true);
    // Float comparison via JSON: assert it's a number, value within epsilon.
    assert!((row["score"].as_f64().unwrap() - 2.5).abs() < 1e-9);
    assert_eq!(row["ownerId"], "owner_a");

    // Now `unlink` the FK by setting it to null. The previous string-collapse
    // path stored "" instead — verify the field actually becomes JSON null.
    let updated = rt
        .update("Typed", &id, &serde_json::json!({"ownerId": null}))
        .expect("update with null");
    assert!(updated);
    let row = rt.get_by_id("Typed", &id).unwrap().unwrap();
    assert!(
        row["ownerId"].is_null(),
        "ownerId should be SQL NULL after update with null, got {:?}",
        row["ownerId"]
    );

    // `{ field: null }` is IS NULL and `{ $not: null }` IS NOT NULL. Bound
    // as `= $1` with a NULL parameter, the first matched nothing.
    rt.insert(
        "Typed",
        &serde_json::json!({"count": 1, "active": false, "score": 1.0, "ownerId": "owner_b"}),
    )
    .unwrap();
    let unset = rt
        .query_filtered("Typed", &serde_json::json!({"ownerId": null}))
        .expect("null filter");
    assert_eq!(unset.len(), 1);
    assert_eq!(unset[0]["id"], serde_json::json!(id));
    let set = rt
        .query_filtered("Typed", &serde_json::json!({"ownerId": {"$not": null}}))
        .expect("$not null filter");
    assert_eq!(set.len(), 1);
    assert_eq!(set[0]["ownerId"], "owner_b");
}

#[test]
fn query_filtered_supports_not_and_in() {
    let Some(url) = pg_url() else {
        return;
    };
    let rt = fresh_runtime(&url);
    for i in 0..5 {
        rt.insert(
            "User",
            &serde_json::json!({"email": format!("p{i}@x.com"), "name": format!("p{i}")}),
        )
        .unwrap();
    }
    let not_p2 = rt
        .query_filtered("User", &serde_json::json!({"email": {"$not": "p2@x.com"}}))
        .expect("$not filter");
    assert_eq!(not_p2.len(), 4);
    assert!(not_p2
        .iter()
        .all(|row| row["email"].as_str().unwrap() != "p2@x.com"));

    let in_set = rt
        .query_filtered(
            "User",
            &serde_json::json!({"email": {"$in": ["p1@x.com", "p3@x.com"]}}),
        )
        .expect("$in filter");
    assert_eq!(in_set.len(), 2);
}

#[test]
fn count_matching_counts_every_match_and_ignores_paging() {
    let Some(url) = pg_url() else {
        return;
    };
    let rt = fresh_runtime(&url);
    for i in 0..12 {
        let name = if i < 5 { Some("early") } else { None };
        rt.insert(
            "User",
            &serde_json::json!({"email": format!("c{i:02}@x.com"), "name": name}),
        )
        .unwrap();
    }
    let count = |filter: serde_json::Value| rt.count_matching("User", &filter).unwrap();
    assert_eq!(count(serde_json::json!({})), 12);
    assert_eq!(count(serde_json::json!({"name": "early"})), 5);
    assert_eq!(count(serde_json::json!({"name": null})), 7);
    assert_eq!(
        count(serde_json::json!({"email": {"$gte": "c10@x.com"}})),
        2
    );
    assert_eq!(
        count(serde_json::json!({"email": {"$in": ["c00@x.com", "c11@x.com", "x"]}})),
        2
    );
    assert_eq!(count(serde_json::json!({"email": {"$in": []}})), 0);
    // Paging and order belong to `query`. The count is of every match.
    assert_eq!(
        count(serde_json::json!({
            "name": null,
            "$limit": 2,
            "$offset": 3,
            "$order": {"email": "desc"},
        })),
        7
    );
    let err = rt
        .count_matching("User", &serde_json::json!({"bad_col": "x"}))
        .unwrap_err();
    assert_eq!(err.code, "UNKNOWN_COLUMN");
}

#[test]
fn aggregate_count_and_groupby_work_on_postgres() {
    let Some(url) = pg_url() else {
        return;
    };
    let rt = fresh_runtime(&url);
    for (email, name) in [
        ("a@x.com", "Alice"),
        ("b@x.com", "Bob"),
        ("c@x.com", "Alice"),
    ] {
        rt.insert("User", &serde_json::json!({"email": email, "name": name}))
            .unwrap();
    }
    // Count total — was returning NOT_SUPPORTED before the PG aggregate impl landed.
    let total = rt
        .aggregate("User", &serde_json::json!({"count": "*"}))
        .expect("aggregate count");
    assert_eq!(total["rows"][0]["count"], 3);

    // Group by name — should yield two buckets (Alice: 2, Bob: 1).
    let by_name = rt
        .aggregate(
            "User",
            &serde_json::json!({"count": "*", "groupBy": ["name"]}),
        )
        .expect("aggregate groupBy");
    let rows = by_name["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
}

#[test]
fn search_on_entity_without_search_config_errors_clearly() {
    use pylon_http::DataStore;
    let Some(url) = pg_url() else {
        return;
    };
    let rt = fresh_runtime(&url);
    // The User entity in `fresh_runtime` declares no `search:` config.
    // The PG search path now rejects with `SEARCH_NOT_CONFIGURED` —
    // same shape as the SQLite path so callers can branch on the
    // code rather than the backend.
    let err = DataStore::search(&rt, "User", &serde_json::json!({"query": "x"})).unwrap_err();
    assert_eq!(err.code, "SEARCH_NOT_CONFIGURED");

    // `$search` inside query_filtered references a `_fts_<entity>`
    // table the planner only creates for searchable entities. On a
    // non-searchable entity the planner emits no shadow table, so
    // the operator hits PG with a missing-table error. Surfaced as
    // PG_QUERY_FAILED, which the SDK can map back to a clear message.
    let err = rt
        .query_filtered("User", &serde_json::json!({"$search": "anything"}))
        .unwrap_err();
    assert!(
        err.code == "PG_QUERY_FAILED" || err.code.contains("FTS"),
        "expected a clear error referencing the missing FTS table; got: {err:?}"
    );
}

#[test]
fn transact_uses_real_postgres_transaction() {
    let Some(url) = pg_url() else {
        return;
    };
    let rt = fresh_runtime(&url);
    use pylon_http::DataStore;

    let ops = vec![
        serde_json::json!({"op":"insert","entity":"User","data":{"email":"tx1@x.com"}}),
        serde_json::json!({"op":"insert","entity":"User","data":{"email":"tx2@x.com"}}),
    ];
    let (ok, results) = DataStore::transact(&rt, &ops).unwrap();
    assert!(ok);
    assert_eq!(results.len(), 2);
    assert!(rt.lookup("User", "email", "tx1@x.com").unwrap().is_some());
    assert!(rt.lookup("User", "email", "tx2@x.com").unwrap().is_some());
}

#[test]
fn alter_field_drops_not_null_when_manifest_makes_field_optional() {
    // Regression: pylon-cloud's User entity made `avatarColor` optional
    // after the framework's OAuth handler started failing
    // USER_CREATE_FAILED on a NOT NULL violation. Before AlterField,
    // the manifest change was a no-op against the live PG schema —
    // operators had to drop NOT NULL by hand. This test pushes the
    // BEFORE schema, then re-plans against the AFTER manifest, and
    // confirms the existing column is altered (no rebuild, no data loss).
    let Some(url) = pg_url() else {
        return;
    };

    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS \"AlterTest\" CASCADE");

    let with_required = AppManifest {
        entities: vec![ManifestEntity {
            name: "AlterTest".into(),
            fields: vec![ManifestField {
                name: "color".into(),
                field_type: "string".into(),
                optional: false,
                unique: false,
                crdt: None,
                server_only: false,
                readonly: false,
                default: None,
                enum_values: None,
                encrypted: false,
                sync_omit: false,
                max_length: None,
                unsearchable: false,
            }],
            indexes: vec![],
            relations: vec![],
            crdt: false,
            sync: true,
            search: None,
            ..Default::default()
        }],
        ..empty_manifest()
    };
    let plan = adapter.plan_from_live(&with_required).unwrap();
    adapter.apply_plan(&plan).unwrap();

    // Insert a row that satisfies NOT NULL — proves the column starts
    // out required, otherwise the assertion below is meaningless.
    adapter
        .exec_raw("INSERT INTO \"AlterTest\" (id, color) VALUES ('row1', 'red')")
        .unwrap();

    // Now flip the manifest: color is optional. Re-plan against the
    // live schema and confirm the diff is one AlterField op.
    let with_optional = AppManifest {
        entities: vec![ManifestEntity {
            name: "AlterTest".into(),
            fields: vec![ManifestField {
                name: "color".into(),
                field_type: "string".into(),
                optional: true,
                unique: false,
                crdt: None,
                server_only: false,
                readonly: false,
                default: None,
                enum_values: None,
                encrypted: false,
                sync_omit: false,
                max_length: None,
                unsearchable: false,
            }],
            indexes: vec![],
            relations: vec![],
            crdt: false,
            sync: true,
            search: None,
            ..Default::default()
        }],
        ..empty_manifest()
    };
    let next_plan = adapter.plan_from_live(&with_optional).unwrap();
    let alter_count = next_plan
        .operations
        .iter()
        .filter(|op| matches!(op, pylon_storage::SchemaOperation::AlterField { .. }))
        .count();
    assert_eq!(
        alter_count, 1,
        "expected exactly one AlterField op, got plan: {:?}",
        next_plan.operations
    );
    adapter.apply_plan(&next_plan).unwrap();

    // The previously-required column should now accept NULL. The
    // existing row stays intact (no table rebuild).
    adapter
        .exec_raw("INSERT INTO \"AlterTest\" (id, color) VALUES ('row2', NULL)")
        .expect("INSERT NULL should now succeed against the optional column");
    adapter
        .exec_raw("UPDATE \"AlterTest\" SET color = NULL WHERE id = 'row1'")
        .expect("UPDATE to NULL should succeed");
}

#[test]
fn alter_field_set_not_null_succeeds_when_data_compatible() {
    // The reverse direction: optional → required. Postgres only accepts
    // SET NOT NULL when every row already has a non-null value, so we
    // pre-populate, then re-plan, then apply. The framework's job is
    // to emit the right SQL — operators are responsible for ensuring
    // the data satisfies the new constraint before applying.
    let Some(url) = pg_url() else {
        return;
    };

    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS \"TightenTest\" CASCADE");

    let optional = AppManifest {
        entities: vec![ManifestEntity {
            name: "TightenTest".into(),
            fields: vec![ManifestField {
                name: "name".into(),
                field_type: "string".into(),
                optional: true,
                unique: false,
                crdt: None,
                server_only: false,
                readonly: false,
                default: None,
                enum_values: None,
                encrypted: false,
                sync_omit: false,
                max_length: None,
                unsearchable: false,
            }],
            indexes: vec![],
            relations: vec![],
            crdt: false,
            sync: true,
            search: None,
            ..Default::default()
        }],
        ..empty_manifest()
    };
    let initial_plan = adapter.plan_from_live(&optional).unwrap();
    adapter.apply_plan(&initial_plan).unwrap();
    adapter
        .exec_raw("INSERT INTO \"TightenTest\" (id, name) VALUES ('a', 'something')")
        .unwrap();

    let required = AppManifest {
        entities: vec![ManifestEntity {
            name: "TightenTest".into(),
            fields: vec![ManifestField {
                name: "name".into(),
                field_type: "string".into(),
                optional: false,
                unique: false,
                crdt: None,
                server_only: false,
                readonly: false,
                default: None,
                enum_values: None,
                encrypted: false,
                sync_omit: false,
                max_length: None,
                unsearchable: false,
            }],
            indexes: vec![],
            relations: vec![],
            crdt: false,
            sync: true,
            search: None,
            ..Default::default()
        }],
        ..empty_manifest()
    };
    let plan = adapter.plan_from_live(&required).unwrap();
    adapter.apply_plan(&plan).unwrap();

    // INSERT NULL should now fail.
    let err = adapter
        .exec_raw("INSERT INTO \"TightenTest\" (id, name) VALUES ('b', NULL)")
        .unwrap_err();
    assert!(
        err.message.to_lowercase().contains("null"),
        "expected NOT NULL violation, got: {}",
        err.message
    );
}

#[test]
fn timestamptz_binds_iso_string_correctly() {
    // Regression: the OAuth callback writes ISO 8601 strings into
    // TIMESTAMPTZ columns (User.createdAt / User.emailVerified). The
    // earlier impl bound the raw ASCII bytes through &str::to_sql,
    // which Postgres rejected with "incorrect binary data format in
    // bind parameter N." This test pushes through the same code path
    // (Runtime::insert against an entity with datetime fields) and
    // confirms the row lands without a wire-format error.
    let Some(url) = pg_url() else {
        return;
    };

    let manifest = AppManifest {
        entities: vec![ManifestEntity {
            name: "TsTest".into(),
            fields: vec![
                ManifestField {
                    name: "label".into(),
                    field_type: "string".into(),
                    optional: false,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                },
                ManifestField {
                    name: "createdAt".into(),
                    field_type: "datetime".into(),
                    optional: false,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                },
                ManifestField {
                    name: "verifiedAt".into(),
                    field_type: "datetime".into(),
                    optional: true,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                },
            ],
            indexes: vec![],
            relations: vec![],
            crdt: false,
            sync: true,
            search: None,
            ..Default::default()
        }],
        ..empty_manifest()
    };

    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    adapter
        .exec_raw("DROP TABLE IF EXISTS \"TsTest\" CASCADE")
        .unwrap();
    let plan = adapter.plan_from_live(&manifest).unwrap();
    adapter.apply_plan(&plan).unwrap();

    let rt = Runtime::open_postgres(&url, manifest).unwrap();
    let id = rt
        .insert(
            "TsTest",
            &serde_json::json!({
                "label": "row1",
                "createdAt": "2026-04-29T14:28:34Z",
                "verifiedAt": serde_json::Value::Null,
            }),
        )
        .expect("TIMESTAMPTZ insert should succeed");

    let row = rt.get_by_id("TsTest", &id).unwrap().unwrap();
    assert_eq!(row["label"], "row1");
    // PG returns timestamps as ISO strings via row_to_json — exact
    // format may differ (with/without 'T' / fractional seconds) but
    // the year + month + day must round-trip.
    let created = row["createdAt"]
        .as_str()
        .expect("createdAt should round-trip as a string");
    assert!(
        created.starts_with("2026-04-29"),
        "expected createdAt to start with 2026-04-29, got {created:?}"
    );
    assert!(
        row["verifiedAt"].is_null(),
        "nullable TIMESTAMPTZ should round-trip as JSON null, got {:?}",
        row["verifiedAt"]
    );

    // Milliseconds survive a round trip, as on SQLite. Before, every read
    // formatted to whole seconds, so `...34.789Z` came back `...34Z`.
    rt.update(
        "TsTest",
        &id,
        &serde_json::json!({"verifiedAt": "2026-04-29T14:28:34.789Z"}),
    )
    .unwrap();
    let row = rt.get_by_id("TsTest", &id).unwrap().unwrap();
    // Datetimes read back in the stored form: UTC, three fractional
    // digits, the same string SQLite returns for the same write.
    assert_eq!(row["createdAt"], "2026-04-29T14:28:34.000Z");
    assert_eq!(row["verifiedAt"], "2026-04-29T14:28:34.789Z");
    let found = rt
        .query_filtered(
            "TsTest",
            &serde_json::json!({"verifiedAt": "2026-04-29T14:28:34.789Z"}),
        )
        .unwrap();
    assert_eq!(found.len(), 1, "a filter on the exact millisecond value");
    assert_eq!(found[0]["verifiedAt"], "2026-04-29T14:28:34.789Z");
}

#[test]
fn query_filtered_like_substring_match_matches_sqlite() {
    // Codex P2: `$like: "ann"` was substring-matching on SQLite (wraps
    // in %...%) but exact-pattern-matching on PG (forwarded literally).
    // Now the PG path wraps too — `{name: $like "ann"}` finds "Joanne".
    let Some(url) = pg_url() else {
        return;
    };
    let rt = fresh_runtime(&url);
    rt.insert(
        "User",
        &serde_json::json!({"email": "j@x.com", "name": "Joanne"}),
    )
    .unwrap();
    rt.insert(
        "User",
        &serde_json::json!({"email": "b@x.com", "name": "Bob"}),
    )
    .unwrap();
    let hits = rt
        .query_filtered("User", &serde_json::json!({"name": {"$like": "ann"}}))
        .unwrap();
    assert_eq!(
        hits.len(),
        1,
        "expected substring match on Joanne, got {hits:?}"
    );
    assert_eq!(hits[0]["name"], "Joanne");
}

#[test]
fn query_filtered_empty_in_returns_no_rows_no_sql_error() {
    // Codex P2: `$in: []` was emitting `field IN ()` which Postgres
    // rejects as a syntax error. Now short-circuits to FALSE → empty
    // result set, matching the SQLite path's behavior.
    let Some(url) = pg_url() else {
        return;
    };
    let rt = fresh_runtime(&url);
    rt.insert(
        "User",
        &serde_json::json!({"email": "x@x.com", "name": "X"}),
    )
    .unwrap();
    let hits = rt
        .query_filtered("User", &serde_json::json!({"email": {"$in": []}}))
        .expect("empty $in should not fail with a SQL error");
    assert_eq!(hits.len(), 0);
    // An operator that would add no condition is an error, not every row.
    let err = rt
        .query_filtered("User", &serde_json::json!({"email": {"$nin": ["x@x.com"]}}))
        .unwrap_err();
    assert_eq!(err.code, "INVALID_FILTER");
}

#[test]
fn query_filtered_default_order_by_id_matches_sqlite() {
    // Codex P2: SQLite filtered queries defaulted to ORDER BY id, PG
    // had no default order — same query returned rows in different
    // orders across backends. Now both default to ORDER BY id.
    let Some(url) = pg_url() else {
        return;
    };
    let rt = fresh_runtime(&url);
    let mut ids = Vec::new();
    for i in 0..5 {
        ids.push(
            rt.insert(
                "User",
                &serde_json::json!({"email": format!("o{i}@x.com"), "name": format!("o{i}")}),
            )
            .unwrap(),
        );
    }
    let hits = rt.query_filtered("User", &serde_json::json!({})).unwrap();
    let returned_ids: Vec<&str> = hits.iter().map(|r| r["id"].as_str().unwrap()).collect();
    let mut sorted = ids.clone();
    sorted.sort();
    let expected: Vec<&str> = sorted.iter().map(|s| s.as_str()).collect();
    assert_eq!(
        returned_ids, expected,
        "rows should come back in id order without explicit $order"
    );
}

// ---------------------------------------------------------------------------
// CRDT integration — exercises PgLoroStore + sidecar table + reprojection
// ---------------------------------------------------------------------------

fn crdt_runtime(url: &str) -> Runtime {
    let manifest = crdt_manifest();
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(url)
        .expect("connect to test postgres");
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS \"Note\" CASCADE");
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS _pylon_crdt_snapshots CASCADE");
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS _pylon_crdt_updates CASCADE");
    let plan = adapter
        .plan_from_live(&manifest)
        .expect("plan against fresh schema");
    adapter.apply_plan(&plan).expect("apply schema");
    Runtime::open_postgres(url, manifest).expect("open postgres runtime")
}

/// Another runtime on the database `crdt_runtime` set up, as a second
/// machine would open it: nothing dropped, nothing cached.
fn crdt_runtime_existing(url: &str) -> Runtime {
    Runtime::open_postgres(url, crdt_manifest()).expect("open postgres runtime")
}

fn crdt_manifest() -> AppManifest {
    AppManifest {
        entities: vec![ManifestEntity {
            name: "Note".into(),
            fields: vec![
                ManifestField {
                    name: "title".into(),
                    field_type: "string".into(),
                    optional: false,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                },
                ManifestField {
                    name: "body".into(),
                    field_type: "string".into(),
                    optional: true,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                },
            ],
            indexes: vec![],
            relations: vec![],
            // crdt: true opts the entity into the LoroDoc projection
            // path. Default field shape is LWW, which we exercise here.
            crdt: true,
            sync: true,
            search: None,
            ..Default::default()
        }],
        ..empty_manifest()
    }
}

#[test]
fn crdt_snapshot_roundtrips_on_postgres() {
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_http::DataStore;
    let rt = crdt_runtime(&url);
    let id = rt
        .insert(
            "Note",
            &serde_json::json!({"title": "hello", "body": "world"}),
        )
        .unwrap();

    // Snapshot returns the encoded LoroDoc bytes — non-empty after a
    // CRDT-mode insert because the apply_patch ran in the PG path.
    let snap = DataStore::crdt_snapshot(&rt, "Note", &id)
        .expect("crdt_snapshot")
        .expect("Some(snap)");
    assert!(
        !snap.is_empty(),
        "snapshot should be non-empty after insert"
    );

    // Sidecar row exists.
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let row = client
        .query_one(
            "SELECT COUNT(*) FROM _pylon_crdt_snapshots WHERE entity = 'Note' AND row_id = $1",
            &[&id],
        )
        .expect("sidecar count");
    let count: i64 = row.get(0);
    assert_eq!(count, 1);
}

fn title_of(doc: &pylon_crdt::loro::LoroDoc) -> String {
    match pylon_crdt::root_map(doc).get("title") {
        Some(pylon_crdt::loro::ValueOrContainer::Value(pylon_crdt::loro::LoroValue::String(s))) => {
            s.to_string()
        }
        other => panic!("title: {other:?}"),
    }
}

/// A CRDT edit appends its ops to the row's update log instead of
/// rewriting the snapshot; another runtime (another machine) reads the
/// snapshot plus the log; past the log's limit the next edit folds it into
/// a new snapshot.
#[test]
fn crdt_edits_append_to_the_update_log_on_postgres() {
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_http::DataStore;
    let rt = crdt_runtime(&url);
    let id = rt
        .insert("Note", &serde_json::json!({"title": "v0", "body": "b"}))
        .unwrap();
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let stored = |client: &mut postgres::Client| -> (Vec<u8>, i64, i64) {
        let row = client
            .query_one(
                "SELECT s.snapshot, s.log_count, \
                        (SELECT count(*) FROM _pylon_crdt_updates u \
                         WHERE u.entity = s.entity AND u.row_id = s.row_id) \
                 FROM _pylon_crdt_snapshots s WHERE s.entity = 'Note' AND s.row_id = $1",
                &[&id],
            )
            .unwrap();
        (row.get(0), row.get(1), row.get(2))
    };
    let (first, count, rows) = stored(&mut client);
    assert_eq!((count, rows), (0, 0), "the first write is a snapshot");

    for i in 1..=3 {
        rt.update("Note", &id, &serde_json::json!({"title": format!("v{i}")}))
            .unwrap();
    }
    let (snapshot, count, rows) = stored(&mut client);
    assert_eq!((count, rows), (3, 3));
    assert_eq!(snapshot, first, "appends leave the snapshot as it was");

    // Another runtime on the same database: nothing cached, so it reads
    // the snapshot and the log.
    let other = crdt_runtime_existing(&url);
    let snap = DataStore::crdt_snapshot(&other, "Note", &id)
        .unwrap()
        .unwrap();
    let doc = pylon_crdt::loro::LoroDoc::new();
    pylon_crdt::apply_update(&doc, &snap).unwrap();
    assert_eq!(title_of(&doc), "v3");
    assert_eq!(
        other.get_by_id("Note", &id).unwrap().unwrap()["title"],
        "v3"
    );

    // Past the limit the log folds into a new snapshot.
    for i in 4..=110 {
        rt.update("Note", &id, &serde_json::json!({"title": format!("v{i}")}))
            .unwrap();
    }
    let (snapshot, count, rows) = stored(&mut client);
    assert!(count < 100 && count == rows, "{count} {rows}");
    assert_ne!(snapshot, first);
    let snap = DataStore::crdt_snapshot(&crdt_runtime_existing(&url), "Note", &id)
        .unwrap()
        .unwrap();
    let doc = pylon_crdt::loro::LoroDoc::new();
    pylon_crdt::apply_update(&doc, &snap).unwrap();
    assert_eq!(title_of(&doc), "v110");
}

#[test]
fn crdt_insert_failure_rolls_back_snapshot() {
    // Atomicity regression: a failed entity insert must not leave a
    // stale snapshot in `_pylon_crdt_snapshots`. Pre-fix the snapshot
    // landed in autocommit before the insert ran, so a CHECK / FK /
    // type-cast violation on the entity row would orphan the snapshot.
    let Some(url) = pg_url() else {
        return;
    };
    let rt = crdt_runtime(&url);
    // Force the entity insert to fail with an unknown column. Anything
    // that breaks the SQL after `apply_patch` succeeds works as the
    // probe; this is the easiest one to trigger from outside.
    let bad_insert = rt.insert(
        "Note",
        &serde_json::json!({"title": "x", "definitely_not_a_column": 1}),
    );
    assert!(bad_insert.is_err(), "insert should have failed");

    // Sidecar must have NO row for any Note id — the failed insert's
    // snapshot was rolled back along with the row write.
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let count: i64 = client
        .query_one(
            "SELECT COUNT(*) FROM _pylon_crdt_snapshots WHERE entity = 'Note'",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        count, 0,
        "failed entity insert must roll back the CRDT snapshot too"
    );
}

#[test]
fn crdt_apply_update_reprojects_to_postgres_row() {
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_http::DataStore;
    let rt = crdt_runtime(&url);
    let id = rt
        .insert("Note", &serde_json::json!({"title": "v1", "body": ""}))
        .unwrap();

    // Take the current snapshot so we can build a remote update from
    // a divergent LoroDoc and feed it back through `crdt_apply_update`.
    // The simplest divergent op: another LoroDoc applies a different
    // title, exports its update, and we ship that to the runtime.
    use pylon_crdt::{encode_snapshot, loro::LoroDoc, root_map};
    let snap = DataStore::crdt_snapshot(&rt, "Note", &id).unwrap().unwrap();
    let peer = LoroDoc::new();
    pylon_crdt::apply_update(&peer, &snap).unwrap();
    // The Pylon CRDT shape stores fields in a root map keyed `"row"` —
    // matching what `pylon_crdt::root_map` returns. Insert directly
    // there so the projection picks up our new value.
    root_map(&peer).insert("title", "v2-from-peer").unwrap();
    peer.commit();
    let update = encode_snapshot(&peer);

    let new_snap = DataStore::crdt_apply_update(&rt, "Note", &id, &update, &|_| Ok(()))
        .expect("crdt_apply_update");
    assert!(!new_snap.is_empty());

    // The materialized row's title column should now reflect the
    // peer's value because crdt_apply_update re-projects into PG.
    let row = rt.get_by_id("Note", &id).unwrap().unwrap();
    assert_eq!(row["title"], "v2-from-peer");
}

// ---------------------------------------------------------------------------
// FTS integration — exercises pg_search create + maintenance + run_search
// ---------------------------------------------------------------------------

fn fts_manifest() -> AppManifest {
    AppManifest {
        entities: vec![ManifestEntity {
            name: "Product".into(),
            fields: vec![
                ManifestField {
                    name: "name".into(),
                    field_type: "string".into(),
                    optional: false,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                },
                ManifestField {
                    name: "description".into(),
                    field_type: "string".into(),
                    optional: true,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                },
                ManifestField {
                    name: "brand".into(),
                    field_type: "string".into(),
                    optional: false,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                },
            ],
            indexes: vec![],
            relations: vec![],
            crdt: false,
            sync: true,
            search: Some(ManifestSearchConfig {
                text: vec!["name".into(), "description".into()],
                facets: vec!["brand".into()],
                sortable: vec![],
                language: None,
            }),
            ..Default::default()
        }],
        ..empty_manifest()
    }
}

fn fts_runtime(url: &str) -> Runtime {
    let manifest = fts_manifest();
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(url)
        .expect("connect to test postgres");
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS \"_fts_Product\" CASCADE");
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS \"Product\" CASCADE");
    let plan = adapter
        .plan_from_live(&manifest)
        .expect("plan against fresh schema");
    adapter.apply_plan(&plan).expect("apply schema");
    Runtime::open_postgres(url, manifest).expect("open postgres runtime")
}

#[test]
fn fts_insert_writes_fts_shadow_row_on_postgres() {
    let Some(url) = pg_url() else {
        return;
    };
    let rt = fts_runtime(&url);
    let _id = rt
        .insert(
            "Product",
            &serde_json::json!({
                "name": "Atlas runner",
                "description": "lightweight trail shoe",
                "brand": "Atlas",
            }),
        )
        .unwrap();

    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let row = client
        .query_one("SELECT COUNT(*) FROM \"_fts_Product\"", &[])
        .expect("fts shadow row count");
    let count: i64 = row.get(0);
    assert_eq!(count, 1, "FTS shadow row should exist after insert");
}

#[test]
fn aggregate_inside_pg_mutation_tx_sees_pending_writes() {
    // Regression: PgTxStore::aggregate previously returned
    // NOT_SUPPORTED_IN_TX. The fix wires the same SQL builder the
    // non-tx path uses so aggregates inside a TS mutation handler
    // run through the held tx and see the handler's own pending
    // writes.
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_storage::pg_datastore::PostgresDataStore;
    let _ = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url)
        .unwrap()
        .exec_raw("DROP TABLE IF EXISTS \"User\" CASCADE");
    let rt = fresh_runtime(&url);
    let store: &PostgresDataStore = rt.pg_data_store_for_tests();
    let count = store
        .with_transaction::<_, serde_json::Value, pylon_http::DataError>(|s| {
            s.insert(
                "User",
                &serde_json::json!({"email": "a@x.com", "name": "a"}),
            )?;
            s.insert(
                "User",
                &serde_json::json!({"email": "b@x.com", "name": "b"}),
            )?;
            // Aggregate runs through the held tx — must see both
            // pending inserts even though they haven't committed yet.
            s.aggregate("User", &serde_json::json!({"count": "*"}))
        })
        .expect("aggregate inside tx should succeed");
    assert_eq!(count["rows"][0]["count"], 2);
}

#[test]
fn crdt_update_on_missing_row_rolls_back_snapshot() {
    // Codex regression: previously apply_patch persisted a snapshot
    // before tx_update ran. If tx_update found no row, the snapshot
    // committed alone — orphaned state pointing at a non-existent
    // row. The fix: tx_update returning false bubbles up as
    // ENTITY_NOT_FOUND so the with_transaction_raw closure rolls back.
    let Some(url) = pg_url() else {
        return;
    };
    let rt = crdt_runtime(&url);
    let updated = rt
        .update("Note", "no-such-id", &serde_json::json!({"title": "ghost"}))
        .expect("update returns Ok(false), not an error");
    assert!(!updated);

    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let count: i64 = client
        .query_one(
            "SELECT COUNT(*) FROM _pylon_crdt_snapshots WHERE entity = 'Note' AND row_id = 'no-such-id'",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        count, 0,
        "no snapshot should have been committed for a missing row"
    );
}

#[test]
fn pg_transact_maintains_fts_shadow() {
    // Codex regression: PG /api/transact bypassed tx_insert so FTS
    // shadow rows weren't maintained for batched admin writes. Now
    // PostgresDataStore::transact runs each op through tx_insert/
    // tx_update/tx_delete so FTS stays in sync.
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_http::DataStore;
    let rt = fts_runtime(&url);
    let store = rt.pg_data_store_for_tests();
    let (_committed, results) = store
        .transact(&[serde_json::json!({
            "op": "insert",
            "entity": "Product",
            "data": {
                "name": "tx-batched",
                "description": "lands via /api/transact",
                "brand": "Atlas",
            }
        })])
        .expect("transact succeeds");
    let inserted_id = results[0]["id"].as_str().unwrap().to_string();

    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let row = client
        .query_one(
            "SELECT COUNT(*) FROM \"_fts_Product\" WHERE entity_id = $1",
            &[&inserted_id],
        )
        .unwrap();
    let count: i64 = row.get(0);
    assert_eq!(
        count, 1,
        "FTS shadow row must exist after /api/transact insert"
    );
}

#[test]
fn pgtxstore_crdt_hook_persists_sidecar_on_insert() {
    // Codex regression #3: TS mutation handlers go through
    // FnOpsImpl::call PG branch, which constructs a PgTxStore
    // wrapped in PgBufferedTxStore. Pre-fix that wrapper just
    // forwarded insert/update/delete to tx_insert/update/delete
    // without CRDT projection. Now PgTxStore::with_crdt installs
    // PgCrdtHookImpl so writes on crdt:true entities persist the
    // sidecar in the same tx.
    //
    // Direct test: use PostgresDataStore::with_transaction_crdt to
    // simulate what FnOpsImpl does.
    let Some(url) = pg_url() else {
        return;
    };
    let rt = crdt_runtime(&url);
    let id = rt
        .run_in_pg_mutation_tx_for_tests::<_, String, pylon_http::DataError>(|store| {
            store.insert(
                "Note",
                &serde_json::json!({"title": "via-mutation", "body": "x"}),
            )
        })
        .expect("with_transaction_crdt insert");

    // Sidecar row exists.
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let count: i64 = client
        .query_one(
            "SELECT COUNT(*) FROM _pylon_crdt_snapshots WHERE entity = 'Note' AND row_id = $1",
            &[&id],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        count, 1,
        "TS-mutation insert via CRDT hook must create sidecar row"
    );
}

#[test]
fn pg_transact_maintains_crdt_sidecar_for_crdt_entities() {
    // Codex regression #2: /api/transact previously bypassed CRDT
    // maintenance — an insert against a `crdt: true` entity wrote
    // the materialized row but no `_pylon_crdt_snapshots` row, so
    // crdt_snapshot returned an empty doc and binary CRDT broadcasts
    // were silently broken. Now Runtime::transact (the DataStore
    // impl) routes through pg_transact_with_crdt which projects
    // through PgLoroStore for crdt:true entities.
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_http::DataStore;
    let rt = crdt_runtime(&url);
    let (_committed, results) = DataStore::transact(
        &rt,
        &[serde_json::json!({
            "op": "insert",
            "entity": "Note",
            "data": {"title": "from-transact", "body": "via /api/transact"}
        })],
    )
    .expect("transact succeeds");
    let id = results[0]["id"].as_str().unwrap().to_string();

    // Sidecar row exists.
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let count: i64 = client
        .query_one(
            "SELECT COUNT(*) FROM _pylon_crdt_snapshots WHERE entity = 'Note' AND row_id = $1",
            &[&id],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        count, 1,
        "transact insert on crdt:true entity must create sidecar row"
    );

    // crdt_snapshot returns non-empty bytes.
    let snap = DataStore::crdt_snapshot(&rt, "Note", &id).unwrap().unwrap();
    assert!(!snap.is_empty());
}

fn counter_runtime(url: &str) -> Runtime {
    let field = |name: &str, ty: &str, crdt: Option<CrdtAnnotation>| ManifestField {
        name: name.into(),
        field_type: ty.into(),
        optional: false,
        unique: false,
        crdt,
        server_only: false,
        readonly: false,
        default: None,
        enum_values: None,
        encrypted: false,
        sync_omit: false,
        max_length: None,
        unsearchable: false,
    };
    let manifest = AppManifest {
        entities: vec![ManifestEntity {
            name: "Tally".into(),
            fields: vec![
                field("name", "string", None),
                field("likes", "int", Some(CrdtAnnotation::Counter)),
                field("tags", "json", Some(CrdtAnnotation::List)),
            ],
            indexes: vec![],
            relations: vec![],
            crdt: true,
            sync: true,
            search: None,
            ..Default::default()
        }],
        ..empty_manifest()
    };
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(url)
        .expect("connect to test postgres");
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS \"Tally\" CASCADE");
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS _pylon_crdt_snapshots CASCADE");
    let plan = adapter
        .plan_from_live(&manifest)
        .expect("plan against fresh schema");
    adapter.apply_plan(&plan).expect("apply schema");
    Runtime::open_postgres(url, manifest).expect("open postgres runtime")
}

/// A counter update's value is an increment; every Postgres update path
/// stores the counter's total in the row, as the CRDT doc holds it. CI runs
/// this against Postgres (the Postgres job); without PYLON_TEST_PG_URL it
/// does not run.
#[test]
fn pg_counter_updates_store_the_total() {
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_http::DataStore;
    let rt = counter_runtime(&url);
    let id = rt
        .insert(
            "Tally",
            &serde_json::json!({"name": "t", "likes": 3, "tags": ["a"]}),
        )
        .unwrap();
    let likes = |rt: &Runtime| rt.get_by_id("Tally", &id).unwrap().unwrap()["likes"].as_i64();

    rt.update("Tally", &id, &serde_json::json!({"likes": 2}))
        .unwrap();
    assert_eq!(likes(&rt), Some(5), "Runtime::update");

    DataStore::transact(
        &rt,
        &[serde_json::json!({
            "op": "update", "entity": "Tally", "id": id, "data": {"likes": 4}
        })],
    )
    .unwrap();
    assert_eq!(likes(&rt), Some(9), "transact");

    rt.run_in_pg_mutation_tx_for_tests::<_, bool, pylon_http::DataError>(|store| {
        store.update("Tally", &id, &serde_json::json!({"likes": 1}))
    })
    .unwrap();
    assert_eq!(likes(&rt), Some(10), "a mutation's ctx.db.update");

    // A list is stored as the doc holds it, in the JSON form reads parse.
    rt.update("Tally", &id, &serde_json::json!({"tags": ["a", "b"]}))
        .unwrap();
    assert_eq!(
        rt.get_by_id("Tally", &id).unwrap().unwrap()["tags"],
        serde_json::json!(["a", "b"])
    );
}

#[test]
fn pg_update_rejects_id_mutation() {
    // Codex regression: build_update_sql used to include `id` in the
    // SET clause when present in the patch — letting a client move a
    // row out from under its CRDT sidecar / FTS shadow keys. Now it
    // errors with PG_INVALID_UPDATE.
    let Some(url) = pg_url() else {
        return;
    };
    let rt = fresh_runtime(&url);
    let id = rt
        .insert(
            "User",
            &serde_json::json!({"email": "z@x.com", "name": "z"}),
        )
        .unwrap();
    let err = rt
        .update(
            "User",
            &id,
            &serde_json::json!({"id": "different-id", "name": "z2"}),
        )
        .unwrap_err();
    assert_eq!(err.code, "PG_INVALID_UPDATE");
}

#[test]
fn fts_insert_failure_rolls_back_shadow_row() {
    // Atomicity regression: a failed entity insert must not leave a
    // stale FTS shadow row. Pre-fix the FTS apply_insert ran in the
    // same `with_transaction` as the entity insert via PgTxStore, so
    // this is mainly a guard against future refactors that might
    // split them again.
    let Some(url) = pg_url() else {
        return;
    };
    let rt = fts_runtime(&url);
    let bad = rt.insert(
        "Product",
        &serde_json::json!({"name": "x", "definitely_not_a_column": 1}),
    );
    assert!(bad.is_err(), "insert should have failed");

    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let count: i64 = client
        .query_one("SELECT COUNT(*) FROM \"_fts_Product\"", &[])
        .unwrap()
        .get(0);
    assert_eq!(
        count, 0,
        "failed entity insert must roll back the FTS shadow row too"
    );
}

/// Rows written before the `search:` block existed are in the FTS index
/// after the schema adds it and the runtime opens.
#[test]
fn fts_backfills_rows_written_before_search_was_added_on_postgres() {
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_http::DataStore;
    let with_search = {
        let mut m = fts_manifest();
        m.entities[0].name = "Listing".into();
        m
    };
    let without_search = {
        let mut m = with_search.clone();
        m.entities[0].search = None;
        m
    };
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url)
        .expect("connect to test postgres");
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS \"_fts_Listing\" CASCADE");
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS \"Listing\" CASCADE");
    let plan = adapter.plan_from_live(&without_search).unwrap();
    adapter.apply_plan(&plan).unwrap();
    let rt = Runtime::open_postgres(&url, without_search).unwrap();
    for (name, description) in [
        ("Atlas runner", "lightweight trail shoe"),
        ("Summit jacket", "waterproof hiking shell"),
        ("Ridge pack", "trail daypack"),
    ] {
        rt.insert(
            "Listing",
            &serde_json::json!({ "name": name, "description": description, "brand": "Atlas" }),
        )
        .unwrap();
    }
    drop(rt);

    let plan = adapter.plan_from_live(&with_search).unwrap();
    adapter.apply_plan(&plan).unwrap();
    let rt = Runtime::open_postgres(&url, with_search).unwrap();
    let result =
        DataStore::search(&rt, "Listing", &serde_json::json!({ "query": "trail" })).unwrap();
    assert_eq!(result["total"], 2);
    assert!(rt.reconcile_search_indexes().unwrap().is_empty());

    // An update after the backfill re-indexes the row's text.
    let hits = DataStore::search(
        &rt,
        "Listing",
        &serde_json::json!({ "query": "waterproof" }),
    )
    .unwrap();
    let id = hits["hits"][0]["id"].as_str().unwrap().to_string();
    rt.update(
        "Listing",
        &id,
        &serde_json::json!({ "description": "trail rain shell" }),
    )
    .unwrap();
    let result =
        DataStore::search(&rt, "Listing", &serde_json::json!({ "query": "trail" })).unwrap();
    assert_eq!(result["total"], 3);
    let result = DataStore::search(
        &rt,
        "Listing",
        &serde_json::json!({ "query": "waterproof" }),
    )
    .unwrap();
    assert_eq!(result["total"], 0);
}

#[test]
fn fts_search_returns_matched_rows_on_postgres() {
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_http::DataStore;
    let rt = fts_runtime(&url);
    rt.insert(
        "Product",
        &serde_json::json!({
            "name": "Atlas runner",
            "description": "lightweight trail shoe",
            "brand": "Atlas",
        }),
    )
    .unwrap();
    rt.insert(
        "Product",
        &serde_json::json!({
            "name": "Summit jacket",
            "description": "waterproof hiking shell",
            "brand": "Summit",
        }),
    )
    .unwrap();

    let result = DataStore::search(
        &rt,
        "Product",
        &serde_json::json!({
            "query": "trail",
            "facets": ["brand"],
            "page": 0,
            "pageSize": 10,
        }),
    )
    .expect("search returns Ok");

    let hits = result["hits"].as_array().expect("hits array");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["name"], "Atlas runner");
    assert_eq!(result["total"], 1);

    // Facet exclusion: the brand facet should report Atlas:1 even
    // though we didn't filter on brand. The non-matching Summit row
    // is excluded by the text query, not by the facet.
    let facets = result["facetCounts"]["brand"]
        .as_object()
        .expect("brand facets");
    assert_eq!(facets["Atlas"], 1);
}

/// The schema fingerprint round-trips, and only changes when the schema does.
///
/// This is the guard that stops a deploy from being a database event. `pylon
/// start` used to reflect the catalog on EVERY boot, and on Postgres that
/// reflection reads ~8.2M rows to return ~16k on a 33-table app — 48 boots in a
/// day pinned a small primary at 100% CPU until it refused connections and the
/// app could no longer start. Skipping the reflection is only safe if the
/// fingerprint is exactly as conservative as the plan, so both halves are
/// asserted here against a real database.
#[test]
fn schema_fingerprint_round_trips_and_tracks_real_changes() {
    let Some(url) = pg_url() else {
        eprintln!("skipping: set PYLON_TEST_PG_URL to run");
        return;
    };
    use pylon_storage::postgres::{live::LivePostgresAdapter, schema_fingerprint};

    let manifest = fingerprint_manifest();
    let mut adapter = LivePostgresAdapter::connect(&url).expect("connect");

    // A database that has never been fingerprinted must NOT be treated as
    // up-to-date — failing open here would skip a needed migration.
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS _pylon_schema_state");
    assert_eq!(
        adapter.read_schema_fingerprint().expect("read"),
        None,
        "an unfingerprinted database must report unknown, not match"
    );

    let plan = adapter.plan_from_live(&manifest).expect("plan");
    adapter.apply_plan(&plan).expect("apply");

    let fp = schema_fingerprint(&manifest);
    adapter.write_schema_fingerprint(&fp).expect("write");

    // Second boot: the stored fingerprint matches, so the caller skips the
    // reflection entirely. This is the saved 8.2M rows.
    assert_eq!(
        adapter.read_schema_fingerprint().expect("reread"),
        Some(fp.clone()),
        "fingerprint did not survive a round trip"
    );

    // A real schema change must not match, or the app would run against a
    // database missing the column.
    let mut changed = fingerprint_manifest();
    changed.entities[0]
        .fields
        .push(pylon_kernel::ManifestField {
            name: "fingerprintProbe".into(),
            field_type: "string".into(),
            optional: true,
            unique: false,
            crdt: None,
            server_only: false,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        });
    assert_ne!(
        schema_fingerprint(&changed),
        fp,
        "a new column must invalidate the fingerprint"
    );

    // And the plan for that change is genuinely non-empty — i.e. the
    // fingerprint and the planner agree about what counts as a change.
    let next = adapter.plan_from_live(&changed).expect("replan");
    assert!(
        !next.is_empty(),
        "planner saw no work for a change the fingerprint flagged"
    );

    let _ = adapter.exec_raw("DROP TABLE IF EXISTS _pylon_schema_state");
}

// ---------------------------------------------------------------------------
// Vector integration — BYTEA storage + read-back decode + pg_vector scan
// ---------------------------------------------------------------------------

fn vector_runtime(url: &str) -> Runtime {
    let field = |name: &str, ty: &str, optional: bool| ManifestField {
        name: name.into(),
        field_type: ty.into(),
        optional,
        unique: false,
        crdt: None,
        server_only: false,
        readonly: false,
        default: None,
        enum_values: None,
        encrypted: false,
        sync_omit: false,
        max_length: None,
        unsearchable: false,
    };
    let manifest = AppManifest {
        entities: vec![ManifestEntity {
            name: "VecDoc".into(),
            fields: vec![
                field("title", "string", false),
                field("kind", "string", false),
                field("embedding", "vector(4)", true),
            ],
            indexes: vec![],
            relations: vec![],
            crdt: false,
            sync: true,
            search: None,
            ..Default::default()
        }],
        ..empty_manifest()
    };
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(url)
        .expect("connect to test postgres");
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS \"VecDoc\" CASCADE");
    let plan = adapter
        .plan_from_live(&manifest)
        .expect("plan against fresh schema");
    adapter.apply_plan(&plan).expect("apply schema");
    Runtime::open_postgres(url, manifest).expect("open postgres runtime")
}

#[test]
fn vector_field_round_trips_and_searches_on_postgres() {
    let Some(url) = pg_url() else {
        return;
    };
    let rt = vector_runtime(&url);
    let rows = vec![
        ("d1", "a", serde_json::json!([1.0, 0.0, 0.0, 0.0])),
        ("d2", "a", serde_json::json!([0.5, 0.5, 0.0, 0.0])),
        ("d3", "b", serde_json::json!([0.0, 1.0, 0.0, 0.0])),
    ];
    let mut ids = Vec::new();
    for (title, kind, emb) in &rows {
        ids.push(
            rt.insert(
                "VecDoc",
                &serde_json::json!({"title": title, "kind": kind, "embedding": emb}),
            )
            .unwrap(),
        );
    }

    // Column really is BYTEA holding 16 packed bytes (4 × f32 LE).
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let row = client
        .query_one(
            "SELECT octet_length(\"embedding\") FROM \"VecDoc\" WHERE \"title\" = 'd1'",
            &[],
        )
        .expect("read embedding length");
    let len: i32 = row.get(0);
    assert_eq!(len, 16, "embedding must be stored as packed f32 bytes");

    // Read-back decodes to a number array.
    let doc = rt.get_by_id("VecDoc", &ids[0]).unwrap().unwrap();
    assert_eq!(doc["embedding"], serde_json::json!([1.0, 0.0, 0.0, 0.0]));

    // k-NN via the DataStore surface, with an equality filter.
    use pylon_http::DataStore;
    let result = DataStore::vector_search(
        &rt,
        "VecDoc",
        &serde_json::json!({"field": "embedding", "vector": [1.0, 0.0, 0.0, 0.0]}),
    )
    .unwrap();
    let hits = result["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[0]["id"], serde_json::json!(ids[0]));
    assert!(
        hits[0]["doc"].get("embedding").is_none(),
        "vector fields stripped from hit docs"
    );

    let result = DataStore::vector_search(
        &rt,
        "VecDoc",
        &serde_json::json!({
            "field": "embedding",
            "vector": [1.0, 0.0, 0.0, 0.0],
            "filter": {"kind": "b"}
        }),
    )
    .unwrap();
    let hits = result["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["id"], serde_json::json!(ids[2]));

    // Dims validation applies on the PG write path too.
    let err = rt
        .insert(
            "VecDoc",
            &serde_json::json!({"title": "bad", "kind": "a", "embedding": [1.0]}),
        )
        .unwrap_err();
    assert_eq!(err.code, "VECTOR_INVALID");
}

/// A Postgres INTEGER column under an `int` field: an out-of-range write is an
/// error (it used to wrap silently), and the next migration widens the column
/// to BIGINT so the same write succeeds and reads back unchanged.
#[test]
fn legacy_integer_column_rejects_overflow_then_widens() {
    let Some(url) = pg_url() else {
        return;
    };
    let manifest = AppManifest {
        entities: vec![ManifestEntity {
            name: "Ledger".into(),
            fields: vec![ManifestField {
                name: "amountMicro".into(),
                field_type: "int".into(),
                optional: false,
                unique: false,
                crdt: None,
                server_only: false,
                readonly: false,
                default: None,
                enum_values: None,
                encrypted: false,
                sync_omit: false,
                max_length: None,
                unsearchable: false,
            }],
            indexes: vec![],
            relations: vec![],
            crdt: false,
            sync: true,
            search: None,
            ..Default::default()
        }],
        ..empty_manifest()
    };
    let big: i64 = 6_287_500_000; // $628.75 in micro-cents, past i32::MAX

    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    adapter
        .exec_raw("DROP TABLE IF EXISTS \"Ledger\" CASCADE")
        .unwrap();
    // The table as an older Pylon created it.
    adapter
        .exec_raw(
            "CREATE TABLE \"Ledger\" (id TEXT PRIMARY KEY NOT NULL, \"amountMicro\" INTEGER NOT NULL)",
        )
        .unwrap();

    {
        let rt = Runtime::open_postgres(&url, manifest.clone()).unwrap();
        let err = rt
            .insert("Ledger", &serde_json::json!({ "amountMicro": big }))
            .expect_err("an out-of-range write must fail, not wrap");
        assert!(
            format!("{err:?}").contains("out of range"),
            "unexpected error: {err:?}"
        );
    }

    let plan = adapter.plan_from_live(&manifest).unwrap();
    adapter.apply_plan(&plan).unwrap();

    let rt = Runtime::open_postgres(&url, manifest).unwrap();
    let id = rt
        .insert("Ledger", &serde_json::json!({ "amountMicro": big }))
        .expect("insert after widening");
    let row = rt.get_by_id("Ledger", &id).unwrap().unwrap();
    assert_eq!(row["amountMicro"], big);
}

/// Prune on Postgres removes orphaned snapshots and snapshots of entities
/// that are not CRDT-backed, and keeps the snapshot of a live CRDT row.
#[test]
fn prune_crdt_snapshots_on_postgres() {
    let Some(url) = pg_url() else {
        return;
    };
    let field = |name: &str| ManifestField {
        name: name.into(),
        field_type: "string".into(),
        optional: false,
        unique: false,
        crdt: None,
        server_only: false,
        readonly: false,
        default: None,
        enum_values: None,
        encrypted: false,
        sync_omit: false,
        max_length: None,
        unsearchable: false,
    };
    let manifest = AppManifest {
        entities: vec![ManifestEntity {
            name: "PruneNote".into(),
            fields: vec![field("title")],
            indexes: vec![],
            relations: vec![],
            crdt: true,
            sync: true,
            search: None,
            ..Default::default()
        }],
        ..empty_manifest()
    };

    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    adapter
        .exec_raw("DROP TABLE IF EXISTS \"PruneNote\" CASCADE")
        .unwrap();
    let plan = adapter.plan_from_live(&manifest).unwrap();
    adapter.apply_plan(&plan).unwrap();

    let rt = Runtime::open_postgres(&url, manifest).unwrap();
    adapter
        .exec_raw("DELETE FROM _pylon_crdt_snapshots WHERE entity IN ('PruneNote', 'PruneGone')")
        .unwrap();
    let live = rt
        .insert("PruneNote", &serde_json::json!({ "title": "keep" }))
        .unwrap();
    adapter
        .exec_raw(
            "INSERT INTO _pylon_crdt_snapshots (entity, row_id, snapshot, updated_at) VALUES \
             ('PruneNote', 'gone-1', '\\x00', now()), ('PruneGone', 'x', '\\x00', now())",
        )
        .unwrap();

    let report = rt
        .prune_crdt_snapshots(1, std::time::Duration::ZERO)
        .unwrap();
    // The shared test database also holds other tests' snapshots, which are
    // not in this manifest and are pruned too; check this test's entities.
    let by = |e: &str| {
        report
            .by_entity
            .iter()
            .find(|(n, _)| n == e)
            .map(|(_, c)| *c)
    };
    assert_eq!(by("PruneNote"), Some(1), "{report:?}");
    assert_eq!(by("PruneGone"), Some(1), "{report:?}");
    let rt_live = rt.get_by_id("PruneNote", &live).unwrap();
    assert!(rt_live.is_some());
    assert_eq!(
        rt.prune_crdt_snapshots(100, std::time::Duration::ZERO)
            .unwrap()
            .deleted,
        0
    );
}

#[test]
fn encryption_key_rotation_reencrypts_postgres_rows() {
    let Some(url) = pg_url() else {
        return;
    };
    for crdt in [false, true] {
        check_key_rotation(&url, crdt);
    }
}

fn check_key_rotation(url: &str, crdt: bool) {
    const OLD_KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const NEW_KEY: &str = "2222222222222222222222222222222222222222222222222222222222222222";
    let field = |name: &str, encrypted: bool| ManifestField {
        name: name.into(),
        field_type: "string".into(),
        optional: false,
        unique: false,
        crdt: None,
        server_only: encrypted,
        readonly: false,
        default: None,
        enum_values: None,
        encrypted,
        sync_omit: false,
        max_length: None,
        unsearchable: false,
    };
    let manifest = AppManifest {
        entities: vec![ManifestEntity {
            name: "Secret".into(),
            fields: vec![field("name", false), field("ssn", true)],
            indexes: vec![],
            relations: vec![],
            crdt,
            sync: true,
            search: None,
            ..Default::default()
        }],
        ..empty_manifest()
    };
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(url).unwrap();
    adapter
        .exec_raw("DROP TABLE IF EXISTS \"Secret\" CASCADE")
        .unwrap();
    let plan = adapter.plan_from_live(&manifest).unwrap();
    adapter.apply_plan(&plan).unwrap();

    let open = |current: &str, previous: Option<&str>| {
        std::env::set_var("PYLON_ENCRYPTION_KEY", current);
        match previous {
            Some(p) => std::env::set_var("PYLON_ENCRYPTION_PREVIOUS_KEYS", p),
            None => std::env::remove_var("PYLON_ENCRYPTION_PREVIOUS_KEYS"),
        }
        let rt = Runtime::open_postgres(url, manifest.clone()).unwrap();
        std::env::remove_var("PYLON_ENCRYPTION_KEY");
        std::env::remove_var("PYLON_ENCRYPTION_PREVIOUS_KEYS");
        rt
    };
    let raw = |id: &str| -> String {
        let mut client = postgres::Client::connect(url, postgres::NoTls).unwrap();
        client
            .query_one("SELECT ssn FROM \"Secret\" WHERE id = $1", &[&id])
            .unwrap()
            .get(0)
    };

    let id = open(OLD_KEY, None)
        .insert(
            "Secret",
            &serde_json::json!({ "name": "a", "ssn": "123-45-6789" }),
        )
        .unwrap();
    let before = raw(&id);

    let rt = open(NEW_KEY, Some(OLD_KEY));
    assert_eq!(
        rt.get_by_id("Secret", &id).unwrap().unwrap()["ssn"],
        "123-45-6789"
    );
    // Another write has the row's document and now takes the row, in the
    // order of every write of a CRDT row. The rotation waits for it, without
    // holding the row.
    let mut client = postgres::Client::connect(url, postgres::NoTls).unwrap();
    let mut writer = client.transaction().unwrap();
    if crdt {
        pylon_storage::pg_tx_store::lock_crdt_row(&mut writer, "Secret", &id).unwrap();
    }
    let report = std::thread::scope(|threads| {
        let rotation = threads.spawn(|| rt.rotate_encrypted_fields(100).unwrap());
        let mut watch = postgres::Client::connect(url, postgres::NoTls).unwrap();
        let waits = "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND \
                     NOT granted AND database = (SELECT oid FROM pg_database \
                     WHERE datname = current_database()))";
        while crdt && !watch.query_one(waits, &[]).unwrap().get::<_, bool>(0) {
            assert!(!rotation.is_finished(), "the rotation did not wait");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let row = "SELECT id FROM \"Secret\" WHERE id = $1 FOR UPDATE NOWAIT";
        if crdt {
            writer.query_one(row, &[&id]).unwrap();
        }
        writer.commit().unwrap();
        rotation.join().unwrap()
    });
    assert_eq!((report.rotated, report.failed), (1, 0), "{report:?}");
    let after = raw(&id);
    assert_ne!(before, after);
    assert!(after.starts_with("enc:v2:"));

    let only_new = open(NEW_KEY, None);
    assert_eq!(
        only_new.get_by_id("Secret", &id).unwrap().unwrap()["ssn"],
        "123-45-6789"
    );
}

/// The `title` a row's CRDT doc holds.
fn doc_title(rt: &Runtime, id: &str) -> String {
    use pylon_http::DataStore;
    let doc = pylon_crdt::loro::LoroDoc::new();
    pylon_crdt::apply_update(&doc, &rt.crdt_snapshot("Note", id).unwrap().unwrap()).unwrap();
    match pylon_crdt::root_map(&doc).get("title") {
        Some(pylon_crdt::loro::ValueOrContainer::Value(v)) => {
            v.as_string().map(|s| s.to_string()).unwrap_or_default()
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn many_row_writes_in_a_mutation_match_one_at_a_time_on_postgres() {
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_http::RowUpdate;
    let rt = crdt_runtime(&url);
    let note = |title: &str| serde_json::json!({ "title": title, "body": "b" });
    let patch = |id: &str, title: &str| RowUpdate {
        id: id.to_string(),
        data: serde_json::json!({ "title": title }),
    };

    let ids = rt
        .run_in_pg_mutation_tx_for_tests::<_, _, pylon_http::DataError>(|store| {
            let inserted =
                store.insert_many_returning("Note", &[note("a"), note("b"), note("c")])?;
            for (id, row) in &inserted {
                let row = row.as_ref().expect("the insert returns the row");
                assert_eq!(&row["id"], id);
            }
            Ok(inserted.into_iter().map(|(id, _)| id).collect::<Vec<_>>())
        })
        .unwrap();
    for (id, title) in ids.iter().zip(["a", "b", "c"]) {
        assert_eq!(rt.get_by_id("Note", id).unwrap().unwrap()["title"], title);
        assert_eq!(doc_title(&rt, id), title);
    }

    // Before and after per row; the docs take the patch.
    let written = rt
        .run_in_pg_mutation_tx_for_tests::<_, _, pylon_http::DataError>(|store| {
            store.update_many_returning("Note", &[patch(&ids[0], "a2"), patch(&ids[2], "c2")])
        })
        .unwrap();
    let first = written[0].as_ref().expect("a exists");
    assert_eq!(first.before.as_ref().unwrap()["title"], "a");
    assert_eq!(first.after.as_ref().unwrap()["title"], "a2");
    assert_eq!(
        written[1].as_ref().unwrap().after.as_ref().unwrap()["title"],
        "c2"
    );
    assert_eq!(doc_title(&rt, &ids[0]), "a2");
    assert_eq!(doc_title(&rt, &ids[1]), "b");
    assert_eq!(doc_title(&rt, &ids[2]), "c2");

    // The same row twice: the later patch wins, as one at a time.
    rt.run_in_pg_mutation_tx_for_tests::<_, _, pylon_http::DataError>(|store| {
        store.update_many("Note", &[patch(&ids[1], "b2"), patch(&ids[1], "b3")])
    })
    .unwrap();
    assert_eq!(
        rt.get_by_id("Note", &ids[1]).unwrap().unwrap()["title"],
        "b3"
    );
    assert_eq!(doc_title(&rt, &ids[1]), "b3");

    // A missing row of a CRDT entity answers false, as one update does
    // and as on SQLite; the other rows are written, and no doc is written
    // for the missing one. Repeated ids (one at a time) answer the same.
    for rows in [
        vec![patch(&ids[0], "a3"), patch("no-such-note", "x")],
        vec![
            patch(&ids[0], "a3"),
            patch("no-such-note", "x"),
            patch(&ids[0], "a3"),
        ],
    ] {
        let written = rt
            .run_in_pg_mutation_tx_for_tests::<_, _, pylon_http::DataError>(|store| {
                store.update_many("Note", &rows)
            })
            .unwrap();
        assert!(written[0] && !written[1], "{written:?}");
        assert_eq!(doc_title(&rt, &ids[0]), "a3");
    }
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let orphans: i64 = client
        .query_one(
            "SELECT count(*) FROM _pylon_crdt_snapshots WHERE entity = 'Note' AND row_id = 'no-such-note'",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(orphans, 0);
}

#[test]
fn many_row_updates_answer_false_for_a_missing_row_on_postgres() {
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_http::RowUpdate;
    let rt = fresh_runtime(&url);
    let ids = rt
        .run_in_pg_mutation_tx_for_tests::<_, _, pylon_http::DataError>(|store| {
            store.insert_many(
                "User",
                &[
                    serde_json::json!({ "email": "a@x.test", "name": "A" }),
                    serde_json::json!({ "email": "b@x.test" }),
                ],
            )
        })
        .unwrap();
    let updated = rt
        .run_in_pg_mutation_tx_for_tests::<_, _, pylon_http::DataError>(|store| {
            store.update_many(
                "User",
                &[
                    RowUpdate {
                        id: ids[0].clone(),
                        data: serde_json::json!({ "name": "A2" }),
                    },
                    RowUpdate {
                        id: "no-such-user".into(),
                        data: serde_json::json!({ "name": "X" }),
                    },
                    RowUpdate {
                        id: ids[1].clone(),
                        data: serde_json::json!({ "name": "B2", "email": "b2@x.test" }),
                    },
                ],
            )
        })
        .unwrap();
    assert_eq!(updated, vec![true, false, true]);
    let a = rt.get_by_id("User", &ids[0]).unwrap().unwrap();
    assert_eq!(
        (&a["email"], &a["name"]),
        (&"a@x.test".into(), &"A2".into())
    );
    let b = rt.get_by_id("User", &ids[1]).unwrap().unwrap();
    assert_eq!(
        (&b["email"], &b["name"]),
        (&"b2@x.test".into(), &"B2".into())
    );

    // A unique-constraint violation fails the batch as it fails one insert.
    let err = rt
        .run_in_pg_mutation_tx_for_tests::<_, _, pylon_http::DataError>(|store| {
            store.insert_many(
                "User",
                &[
                    serde_json::json!({ "email": "c@x.test" }),
                    serde_json::json!({ "email": "a@x.test" }),
                ],
            )
        })
        .unwrap_err();
    assert_eq!(err.code, "PG_REJECTED", "{err}");
    let c: i64 = postgres::Client::connect(&url, postgres::NoTls)
        .unwrap()
        .query_one(
            "SELECT count(*) FROM \"User\" WHERE email = 'c@x.test'",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(c, 0, "the batch rolled back");
}

#[test]
fn pg_transact_encrypts_fields_canonicalizes_datetimes_and_preserves_crdt_id() {
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_http::DataStore;

    const KEY: &str = "7777777777777777777777777777777777777777777777777777777777777777";
    let field = |name: &str, ty: &str, encrypted: bool| ManifestField {
        name: name.into(),
        field_type: ty.into(),
        optional: true,
        unique: false,
        crdt: None,
        server_only: encrypted,
        readonly: false,
        default: None,
        enum_values: None,
        encrypted,
        sync_omit: false,
        max_length: None,
        unsearchable: false,
    };
    let manifest = AppManifest {
        entities: vec![ManifestEntity {
            name: "VaultNote".into(),
            fields: vec![
                field("title", "string", false),
                field("secret", "string", true),
                field("recordedAt", "datetime", false),
            ],
            indexes: vec![],
            relations: vec![],
            crdt: true,
            sync: true,
            search: None,
            ..Default::default()
        }],
        ..empty_manifest()
    };

    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS \"VaultNote\" CASCADE");
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS _pylon_crdt_snapshots CASCADE");
    let plan = adapter.plan_from_live(&manifest).unwrap();
    adapter.apply_plan(&plan).unwrap();

    std::env::set_var("PYLON_ENCRYPTION_KEY", KEY);
    std::env::remove_var("PYLON_ENCRYPTION_PREVIOUS_KEYS");
    let rt = Runtime::open_postgres(&url, manifest).unwrap();
    std::env::remove_var("PYLON_ENCRYPTION_KEY");

    let client_id = "0123456789abcdef0123456789abcdef01234567";
    let (committed, results) = DataStore::transact(
        &rt,
        &[serde_json::json!({
            "op": "insert",
            "entity": "VaultNote",
            "data": {
                "id": client_id,
                "title": "initial",
                "secret": "alpha-secret",
                "recordedAt": "2026-04-29T16:28:34+02:00",
            }
        })],
    )
    .expect("transact insert succeeds");
    assert!(committed);
    assert_eq!(
        results[0]["id"].as_str(),
        Some(client_id),
        "CRDT transact insert must preserve client-supplied 40-hex id"
    );

    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let row = client
        .query_one(
            "SELECT secret, to_char(\"recordedAt\" AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') FROM \"VaultNote\" WHERE id = $1",
            &[&client_id],
        )
        .unwrap();
    let raw_secret: String = row.get(0);
    let raw_recorded_at: String = row.get(1);
    assert!(
        raw_secret.starts_with("enc:v2:"),
        "Postgres row must store ciphertext, got {raw_secret}"
    );
    assert_ne!(raw_secret, "alpha-secret");
    assert_eq!(raw_recorded_at, "2026-04-29T14:28:34.000Z");

    // CRDT sidecar snapshot must exist under client_id and must not hold plaintext.
    let snap: Vec<u8> = client
        .query_one(
            "SELECT snapshot FROM _pylon_crdt_snapshots WHERE entity = 'VaultNote' AND row_id = $1",
            &[&client_id],
        )
        .unwrap()
        .get(0);
    assert!(
        !snap
            .windows(b"alpha-secret".len())
            .any(|w| w == b"alpha-secret"),
        "CRDT sidecar snapshot must not store plaintext secret"
    );

    // Readback decrypts secret and returns canonicalized UTC datetime.
    let got = rt.get_by_id("VaultNote", client_id).unwrap().unwrap();
    assert_eq!(got["secret"], "alpha-secret");
    assert_eq!(got["recordedAt"], "2026-04-29T14:28:34.000Z");

    // Transact update also encrypts and canonicalizes.
    DataStore::transact(
        &rt,
        &[serde_json::json!({
            "op": "update",
            "entity": "VaultNote",
            "id": client_id,
            "data": {
                "secret": "beta-secret",
                "recordedAt": "2026-04-29T09:28:34-05:00",
            }
        })],
    )
    .expect("transact update succeeds");

    let row = client
        .query_one(
            "SELECT secret, to_char(\"recordedAt\" AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') FROM \"VaultNote\" WHERE id = $1",
            &[&client_id],
        )
        .unwrap();
    let updated_raw_secret: String = row.get(0);
    let updated_raw_recorded_at: String = row.get(1);
    assert!(
        updated_raw_secret.starts_with("enc:v2:"),
        "Postgres update must store ciphertext, got {updated_raw_secret}"
    );
    assert_ne!(updated_raw_secret, "beta-secret");
    assert_eq!(updated_raw_recorded_at, "2026-04-29T14:28:34.000Z");

    let got = rt.get_by_id("VaultNote", client_id).unwrap().unwrap();
    assert_eq!(got["secret"], "beta-secret");
    assert_eq!(got["recordedAt"], "2026-04-29T14:28:34.000Z");
}

#[test]
fn pg_buffered_tx_canonicalizes_datetimes() {
    let Some(url) = pg_url() else {
        return;
    };
    use pylon_http::RowUpdate;

    let field = |name: &str, ty: &str| ManifestField {
        name: name.into(),
        field_type: ty.into(),
        optional: true,
        unique: false,
        crdt: None,
        server_only: false,
        readonly: false,
        default: None,
        enum_values: None,
        encrypted: false,
        sync_omit: false,
        max_length: None,
        unsearchable: false,
    };
    let manifest = AppManifest {
        entities: vec![ManifestEntity {
            name: "EventLog".into(),
            fields: vec![field("label", "string"), field("at", "datetime")],
            indexes: vec![],
            relations: vec![],
            crdt: false,
            sync: true,
            search: None,
            ..Default::default()
        }],
        ..empty_manifest()
    };

    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS \"EventLog\" CASCADE");
    let plan = adapter.plan_from_live(&manifest).unwrap();
    adapter.apply_plan(&plan).unwrap();

    let rt = Runtime::open_postgres(&url, manifest).unwrap();
    let (id1, batch_ids) = rt
        .run_in_pg_buffered_tx_for_tests::<_, _, pylon_http::DataError>(|store| {
            let id1 = store.insert(
                "EventLog",
                &serde_json::json!({
                    "label": "one",
                    "at": "2026-04-29T16:28:34+02:00",
                }),
            )?;
            let batch_ids = store.insert_many(
                "EventLog",
                &[serde_json::json!({
                    "label": "two",
                    "at": "2026-05-01T00:30:00+02:00",
                })],
            )?;
            Ok((id1, batch_ids))
        })
        .expect("buffered tx inserts succeed");

    assert_eq!(
        rt.get_by_id("EventLog", &id1).unwrap().unwrap()["at"],
        "2026-04-29T14:28:34.000Z"
    );
    assert_eq!(
        rt.get_by_id("EventLog", &batch_ids[0]).unwrap().unwrap()["at"],
        "2026-04-30T22:30:00.000Z"
    );

    rt.run_in_pg_buffered_tx_for_tests::<_, _, pylon_http::DataError>(|store| {
        store.update(
            "EventLog",
            &id1,
            &serde_json::json!({ "at": "2026-04-29T09:28:34-05:00" }),
        )?;
        store.update_many(
            "EventLog",
            &[RowUpdate {
                id: batch_ids[0].clone(),
                data: serde_json::json!({ "at": "2026-05-01T09:00:00+09:00" }),
            }],
        )?;
        Ok(())
    })
    .expect("buffered tx updates succeed");

    assert_eq!(
        rt.get_by_id("EventLog", &id1).unwrap().unwrap()["at"],
        "2026-04-29T14:28:34.000Z"
    );
    assert_eq!(
        rt.get_by_id("EventLog", &batch_ids[0]).unwrap().unwrap()["at"],
        "2026-05-01T00:00:00.000Z"
    );
}

/// A `json` field keeps its JSON type through the transaction store (the
/// path entity API writes, actions and function mutations take): the
/// string "42" stays a string, and JSON null stays JSON null. Plain and
/// CRDT entities, one row and many.
#[test]
fn json_scalars_keep_their_type_through_the_transaction_store() {
    use pylon_http::DataStore;
    let Some(url) = pg_url() else {
        return;
    };
    let entity = |name: &str, crdt: bool| ManifestEntity {
        name: name.into(),
        fields: vec![ManifestField {
            name: "meta".into(),
            field_type: "json".into(),
            optional: true,
            ..Default::default()
        }],
        crdt,
        sync: true,
        ..Default::default()
    };
    let manifest = AppManifest {
        entities: vec![entity("JsonPlain", false), entity("JsonCrdt", true)],
        ..empty_manifest()
    };
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    for t in ["JsonPlain", "JsonCrdt"] {
        adapter
            .exec_raw(&format!("DROP TABLE IF EXISTS \"{t}\" CASCADE"))
            .unwrap();
    }
    let plan = adapter.plan_from_live(&manifest).unwrap();
    adapter.apply_plan(&plan).unwrap();
    let rt = Runtime::open_postgres(&url, manifest).unwrap();

    let values = [
        serde_json::json!("42"),
        serde_json::json!("true"),
        serde_json::json!("null"),
        serde_json::Value::Null,
        serde_json::json!({"a": [1, "2"]}),
    ];
    for name in ["JsonPlain", "JsonCrdt"] {
        for value in &values {
            let meta = serde_json::json!({ "meta": value });
            let mut ids = Vec::new();
            rt.in_transaction(&mut |tx| {
                ids = vec![tx.insert(name, &meta)?];
                ids.extend(tx.insert_many(name, &[meta.clone(), meta.clone()])?);
                Ok(())
            })
            .unwrap();
            for id in &ids {
                let row = rt.get_by_id(name, id).unwrap().unwrap();
                assert_eq!(&row["meta"], value, "{name} insert of {value}");
            }
            // Update every row to the value, from a different one.
            rt.in_transaction(&mut |tx| {
                for id in &ids {
                    tx.update(name, id, &serde_json::json!({ "meta": "other" }))?;
                }
                tx.update(name, &ids[0], &meta)?;
                let rows: Vec<_> = ids[1..]
                    .iter()
                    .map(|id| pylon_http::RowUpdate {
                        id: id.clone(),
                        data: meta.clone(),
                    })
                    .collect();
                tx.update_many(name, &rows)?;
                Ok(())
            })
            .unwrap();
            for id in &ids {
                let row = rt.get_by_id(name, id).unwrap().unwrap();
                assert_eq!(&row["meta"], value, "{name} update of {value}");
            }
        }
    }
}

/// A delete that waits on the row lock while another transaction deletes
/// the row and inserts a new one with the same id finds no row, and
/// deletes nothing: under READ COMMITTED a later statement would see the
/// new row, which is not this delete's to remove.
#[test]
fn a_delete_that_lost_its_row_leaves_a_reinserted_row_alone() {
    use pylon_http::DataStore;
    let Some(url) = pg_url() else {
        return;
    };
    let manifest = AppManifest {
        entities: vec![ManifestEntity {
            name: "Reborn".into(),
            fields: vec![ManifestField {
                name: "gen".into(),
                field_type: "string".into(),
                ..Default::default()
            }],
            sync: true,
            ..Default::default()
        }],
        ..empty_manifest()
    };
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    adapter
        .exec_raw("DROP TABLE IF EXISTS \"Reborn\" CASCADE")
        .unwrap();
    let plan = adapter.plan_from_live(&manifest).unwrap();
    adapter.apply_plan(&plan).unwrap();
    let rt = std::sync::Arc::new(Runtime::open_postgres(&url, manifest).unwrap());
    let id = rt
        .insert("Reborn", &serde_json::json!({ "gen": "old" }))
        .unwrap();

    // Another transaction deletes the row and inserts a new one with the
    // same id, and holds both until our delete is waiting on the lock.
    let mut other = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let mut tx = other.transaction().unwrap();
    tx.execute("DELETE FROM \"Reborn\" WHERE id = $1", &[&id])
        .unwrap();
    tx.execute(
        "INSERT INTO \"Reborn\" (id, gen) VALUES ($1, 'new')",
        &[&id],
    )
    .unwrap();
    let deleter = {
        let rt = std::sync::Arc::clone(&rt);
        let id = id.clone();
        std::thread::spawn(move || {
            let mut deleted = None;
            rt.in_transaction(&mut |store| {
                deleted = Some(store.delete("Reborn", &id)?);
                Ok(())
            })
            .unwrap();
            deleted.unwrap()
        })
    };
    // Commit only once the delete waits on the row lock.
    let mut watch = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let blocked: i64 = watch
            .query_one(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock' \
                 AND query LIKE '%Reborn%'",
                &[],
            )
            .unwrap()
            .get(0);
        if blocked > 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the delete never waited on the lock"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    tx.commit().unwrap();

    assert!(!deleter.join().unwrap(), "the delete found no row");
    let row = rt.get_by_id("Reborn", &id).unwrap().expect("the new row");
    assert_eq!(row["gen"], "new");
}
