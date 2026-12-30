//! `POST /api/vector-search/<entity>` — exact k-NN over a
//! `vector(dims)` field. Same aggregate-safety stance as the faceted
//! search route: entities whose read policy depends on row data are
//! refused, because top-k similarity ranks over every row and would
//! leak proximity of rows the caller can't read.

use crate::{json_error, parse_json, RouterContext};
use pylon_http::HttpMethod;

pub(crate) fn handle(
    ctx: &RouterContext,
    method: HttpMethod,
    url: &str,
    body: &str,
    _auth_token: Option<&str>,
) -> Option<(u16, String)> {
    let rest = url.strip_prefix("/api/vector-search/")?;
    let entity_name = rest.split('?').next().unwrap_or(rest).trim_end_matches('/');
    if entity_name.is_empty() {
        return Some((
            400,
            json_error(
                "MISSING_ENTITY",
                "vector search path is /api/vector-search/<Entity>",
            ),
        ));
    }
    if method != HttpMethod::Post {
        return Some((
            405,
            json_error(
                "METHOD_NOT_ALLOWED",
                "vector search requires POST with a JSON body",
            ),
        ));
    }
    let query_json: serde_json::Value = match parse_json(body) {
        Ok(v) => v,
        Err((status, message)) => return Some((status, message)),
    };
    // Aggregate safety requires a policy with no row dependencies.
    let aggregate = ctx
        .policy_engine
        .check_entity_read_aggregate(entity_name, ctx.auth_ctx);
    if aggregate.is_lookup_failure() {
        return Some(crate::mutate::denied_response(entity_name, &aggregate));
    }
    if !aggregate.is_allowed() {
        return Some((
            403,
            json_error(
                "SEARCH_REQUIRES_ROW_INDEPENDENT_POLICY",
                &format!(
                    "Entity {entity_name} has a read policy that depends on row data. \
                     Top-k vector search ranks every row and would leak proximity of \
                     rows you can't read. Make the read policy row-independent, or \
                     search from a server function via ctx.db.vectorSearch."
                ),
            ),
        ));
    }
    if let Some(filter) = query_json.get("filter") {
        if let Err(error) = crate::validate_public_filter(ctx.store.manifest(), entity_name, filter)
        {
            return Some(error);
        }
    }
    // Exact scores let a caller solve for the stored vector, and vector fields
    // are never sent to clients. With "dot" the order alone gives as much,
    // because the caller picks the length of the query vector.
    let show_scores = ctx.auth_ctx.is_unscoped_admin();
    if !show_scores && query_json.get("metric").and_then(|m| m.as_str()) == Some("dot") {
        return Some((
            400,
            json_error(
                "INVALID_QUERY",
                "The \"dot\" metric is not available to clients. Use \"cosine\" or \"l2\", or \
                 search from a server function with ctx.db.vectorSearch.",
            ),
        ));
    }
    Some(match ctx.store.vector_search(entity_name, &query_json) {
        Ok(mut result) => {
            // Belt-and-suspenders per-hit filter + wire projection on
            // each hit's `doc` (hits are `{ id, score, doc }`; only an
            // unscoped admin gets `score`).
            if let Some(hits) = result.get_mut("hits").and_then(|v| v.as_array_mut()) {
                let manifest = ctx.store.manifest();
                let auth_user = &manifest.auth.user;
                let mut failed = None;
                let projected: Vec<serde_json::Value> = std::mem::take(hits)
                    .into_iter()
                    .filter_map(|mut hit| {
                        let doc = hit.get_mut("doc")?.take();
                        let readable = ctx
                            .policy_engine
                            .check_entity_read(entity_name, ctx.auth_ctx, Some(&doc))
                            .decided()
                            .unwrap_or_else(|denied| {
                                failed = Some(crate::mutate::denied_response(entity_name, &denied));
                                false
                            });
                        if !readable {
                            return None;
                        }
                        let projected_doc =
                            crate::project_row_for_wire(manifest, auth_user, entity_name, doc);
                        let fields = hit.as_object_mut()?;
                        fields.insert("doc".to_string(), projected_doc);
                        if !show_scores {
                            fields.remove("score");
                        }
                        Some(hit)
                    })
                    .collect();
                if failed.is_some() {
                    return failed;
                }
                *hits = projected;
            }
            (200, result.to_string())
        }
        Err(e) => {
            let status = match e.code.as_str() {
                "ENTITY_NOT_FOUND" => 404,
                "VECTOR_FIELD_NOT_FOUND" | "INVALID_QUERY" => 400,
                "NOT_SUPPORTED" => 501,
                code => crate::store_failure_status(code),
            };
            (status, json_error(&e.code, &e.message))
        }
    })
}
