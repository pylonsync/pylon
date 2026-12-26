//! Admin-only bulk data endpoints: export (full or per-entity) and
//! import. Both intentionally bypass entity policies — operator
//! escape hatches for migrations, backups, fixups. Do NOT proxy
//! user-supplied data through these.

use crate::{
    chrono_now_iso, json_error, json_error_safe, parse_json, require_global_admin, RouterContext,
};
use pylon_http::HttpMethod;

/// The key of an export and of an import report that lists the connections
/// somebody must connect again.
const RECONNECT_KEY: &str = "connections_to_reconnect";

/// An export. A provider token or key works outside the app, so connections
/// are not in `entities`, which an import inserts. They are listed without
/// their tokens and keys.
fn export_bundle(
    entities: serde_json::Map<String, serde_json::Value>,
    counts: serde_json::Map<String, serde_json::Value>,
    reconnect: Vec<serde_json::Value>,
) -> String {
    let mut bundle = serde_json::json!({
        "exported_at": chrono_now_iso(),
        "entities": entities,
        "counts": counts,
    });
    add_reconnect_list(
        &mut bundle,
        reconnect,
        "The export has no connection tokens or keys. After an import, connect these accounts again.",
    );
    bundle.to_string()
}

/// Add the connections to `answer`, with a message, when there are any.
fn add_reconnect_list(
    answer: &mut serde_json::Value,
    reconnect: Vec<serde_json::Value>,
    message: &str,
) {
    if !reconnect.is_empty() {
        answer[RECONNECT_KEY] = serde_json::Value::Array(reconnect);
        answer["message"] = message.into();
    }
}

fn connections_without_secrets(rows: Vec<serde_json::Value>) -> Vec<serde_json::Value> {
    rows.into_iter()
        .map(crate::connection_without_secrets)
        .collect()
}

/// Whether an import can restore a `_Connection` row. An export without
/// tokens can still have the row in its `entities`.
fn has_access_token(row: &serde_json::Value) -> bool {
    row.get("accessToken")
        .and_then(|token| token.as_str())
        .is_some_and(|token| !token.is_empty())
}

pub(crate) fn handle(
    ctx: &RouterContext,
    method: HttpMethod,
    url: &str,
    body: &str,
    _auth_token: Option<&str>,
) -> Option<(u16, String)> {
    // GET /api/export — full database dump
    if url == "/api/export" && method == HttpMethod::Get {
        if let Some(error) = require_global_admin(ctx) {
            return Some(error);
        }
        let manifest = ctx.store.manifest();
        let mut entities_map = serde_json::Map::new();
        let mut counts_map = serde_json::Map::new();
        let mut reconnect = Vec::new();
        for ent in &manifest.entities {
            match ctx.store.list(&ent.name) {
                Ok(rows) => {
                    if ent.name == crate::CONNECTION_ENTITY {
                        reconnect = connections_without_secrets(rows);
                        continue;
                    }
                    counts_map.insert(ent.name.clone(), serde_json::json!(rows.len()));
                    entities_map.insert(ent.name.clone(), serde_json::Value::Array(rows));
                }
                Err(e) => {
                    return Some((
                        500,
                        json_error_safe(
                            "EXPORT_FAILED",
                            "Export operation failed",
                            &format!("Failed to export {}: {}", ent.name, e.message),
                        ),
                    ));
                }
            }
        }
        return Some((200, export_bundle(entities_map, counts_map, reconnect)));
    }

    // GET /api/export/<entity> — per-entity dump
    if let Some(entity_name) = url.strip_prefix("/api/export/") {
        let entity_name = entity_name.split('?').next().unwrap_or(entity_name);
        if method == HttpMethod::Get && !entity_name.is_empty() {
            if let Some(error) = require_global_admin(ctx) {
                return Some(error);
            }
            return Some(match ctx.store.list(entity_name) {
                Ok(rows) => {
                    let mut entities_map = serde_json::Map::new();
                    let mut counts_map = serde_json::Map::new();
                    let mut reconnect = Vec::new();
                    if entity_name == crate::CONNECTION_ENTITY {
                        reconnect = connections_without_secrets(rows);
                    } else {
                        counts_map.insert(entity_name.to_string(), serde_json::json!(rows.len()));
                        entities_map
                            .insert(entity_name.to_string(), serde_json::Value::Array(rows));
                    }
                    (200, export_bundle(entities_map, counts_map, reconnect))
                }
                Err(e) => (400, json_error(&e.code, &e.message)),
            });
        }
    }

    // POST /api/import — load a backup bundle
    if url == "/api/import" && method == HttpMethod::Post {
        if let Some(err) = require_global_admin(ctx) {
            return Some(err);
        }
        let data: serde_json::Value = match parse_json(body) {
            Ok(v) => v,
            Err((s, b)) => return Some((s, b)),
        };
        let entities_obj = match data.get("entities").and_then(|v| v.as_object()) {
            Some(o) => o,
            None => {
                return Some((
                    400,
                    json_error("MISSING_FIELD", "Import requires `entities` object"),
                ));
            }
        };

        let mut report: Vec<serde_json::Value> = Vec::new();
        let mut total_inserted: u64 = 0;
        let mut total_failed: u64 = 0;
        let mut reconnect = connections_without_secrets(
            data.get(RECONNECT_KEY)
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default(),
        );

        for (entity_name, rows_value) in entities_obj {
            let rows = match rows_value.as_array() {
                Some(a) => a,
                None => continue,
            };
            let mut inserted = 0u64;
            let mut failed = 0u64;
            for row in rows {
                if entity_name == crate::CONNECTION_ENTITY && !has_access_token(row) {
                    reconnect.push(crate::connection_without_secrets(row.clone()));
                    continue;
                }
                let mut data = row.clone();
                if let Some(obj) = data.as_object_mut() {
                    obj.remove("__internal__");
                }
                // One transaction per row: a bad row fails alone, and
                // each imported row reaches the change log and live
                // subscribers.
                let logged = crate::write_logged(ctx.store, ctx.change_log, |tx| {
                    tx.insert(entity_name, &data)
                });
                match logged {
                    Ok((_, events)) => {
                        crate::broadcast_events(ctx.notifier, ctx.store, &events);
                        inserted += 1;
                    }
                    Err(_) => failed += 1,
                }
            }
            total_inserted += inserted;
            total_failed += failed;
            report.push(serde_json::json!({
                "entity": entity_name,
                "inserted": inserted,
                "failed": failed,
            }));
        }

        let mut answer = serde_json::json!({
            "imported": total_inserted,
            "failed": total_failed,
            "by_entity": report,
        });
        add_reconnect_list(
            &mut answer,
            reconnect,
            "These connections were not imported because the export has no tokens or keys for them. \
             Connect these accounts again.",
        );
        return Some((200, answer.to_string()));
    }

    None
}
