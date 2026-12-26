//! Read-shaped query routes: transact (admin), filtered query, lookup,
//! aggregate, graph query. All non-admin paths apply read-policy
//! gates (entity-level + per-row).

use crate::{json_error, json_error_safe, parse_json, RouterContext};
use pylon_http::HttpMethod;
use pylon_sync::ChangeKind;

pub(crate) fn handle(
    ctx: &RouterContext,
    method: HttpMethod,
    url: &str,
    body: &str,
    _auth_token: Option<&str>,
) -> Option<(u16, String)> {
    // POST /api/transact (global admin-only; intentionally bypasses entity policies)
    if url == "/api/transact" && method == HttpMethod::Post {
        if let Some(err) = crate::require_global_admin(ctx) {
            return Some(err);
        }
        let ops: Vec<serde_json::Value> = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe(
                        "INVALID_JSON",
                        "Invalid request body",
                        &format!("Invalid JSON: {e}"),
                    ),
                ));
            }
        };
        return Some(
            match crate::transact_logged(ctx.store, ctx.change_log, &ops) {
                Ok(done) => {
                    // After the commit: fan out each change, then run the
                    // `after_*` plugin hook of every write, as the entity
                    // API and sync push do. An update that left its row as
                    // it was has no event but still runs its hook.
                    for write in &done.writes {
                        if matches!(write.kind, ChangeKind::Delete) {
                            ctx.user_row_deleted(&write.entity, &write.id);
                        }
                    }
                    crate::broadcast_events(ctx.notifier, ctx.store, &done.events);
                    for write in &done.writes {
                        match (&write.kind, &write.row) {
                            (ChangeKind::Insert, Some(row)) => ctx.plugin_hooks.after_insert(
                                &write.entity,
                                &write.id,
                                row,
                                ctx.auth_ctx,
                            ),
                            (ChangeKind::Update, Some(row)) => ctx.plugin_hooks.after_update(
                                &write.entity,
                                &write.id,
                                row,
                                ctx.auth_ctx,
                            ),
                            (ChangeKind::Delete, _) => ctx.plugin_hooks.after_delete(
                                &write.entity,
                                &write.id,
                                ctx.auth_ctx,
                            ),
                            _ => {}
                        }
                    }
                    (
                        200,
                        serde_json::json!({ "committed": true, "results": done.results })
                            .to_string(),
                    )
                }
                Err(crate::TransactError::Failed(results)) => (
                    400,
                    serde_json::json!({ "committed": false, "results": results }).to_string(),
                ),
                Err(crate::TransactError::Invalid(e)) => (400, json_error(&e.code, &e.message)),
                Err(crate::TransactError::Store(e)) => (500, json_error(&e.code, &e.message)),
            },
        );
    }

    // POST /api/query/:entity (filtered)
    if url.starts_with("/api/query/") && method == HttpMethod::Post {
        let entity = url
            .strip_prefix("/api/query/")
            .unwrap_or("")
            .split('?')
            .next()
            .unwrap_or("");
        if !entity.is_empty() && entity != "filtered" {
            if let pylon_policy::PolicyResult::Denied {
                policy_name,
                reason,
            } = ctx.policy_engine.check_entity_scan(entity, ctx.auth_ctx)
            {
                tracing::warn!("[policy] query {entity} denied by \"{policy_name}\": {reason}");
                return Some((
                    403,
                    crate::json_error_with_hint(
                        "POLICY_DENIED",
                        "Access denied by policy",
                        "Check your auth token or the policy rules in your schema",
                    ),
                ));
            }
            let filter: serde_json::Value = match serde_json::from_str(body) {
                Ok(v) => v,
                Err(e) => {
                    return Some((
                        400,
                        json_error_safe(
                            "INVALID_JSON",
                            "Invalid request body",
                            &format!("Invalid JSON: {e}"),
                        ),
                    ));
                }
            };
            if let Err(error) = crate::validate_public_filter(ctx.store.manifest(), entity, &filter)
            {
                return Some(error);
            }
            let read_filter = ctx
                .policy_engine
                .effective_read_filter(entity, ctx.auth_ctx, false);
            if matches!(
                read_filter,
                Some(pylon_kernel::row_filter::RowFilter::Nothing)
            ) {
                return Some((200, "[]".into()));
            }
            let query_res = match &read_filter {
                Some(rf) => ctx
                    .store
                    .query_filtered_with_row_filter(entity, &filter, rf),
                None => ctx.store.query_filtered(entity, &filter),
            };
            return Some(match query_res {
                Ok(rows) => {
                    let _exists_memo = pylon_policy::ExistsMemo::scope();
                    let manifest = ctx.store.manifest();
                    let auth_user = &manifest.auth.user;
                    let allowed: Vec<serde_json::Value> = rows
                        .into_iter()
                        .filter(|row| {
                            // Policy check runs against the RAW row
                            // so predicates referencing `serverOnly`
                            // fields evaluate against actual values.
                            matches!(
                                ctx.policy_engine.check_entity_read(
                                    entity,
                                    ctx.auth_ctx,
                                    Some(row),
                                ),
                                pylon_policy::PolicyResult::Allowed
                            )
                        })
                        // Project for the wire AFTER the policy
                        // check — strips User-entity secrets and any
                        // entity's `serverOnly` fields.
                        .map(|row| crate::project_row_for_wire(manifest, auth_user, entity, row))
                        .collect();
                    (
                        200,
                        serde_json::to_string(&allowed).unwrap_or_else(|_| "[]".into()),
                    )
                }
                Err(e) => (400, json_error(&e.code, &e.message)),
            });
        }
    }

    // GET /api/lookup/:entity/:field/:value
    if let Some(path) = url.strip_prefix("/api/lookup/") {
        let path = path.split('?').next().unwrap_or(path);
        let parts: Vec<&str> = path.splitn(3, '/').collect();
        if parts.len() == 3 && method == HttpMethod::Get {
            // Fetch the row FIRST, then run the policy against the
            // actual row data. Without this, per-row policies like
            // `auth.userId == data.createdBy` see `data` as null and
            // ALWAYS deny — every lookup 403s for non-admin callers.
            // Same pattern the GET /api/entities/:id/:field path uses.
            if let Err(error) =
                crate::require_public_field(ctx.store.manifest(), parts[0], parts[1])
            {
                return Some(error);
            }
            let row = match ctx.store.lookup(parts[0], parts[1], parts[2]) {
                Ok(r) => r,
                Err(e) => return Some((400, json_error(&e.code, &e.message))),
            };
            // Return 404 BEFORE the policy check when the row is
            // missing — the existence of a row at this slug isn't
            // policy-relevant, and the alternative (404 vs 403) leaks
            // less information about other tenants' rows.
            let row = match row {
                Some(r) => r,
                None => {
                    return Some((
                        404,
                        json_error(
                            "NOT_FOUND",
                            &format!("{}.{} = {} not found", parts[0], parts[1], parts[2]),
                        ),
                    ));
                }
            };
            let check = ctx
                .policy_engine
                .check_entity_read(parts[0], ctx.auth_ctx, Some(&row));
            if let pylon_policy::PolicyResult::Denied {
                policy_name,
                reason,
            } = check
            {
                tracing::warn!(
                    "[policy] lookup on {} denied by \"{policy_name}\": {reason}",
                    parts[0]
                );
                return Some((403, json_error("POLICY_DENIED", "Access denied by policy")));
            }
            let manifest = ctx.store.manifest();
            let auth_user = &manifest.auth.user;
            let projected = crate::project_row_for_wire(manifest, auth_user, parts[0], row);
            return Some((
                200,
                serde_json::to_string(&projected).unwrap_or_else(|_| "{}".into()),
            ));
        }
    }

    // POST /api/aggregate/:entity
    if let Some(rest) = url.strip_prefix("/api/aggregate/") {
        let entity = rest.split('?').next().unwrap_or(rest);
        if method == HttpMethod::Post && !entity.is_empty() {
            let check = ctx
                .policy_engine
                .check_entity_read_aggregate(entity, ctx.auth_ctx);
            if let pylon_policy::PolicyResult::Denied {
                policy_name,
                reason,
            } = check
            {
                tracing::warn!(
                    "[policy] aggregate on {entity} denied by \"{policy_name}\": {reason}"
                );
                return Some((403, json_error("POLICY_DENIED", "Access denied by policy")));
            }
            let mut spec = match parse_json(body) {
                Ok(v) => v,
                Err((s, b)) => return Some((s, b)),
            };
            if let Err(error) = validate_public_aggregate(ctx.store.manifest(), entity, &spec) {
                return Some(error);
            }
            // Tenant clamp — if the entity has an `orgId` column and the
            // caller has an active tenant, force WHERE orgId = tenantId.
            // Server overwrites any client-supplied value, so a payload
            // can't sum cross-tenant rows.
            if let Some(tenant_id) = ctx.auth_ctx.tenant_id.as_deref() {
                let manifest = ctx.store.manifest();
                let has_org_id = manifest
                    .entities
                    .iter()
                    .find(|e| e.name == entity)
                    .map(|e| e.fields.iter().any(|f| f.name == "orgId"))
                    .unwrap_or(false);
                if has_org_id {
                    if let Some(obj) = spec.as_object_mut() {
                        let entry = obj
                            .entry("where".to_string())
                            .or_insert_with(|| serde_json::json!({}));
                        if let Some(where_obj) = entry.as_object_mut() {
                            where_obj.insert(
                                "orgId".to_string(),
                                serde_json::Value::String(tenant_id.to_string()),
                            );
                        }
                    }
                }
            }
            return Some(match ctx.store.aggregate(entity, &spec) {
                Ok(result) => (
                    200,
                    serde_json::to_string(&result).unwrap_or_else(|_| "{}".into()),
                ),
                Err(e) => (400, json_error(&e.code, &e.message)),
            });
        }
    }

    // POST /api/query (graph)
    if url == "/api/query" && method == HttpMethod::Post {
        let query: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => {
                return Some((
                    400,
                    json_error_safe(
                        "INVALID_JSON",
                        "Invalid request body",
                        &format!("Invalid JSON: {e}"),
                    ),
                ));
            }
        };
        let manifest = ctx.store.manifest();

        // Gate EVERY entity the graph can read: the named top-level
        // entities AND, recursively, the target entity of every `include`
        // relation. `query_graph` traverses relations to arbitrary target
        // entities with no `AuthContext` of its own, so the per-row read
        // policy can't run inside it — we authorize the whole shape here,
        // up front. An `include` target whose read policy is row-dependent
        // (or denies) for this caller can't be proven row-independently
        // readable with `data: None`, so the request is denied — same
        // posture as `/api/aggregate` + `/api/search` — rather than
        // leaking the target's rows (the include-bypass class).
        if let Some(obj) = query.as_object() {
            let mut touched: Vec<String> = Vec::new();
            for (entity_name, opts) in obj {
                if let Err(error) = validate_public_graph(manifest, entity_name, opts) {
                    return Some(error);
                }
                collect_graph_entities(entity_name, opts, manifest, &mut touched);
            }
            let _exists_memo = pylon_policy::ExistsMemo::scope();
            for entity_name in &touched {
                if let pylon_policy::PolicyResult::Denied {
                    policy_name,
                    reason,
                } = ctx
                    .policy_engine
                    .check_entity_read_aggregate(entity_name, ctx.auth_ctx)
                {
                    tracing::warn!(
                        "[policy] graph query on {entity_name} denied by \"{policy_name}\": {reason}"
                    );
                    return Some((403, json_error("POLICY_DENIED", "Access denied by policy")));
                }
            }
        }

        let mut result = match ctx.store.query_graph(&query) {
            Ok(r) => r,
            Err(e) => return Some((400, json_error(&e.code, &e.message))),
        };
        // Project every row for the wire BEFORE serialization — top-level
        // rows AND `include`d relation rows. `query_graph` returns raw
        // stored rows; without this, the User entity's `passwordHash` and
        // any `serverOnly` column leak through the graph surface even
        // though every other read path (`/api/query/:entity`, lookup,
        // entities) projects.
        project_graph_result(&mut result, &query, manifest, &manifest.auth.user);
        return Some((
            200,
            serde_json::to_string(&result).unwrap_or_else(|_| "{}".into()),
        ));
    }

    None
}

