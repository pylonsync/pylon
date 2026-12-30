//! Batched PostgreSQL graph includes with a separate child limit per key.

#![cfg(feature = "postgres-live")]

use std::collections::{HashMap, HashSet};

use pylon_http::DataError;
use pylon_kernel::{AppManifest, ManifestEntity, ManifestRelation};
use serde_json::Value;

use crate::graph::{is_misdeclared_relation, json_size, GraphBudget, GraphReader};
use crate::pg_exec::PgConn;
use crate::postgres::quote_ident_pub as quote_ident;

/// Put the related rows of each include on its parent row. `fetch` reads the
/// children of the keys, and counts them with the reader. Fails with
/// `GRAPH_TOO_LARGE` when the includes need more than `budget` holds, and
/// with the error of a `fetch` that fails.
pub(crate) fn expand_includes(
    mut rows: Vec<Value>,
    entity: &ManifestEntity,
    include: &serde_json::Map<String, Value>,
    budget: &mut GraphBudget,
    mut fetch: impl FnMut(&ManifestRelation, &[String], GraphReader) -> Result<Vec<Value>, DataError>,
) -> Result<Vec<Value>, DataError> {
    for (name, _) in include {
        let Some(relation) = entity.relations.iter().find(|r| r.name == *name) else {
            continue;
        };
        let parent_keys: Vec<Option<String>> = rows
            .iter_mut()
            .map(|row| {
                let key = row
                    .get(&relation.field)
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if let Some(object) = row.as_object_mut() {
                    object.remove(name);
                }
                key
            })
            .collect();
        let mut seen = HashSet::new();
        let keys: Vec<String> = parent_keys
            .iter()
            .flatten()
            .filter(|key| seen.insert(key.as_str()))
            .cloned()
            .collect();
        if keys.is_empty() {
            continue;
        }
        let related = match fetch(relation, &keys, budget.reader()) {
            Ok(related) => related,
            Err(e) if is_misdeclared_relation(&e.code) => continue,
            Err(e) => return Err(e),
        };
        let join_field = if relation.many { &relation.field } else { "id" };
        let mut buckets: HashMap<String, Vec<Value>> = HashMap::new();
        for child in related {
            if let Some(key) = child.get(join_field).and_then(Value::as_str) {
                buckets.entry(key.to_owned()).or_default().push(child);
            }
        }
        if !relation.many {
            buckets
                .values_mut()
                .for_each(|children| children.truncate(1));
        }
        let sizes: HashMap<&str, u64> = buckets
            .iter()
            .map(|(key, children)| (key.as_str(), children.iter().map(json_size).sum()))
            .collect();
        for (row, key) in rows.iter_mut().zip(&parent_keys) {
            let Some(key) = key else {
                continue;
            };
            let children = buckets.get(key).map(Vec::as_slice).unwrap_or_default();
            let size = sizes.get(key.as_str()).copied().unwrap_or_default();
            budget
                .charge(children.len() as u64, size)
                .map_err(|e| DataError {
                    code: e.code,
                    message: e.message,
                })?;
            if relation.many {
                row[name] = Value::Array(children.to_vec());
            } else if let Some(child) = children.first() {
                row[name] = child.clone();
            }
        }
    }
    Ok(rows)
}

fn relation_sql(relation: &ManifestRelation, max_rows: u64) -> String {
    let field = if relation.many { &relation.field } else { "id" };
    let limit = if relation.many {
        pylon_kernel::util::effective_query_limit(None)
    } else {
        1
    };
    // LATERAL retains the old limit for EACH foreign key. An aggregate LIMIT
    // would allow one parent's children to consume another parent's capacity.
    // The outer LIMIT bounds the whole read; the caller fails when it is
    // reached, so no parent silently loses children.
    format!(
        "SELECT related.* FROM unnest($1::text[]) WITH ORDINALITY AS keys(fk, ordinal) \
         CROSS JOIN LATERAL (SELECT child.* FROM {} AS child \
         WHERE child.{} = keys.fk ORDER BY child.\"id\" LIMIT {limit}) AS related \
         ORDER BY keys.ordinal, related.\"id\" LIMIT {max_rows}",
        quote_ident(&relation.target),
        quote_ident(field),
    )
}

