//! `$order` on both backends: the array form sorts by its elements in
//! order, and a multi-field object is rejected.
//!
//! Every scenario runs on SQLite. With `PYLON_TEST_PG_URL` set it also runs
//! on Postgres (one database, so `--test-threads=1`):
//!
//! ```sh
//! PYLON_TEST_PG_URL=postgres://postgres:test@localhost:5544/postgres \
//!   cargo test -p pylon-runtime --test query_order_parity -- --test-threads=1
//! ```

use pylon_http::DataStore as _;
use pylon_kernel::{AppManifest, ManifestEntity, ManifestField};
use pylon_runtime::Runtime;
use serde_json::{json, Value};

const ENTITY: &str = "Slot";

fn manifest() -> AppManifest {
    AppManifest {
        name: "order_parity".into(),
        version: "1".into(),
        manifest_version: 1,
        entities: vec![ManifestEntity {
            name: ENTITY.into(),
            crdt: false,
            fields: [
                ("key", "string"),
                ("name", "string"),
                ("startsAt", "string"),
            ]
            .into_iter()
            .map(|(name, field_type)| ManifestField {
                name: name.into(),
                field_type: field_type.into(),
                optional: true,
                ..Default::default()
            })
            .collect(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

struct Env {
    rt: Runtime,
    name: &'static str,
    _dir: Option<tempfile::TempDir>,
}

fn sqlite() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.db");
    Env {
        rt: Runtime::open(path.to_str().unwrap(), manifest()).unwrap(),
        name: "sqlite",
        _dir: Some(dir),
    }
}

fn postgres(url: &str) -> Env {
    let manifest = manifest();
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(url)
        .expect("connect to test postgres");
    adapter
        .exec_raw(&format!("DROP TABLE IF EXISTS \"{ENTITY}\" CASCADE"))
        .unwrap();
    let plan = adapter.plan_from_live(&manifest).expect("plan schema");
    adapter.apply_plan(&plan).expect("apply schema");
    Env {
        rt: Runtime::open_postgres(url, manifest).expect("open postgres runtime"),
        name: "postgres",
        _dir: None,
    }
}

/// Run `scenario` on SQLite, then on Postgres when a test database is set.
fn on_both(scenario: impl Fn(&Env)) {
    scenario(&seeded(sqlite()));
    if let Ok(url) = std::env::var("PYLON_TEST_PG_URL") {
        scenario(&seeded(postgres(&url)));
    }
}

/// Four rows. Sorting by `name` first (the alphabetical key order of
/// `{ startsAt, name }`) gives a different result from `startsAt` first.
fn seeded(env: Env) -> Env {
    for (key, name, starts_at) in [
        ("a", "a", "2026-01-02"),
        ("b", "b", "2026-01-01"),
        ("c", "c", "2026-01-01"),
        ("d", "a", "2026-01-03"),
    ] {
        env.rt
            .insert(
                ENTITY,
                &json!({ "key": key, "name": name, "startsAt": starts_at }),
            )
            .unwrap();
    }
    env
}

fn keys(rows: &[Value]) -> Vec<String> {
    rows.iter()
        .map(|r| r["key"].as_str().unwrap().to_string())
        .collect()
}

fn query(env: &Env, filter: Value) -> Vec<String> {
    keys(&env.rt.query_filtered(ENTITY, &filter).unwrap())
}

#[test]
fn the_array_form_sorts_by_its_elements_in_order() {
    on_both(|env| {
        assert_eq!(
            query(
                env,
                json!({ "$order": [{ "startsAt": "asc" }, { "name": "asc" }] })
            ),
            ["b", "c", "a", "d"],
            "{}",
            env.name
        );
        assert_eq!(
            query(
                env,
                json!({ "$order": [{ "name": "asc" }, { "startsAt": "desc" }] })
            ),
            ["d", "a", "b", "c"],
            "{}",
            env.name
        );
        assert_eq!(
            query(
                env,
                json!({
                    "$order": [{ "startsAt": "desc" }, { "key": "desc" }],
                    "$limit": 2,
                    "$offset": 1,
                })
            ),
            ["a", "c"],
            "{}",
            env.name
        );
        assert_eq!(
            query(
                env,
                json!({ "name": { "$in": ["b", "c"] }, "$order": [{ "key": "DESC" }] })
            ),
            ["c", "b"],
            "{}",
            env.name
        );
    });
}

#[test]
fn a_single_field_object_still_works() {
    on_both(|env| {
        assert_eq!(
            query(env, json!({ "$order": { "key": "desc" } })),
            ["d", "c", "b", "a"],
            "{}",
            env.name
        );
    });
}

#[test]
fn the_array_form_sorts_inside_a_transaction() {
    on_both(|env| {
        let mut rows = Vec::new();
        env.rt
            .in_transaction(&mut |tx| {
                rows = tx.query_filtered(
                    ENTITY,
                    &json!({ "$order": [{ "startsAt": "asc" }, { "name": "asc" }] }),
                )?;
                Ok(())
            })
            .unwrap();
        assert_eq!(keys(&rows), ["b", "c", "a", "d"], "{}", env.name);
    });
}

#[test]
fn the_array_form_sorts_with_a_pushed_down_row_filter() {
    use pylon_kernel::row_filter::RowFilter;
    on_both(|env| {
        let rows = env
            .rt
            .query_filtered_with_row_filter(
                ENTITY,
                &json!({ "$order": [{ "startsAt": "asc" }, { "name": "asc" }] }),
                &RowFilter::All,
            )
            .unwrap();
        assert_eq!(keys(&rows), ["b", "c", "a", "d"], "{}", env.name);
    });
}

#[test]
fn a_multi_field_object_is_rejected() {
    on_both(|env| {
        let err = env
            .rt
            .query_filtered(
                ENTITY,
                &json!({ "$order": { "startsAt": "asc", "name": "asc" } }),
            )
            .unwrap_err();
        assert_eq!(err.code, "INVALID_ORDER", "{}", env.name);
        assert!(
            err.message.contains(r#"[{ "a": "asc" }, { "b": "desc" }]"#),
            "{}: {}",
            env.name,
            err.message
        );

        let mut tx_err = None;
        let _ = env.rt.in_transaction(&mut |tx| {
            tx_err = tx
                .query_filtered(
                    ENTITY,
                    &json!({ "$order": { "key": "asc", "name": "asc" } }),
                )
                .err();
            Ok(())
        });
        assert_eq!(
            tx_err.map(|e| e.code),
            Some("INVALID_ORDER".to_string()),
            "{}",
            env.name
        );
    });
}

#[test]
fn bad_order_values_are_rejected() {
    on_both(|env| {
        for order in [
            json!([{ "key": "asc", "name": "asc" }]),
            json!(["key"]),
            json!("key"),
            json!({ "key": "DROP TABLE Slot" }),
            json!([{ "key": "descending" }]),
        ] {
            let err = env
                .rt
                .query_filtered(ENTITY, &json!({ "$order": order }))
                .unwrap_err();
            assert_eq!(err.code, "INVALID_ORDER", "{} {order}", env.name);
        }
        // An unknown column in the array form fails like one in the object form.
        assert!(
            env.rt
                .query_filtered(
                    ENTITY,
                    &json!({ "$order": [{ "key": "asc" }, { "nope": "asc" }] })
                )
                .is_err(),
            "{}",
            env.name
        );
    });
}

/// NULL sorts after every value in ascending order and before every value
/// in descending order on both backends, so a page cut by `$limit` holds
/// the same rows on each. The client comparator uses the same rule.
#[test]
fn null_sorts_last_ascending_and_first_descending() {
    on_both(|env| {
        env.rt
            .insert(ENTITY, &json!({ "key": "e", "name": "e" }))
            .unwrap();
        assert_eq!(
            query(
                env,
                json!({ "$order": [{ "startsAt": "asc" }, { "key": "asc" }] })
            ),
            ["b", "c", "a", "d", "e"],
            "{}",
            env.name
        );
        assert_eq!(
            query(
                env,
                json!({ "$order": [{ "startsAt": "desc" }, { "key": "asc" }] })
            ),
            ["e", "d", "a", "b", "c"],
            "{}",
            env.name
        );
        assert_eq!(
            query(
                env,
                json!({ "$order": [{ "startsAt": "asc" }, { "key": "asc" }], "$limit": 1, "$offset": 4 })
            ),
            ["e"],
            "{}",
            env.name
        );
    });
}

/// A count has no order, so it ignores `$order`, also a value a query
/// rejects.
#[test]
fn a_count_ignores_the_order() {
    on_both(|env| {
        for order in [
            json!({ "startsAt": "asc", "name": "asc" }),
            json!([{ "startsAt": "asc" }, { "name": "asc" }]),
        ] {
            assert_eq!(
                env.rt
                    .count_matching(ENTITY, &json!({ "name": "a", "$order": order }))
                    .unwrap(),
                2,
                "{} {order}",
                env.name
            );
        }
    });
}