/// Collect every entity a graph query can read: the named entity plus,
/// recursively, the target entity of each `include` relation. The route
/// authorizes this whole set before dispatch because `query_graph`
/// expands relations with no policy context of its own. Dedups so a
/// shared target isn't checked twice.
fn collect_graph_entities(
    entity_name: &str,
    opts: &serde_json::Value,
    manifest: &pylon_kernel::AppManifest,
    out: &mut Vec<String>,
) {
    if !out.iter().any(|e| e == entity_name) {
        out.push(entity_name.to_string());
    }
    let Some(include) = opts.get("include").and_then(|v| v.as_object()) else {
        return;
    };
    let Some(ent) = manifest.entities.iter().find(|e| e.name == entity_name) else {
        return;
    };
    for (rel_name, sub_opts) in include {
        if let Some(rel) = ent.relations.iter().find(|r| r.name == *rel_name) {
            collect_graph_entities(&rel.target, sub_opts, manifest, out);
        }
    }
}

/// Project every row in a graph-query result for the wire: strip
/// `serverOnly` columns and User-entity secrets from the top-level rows
/// AND from every `include`d relation's rows (each keyed by relation
/// name and projected against the relation's *target* entity).
fn project_graph_result(
    result: &mut serde_json::Value,
    query: &serde_json::Value,
    manifest: &pylon_kernel::AppManifest,
    auth_user: &pylon_kernel::ManifestAuthUserConfig,
) {
    let Some(result_obj) = result.as_object_mut() else {
        return;
    };
    for (entity_name, rows_val) in result_obj.iter_mut() {
        let options = query.get(entity_name).unwrap_or(&serde_json::Value::Null);
        project_graph_rows(rows_val, options, manifest, auth_user, entity_name);
    }
}

