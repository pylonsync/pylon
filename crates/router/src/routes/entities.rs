//! Entity-CRUD routes: cursor pagination, batch (admin), and the main
//! `/api/entities/<entity>[/<id>]` GET/POST/PATCH/DELETE surface.
//!
//! Every path applies the entity's read/insert/update/delete policy
//! before dispatching. Per-row policies on PATCH/DELETE evaluate
//! against the EXISTING row (loaded once here) so a caller can't
//! sidestep ownership rules by omitting the ownership field from
//! their patch.

use crate::mutate::{apply_mutation, denied_response, MutationCtx, MutationOp};
use crate::sealed_cursor::CursorSeal;
use crate::{
    handle_delete, handle_get, handle_insert, handle_list, handle_update, json_error,
    json_error_safe, RouterContext,
};
use pylon_http::HttpMethod;

/// Prefix of the cursor a capped replication fetch hands out. The rest is
/// sealed: the rows emitted so far and the id to continue below. Clients
/// pass a cursor back unread, so its form is the server's own.
const TAIL_CURSOR_PREFIX: &str = "tail.";

/// Prefix of the cursor of a page that ended at the scan budget. The rest is
/// sealed: the id to continue after, and how many pages of the fetch ended
/// so. A server of an older version reads the
/// cursor as a row id; this prefix sorts before every id, with punctuation
/// counted or not, so that server starts again at the first row.
const SCAN_CURSOR_PREFIX: &str = "-0000000000000000000000000000000000000000.";

/// Where a capped replication fetch continues: the rows earlier pages
/// emitted, the id to read below, and how many of the pages ended at the
/// scan budget. Anything else starts at the newest row. A server of an older
/// version hands out `<rows>.<id>` in the open.
fn parse_tail_cursor(seal: &CursorSeal, after: Option<&str>) -> (usize, Option<String>, u32) {
    let Some(rest) = after.and_then(|a| a.strip_prefix(TAIL_CURSOR_PREFIX)) else {
        return (0, None, 0);
    };
    let position = match rest.split_once('.') {
        Some((n, id)) => n.parse::<usize>().ok().map(|n| (n, id.to_string(), 0)),
        None => seal
            .open(rest)
            .and_then(|position| serde_json::from_value(position).ok()),
    };
    match position {
        Some((emitted, id, short_pages)) if !id.is_empty() => (emitted, Some(id), short_pages),
        _ => (0, None, 0),
    }
}

/// Rows one page of a replication fetch may read, visible or not, after
/// `short_pages` pages that ended at this budget. A client stops after 20
/// pages and starts again at the first row next time, so the budget grows:
/// each fetch gets to the end of a table whose visible rows are far apart.
fn replication_scan_budget(short_pages: u32) -> usize {
    crate::routes::sync::snapshot_scan_budget()
        .saturating_mul(1 << short_pages.saturating_sub(3).min(10))
}