pub(crate) fn fetch_relation<C: PgConn>(
    conn: &mut C,
    manifest: &AppManifest,
    relation: &ManifestRelation,
    keys: &[String],
    mut reader: GraphReader,
) -> Result<Vec<Value>, DataError> {
    let target = manifest
        .entities
        .iter()
        .find(|e| e.name == relation.target)
        .ok_or_else(|| DataError {
            code: "ENTITY_NOT_FOUND".into(),
            message: format!("Unknown entity: \"{}\"", relation.target),
        })?;
    if relation.many
        && relation.field != "id"
        && !target.fields.iter().any(|f| f.name == relation.field)
    {
        return Err(DataError {
            code: "UNKNOWN_COLUMN".into(),
            message: format!(
                "Unknown column \"{}\" on entity \"{}\"",
                relation.field, relation.target
            ),
        });
    }
    let to_data = |e: crate::StorageError| DataError {
        code: e.code,
        message: e.message,
    };
    let mut rows = Vec::new();
    let mut refused = None;
    conn.query_while(
        &relation_sql(relation, reader.max_rows()),
        &[&keys],
        &mut |row| {
            let row = crate::postgres::row_to_json_pub(&row);
            refused = reader.take(&row).err();
            rows.push(row);
            refused.is_none()
        },
    )
    .map_err(|e| to_data(crate::postgres::live::pg_err(e)))?;
    match refused {
        Some(e) => Err(to_data(e)),
        None => Ok(rows),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entity() -> ManifestEntity {
        ManifestEntity {
            name: "Parent".into(),
            relations: vec![
                ManifestRelation {
                    name: "children".into(),
                    target: "Child".into(),
                    field: "group".into(),
                    many: true,
                },
                ManifestRelation {
                    name: "owner".into(),
                    target: "Owner".into(),
                    field: "owner_id".into(),
                    many: false,
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn batches_each_relation_and_preserves_duplicates_missing_keys_and_order() {
        let mut rows: Vec<_> = (0..100)
            .map(|i| json!({"id": i.to_string(), "group": "g", "owner_id": "o"}))
            .collect();
        rows.push(json!({"id": "missing", "group": "absent", "owner_id": "absent"}));
        rows.push(json!({"id": "null", "group": null}));
        let mut calls = 0;
        let result = expand_includes(
            rows,
            &entity(),
            json!({"children": {}, "owner": {}, "unknown": {}})
                .as_object()
                .unwrap(),
            &mut GraphBudget::new(1_000, 1),
            |relation, keys, _| {
                calls += 1;
                assert_eq!(keys.len(), 2);
                Ok(if relation.many {
                    vec![
                        json!({"id": "c1", "group": "g"}),
                        json!({"id": "c2", "group": "g"}),
                    ]
                } else {
                    vec![json!({"id": "o"})]
                })
            },
        )
        .unwrap();
        assert_eq!(calls, 2);
        for row in &result[..100] {
            assert_eq!(
                row["children"],
                json!([{"id":"c1","group":"g"},{"id":"c2","group":"g"}])
            );
            assert_eq!(row["owner"], json!({"id":"o"}));
        }
        assert_eq!(result[100]["children"], json!([]));
        assert!(result[100].get("owner").is_none());
        assert!(result[101].get("children").is_none());
        assert_eq!(result[99]["id"], "99");
    }

    #[test]
    fn retained_columns_cannot_impersonate_relations() {
        let rows = vec![
            json!({"id":"p", "group":null, "owner_id":null, "children":[{"id":"secret"}], "owner":{"id":"secret"}}),
        ];
        let result = expand_includes(
            rows,
            &entity(),
            json!({"children":{}, "owner":{}}).as_object().unwrap(),
            &mut GraphBudget::new(1_000, 1),
            |_, _, _| panic!("null keys must not query"),
        )
        .unwrap();
        assert!(result[0].get("children").is_none());
        assert!(result[0].get("owner").is_none());
    }

    #[test]
    fn a_failed_include_fails_the_query_and_empty_parents_need_no_queries() {
        let include = json!({"children": {}});
        let rows = vec![json!({"id":"p", "group":"g"})];
        let failing = |code: &str| {
            expand_includes(
                rows.clone(),
                &entity(),
                include.as_object().unwrap(),
                &mut GraphBudget::new(1_000, 1),
                |_, _, _| {
                    Err(DataError {
                        code: code.into(),
                        message: "test".into(),
                    })
                },
            )
        };
        assert_eq!(failing("QUERY_TIMEOUT").unwrap_err().code, "QUERY_TIMEOUT");
        assert_eq!(failing("UNKNOWN_COLUMN").unwrap(), rows);
        assert!(expand_includes(
            vec![],
            &entity(),
            include.as_object().unwrap(),
            &mut GraphBudget::new(1_000, 1),
            |_, _, _| panic!("empty includes must not query")
        )
        .unwrap()
        .is_empty());
    }

    /// The read of related rows ends at the budget, before the rest of them
    /// is in memory. Env-gated: PYLON_TEST_PG_URL.
    #[test]
    fn related_rows_over_the_budget_end_their_read() {
        let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
            eprintln!("skipping: PYLON_TEST_PG_URL not set");
            return;
        };
        let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
        let entity = entity();
        let relation = entity.relations.iter().find(|r| r.many).unwrap().clone();
        client
            .batch_execute(&format!(
                "CREATE TEMP TABLE \"{}\" (id text, \"{}\" text, body text);
                 INSERT INTO \"{0}\" SELECT i::text, 'g', repeat('x', 100000)
                 FROM generate_series(1, 30) AS i;",
                relation.target, relation.field
            ))
            .unwrap();
        let field = |name: &str| pylon_kernel::ManifestField {
            name: name.into(),
            field_type: "string".into(),
            ..Default::default()
        };
        let manifest = AppManifest {
            entities: vec![pylon_kernel::ManifestEntity {
                name: relation.target.clone(),
                fields: vec![field(&relation.field), field("body")],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut fetch = |max_rows, max_mb| {
            fetch_relation(
                &mut client,
                &manifest,
                &relation,
                &["g".to_string()],
                GraphBudget::new(max_rows, max_mb).reader(),
            )
        };
        for (max_rows, max_mb, setting) in [
            (1_000, 1, "PYLON_GRAPH_MAX_MB"),
            (10, 100, "PYLON_QUERY_MAX_LIMIT"),
        ] {
            let err = fetch(max_rows, max_mb).unwrap_err();
            assert_eq!(err.code, "GRAPH_TOO_LARGE");
            assert!(err.message.contains(setting), "{}", err.message);
        }
        // The connection serves the next read.
        assert_eq!(fetch(30, 100).unwrap().len(), 30);
    }

    #[test]
    fn includes_over_the_budget_are_refused() {
        let parents: Vec<_> = (0..10)
            .map(|i| json!({"id": i.to_string(), "group": "g"}))
            .collect();
        let expand = |rows, mb, text: &str| {
            expand_includes(
                parents.clone(),
                &entity(),
                json!({"children": {}}).as_object().unwrap(),
                &mut GraphBudget::new(rows, mb),
                |_, _, limit| {
                    assert_eq!(limit.max_rows(), rows + 1);
                    Ok(vec![
                        json!({"id": "c1", "group": "g", "text": text}),
                        json!({"id": "c2", "group": "g", "text": text}),
                    ])
                },
            )
        };
        assert!(expand(20, 1, "short").is_ok());
        assert_eq!(expand(19, 1, "short").unwrap_err().code, "GRAPH_TOO_LARGE");
        let long = "x".repeat(100_000);
        assert_eq!(expand(20, 1, &long).unwrap_err().code, "GRAPH_TOO_LARGE");
        assert!(expand(20, 3, &long).is_ok());
    }
}