fn project_graph_rows(
    value: &mut serde_json::Value,
    options: &serde_json::Value,
    manifest: &pylon_kernel::AppManifest,
    auth_user: &pylon_kernel::ManifestAuthUserConfig,
    entity: &str,
) {
    if let Some(rows) = value.as_array_mut() {
        for row in rows {
            project_graph_rows(row, options, manifest, auth_user, entity);
        }
        return;
    }
    let Some(row) = value.as_object_mut() else {
        *value = serde_json::Value::Null;
        return;
    };
    let mut related = serde_json::Map::new();
    if let (Some(includes), Some(definition)) = (
        options.get("include").and_then(|value| value.as_object()),
        manifest
            .entities
            .iter()
            .find(|definition| definition.name == entity),
    ) {
        for (name, child_options) in includes {
            if let Some(relation) = definition
                .relations
                .iter()
                .find(|relation| relation.name == *name)
            {
                if let Some(mut child) = row.remove(name) {
                    project_graph_rows(
                        &mut child,
                        child_options,
                        manifest,
                        auth_user,
                        &relation.target,
                    );
                    related.insert(name.clone(), child);
                }
            }
        }
    }
    let taken = value.take();
    *value = crate::project_row_for_wire(manifest, auth_user, entity, taken);
    if let Some(row) = value.as_object_mut() {
        row.extend(related);
    }
}