/// One page of a replication fetch (`?sync=1`) of an entity with a
/// `sync_limit`: the newest `cap` rows the caller can see, newest first,
/// `limit` rows per page. The same set the snapshot pull gives a replica
/// (see the tail walk in routes/sync.rs).
///
/// Before this, the fetch applied the entity's scope but not its cap, and
/// walked the table from the oldest row. A reconcile of an entity capped at
/// 2,000 rows downloaded every in-scope row, up to the client's 20,000-row
/// limit, on every pass.
///
/// `None`: the store cannot scan backwards and nothing was read.
fn capped_replication_page(
    ctx: &RouterContext,
    seal: &CursorSeal,
    entity_name: &str,
    cap: usize,
    after: Option<&str>,
    limit: usize,
) -> Option<(u16, String)> {
    const RAW_CHUNK: usize = 200;
    const FILTERED_CHUNK: usize = 1000;
    let limit = limit.max(1);
    let (mut emitted, mut before, mut short_pages) = parse_tail_cursor(seal, after);
    let fresh_start = before.is_none();
    let scope_filter = ctx
        .policy_engine
        .effective_read_filter(entity_name, ctx.auth_ctx, true);
    if matches!(
        scope_filter,
        Some(pylon_kernel::row_filter::RowFilter::Nothing)
    ) {
        return Some((
            200,
            serde_json::json!({
                "data": [],
                "next_cursor": null,
                "has_more": false,
            })
            .to_string(),
        ));
    }
    let chunk = match scope_filter {
        Some(_) => FILTERED_CHUNK,
        None => RAW_CHUNK,
    };
    let scan_budget = replication_scan_budget(short_pages);
    let manifest = ctx.store.manifest();
    let auth_user = &manifest.auth.user;
    let mut page: Vec<serde_json::Value> = Vec::new();
    let mut scanned = 0usize;
    let mut exhausted = false;
    'walk: while emitted < cap {
        let read = match &scope_filter {
            Some(filter) => {
                ctx.store
                    .list_last_filtered(entity_name, before.as_deref(), chunk, filter)
            }
            None => ctx.store.list_last(entity_name, before.as_deref(), chunk),
        };
        let rows = match read {
            Ok(Some(rows)) => rows,
            Ok(None) if fresh_start && page.is_empty() => return None,
            Ok(None) => {
                exhausted = true;
                break;
            }
            Err(e) => {
                return Some((
                    crate::query_failure_status(&e.code),
                    json_error(&e.code, &e.message),
                ))
            }
        };
        let last_chunk = rows.len() < chunk;
        for row in rows {
            let Some(row_id) = row.get("id").and_then(|v| v.as_str()).map(str::to_string) else {
                continue;
            };
            before = Some(row_id);
            scanned += 1;
            // The client removes rows that are not in the pages it gets, so
            // a page is complete or an error.
            let visible = match ctx
                .policy_engine
                .in_replica(entity_name, ctx.auth_ctx, Some(&row))
            {
                Ok(visible) => visible,
                Err(e) => return Some(crate::mutate::denied_response(entity_name, &e)),
            };
            if visible {
                page.push(crate::project_row_for_replication(
                    manifest,
                    auth_user,
                    entity_name,
                    row,
                ));
                emitted += 1;
                if emitted >= cap || page.len() >= limit {
                    break 'walk;
                }
            }
            if scanned >= scan_budget {
                short_pages += 1;
                break 'walk;
            }
        }
        if last_chunk {
            exhausted = true;
            break;
        }
    }
    let has_more = emitted < cap && !exhausted;
    let next_cursor = match (&before, has_more) {
        (Some(id), true) => {
            let position = seal.seal(&serde_json::json!([emitted, id, short_pages]));
            Some(format!("{TAIL_CURSOR_PREFIX}{position}"))
        }
        _ => None,
    };
    let mut response = serde_json::json!({
        "next_cursor": next_cursor,
        "has_more": has_more,
    });
    response["data"] = serde_json::Value::Array(page);
    Some((200, response.to_string()))
}

