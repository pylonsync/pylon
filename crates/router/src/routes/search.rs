//! `POST /api/search/<entity>` — faceted search over the entity's
//! search index. Refuses entities whose read policy depends on row
//! data because facet aggregates would leak counts even when hits
//! were filtered.

use crate::{json_error, parse_json, RouterContext};
use pylon_http::HttpMethod;

pub(crate) fn handle(
    ctx: &RouterContext,
    method: HttpMethod,
    url: &str,
    body: &str,
    _auth_token: Option<&str>,
) -> Option<(u16, String)> {
    let rest = url.strip_prefix("/api/search/")?;
    let entity_name = rest.split('?').next().unwrap_or(rest).trim_end_matches('/');
    if entity_name.is_empty() {
        return Some((
            400,
            json_error("MISSING_ENTITY", "search path is /api/search/<Entity>"),
        ));
    }
    if method != HttpMethod::Post {
        return Some((
            405,
            json_error(
                "METHOD_NOT_ALLOWED",
                "search requires POST with a JSON body",
            ),
        ));
    }
    let query_json: serde_json::Value = match parse_json(body) {
        Ok(v) => v,
        Err((status, message)) => return Some((status, message)),
    };
    // Refuse search on entities whose read policy depends on per-row
    // fields (e.g. `auth.userId == data.ownerId`). Facet counts +
    // totals are computed across the full match-set via bitmap
    // intersection — exposing aggregates for row-scoped data leaks
    // "how many X does tenant Y have" even if individual hits were
    // filtered. Check the policy expression for row dependencies.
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
                     Faceted search computes aggregates over every match and would \
                     leak counts for rows you can't read. Make the read policy \
                     row-independent, or disable search: in the manifest."
                ),
            ),
        ));
    }
    Some(match ctx.store.search(entity_name, &query_json) {
        Ok(mut result) => {
            // Belt-and-suspenders per-hit filter. With the check
            // above, the policy already allows "anyone who passes the
            // auth check" — should be a no-op here, but guards against
            // future relaxations of that check.
            if let Some(hits) = result.get_mut("hits").and_then(|v| v.as_array_mut()) {
                let manifest = ctx.store.manifest();
                let auth_user = &manifest.auth.user;
                let readable = match crate::readable_rows(ctx, entity_name, std::mem::take(hits)) {
                    Ok(rows) => rows,
                    Err(failed) => return Some(failed),
                };
                let projected: Vec<serde_json::Value> = readable
                    .into_iter()
                    // Wire projection — hits are full rows straight off the
                    // entity table, so `server_only` fields (and the User
                    // row's passwordHash) must be stripped here exactly like
                    // every other HTTP read surface. Pre-fix, /api/search
                    // returned serverOnly columns to any caller passing the
                    // read policy.
                    .map(|hit| crate::project_row_for_wire(manifest, auth_user, entity_name, hit))
                    .collect();
                *hits = projected;
            }
            (200, result.to_string())
        }
        Err(e) => {
            let status = match e.code.as_str() {
                "ENTITY_NOT_FOUND" => 404,
                "SEARCH_NOT_CONFIGURED" | "INVALID_QUERY" => 400,
                code => crate::store_failure_status(code),
            };
            (status, json_error(&e.code, &e.message))
        }
    })
}