fn validate_public_aggregate(
    manifest: &pylon_kernel::AppManifest,
    entity: &str,
    spec: &serde_json::Value,
) -> Result<(), (u16, String)> {
    // The tenant filter requires an object. A non-object `where` would
    // skip that filter and reach storage as an unrestricted aggregate.
    if !spec.is_object() || spec.get("where").is_some_and(|filter| !filter.is_object()) {
        return Err((
            400,
            json_error("INVALID_QUERY", "aggregate spec and where must be objects"),
        ));
    }
    if let Some(field) = spec.get("count").and_then(|value| value.as_str()) {
        if field != "*" {
            crate::require_public_field(manifest, entity, field)?;
        }
    }
    for key in ["sum", "avg", "min", "max", "countDistinct", "groupBy"] {
        if let Some(fields) = spec.get(key).and_then(|value| value.as_array()) {
            for field in fields {
                if let Some(name) = field
                    .as_str()
                    .or_else(|| field.get("field").and_then(|value| value.as_str()))
                {
                    crate::require_public_field(manifest, entity, name)?;
                }
            }
        }
    }
    if let Some(filter) = spec.get("where") {
        crate::validate_public_filter(manifest, entity, filter)?;
    }
    Ok(())
}

fn validate_public_graph(
    manifest: &pylon_kernel::AppManifest,
    entity: &str,
    options: &serde_json::Value,
) -> Result<(), (u16, String)> {
    if let Some(filter) = options.get("where") {
        crate::validate_public_filter(manifest, entity, filter)?;
    }
    if let (Some(includes), Some(definition)) = (
        options.get("include").and_then(|value| value.as_object()),
        manifest
            .entities
            .iter()
            .find(|definition| definition.name == entity),
    ) {
        for (name, options) in includes {
            if let Some(relation) = definition
                .relations
                .iter()
                .find(|relation| relation.name == *name)
            {
                validate_public_graph(manifest, &relation.target, options)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod public_field_tests {
    use super::*;
    use pylon_kernel::{AppManifest, ManifestEntity, ManifestField, ManifestRelation};
    use serde_json::json;

    fn manifest() -> AppManifest {
        AppManifest {
            entities: vec![ManifestEntity {
                name: "Doc".into(),
                fields: vec![
                    ManifestField {
                        name: "title".into(),
                        ..Default::default()
                    },
                    ManifestField {
                        name: "secret".into(),
                        server_only: true,
                        ..Default::default()
                    },
                ],
                relations: vec![ManifestRelation {
                    name: "children".into(),
                    target: "Doc".into(),
                    field: "parentId".into(),
                    many: true,
                }],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn graph_projection_preserves_requested_nested_relations_only() {
        let manifest = manifest();
        let query = json!({"Doc":{"include":{"children":{"include":{"children":{}}}}}});
        let mut result = json!({"Doc":[{"id":"a", "title":"root", "removedSecret":"hidden", "children":[{"id":"b", "secret":"hidden", "children":[{"id":"c", "removedSecret":"hidden", "children":"old-column"}]}]}]});
        project_graph_result(&mut result, &query, &manifest, &manifest.auth.user);
        assert_eq!(
            result,
            json!({"Doc":[{"id":"a", "title":"root", "children":[{"id":"b", "children":[{"id":"c"}]}]}]})
        );
    }

    #[test]
    fn aggregate_requires_object_spec_and_filter() {
        let manifest = manifest();
        for invalid in [
            json!(null),
            json!([]),
            json!("invalid"),
            json!(false),
            json!(0),
        ] {
            for spec in [invalid.clone(), json!({"count": "*", "where": invalid})] {
                let (status, body) =
                    validate_public_aggregate(&manifest, "Doc", &spec).unwrap_err();
                assert_eq!(status, 400);
                assert!(body.contains("INVALID_QUERY"));
            }
        }
        for spec in [
            json!({"count": "*"}),
            json!({"count": "*", "where": {"title": "allowed"}}),
        ] {
            assert!(validate_public_aggregate(&manifest, "Doc", &spec).is_ok());
        }
    }

    #[test]
    fn aggregate_and_graph_filters_reject_hidden_user_fields() {
        let mut manifest = manifest();
        manifest.auth.user.entity = "Doc".into();
        manifest.auth.user.expose = vec!["title".into()];
        for field in ["secret", "passwordHash", "removed", "_token"] {
            assert!(validate_public_aggregate(&manifest, "Doc", &json!({"min":[field]})).is_err());
        }
        manifest.auth.user.hide = vec!["title".into()];
        assert!(
            validate_public_aggregate(&manifest, "Doc", &json!({"groupBy":["title"]})).is_err()
        );
        assert!(validate_public_graph(
            &manifest,
            "Doc",
            &json!({"include":{"children":{"where":{"title":"probe"}}}})
        )
        .is_err());
        assert!(validate_public_aggregate(&manifest, "Doc", &json!({"count":"*"})).is_ok());
    }
}