pub(crate) fn handle(
    ctx: &RouterContext,
    method: HttpMethod,
    url: &str,
    body: &str,
    _auth_token: Option<&str>,
) -> Option<(u16, String)> {
    // GET /api/entities/<entity>/cursor
    if let Some(rest) = url.strip_prefix("/api/entities/") {
        let rest_no_qs = rest.split('?').next().unwrap_or(rest);
        if let Some(entity_name) = rest_no_qs.strip_suffix("/cursor") {
            if method == HttpMethod::Get {
                // Per-row read-policy evaluation below; a tenant gate asks the
                // same `exists(...)` question of every row. Memoized for this
                // page only — see ExistsMemo. Same reasoning as the snapshot
                // path in routes/sync.rs.
                let _exists_memo = pylon_policy::ExistsMemo::scope();
                // Codex P1: same underscore-prefix gate as below —
                // framework-managed entities are admin-only on the
                // entity REST surface.
                if entity_name.starts_with('_') && !ctx.auth_ctx.is_unscoped_admin() {
                    return Some((404, json_error("NOT_FOUND", "Entity not found")));
                }
                // Scan-aware pre-check: hard-deny policies (`"false"`
                // or default-deny) still 403 here. Data-dependent
                // predicates (anything referencing `data.X`) are
                // deferred to per-row filtering below — without this
                // deferral, `auth.tenantId == data.orgId` evaluates
                // `data.orgId` to Null at pre-check time, the
                // comparison resolves to false, and every tenant-
                // scoped cursor returns 403 to legitimate members.
                let scan = ctx
                    .policy_engine
                    .check_entity_scan(entity_name, ctx.auth_ctx);
                if !scan.is_allowed() {
                    return Some(denied_response(&format!("cursor {entity_name}"), &scan));
                }
                let after: Option<&str> = url
                    .split("after=")
                    .nth(1)
                    .and_then(|s| s.split('&').next())
                    .filter(|s| !s.is_empty());
                // `?sync=1` marks this as a REPLICATION fetch — the sync
                // engine filling a client's local replica, not an app reading
                // the table. Only then does the entity's `sync_scope` apply.
                //
                // The distinction matters: `sync: false` documents that direct
                // reads and policies are unchanged, and a scope is the same
                // kind of promise. An app that deliberately reads outside the
                // replicated window (an archive view, an admin report) must
                // still get its rows, so scoping every caller would silently
                // break reads that have nothing to do with replication.
                let replication_fetch = url
                    .split("sync=")
                    .nth(1)
                    .and_then(|s| s.split('&').next())
                    .is_some_and(|v| v == "1" || v == "true");
                // A replication fetch of a `sync: false` entity is empty: the
                // entity is never in a client replica. Without this, rows that
                // reached a replica anyway (an older server's WS fan-out) made
                // every reconcile page the whole table.
                if replication_fetch
                    && !crate::is_replicated_entity(ctx.store.manifest(), entity_name)
                {
                    return Some((
                        200,
                        serde_json::json!({
                            "data": [],
                            "next_cursor": null,
                            "has_more": false,
                        })
                        .to_string(),
                    ));
                }
                // Replication fetches page at up to 5000 — a reconcile sweep
                // pays one round trip per page, so the cap directly divides
                // sweep latency. The client starts at 1000 and doubles. Total
                // scan work is the same either way; only the slicing changes.
                // App reads keep the 100 cap.
                let limit_cap: usize = if replication_fetch { 5000 } else { 100 };
                let limit: usize = url
                    .split("limit=")
                    .nth(1)
                    .and_then(|s| s.split('&').next())
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(20)
                    .clamp(1, limit_cap);
                let seal = match CursorSeal::new(ctx, &format!("entity:{entity_name}")) {
                    Ok(seal) => seal,
                    Err(refused) => return Some(refused),
                };

                // A capped entity (`sync: { limit }`) replicates the newest
                // `cap` rows the caller can see. `None` means the store
                // cannot scan backwards: the ascending walk below answers.
                if replication_fetch {
                    let cap = ctx
                        .store
                        .manifest()
                        .entities
                        .iter()
                        .find(|e| e.name == entity_name)
                        .and_then(|e| e.sync_limit);
                    // A cursor an older server handed out (a bare row id)
                    // continues that server's ascending walk below. Starting
                    // the newest-first walk in the middle of it would mix two
                    // row sets in one fetch.
                    let legacy_cursor = after.is_some_and(|a| !a.starts_with(TAIL_CURSOR_PREFIX));
                    if let Some(cap) = cap.filter(|_| !legacy_cursor) {
                        if let Some(response) =
                            capped_replication_page(ctx, &seal, entity_name, cap, after, limit)
                        {
                            return Some(response);
                        }
                    }
                }

                // Scan raw pages until we accumulate enough visible rows
                // after the read-policy filter or exhaust the source.
                // Previously this fetched `limit + 1` raw rows once and
                // declared `has_more` from the filtered count — codex
                // P1: if hidden rows dominate a page, the caller saw an
                // early `has_more: false` even though more visible rows
                // existed further down the source order. The internal
                // scan cursor advances by the last RAW id processed so
                // we don't re-fetch the same hidden tail; the external
                // `next_cursor` returned to the client is the last
                // visible id. A page that ends at the scan budget instead
                // returns the rows found so far, perhaps none, and a sealed
                // cursor: the last row read can be a hidden one.
                let (mut current_after, mut short_pages): (Option<String>, u32) =
                    match after.map(|a| (a, a.strip_prefix(SCAN_CURSOR_PREFIX))) {
                        Some((_, Some(sealed))) => seal
                            .open(sealed)
                            .and_then(|position| serde_json::from_value(position).ok())
                            .unwrap_or_default(),
                        Some((id, None)) => (Some(id.to_string()), 0),
                        None => (None, 0),
                    };
                let scan_budget = if replication_fetch {
                    replication_scan_budget(short_pages)
                } else {
                    crate::routes::sync::snapshot_scan_budget()
                };
                let mut scanned = 0usize;
                const RAW_BATCH: usize = 200;
                // Push down read policy (and replication scope on `?sync=1`)
                // into the storage query where possible so multi-tenant scans
                // don't walk other tenants' rows. The per-row checks below
                // still decide each returned row.
                let scope_filter = ctx.policy_engine.effective_read_filter(
                    entity_name,
                    ctx.auth_ctx,
                    replication_fetch,
                );
                if matches!(
                    scope_filter,
                    Some(pylon_kernel::row_filter::RowFilter::Nothing)
                ) {
                    return Some((
                        200,
                        serde_json::json!({
                            "data": [],
                            "next_cursor": null,
                            "has_more": false,
                        })
                        .to_string(),
                    ));
                }
                let full_batch = match scope_filter {
                    Some(_) => (limit + 1).clamp(RAW_BATCH, 1000),
                    None => RAW_BATCH,
                };
                let manifest = ctx.store.manifest();
                let auth_user = &manifest.auth.user;
                let mut visible: Vec<serde_json::Value> = Vec::new();
                let mut source_exhausted = false;
                let mut fetch_error: Option<pylon_http::DataError> = None;
                while visible.len() <= limit && !source_exhausted && scanned < scan_budget {
                    let raw_batch = full_batch.min(scan_budget - scanned);
                    let read = match &scope_filter {
                        Some(filter) => ctx.store.list_after_filtered(
                            entity_name,
                            current_after.as_deref(),
                            raw_batch,
                            filter,
                        ),
                        None => {
                            ctx.store
                                .list_after(entity_name, current_after.as_deref(), raw_batch)
                        }
                    };
                    let raw = match read {
                        Ok(r) => r,
                        Err(e) => {
                            fetch_error = Some(e);
                            break;
                        }
                    };
                    if raw.len() < raw_batch {
                        source_exhausted = true;
                    }
                    scanned += raw.len();
                    for row in raw {
                        let row_id = row.get("id").and_then(|v| v.as_str()).map(String::from);
                        // Always advance the internal scan cursor — even
                        // for filtered-out rows, so the NEXT raw fetch
                        // starts strictly past everything we've seen.
                        if row_id.is_some() {
                            current_after = row_id;
                        }
                        // Replication scope, on top of the read policy and
                        // only for a replication fetch. Same layering as the
                        // snapshot path in routes/sync.rs. The client removes
                        // rows that are not in the pages it gets, so a page
                        // is complete or an error.
                        let allowed = if replication_fetch {
                            ctx.policy_engine
                                .in_replica(entity_name, ctx.auth_ctx, Some(&row))
                        } else {
                            ctx.policy_engine
                                .check_entity_read(entity_name, ctx.auth_ctx, Some(&row))
                                .decided()
                        };
                        match allowed {
                            Ok(true) => {}
                            Ok(false) => continue,
                            Err(e) => {
                                return Some(crate::mutate::denied_response(entity_name, &e));
                            }
                        }
                        // Apply both wire projections: User-entity
                        // allowlist + `serverOnly` field strip.
                        // Pre-fix only the User-entity allowlist
                        // ran here so server-only fields on non-User
                        // entities leaked through cursor pagination.
                        // Replication fetches additionally shed
                        // `syncOmit` columns — these rows land in the
                        // client replica; a direct read keeps them.
                        visible.push(if replication_fetch {
                            crate::project_row_for_replication(
                                manifest,
                                auth_user,
                                entity_name,
                                row,
                            )
                        } else {
                            crate::project_row_for_wire(manifest, auth_user, entity_name, row)
                        });
                        if visible.len() > limit {
                            break;
                        }
                    }
                }
                if let Some(e) = fetch_error {
                    return Some((
                        crate::query_failure_status(&e.code),
                        json_error(&e.code, &e.message),
                    ));
                }
                let page_full = visible.len() > limit;
                let has_more = page_full || !source_exhausted;
                let page: Vec<serde_json::Value> = visible.into_iter().take(limit).collect();
                let last_visible = page
                    .last()
                    .and_then(|r| r.get("id"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let scan_cursor = |id: &Option<String>, short_pages: u32| {
                    let position = serde_json::json!([id, short_pages]);
                    Some(format!("{SCAN_CURSOR_PREFIX}{}", seal.seal(&position)))
                };
                let next_cursor = if has_more && !page_full {
                    short_pages += 1;
                    scan_cursor(&current_after, short_pages)
                } else if has_more && replication_fetch && short_pages > 0 {
                    scan_cursor(&last_visible, short_pages)
                } else {
                    last_visible
                };
                let mut response = serde_json::json!({
                    "next_cursor": next_cursor,
                    "has_more": has_more,
                });
                response["data"] = serde_json::Value::Array(page);
                return Some((200, response.to_string()));
            }
        }
    }

    // POST /api/batch (global admin-only; bypasses per-op entity policies)
    if url == "/api/batch" && method == HttpMethod::Post {
        if let Some(err) = crate::require_global_admin(ctx) {
            return Some(err);
        }
        let batch: serde_json::Value = match serde_json::from_str(body) {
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
        let ops = match batch.get("operations").and_then(|v| v.as_array()) {
            Some(arr) => arr,
            None => {
                return Some((
                    400,
                    json_error(
                        "MISSING_OPERATIONS",
                        "Request body must contain an \"operations\" array",
                    ),
                ));
            }
        };

        let mut results: Vec<serde_json::Value> = Vec::new();
        let mut succeeded: u32 = 0;
        let mut failed: u32 = 0;

        let mctx = MutationCtx::from_router_admin(ctx);
        for op in ops {
            let op_type = op.get("op").and_then(|v| v.as_str()).unwrap_or("");
            let entity = op.get("entity").and_then(|v| v.as_str()).unwrap_or("");

            match op_type {
                "insert" => {
                    let data = op.get("data").cloned().unwrap_or(serde_json::json!({}));
                    match apply_mutation(
                        &mctx,
                        MutationOp::Insert {
                            entity,
                            data: &data,
                        },
                    ) {
                        Ok(outcome) => {
                            results.push(serde_json::json!({
                                "op": "insert",
                                "id": outcome.row_id,
                                "ok": true,
                            }));
                            succeeded += 1;
                        }
                        Err(err) => {
                            let (_status, _code, message) = crate::mutate::error_response(&err);
                            results.push(serde_json::json!({
                                "op": "insert",
                                "ok": false,
                                "error": message,
                            }));
                            failed += 1;
                        }
                    }
                }
                "update" => {
                    let id = op.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let data = op.get("data").cloned().unwrap_or(serde_json::json!({}));
                    match apply_mutation(
                        &mctx,
                        MutationOp::Update {
                            entity,
                            row_id: id,
                            data: &data,
                        },
                    ) {
                        Ok(_) => {
                            results.push(serde_json::json!({
                                "op": "update",
                                "id": id,
                                "ok": true,
                            }));
                            succeeded += 1;
                        }
                        Err(err) => {
                            let (_status, _code, message) = crate::mutate::error_response(&err);
                            results.push(serde_json::json!({
                                "op": "update",
                                "id": id,
                                "ok": false,
                                "error": message,
                            }));
                            failed += 1;
                        }
                    }
                }
                "delete" => {
                    let id = op.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    match apply_mutation(&mctx, MutationOp::Delete { entity, row_id: id }) {
                        Ok(_) => {
                            results.push(serde_json::json!({"op": "delete", "id": id, "ok": true}));
                            succeeded += 1;
                        }
                        Err(err) => {
                            let (_status, _code, message) = crate::mutate::error_response(&err);
                            results.push(serde_json::json!({
                                "op": "delete",
                                "id": id,
                                "ok": false,
                                "error": message,
                            }));
                            failed += 1;
                        }
                    }
                }
                _ => {
                    results.push(
                        serde_json::json!({"op": op_type, "ok": false, "error": "unknown operation"}),
                    );
                    failed += 1;
                }
            }
        }

        return Some((
            200,
            serde_json::json!({
                "results": results,
                "succeeded": succeeded,
                "failed": failed,
            })
            .to_string(),
        ));
    }

    // /api/entities/<entity>[/<id>] GET/POST/PATCH/DELETE
    if let Some(path) = url.strip_prefix("/api/entities/") {
        let path = path.split('?').next().unwrap_or(path);
        let segments: Vec<&str> = path.splitn(2, '/').collect();
        let entity_name = segments[0];
        let entity_id = segments.get(1).filter(|s| !s.is_empty()).copied();

        // Codex P1: underscore-prefix entities are framework-managed
        // (`_Connection`, `_PylonJobs`, etc.). The policy layer
        // bypasses them as "internal scaffolding" — but the entity
        // REST surface still mounts them, so a SELECT cursor
        // enumerates every user's connection metadata. Gate the
        // surface to admin-only at the route edge.
        if entity_name.starts_with('_') && !ctx.auth_ctx.is_unscoped_admin() {
            return Some((404, json_error("NOT_FOUND", "Entity not found")));
        }

        // Parse body up-front for POST/PATCH so the policy can see
        // incoming data. Parse errors short-circuit to 400 before the
        // store is touched.
        let parsed_body_for_policy: Option<serde_json::Value> = match method {
            HttpMethod::Post | HttpMethod::Patch if !body.trim().is_empty() => {
                match serde_json::from_str(body) {
                    Ok(v) => Some(v),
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
                }
            }
            _ => None,
        };

        // Pre-fetch the row for GET/PATCH/DELETE-by-id so policies
        // that reference `data.*` (ownership, tenant, etc.) actually
        // see the row they're authorizing against. Skipping this on
        // GET caused `auth.userId == data.id` to ALWAYS deny — the
        // policy evaluator can't compare userId against an absent
        // `data.id`. PATCH/DELETE already loaded the row to defend
        // against bypass-via-omitted-fields; GET joins them.
        let existing_row_for_policy: Option<serde_json::Value> = match (method, entity_id) {
            (HttpMethod::Get, Some(id))
            | (HttpMethod::Patch, Some(id))
            | (HttpMethod::Delete, Some(id)) => match ctx.store.get_by_id(entity_name, id) {
                Ok(row) => row,
                Err(e) if crate::store_failure_status(&e.code) == 503 => {
                    return Some((503, json_error(&e.code, &e.message)));
                }
                // The policy decides without the row; the read or write
                // below meets the error again.
                Err(_) => None,
            },
            _ => None,
        };

        // Reject forbidden client writes (privileged auth-owned `User` columns
        // on POST and PATCH, plus `.readonly()` fields on PATCH) BEFORE policy
        // evaluation — closes both privilege escalation on `User` and
        // IDOR-via-update-payload shapes. See `reject_client_forbidden_fields`
        // for the field-level semantics.
        if matches!(method, HttpMethod::Post | HttpMethod::Patch) {
            if let Some(payload) = parsed_body_for_policy.as_ref() {
                if let Err((code, message)) = crate::reject_client_forbidden_fields(
                    ctx.store.manifest(),
                    entity_name,
                    payload,
                    ctx.auth_ctx,
                    method == HttpMethod::Patch,
                ) {
                    let status = if code == "FORBIDDEN_FIELD" { 403 } else { 400 };
                    return Some((status, crate::json_error(code, &message)));
                }
            }
        }

        let check = |row: Option<&serde_json::Value>| match method {
            // GET-by-id authorizes against the fetched row. GET-list has no
            // row at the edge, so a data-dependent read policy can't be
            // evaluated here — use the scan-level gate (rejects only
            // data-INDEPENDENT denials) and defer per-row filtering to
            // `handle_list`. Without the scan gate + per-row filter, a
            // data-independent-OR policy (`auth.userId != null || …`) passes
            // the edge with data:None and `handle_list` dumps EVERY row
            // (cross-tenant read); and a purely data-dependent policy 403s
            // the whole list for legitimate members.
            HttpMethod::Get if entity_id.is_none() => ctx
                .policy_engine
                .check_entity_scan(entity_name, ctx.auth_ctx),
            HttpMethod::Get => ctx
                .policy_engine
                .check_entity_read(entity_name, ctx.auth_ctx, row),
            HttpMethod::Post => ctx.policy_engine.check_entity_insert(
                entity_name,
                ctx.auth_ctx,
                parsed_body_for_policy.as_ref(),
            ),
            // Checked against the stored row AND the row after the patch,
            // so a PATCH can't move a row out of the caller's scope.
            HttpMethod::Patch => ctx.policy_engine.check_entity_update(
                entity_name,
                ctx.auth_ctx,
                row,
                parsed_body_for_policy.as_ref(),
            ),
            HttpMethod::Delete => {
                ctx.policy_engine
                    .check_entity_delete(entity_name, ctx.auth_ctx, row)
            }
            _ => pylon_policy::PolicyResult::Allowed,
        };
        let row = existing_row_for_policy.as_ref();
        let mut policy_check = check(row);
        if let (Some(id), Some(_), false) = (entity_id, row, policy_check.is_allowed()) {
            // A row the caller may not read gets the answer for a missing
            // row. For a write, `write_one` refuses the row the same way.
            let read = ctx
                .policy_engine
                .check_entity_read(entity_name, ctx.auth_ctx, row);
            if read.is_lookup_failure() {
                policy_check = read;
            } else if !read.is_allowed() && !policy_check.is_lookup_failure() {
                policy_check = check(None);
                if policy_check.is_allowed() && method == HttpMethod::Get {
                    return Some(crate::row_not_found(entity_name, id));
                }
            }
        }
        if !policy_check.is_allowed() {
            return Some(denied_response(
                &format!("{method:?} {entity_name}"),
                &policy_check,
            ));
        }

        return Some(match (method, entity_id) {
            (HttpMethod::Get, None) => handle_list(ctx, entity_name, url),
            (HttpMethod::Post, None) => handle_insert(ctx, entity_name, body),
            (HttpMethod::Get, Some(id)) => handle_get(ctx.store, entity_name, id),
            (HttpMethod::Patch, Some(id)) => handle_update(ctx, entity_name, id, body),
            (HttpMethod::Delete, Some(id)) => handle_delete(ctx, entity_name, id),
            _ => (405, json_error("METHOD_NOT_ALLOWED", "Method not allowed")),
        });
    }

    None
}
