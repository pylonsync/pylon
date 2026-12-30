//! `/api/sync/*` + GDPR `/api/admin/users/:id/{export,purge}` routes.
//!
//! Sync pull filters changes through the read-policy fence so callers
//! can't sidestep entity policies via the change feed (regression
//! coverage in the auth-matrix scaffold).
//!
//! Structure: `handle` is a thin top-level router. It dispatches to:
//!   - `handle_snapshot_pull` — snapshot pagination at `since=0`
//!   - `handle_delta_pull`    — change-log tail at `since>0`
//!   - GDPR export/purge      — admin-gated data-subject endpoints
//!   - `handle_push`          — client write path through the
//!                              shared mutation pipeline
//! Plus `project_changes_for_caller` — the read-policy filter of the
//! delta path, which sends current rows and never logged ones.

use crate::mutate::{apply_mutation, MutationCtx, MutationError, MutationOp};
use crate::{gdpr_export, gdpr_purge, json_error, json_error_safe, require_admin, RouterContext};
use pylon_http::HttpMethod;
use pylon_sync::{ChangeEvent, ChangeKind, SyncCursor};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Minimal URL percent-decoder for the snapshot cursor query param.
/// Avoids dragging in a `urlencoding` crate for one usage site.
fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_default()
}

/// Minimal URL percent-encoder for query params. Encodes anything
/// that isn't an unreserved RFC 3986 character.
fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

/// Rows per pull page when the client does not ask (`limit=`). Older
/// clients send no limit and keep the page size they were written for.
const DEFAULT_PAGE_ROWS: usize = 1000;

/// The most rows one pull page may carry, whatever the client asks.
pub const MAX_PAGE_ROWS: usize = 10_000;

/// Approximate JSON bytes one pull page may carry. Pages end at the row
/// limit or at this size, whichever comes first, so a client that asks for
/// large pages of wide rows does not get a response of tens of megabytes.
/// `PYLON_SYNC_PAGE_BYTES` overrides the default of 4 MiB.
fn page_byte_budget() -> usize {
    std::env::var("PYLON_SYNC_PAGE_BYTES")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(4 * 1024 * 1024)
}

/// The rows the client asked for per page (`limit=`), clamped to
/// `1..=MAX_PAGE_ROWS`; `DEFAULT_PAGE_ROWS` when absent.
fn requested_page_rows(url: &str) -> usize {
    url.split('?')
        .nth(1)
        .and_then(|qs| {
            qs.split('&')
                .find_map(|kv| kv.strip_prefix("limit="))
                .and_then(|v| v.parse::<usize>().ok())
        })
        .map(|n| n.clamp(1, MAX_PAGE_ROWS))
        .unwrap_or(DEFAULT_PAGE_ROWS)
}

/// Ends a pull page at a row limit or a byte budget.
struct PageBudget {
    rows: usize,
    bytes: usize,
    used: usize,
}

impl PageBudget {
    fn new(rows: usize) -> Self {
        Self::with_bytes(rows, page_byte_budget())
    }

    fn with_bytes(rows: usize, bytes: usize) -> Self {
        Self {
            rows,
            bytes,
            used: 0,
        }
    }

    /// Count one event's approximate wire size.
    fn add(&mut self, ev: &ChangeEvent) {
        self.used += pylon_sync::event_bytes(ev);
    }

    fn full(&self, rows: usize) -> bool {
        rows >= self.rows || self.used >= self.bytes
    }
}

/// Rows a single snapshot request may TOUCH before paginating.
///
/// Overridable without the environment. Tests need a small budget to force
/// pagination, and `std::env::set_var` from a test thread races every other
/// thread reading the environment — which is why it is unsafe, and which
/// showed up as whole test binaries aborting and their remaining tests failing
/// on `connect: ConnectionRefused`. An atomic is the same knob without the UB.
static SNAPSHOT_SCAN_BUDGET: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Override the per-request scanned-row budget. 0 restores the default.
pub fn set_snapshot_scan_budget(rows: usize) {
    SNAPSHOT_SCAN_BUDGET.store(rows, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn snapshot_scan_budget() -> usize {
    let overridden = SNAPSHOT_SCAN_BUDGET.load(std::sync::atomic::Ordering::Relaxed);
    if overridden > 0 {
        return overridden;
    }
    std::env::var("PYLON_SNAPSHOT_SCAN_BUDGET")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(50_000)
}

pub(crate) fn handle(
    ctx: &RouterContext,
    method: HttpMethod,
    url: &str,
    body: &str,
    auth_token: Option<&str>,
) -> Option<(u16, String)> {
    if url.starts_with("/api/sync/pull") && method == HttpMethod::Get {
        return Some(handle_pull(ctx, url));
    }
    if let Some(out) = handle_gdpr(ctx, method, url) {
        return Some(out);
    }
    if url == "/api/sync/push" && method == HttpMethod::Post {
        return Some(handle_push(ctx, body));
    }
    if url.starts_with("/api/sync/relay-token") && method == HttpMethod::Get {
        return Some(handle_relay_token(ctx, auth_token));
    }
    None
}

// ---------------------------------------------------------------------------
// Relay token
// ---------------------------------------------------------------------------

/// GET /api/sync/relay-token — mint a signed auth blob for the Durable
/// Object sync relay (https://docs.pylonsync.com/operations/sync-relay).
///
/// The relay filters change events per subscriber with `pylon-policy`
/// but has no session store, so the machine authenticates + enriches
/// ONCE here and signs the resulting context. Anonymous callers get an
/// anonymous blob — same as connecting to the machine's own WS, where
/// policies decide row visibility, not the transport.
///
/// 404 when no relay is configured (opt-in surface, mirrors
/// trusted-mint): plain installs must not expose a signing oracle.
fn handle_relay_token(ctx: &RouterContext, auth_token: Option<&str>) -> (u16, String) {
    let secret = std::env::var("PYLON_SYNC_RELAY_SECRET")
        .ok()
        .filter(|s| !s.is_empty());
    let base = std::env::var("PYLON_SYNC_RELAY_URL")
        .ok()
        .filter(|s| !s.is_empty());
    let (Some(secret), Some(base)) = (secret, base) else {
        return (
            404,
            json_error_safe(
                "NOT_FOUND",
                "No sync relay configured",
                "PYLON_SYNC_RELAY_URL / PYLON_SYNC_RELAY_SECRET are unset",
            ),
        );
    };
    let manifest = ctx.store.manifest();
    // The server does not ship this app's changes to the relay (see
    // `relay_limits`); clients sync over the server's WebSocket.
    if !crate::relay_limits(manifest, ctx.policy_engine).is_empty() {
        return (
            404,
            json_error_safe(
                "NOT_FOUND",
                "No sync relay configured",
                "the sync relay cannot filter this app's changes as the server does",
            ),
        );
    }
    let app = std::env::var("PYLON_SYNC_RELAY_APP")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var("PYLON_PROJECT_ID")
                .ok()
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| manifest.name.clone());
    let ttl = std::env::var("PYLON_SYNC_RELAY_TOKEN_TTL_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(pylon_auth::relay_blob::DEFAULT_TTL_SECS);
    let lifetime = match super::relay_token::lifetime(ctx, auth_token, ttl) {
        Ok(lifetime) => lifetime,
        Err(refused) => return refused,
    };
    let exp = lifetime.expires_at;
    let token =
        match pylon_auth::relay_blob::mint(&secret, &app, ctx.auth_ctx, lifetime.issued_ms, exp) {
            Ok(t) => t,
            Err(e) => {
                return (
                    500,
                    json_error_safe(
                        "RELAY_MINT_FAILED",
                        "Could not mint relay token",
                        &e.to_string(),
                    ),
                );
            }
        };
    // The socket endpoint clients should dial. Override for split
    // ingress; default derives ws(s):// from the relay base URL.
    let ws_url = std::env::var("PYLON_SYNC_RELAY_PUBLIC_WS_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let ws_base = if let Some(rest) = base.strip_prefix("https://") {
                format!("wss://{rest}")
            } else if let Some(rest) = base.strip_prefix("http://") {
                format!("ws://{rest}")
            } else {
                base.clone()
            };
            let mut enc = String::with_capacity(app.len());
            for b in app.bytes() {
                match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                        enc.push(b as char)
                    }
                    other => enc.push_str(&format!("%{other:02X}")),
                }
            }
            format!("{}/sync/ws?app={enc}", ws_base.trim_end_matches('/'))
        });
    (
        200,
        serde_json::json!({ "token": token, "url": ws_url, "exp": exp }).to_string(),
    )
}

// ---------------------------------------------------------------------------
// Pull paths
// ---------------------------------------------------------------------------

fn handle_pull(ctx: &RouterContext, url: &str) -> (u16, String) {
    let since: u64 = url
        .split("since=")
        .nth(1)
        .and_then(|s| s.split('&').next())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if since == 0 {
        handle_snapshot_pull(ctx, url)
    } else {
        handle_delta_pull(ctx, url, since)
    }
}

/// Fresh client (since=0): synthesize a snapshot from current entity
/// rows instead of relying on the in-memory change-log tail. Startup
/// seeds the log with current rows, but retention can evict those
/// seed events before the first client connects; a 50k-row table
/// behind a 10k-event log loses 40k seeds. Snapshot-on-pull closes
/// the gap deterministically: every entity is queried at request
/// time, each row emitted as a synthetic Insert with seq = snapshot
/// as-of seq so the caller's cursor lands at the same position the
/// log tail would have given them.
///
/// Pagination: `?snapshot_after=<urlenc(json)>` carries the entity we
/// paused inside + the last row id emitted for it + the pinned
/// as-of seq, so successive pages share one consistent snapshot
/// frame even if writes land mid-pagination.
fn handle_snapshot_pull(ctx: &RouterContext, url: &str) -> (u16, String) {
    const RAW_FETCH_CHUNK: usize = 200;
    const FILTERED_FETCH_CHUNK: usize = 1000;
    let mut page = PageBudget::new(requested_page_rows(url));

    let snapshot_after_raw: Option<String> = url
        .split("snapshot_after=")
        .nth(1)
        .and_then(|s| s.split('&').next())
        .map(|s| s.to_string());
    let mut snapshot_after_parsed: Option<serde_json::Value> = snapshot_after_raw
        .as_deref()
        .map(url_decode)
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    // A present-but-unparseable cursor MUST fail loudly. Falling through to
    // "no cursor" silently restarts the snapshot at page 1, and a client
    // that keeps echoing the bad cursor (e.g. one that re-encoded the
    // opaque value) pulls page 1 in an infinite loop at full tilt.
    if snapshot_after_raw.is_some() && snapshot_after_parsed.is_none() {
        return (
            400,
            json_error_safe(
                "SNAPSHOT_CURSOR_INVALID",
                "snapshot_after did not parse — pass the server-issued value verbatim (it is already URL-encoded)",
                "snapshot_after present but not urlenc(json)",
            ),
        );
    }
    let seal = match crate::sealed_cursor::CursorSeal::new(ctx, "snapshot") {
        Ok(seal) => seal,
        Err(refused) => return refused,
    };
    // A cursor without `v` is one that a server of an older version handed
    // out: its position is in the open.
    if let Some(sealed) = snapshot_after_parsed.as_ref().and_then(|v| v.get("v")) {
        match sealed.as_str().and_then(|v| seal.open(v)) {
            Some(position) => snapshot_after_parsed = Some(position),
            // Made for another user or tenant, or changed on the way.
            None => {
                return (
                    410,
                    json_error(
                        "RESYNC_REQUIRED",
                        "This snapshot cursor is not valid for the caller. Start a new snapshot from since=0.",
                    ),
                );
            }
        }
    }
    // Validate `log_epoch` on snapshot continuations: if a non-persistent
    // server restarted between pages, continuing with the old `snapshot_seq`
    // and pairing it with the new `log_epoch` would silently skip rows or
    // issue an invalid watermark. Fail closed with 410 so the client starts a
    // fresh snapshot from page 1.
    if let Some(token_epoch) = snapshot_after_parsed
        .as_ref()
        .and_then(|v| v.get("ep").and_then(|s| s.as_str()))
    {
        if ctx.change_log.log_epoch() != Some(token_epoch) {
            return (
                410,
                serde_json::json!({
                    "error": {
                        "code": "RESYNC_REQUIRED",
                        "message": "Snapshot continuation epoch expired; restart snapshot pull from since=0"
                    }
                })
                .to_string(),
            );
        }
    }
    let snapshot_after: Option<(String, Option<String>)> =
        snapshot_after_parsed.as_ref().and_then(|v| {
            let entity = v.get("e").and_then(|s| s.as_str())?.to_string();
            let after_id = v.get("a").and_then(|s| s.as_str()).map(|s| s.to_string());
            Some((entity, after_id))
        });
    // Pin snapshot_seq across all pages of a single client's snapshot
    // fetch. Without that, each page would capture a fresh
    // `current_seq` and a write landing between pages could be
    // skipped (page 1 emitted row at seq=N, write landed at seq=N+1,
    // final page advanced cursor to N+2 — the in-between write lost
    // because pages claimed seq=N+2 too). The seq is captured once
    // on the first page and carried through `snapshot_after`.
    let snapshot_seq: u64 = snapshot_after_parsed
        .as_ref()
        .and_then(|v| v.get("s").and_then(|s| s.as_u64()))
        .unwrap_or_else(|| ctx.change_log.durable_seq());

    // Per-request scanned-row budget. The page row limit bounds rows
    // EMITTED, but a data-dependent sparse policy (e.g. `auth.userId ==
    // data.ownerId` on a large shared table) passes `check_entity_scan` and is
    // walked row-by-row, with most rows dropped at the per-row `check_entity_read`
    // fence — so `changes.len()` never reaches the emit limit and the loop would
    // scan the whole table in one request (DB-egress / request-timeout storm,
    // then a never-converging since=0 re-snapshot). Bound rows TOUCHED, not just
    // rows passed: break with a `snapshot_after` continuation once the budget is
    // hit so pagination is bounded by scan progress. Env-tunable for ops.
    let raw_scan_budget: usize = snapshot_scan_budget();

    // Read policies are evaluated PER ROW below, and a tenant gate asks the
    // same `exists(...)` question for every row of the scan — a real app
    // gating its stat tables on an active-subscription check was running three
    // identical subqueries per row, thousands per dashboard load, which
    // dominated the request. Memoize for the length of this scan only; the
    // guard drops with the request so nothing goes stale.
    let _exists_memo = pylon_policy::ExistsMemo::scope();

    let manifest = ctx.store.manifest();
    let auth_user = &manifest.auth.user;
    let mut changes: Vec<ChangeEvent> = Vec::new();
    let mut scanned: usize = 0;
    // (entity, ascending `after` id, rows emitted for the entity, backward
    // `before` id of a capped entity's tail walk)
    let mut next_after: Option<(String, Option<String>, usize, Option<String>)> = None;
    let resume_entity = snapshot_after.as_ref().map(|c| c.0.clone());
    let resume_after_id = snapshot_after.as_ref().and_then(|c| c.1.clone());
    // A capped entity's backward walk resumes before this id.
    let resume_before: Option<String> = snapshot_after_parsed
        .as_ref()
        .and_then(|v| v.get("b").and_then(|s| s.as_str()).map(str::to_string));
    // Rows already emitted for the entity we're resuming INTO. `sync_limit` is
    // a per-client-per-entity ceiling, and a snapshot spans however many
    // requests the page row limit forces — so a counter that reset each
    // request would let a big table emit `limit` rows per page and bound
    // nothing at all.
    let resume_emitted: usize = snapshot_after_parsed
        .as_ref()
        .and_then(|v| v.get("n").and_then(|n| n.as_u64()))
        .unwrap_or(0) as usize;
    // The page ends before a row that could not be read, or whose rule could
    // not be answered. To leave the row out would hide it for good.
    let mut failed = false;
    let mut started = resume_entity.is_none();

    'outer: for entity in &manifest.entities {
        if entity.name.starts_with('_') {
            continue;
        }
        // `sync: false` entities (large server-queried catalogs) are never bulk-
        // replicated into the client — reached via search + by-id fetch instead.
        if !entity.sync {
            continue;
        }
        if !started {
            if Some(&entity.name) == resume_entity.as_ref() {
                started = true;
            } else {
                continue;
            }
        }
        // Entity-level read short-circuits — skip the ENTIRE entity without
        // reading a page, so a deny-all table never gets walked top-to-bottom
        // only to drop every row at the per-row fence below. For a large
        // append-only table (an audit log) that wasted read either dominates
        // DB egress or can't finish inside the request window, so the client
        // never sees `has_more: false` and re-snapshots `since=0` forever
        // (the 2026-06-03 pylon-cloud egress storm).
        //
        // (1) `is_read_statically_denied` — a literal `allowRead: "false"`
        // entity is never bulk-snapshotted to ANY caller, ADMIN INCLUDED.
        // The admin bypass that `check_entity_scan` honors does NOT apply to
        // bulk replication: an admin still reads the table via /api/entities
        // or a function, but the whole ever-growing table is not streamed
        // into their browser on every connect.
        if ctx.policy_engine.is_read_statically_denied(&entity.name) {
            continue;
        }
        // (2) Per-caller scan short-circuit (admin-bypassed): skip entities a
        // non-admin caller can't read at all (a failing data-independent auth
        // gate). Data-dependent tenant policies (`exists(...)`, `data.X ==
        // auth.Y`) return Allowed and are still scanned + per-row filtered.
        let resuming_this_entity = Some(&entity.name) == resume_entity.as_ref();
        match ctx
            .policy_engine
            .check_entity_scan(&entity.name, ctx.auth_ctx)
            .decided()
        {
            Ok(true) => {}
            Ok(false) => continue,
            Err(e) => {
                rule_unanswered(&entity.name, &e);
                failed = true;
                next_after = Some(if resuming_this_entity {
                    (
                        entity.name.clone(),
                        resume_after_id.clone(),
                        resume_emitted,
                        resume_before.clone(),
                    )
                } else {
                    (entity.name.clone(), None, 0, None)
                });
                break 'outer;
            }
        }
        let initial_after = if resuming_this_entity {
            resume_after_id.clone()
        } else {
            None
        };
        let mut entity_after = initial_after;
        let mut emitted_for_entity: usize = if resuming_this_entity {
            resume_emitted
        } else {
            0
        };

        // A capped entity takes the tail of the table, walking BACKWARDS from
        // the newest row, instead of walking it from the beginning: the cap
        // is aimed at time-series tables, and an id-ascending walk truncated
        // to `cap` would hand the replica the OLDEST rows.
        //
        // The walk is paged across requests like the ascending one: a
        // continuation carries the backward position (`b`) and the rows
        // emitted so far (`n`). It stops at `cap` visible rows or at the start
        // of the table. Pre-fix it stopped at the per-request scan budget and
        // emitted what it had with no continuation, so after a bulk import of
        // rows another caller sees, every in-scope row older than 50,000 of
        // them never reached the replica: a rep with ~7,400 in-scope
        // properties synced 70, with no error. Rows dropped by the policy
        // just mean fewer than `cap` arrive, which the contract allows:
        // `sync_limit` is a ceiling, not a quota.
        // Read only the rows the caller's scope can keep (the store runs
        // the scope in its query where it can); the checks below still
        // decide each row.
        let scope_filter =
            ctx.policy_engine
                .effective_read_filter(&entity.name, ctx.auth_ctx, true);
        if let Some(cap) = entity.sync_limit {
            // Paged rather than one `list_last(cap)` fetch: the cap counts
            // VISIBLE rows, and visibility is decided per row by the read
            // policy. A single fetch would take the newest `cap` rows across
            // every tenant and then filter, so on a busy multi-tenant table a
            // quiet tenant could receive nothing at all.
            let mut before: Option<String> = if resuming_this_entity {
                resume_before.clone()
            } else {
                None
            };
            let mut supported = true;
            // This request's rows of the entity, newest first. Emitted
            // oldest-first below, like every other snapshot page.
            let mut batch: Vec<ChangeEvent> = Vec::new();
            // Where the walk paused, when it did: the continuation.
            let mut paused = false;
            'tail: while emitted_for_entity + batch.len() < cap {
                let read = match &scope_filter {
                    Some(filter) => ctx.store.list_last_filtered(
                        &entity.name,
                        before.as_deref(),
                        RAW_FETCH_CHUNK,
                        filter,
                    ),
                    None => ctx
                        .store
                        .list_last(&entity.name, before.as_deref(), RAW_FETCH_CHUNK),
                };
                let rows = match read {
                    Ok(Some(rows)) => rows,
                    // Store can't scan backwards — fall through to the
                    // ascending walk rather than failing the snapshot.
                    Ok(None) if batch.is_empty() && before.is_none() => {
                        supported = false;
                        break;
                    }
                    Ok(None) => break,
                    Err(e) => {
                        tracing::error!(
                            entity = %entity.name,
                            error = ?e,
                            "sync_limit tail read failed; the client asks again from there"
                        );
                        failed = true;
                        paused = true;
                        break 'tail;
                    }
                };
                if rows.is_empty() {
                    break;
                }
                let chunk_len = rows.len();
                for row in rows {
                    let Some(row_id) = row.get("id").and_then(|v| v.as_str()).map(str::to_string)
                    else {
                        continue;
                    };
                    scanned += 1;
                    let visible =
                        match ctx
                            .policy_engine
                            .in_replica(&entity.name, ctx.auth_ctx, Some(&row))
                        {
                            Ok(visible) => visible,
                            Err(e) => {
                                rule_unanswered(&entity.name, &e);
                                failed = true;
                                paused = true;
                                break 'tail;
                            }
                        };
                    before = Some(row_id.clone());
                    if visible {
                        let event = ChangeEvent {
                            seq: snapshot_seq,
                            entity: entity.name.clone(),
                            row_id,
                            kind: ChangeKind::Insert,
                            data: Some(crate::project_row_for_replication(
                                manifest,
                                auth_user,
                                &entity.name,
                                row,
                            )),
                            prev_data: None,
                            timestamp: String::new(),
                        };
                        page.add(&event);
                        batch.push(event);
                        if emitted_for_entity + batch.len() >= cap {
                            break 'tail;
                        }
                        if page.full(changes.len() + batch.len()) {
                            paused = true;
                            break 'tail;
                        }
                    }
                    // Bound rows TOUCHED per request, as the ascending path
                    // does: pause with a continuation instead of stopping.
                    if scanned >= raw_scan_budget {
                        paused = true;
                        break 'tail;
                    }
                }
                if chunk_len < RAW_FETCH_CHUNK {
                    break;
                }
            }
            if supported {
                emitted_for_entity += batch.len();
                changes.extend(batch.into_iter().rev());
                if paused && emitted_for_entity < cap {
                    next_after = Some((entity.name.clone(), None, emitted_for_entity, before));
                    break 'outer;
                }
                continue;
            }
        }

        // Rows that come through a scope mostly pass: read them in larger
        // chunks.
        let chunk = match scope_filter {
            Some(_) => FILTERED_FETCH_CHUNK,
            None => RAW_FETCH_CHUNK,
        };
        loop {
            let read = match &scope_filter {
                Some(filter) => ctx.store.list_after_filtered(
                    &entity.name,
                    entity_after.as_deref(),
                    chunk,
                    filter,
                ),
                None => ctx
                    .store
                    .list_after(&entity.name, entity_after.as_deref(), chunk),
            };
            let raw = match read {
                Ok(r) => r,
                Err(e) => {
                    // Mid-snapshot read failure. The original code
                    // logged + `break`'d out of the entity loop —
                    // but if no later entity overflowed the batch
                    // limit, `has_more` ended up `false` and the
                    // cursor advanced to `snapshot_seq`. The
                    // truncated entity's missing rows became
                    // structurally invisible: pull retry wouldn't
                    // recover them because the cursor was past
                    // the snapshot.
                    //
                    // End the page here with a `snapshot_after` that
                    // points at where we got to in this entity. Cursor
                    // MUST NOT advance for a truncated entity.
                    tracing::error!(
                        entity = %entity.name,
                        after = ?entity_after,
                        error = ?e,
                        "snapshot pagination list_after failed; the client asks again from there"
                    );
                    failed = true;
                    next_after =
                        Some((entity.name.clone(), entity_after, emitted_for_entity, None));
                    break 'outer;
                }
            };
            if raw.is_empty() {
                break;
            }
            let raw_len = raw.len();
            for row in raw {
                let row_id = row
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                if row_id.is_empty() {
                    continue;
                }
                scanned += 1;
                let visible =
                    match ctx
                        .policy_engine
                        .in_replica(&entity.name, ctx.auth_ctx, Some(&row))
                    {
                        Ok(visible) => visible,
                        Err(e) => {
                            rule_unanswered(&entity.name, &e);
                            failed = true;
                            next_after =
                                Some((entity.name.clone(), entity_after, emitted_for_entity, None));
                            break 'outer;
                        }
                    };
                entity_after = Some(row_id.clone());
                // Per-entity replication ceiling. Belt to the scope's braces:
                // a predicate that turns out not to bound growth still can't
                // flood the replica. Counted per entity, per request-chain,
                // and enforced BEFORE the row is emitted.
                if let Some(cap) = entity.sync_limit {
                    if emitted_for_entity >= cap {
                        // Stop this entity entirely — advancing the cursor
                        // past it rather than paginating a table we have
                        // already decided not to finish.
                        break;
                    }
                }
                if visible {
                    // Apply both projections in one pass: User entity
                    // allowlist + `serverOnly` field strip. Without the
                    // second, fields like `Org.stripeCustomerId.serverOnly()`
                    // leak through the snapshot path even though
                    // `/api/entities` enforces them.
                    let projected_data = Some(crate::project_row_for_replication(
                        manifest,
                        auth_user,
                        &entity.name,
                        row,
                    ));
                    changes.push(ChangeEvent {
                        seq: snapshot_seq,
                        entity: entity.name.clone(),
                        row_id,
                        kind: ChangeKind::Insert,
                        data: projected_data,
                        prev_data: None,
                        timestamp: String::new(),
                    });
                    page.add(changes.last().expect("just pushed"));
                    emitted_for_entity += 1;
                    if page.full(changes.len()) {
                        next_after = Some((
                            entity.name.clone(),
                            entity_after.clone(),
                            emitted_for_entity,
                            None,
                        ));
                        break 'outer;
                    }
                }
                // Bound rows TOUCHED per request — checked after emitting the
                // current row (so a passing row at the boundary is never
                // skipped). A sparse data-dependent policy that drops most rows
                // paginates by scan progress instead of walking the whole table.
                if scanned >= raw_scan_budget {
                    next_after = Some((
                        entity.name.clone(),
                        entity_after.clone(),
                        emitted_for_entity,
                        None,
                    ));
                    break 'outer;
                }
            }
            if raw_len < chunk {
                break;
            }
        }
    }

    // Stay at `last_seq: 0` while paginating so a follow-up pull with
    // since=0 still routes back to this branch. Only advance to the
    // captured snapshot_seq on the FINAL batch (no more snapshot
    // pages) so the client transitions to the change-log tail at the
    // right "as of" point.
    let has_more = next_after.is_some();
    let cursor_seq = if has_more { 0 } else { snapshot_seq };
    let next_after_str = next_after.map(|(entity, after, emitted, before)| {
        SnapshotPosition {
            entity: &entity,
            after: after.as_deref(),
            emitted,
            before: before.as_deref(),
        }
        .cursor(&seal, snapshot_seq, ctx.change_log.log_epoch())
    });
    // Rows read before the failure go out as a page. Without any, the client
    // retries.
    if failed && changes.is_empty() {
        return (
            503,
            serde_json::json!({
                "error": {
                    "code": "SNAPSHOT_PAGE_FAILED",
                    "hint": "transient storage error mid-snapshot — retry with the same snapshot_after",
                    "message": "The next rows of the snapshot could not be read. Retry.",
                    "snapshot_after": next_after_str,
                }
            })
            .to_string(),
        );
    }
    let resp = SnapshotPullResponse {
        changes: &changes,
        cursor: SyncCursor {
            last_seq: cursor_seq,
        },
        has_more,
        snapshot_after: next_after_str,
        // Every page of a snapshot says so: a catching-up client can be
        // answered with one (see `handle_delta_pull`) and must know.
        snapshot: true,
        // The entities this snapshot holds the complete visible set of. A
        // client that kept rows from before deletes the ones not sent (the
        // snapshot has no tombstones).
        snapshot_entities: (!has_more).then(|| {
            manifest
                .entities
                .iter()
                .filter(|e| crate::is_replicated_entity(manifest, &e.name))
                .map(|e| e.name.as_str())
                .collect()
        }),
        log_epoch: ctx.change_log.log_epoch(),
    };
    (
        200,
        serde_json::to_string(&resp).unwrap_or_else(|_| "{}".into()),
    )
}

/// Log a rule that could not be answered for a row of `entity`.
fn rule_unanswered(entity: &str, denied: &pylon_policy::PolicyResult) {
    tracing::error!(entity = %entity, error = ?denied, "a policy could not be checked");
}

/// Where a snapshot continues.
struct SnapshotPosition<'a> {
    entity: &'a str,
    /// The last row id read, ascending.
    after: Option<&'a str>,
    /// Rows of the entity sent so far, so `sync_limit` counts across pages.
    emitted: usize,
    /// The last row id read of a capped entity, which is walked backwards.
    before: Option<&'a str>,
}

impl SnapshotPosition<'_> {
    /// The `snapshot_after` value a client sends back as it is. The row ids
    /// can belong to rows that the caller may not read, so they are sealed.
    fn cursor(
        &self,
        seal: &crate::sealed_cursor::CursorSeal,
        snapshot_seq: u64,
        log_epoch: Option<&str>,
    ) -> String {
        let mut position = serde_json::json!({
            "e": self.entity,
            "a": self.after,
            "s": snapshot_seq,
            "n": self.emitted,
        });
        if let Some(before) = self.before {
            position["b"] = before.into();
        }
        if let Some(epoch) = log_epoch {
            position["ep"] = epoch.into();
        }
        // A server of an older version cannot open the cursor. It compares
        // `ep` with its log's epoch and answers 410, so the client starts a
        // new snapshot and does not mix pages of two.
        url_encode(&serde_json::json!({ "v": seal.seal(&position), "ep": "sealed" }).to_string())
    }
}

#[derive(serde::Serialize)]
struct SnapshotPullResponse<'a> {
    changes: &'a [ChangeEvent],
    cursor: SyncCursor,
    has_more: bool,
    snapshot_after: Option<String>,
    snapshot: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot_entities: Option<Vec<&'a str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    log_epoch: Option<&'a str>,
}

/// Whether the client handles a snapshot in answer to a delta pull
/// (`snapshot_ok=1`). Older clients get the 410 instead, which makes them
/// wipe the replica and pull from 0.
fn accepts_snapshot_catch_up(url: &str) -> bool {
    url.split('?').nth(1).is_some_and(|qs| {
        qs.split('&')
            .any(|kv| kv == "snapshot_ok=1" || kv == "snapshot_ok=true")
    })
}

/// Test override for [`delta_scan_budget`] — same atomic-not-env
/// pattern (and rationale) as [`SNAPSHOT_SCAN_BUDGET`]. 0 = default.
static DELTA_SCAN_BUDGET: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Override the per-request raw-event scan budget for delta pulls.
/// 0 restores the default.
pub fn set_delta_scan_budget(events: usize) {
    DELTA_SCAN_BUDGET.store(events, std::sync::atomic::Ordering::Relaxed);
}

/// Raw change-log events one delta request may SCAN while refilling a
/// page (see the refill loop below). Bounds request time when the
/// policy fence drops most events for this caller.
fn delta_scan_budget() -> usize {
    let overridden = DELTA_SCAN_BUDGET.load(std::sync::atomic::Ordering::Relaxed);
    if overridden > 0 {
        return overridden;
    }
    std::env::var("PYLON_DELTA_SCAN_BUDGET")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(10_000)
}

/// Logged events one read of a delta pull takes.
const RAW_DELTA_PAGE: usize = 500;

/// The most event data one delta pull reads from the log, sent or not. The
/// next request goes on after it.
const DELTA_SCAN_BYTES: usize = 32 * 1024 * 1024;

/// Test override for [`delta_resync_threshold`]. 0 = no override.
static DELTA_RESYNC_THRESHOLD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Override the far-behind cutover threshold. 0 restores the default.
pub fn set_delta_resync_threshold(gap: u64) {
    DELTA_RESYNC_THRESHOLD.store(gap, std::sync::atomic::Ordering::Relaxed);
}

/// Minimum cursor gap (in change-log events) before the far-behind
/// cutover even considers forcing a snapshot resync. 0 disables the
/// cutover entirely.
fn delta_resync_threshold() -> u64 {
    let overridden = DELTA_RESYNC_THRESHOLD.load(std::sync::atomic::Ordering::Relaxed);
    if overridden > 0 {
        return overridden;
    }
    match std::env::var("PYLON_DELTA_RESYNC_THRESHOLD") {
        Ok(v) => v.parse().unwrap_or(10_000),
        Err(_) => 10_000,
    }
}

/// Total rows across synced entities, cached process-wide for 60s.
/// Feeds the far-behind cutover: COUNT(*) per entity is not free on a
/// large table, and a fleet of stale clients reconnecting at once must
/// not turn the cheap "should we snapshot instead?" question into its
/// own COUNT storm. Best-effort: `None` when any count fails (backend
/// without aggregate support) — the caller then skips the cutover and
/// serves the delta as before.
fn total_synced_rows(ctx: &RouterContext) -> Option<u64> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    // Single-slot cache keyed by store identity: one process normally
    // serves one store, but test binaries (and any future multi-app
    // host) run several — a count cached for one store must never
    // answer for another.
    static CACHE: Mutex<Option<(usize, Instant, Option<u64>)>> = Mutex::new(None);
    let store_key = ctx.store as *const dyn crate::DataStore as *const () as usize;
    if let Ok(guard) = CACHE.lock() {
        if let Some((key, at, total)) = *guard {
            if key == store_key && at.elapsed() < Duration::from_secs(60) {
                return total;
            }
        }
    }
    let manifest = ctx.store.manifest();
    let mut total: u64 = 0;
    let mut ok = true;
    for entity in &manifest.entities {
        if !entity.sync || entity.name.starts_with('_') {
            continue;
        }
        match ctx
            .store
            .aggregate(&entity.name, &serde_json::json!({ "count": "*" }))
        {
            Ok(res) => {
                let count = res
                    .get("rows")
                    .and_then(|r| r.get(0))
                    .and_then(|row| row.get("count"))
                    .and_then(|c| c.as_u64())
                    .unwrap_or(0);
                total = total.saturating_add(count);
            }
            Err(_) => {
                ok = false;
                break;
            }
        }
    }
    let result = if ok { Some(total) } else { None };
    if let Ok(mut guard) = CACHE.lock() {
        *guard = Some((store_key, Instant::now(), result));
    }
    result
}

fn resync_required_body(since: u64, oldest_seq: u64) -> String {
    serde_json::json!({
        "error": {
            "code": "RESYNC_REQUIRED",
            "message": format!(
                "cursor last_seq={since} is older than the oldest retained seq={oldest_seq}; client must re-sync"
            ),
            "oldest_seq": oldest_seq,
        }
    })
    .to_string()
}

/// Catching-up client (since>0): replay the change-log tail since the
/// caller's cursor, with the read-policy fence applied to each event.
fn handle_delta_pull(ctx: &RouterContext, url: &str, since: u64) -> (u16, String) {
    // If the client supplies its known `log_epoch` (`?since=N&epoch=...`),
    // verify it matches the live log lifetime before serving a delta. A
    // restarted server whose new sequence numbers happened to grow past
    // `since` would otherwise honor the numeric cursor and silently skip
    // new-lifetime rows.
    if let Some(client_epoch) = url
        .split('?')
        .nth(1)
        .and_then(|qs| qs.split('&').find_map(|kv| kv.strip_prefix("epoch=")))
        .map(url_decode)
        .filter(|s| !s.is_empty())
    {
        if ctx.change_log.log_epoch() != Some(client_epoch.as_str()) {
            return (
                410,
                serde_json::json!({
                    "error": {
                        "code": "RESYNC_REQUIRED",
                        "message": "Change-log epoch mismatch; client must re-sync from since=0"
                    }
                })
                .to_string(),
            );
        }
    }

    // Far-behind cutover. Replaying a delta costs one event per CHANGE
    // since the cursor; a snapshot costs one event per CURRENT visible
    // row, with every intermediate update coalesced and deleted rows
    // absent. When the gap clearly exceeds what a full snapshot would
    // send, force the snapshot path via the same 410 the retention
    // window uses — the client already handles it (reset replica, keep
    // pending mutations, re-pull from 0).
    //
    // Deliberately conservative: total rows OVERSTATES the per-caller
    // snapshot (policies filter rows out), so the cutover only fires
    // when the delta is worse than even a whole-table snapshot. Gap ≥
    // threshold gates the row count, so routine catch-ups never pay
    // the COUNT.
    //
    // A client that accepts a snapshot catch-up (`snapshot_ok=1`) gets the
    // snapshot in this response instead of a 410: it keeps its replica on
    // screen, applies the current rows, deletes the ones the snapshot no
    // longer holds, and resumes the log from the snapshot's seq. That costs
    // nothing extra on the client, so the cutover fires as soon as the
    // delta is longer than a whole-table snapshot (not twice as long).
    let snapshot_ok = accepts_snapshot_catch_up(url);
    let threshold = delta_resync_threshold();
    if threshold > 0 {
        let current = ctx.change_log.current_seq();
        let gap = current.saturating_sub(since);
        if gap >= threshold {
            if let Some(total) = total_synced_rows(ctx) {
                if snapshot_ok && gap > total {
                    return handle_snapshot_pull(ctx, url);
                }
                if gap > total.saturating_mul(2) {
                    return (410, resync_required_body(since, current.saturating_add(1)));
                }
            }
        }
    }

    let manifest = ctx.store.manifest();
    // Delta rows must belong to the same public entity set as snapshots.
    // Data-dependent policies ask the same `exists(...)` question for
    // every event of the page; memoize for this request only, same as
    // the snapshot path.
    let _exists_memo = pylon_policy::ExistsMemo::scope();

    // Refill loop. `change_log.pull` pages RAW events, but the policy
    // fence below can drop most of them for this caller (other tenants'
    // writes, non-synced entities) — and the client pays a full round
    // trip per response regardless of how many events survive. So keep
    // scanning the log until a real page accumulates, the log is
    // exhausted, or the scan budget is hit. The response cursor always
    // advances to the last RAW event scanned, so filtered-out spans are
    // never re-scanned on the next request.
    let mut page_budget = PageBudget::new(requested_page_rows(url));
    let scan_budget = delta_scan_budget();
    let mut scanned_bytes: usize = 0;
    let mut changes: Vec<ChangeEvent> = Vec::new();
    let mut cursor_seq = since;
    let mut has_more;
    let mut scanned: usize = 0;
    loop {
        let page = match ctx.change_log.pull(
            &SyncCursor {
                last_seq: cursor_seq,
            },
            page_budget.rows.min(RAW_DELTA_PAGE),
        ) {
            Ok(page) => page,
            Err(pylon_sync::PullError::ResyncRequired { oldest_seq, .. }) => {
                if changes.is_empty() && cursor_seq == since {
                    // The log no longer holds the cursor's events.
                    if snapshot_ok {
                        return handle_snapshot_pull(ctx, url);
                    }
                    return (410, resync_required_body(since, oldest_seq));
                }
                // Mid-refill resync signal with a valid partial page
                // already accumulated: return the page (contiguous from
                // `since`) with has_more so the NEXT request surfaces
                // the 410 cleanly on its own.
                has_more = true;
                break;
            }
            Err(pylon_sync::PullError::Store(e)) => {
                if changes.is_empty() && cursor_seq == since {
                    // The cursor does not move; the client retries it.
                    return (
                        503,
                        json_error(
                            e.code(),
                            "The change log could not be read past this cursor. Retry.",
                        ),
                    );
                }
                // Serve what was read, and the cursor past events the
                // caller may not see; the next request reports the error.
                has_more = true;
                break;
            }
        };
        let raw_events = page.changes.len();
        scanned_bytes += page
            .changes
            .iter()
            .map(pylon_sync::event_bytes)
            .sum::<usize>();
        let visible = match project_changes_for_caller(
            ctx,
            page.changes
                .into_iter()
                .filter(|ev| crate::is_replicated_entity(manifest, &ev.entity))
                .collect(),
            page_budget.bytes.saturating_sub(page_budget.used),
        ) {
            Ok(visible) => visible,
            Err(e) => {
                tracing::error!(
                    error = ?e,
                    "delta pull could not read the changed rows; the client retries"
                );
                if changes.is_empty() && cursor_seq == since {
                    // The cursor does not move; the client retries it.
                    return (
                        503,
                        json_error(
                            "DELTA_PAGE_FAILED",
                            "The changed rows could not be read. Retry.",
                        ),
                    );
                }
                // Serve the pages before this one. The next request starts
                // at this page.
                has_more = true;
                break;
            }
        };
        scanned += raw_events;
        let page_end = visible.stopped_at.unwrap_or(page.cursor.last_seq);
        let advanced = page_end > cursor_seq;
        cursor_seq = page_end;
        // No forward progress (store-error no-progress page, or any
        // future path that returns an empty page with has_more): break
        // rather than spin the refill loop against the same cursor.
        has_more = (page.has_more || visible.stopped_at.is_some()) && advanced;
        for ev in visible.changes {
            page_budget.add(&ev);
            changes.push(ev);
        }
        if !has_more
            || visible.stopped_at.is_some()
            || page_budget.full(changes.len())
            || scanned >= scan_budget
            || scanned_bytes >= DELTA_SCAN_BYTES
        {
            break;
        }
    }

    // Wire-level projection on every kept event, so server-only fields
    // stay out of the response.
    let auth_user = &manifest.auth.user;
    for ev in changes.iter_mut() {
        if let Some(data) = ev.data.take() {
            ev.data = Some(crate::project_row_for_replication(
                manifest, auth_user, &ev.entity, data,
            ));
        }
    }
    let resp = pylon_sync::PullResponse {
        changes,
        cursor: SyncCursor {
            last_seq: cursor_seq,
        },
        has_more,
        log_epoch: ctx.change_log.log_epoch().map(str::to_string),
    };
    (
        200,
        serde_json::to_string(&resp).unwrap_or_else(|_| "{}".into()),
    )
}

/// The most ids per query when a delta page reads its current rows. A lower
/// `PYLON_QUERY_MAX_LIMIT` makes the chunks smaller.
const CURRENT_ROW_CHUNK: usize = 32;

/// Ids for the next query of a delta page, after `rows` rows of `bytes` bytes.
/// Rows can be much larger than their logged events, so the first query reads
/// one row, and each later one at most twice as many as all before it, and no
/// more than fit the rest of the budget at the average size so far.
fn next_row_chunk(rows: usize, bytes: usize, max_bytes: usize, most: usize) -> usize {
    if rows == 0 {
        return 1;
    }
    let average = (bytes / rows).max(1);
    let fit = max_bytes.saturating_sub(bytes) / average;
    fit.min(rows * 2).clamp(1, most.max(1))
}

/// The events of a log page as the caller gets them.
struct Projected {
    changes: Vec<ChangeEvent>,
    /// The number of the last event handled, when the rows reached the byte
    /// budget before the end of the page.
    stopped_at: Option<u64>,
}

/// Apply the read-policy fence to one page of change events. The log
/// decides which changes concern the caller; the database decides what
/// they receive. A logged row can be an old version, or a row that was
/// deleted later, so its data never goes out:
///
///   - an insert or update of a row the caller may read now → the event
///     with the row as it is stored now
///   - an insert or update of a row that is gone, or that the caller may
///     no longer read → a Delete with the row id only
///   - a delete → the Delete with the row id only
///   - an event whose logged rows the caller may not read → dropped
///     (callers can't tell a row was filtered from one that never existed)
///
/// Each row goes out once per page, on its last insert or update event: the
/// earlier ones would repeat the same row.
///
/// A client that applies the page therefore holds rows at least as new as
/// its cursor. The current rows are read in one query per entity (and per
/// [`CURRENT_ROW_CHUNK`] rows), only for the events that concern the caller,
/// in the order of the events, until they hold `max_bytes`. The caller
/// applies the wire projection.
fn project_changes_for_caller(
    ctx: &RouterContext,
    events: Vec<ChangeEvent>,
    max_bytes: usize,
) -> Result<Projected, pylon_http::DataError> {
    // "Visible" on the replication path means readable AND inside the
    // caller's sync scope, so a row that leaves the scope becomes a Delete
    // and the client evicts it.
    let unanswered = |entity: &str, denied: pylon_policy::PolicyResult| {
        rule_unanswered(entity, &denied);
        pylon_http::DataError {
            code: crate::mutate::POLICY_CHECK_FAILED.into(),
            message: "The server could not check the access policy.".into(),
        }
    };
    let visible = |entity: &str, row: Option<&serde_json::Value>| {
        ctx.policy_engine
            .in_replica(entity, ctx.auth_ctx, row)
            .map_err(|e| unanswered(entity, e))
    };
    let mut concerned: Vec<ChangeEvent> = Vec::new();
    for ev in events {
        let concerns_caller = if ev.data.is_none() && ev.prev_data.is_none() {
            // The log no longer holds the row, because its user was purged:
            // nothing decides who had it. Only its id goes out, or the row
            // as it is stored now when the caller may read it.
            ctx.policy_engine
                .check_entity_scan(&ev.entity, ctx.auth_ctx)
                .decided()
                .map_err(|e| unanswered(&ev.entity, e))?
        } else {
            visible(&ev.entity, ev.data.as_ref())?
                || (matches!(ev.kind, ChangeKind::Update)
                    && ev.prev_data.is_some()
                    && visible(&ev.entity, ev.prev_data.as_ref())?)
        };
        if concerns_caller {
            concerned.push(ev);
        }
    }

    // Each row once, with the number of its first event.
    let mut wanted: Vec<(&str, &str, u64)> = Vec::new();
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    for ev in &concerned {
        if !matches!(ev.kind, ChangeKind::Delete) && seen.insert((&ev.entity, &ev.row_id)) {
            wanted.push((&ev.entity, &ev.row_id, ev.seq));
        }
    }
    // The rows the caller may read now, by entity and id.
    let mut current: HashMap<(String, String), serde_json::Value> = HashMap::new();
    // A query returns at most `query_max_limit` rows, and a row missing from
    // the answer goes out as deleted.
    let chunk = CURRENT_ROW_CHUNK.min(pylon_kernel::util::query_max_limit() as usize);
    let mut looked_up = 0;
    let mut bytes = 0;
    while looked_up < wanted.len() && (looked_up == 0 || bytes < max_bytes) {
        let ids = next_row_chunk(looked_up, bytes, max_bytes, chunk);
        let end = wanted.len().min(looked_up + ids);
        let mut by_entity: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (entity, id, _) in &wanted[looked_up..end] {
            by_entity.entry(entity).or_default().push(id);
        }
        for (entity, ids) in by_entity {
            let rows = ctx
                .store
                .query_filtered(entity, &serde_json::json!({ "id": { "$in": ids } }))?;
            for row in rows {
                let Some(id) = row.get("id").and_then(|v| v.as_str()).map(str::to_string) else {
                    continue;
                };
                bytes += pylon_sync::json_bytes(&row);
                if visible(entity, Some(&row))? {
                    current.insert((entity.to_string(), id), row);
                }
            }
        }
        looked_up = end;
    }
    // The page ends before the first event whose row was not looked up.
    let stopped_at = wanted.get(looked_up).map(|(_, _, seq)| seq - 1);
    if let Some(last) = stopped_at {
        concerned.retain(|ev| ev.seq <= last);
    }

    let mut out: Vec<ChangeEvent> = Vec::with_capacity(concerned.len());
    // Newest first, so a row goes to its last insert or update event.
    let mut sent: HashSet<(String, String)> = HashSet::new();
    for mut ev in concerned.into_iter().rev() {
        ev.prev_data = None;
        ev.data = None;
        if !matches!(ev.kind, ChangeKind::Delete) {
            let key = (ev.entity.clone(), ev.row_id.clone());
            if sent.contains(&key) {
                continue;
            }
            match current.remove(&key) {
                Some(row) => ev.data = Some(row),
                None => ev.kind = ChangeKind::Delete,
            }
            sent.insert(key);
        }
        out.push(ev);
    }
    out.reverse();
    Ok(Projected {
        changes: out,
        stopped_at,
    })
}

// ---------------------------------------------------------------------------
// GDPR endpoints
// ---------------------------------------------------------------------------

fn handle_gdpr(ctx: &RouterContext, method: HttpMethod, url: &str) -> Option<(u16, String)> {
    let tail = url.strip_prefix("/api/admin/users/")?;
    let tail = tail.split('?').next().unwrap_or(tail);
    let (user_id, action) = tail.split_once('/')?;
    if user_id.is_empty() {
        return None;
    }
    if action == "export" && method == HttpMethod::Post {
        if let Some(err) = require_admin(ctx) {
            return Some(err);
        }
        if let Some(err) = crate::require_gdpr_tenant_scope(ctx, user_id) {
            return Some(err);
        }
        return Some(gdpr_export(ctx, user_id));
    }
    if action == "purge" && method == HttpMethod::Delete {
        if let Some(err) = require_admin(ctx) {
            return Some(err);
        }
        if let Some(err) = crate::require_gdpr_tenant_scope(ctx, user_id) {
            return Some(err);
        }
        return Some(gdpr_purge(ctx, user_id));
    }
    None
}

// ---------------------------------------------------------------------------
// Push path
// ---------------------------------------------------------------------------

/// POST /api/sync/push — client-safe public write path. Each op runs
/// through the same mutation pipeline as the entity-API handlers
/// (apply_mutation), so a non-admin caller's write must pass the
/// action-specific policy check (insert/update/delete) AND any
/// registered before_* plugin hook (validation, tenant-scope, audit).
///
/// Invariant: partial-failure batches return the per-op result
/// envelope intact — successful ops apply and broadcast; failed ops
/// short-circuit with their error code without rolling back siblings.
fn handle_push(ctx: &RouterContext, body: &str) -> (u16, String) {
    let push_req: pylon_sync::PushRequest = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => {
            return (
                400,
                json_error_safe(
                    "INVALID_JSON",
                    "Invalid request body",
                    &format!("Invalid JSON: {e}"),
                ),
            );
        }
    };

    let expected = push_req.expected_user.as_ref().map(Option::as_deref);
    if let Some(refused) = crate::session_changed(expected, ctx.auth_ctx) {
        return refused;
    }

    let mut applied = 0u32;
    let mut errors: Vec<String> = Vec::new();
    let mut deduped = 0u32;
    // Highest seq we assigned, so the response cursor reflects real
    // current_seq instead of `change_log.len()` which silently
    // diverges from truth as retention evicts old events.
    let mut max_seq: u64 = 0;
    // Per-op result envelope: { op_id, row_id, entity, kind, status,
    // seq?, error?, server_seq?, server_row? }. Clients map each entry back to
    // its op_id (or array index when op_id is absent) to know exactly which
    // mutations applied, were deduplicated, or failed.
    let mut op_results: Vec<serde_json::Value> = Vec::with_capacity(push_req.changes.len());
    // Tracks per-`(entity, row_id)` exact batch-owned seqs AND per-exact-base
    // verified watermarks (`base_seq -> seq`) from earlier ops in THIS batch.
    // Because each verified span is keyed by its EXACT `base_seq`, a guarded op
    // with `base_seq = 12` can never extend an older `base_seq = 10` across an
    // external edit at seq 12, and unguarded ops never add a verified span.
    let mut batch_history = BatchHistory::new();
    // Rows where an earlier op in this batch met a temporary failure (the
    // database, the change log or a policy lookup): defer later ops on the same row in this batch so edit B never commits
    // ahead of a transiently blocked edit A.
    let mut transiently_blocked_rows: std::collections::HashSet<(String, String)> =
        std::collections::HashSet::new();

    // What the conflict checks of this push have read of the durable log.
    let mut conflict_history = pylon_sync::ConflictHistory::default();

    let manifest = ctx.store.manifest();

    let (now, later) = push_req
        .changes
        .split_at(push_req.changes.len().min(MAX_PUSH_OPS));
    for change in now {
        // SECURITY: gate framework-internal `_`-prefixed entities
        // (_Connection, _PylonJobs, _PylonWorkflows, _PylonSchemaVersion, …)
        // to admins. Apps register no policy for them, so the policy gate's
        // "no policy ⇒ Allowed for underscore entities" bypass (it trusts the
        // route edge to gate) would otherwise let ANY caller insert/update/
        // delete framework state through /api/sync/push. The entity REST
        // surface already gates this (entities.rs); the push surface must too.
        // 404 (not 403) so we don't confirm the table exists. Done BEFORE the
        // op-id claim so a rejected op leaves no in-flight claim behind.
        if change.entity.starts_with('_') && !ctx.auth_ctx.is_unscoped_admin() {
            errors.push(format!(
                "{} {}/{}: Entity not found",
                change_kind_label(&change.kind),
                change.entity,
                change.row_id
            ));
            op_results.push(serde_json::json!({
                "op_id": change.op_id,
                "entity": change.entity,
                "row_id": change.row_id,
                "kind": change_kind_label(&change.kind),
                "status": "error",
                "error": { "code": "NOT_FOUND", "message": "Entity not found" },
            }));
            continue;
        }
        // A `sync: false` entity is not in any client replica, so a
        // replica write to it is never echoed back and the client's next
        // reconcile drops its optimistic row. Refuse it with an error that
        // says what to do instead, rather than apply a write the client
        // will then lose from view.
        if !crate::is_replicated_entity(manifest, &change.entity) {
            let message = format!(
                "{} is sync: false, so it is not in the client replica and a replica \
                 write to it cannot be confirmed. Write it with a mutation or \
                 /api/entities/{}.",
                change.entity, change.entity
            );
            if ctx.is_dev {
                tracing::warn!("[sync] refused a client write: {message}");
            }
            errors.push(format!(
                "{} {}/{}: {message}",
                change_kind_label(&change.kind),
                change.entity,
                change.row_id
            ));
            op_results.push(serde_json::json!({
                "op_id": change.op_id,
                "entity": change.entity,
                "row_id": change.row_id,
                "kind": change_kind_label(&change.kind),
                "status": "error",
                "error": { "code": "ENTITY_NOT_SYNCED", "message": message },
            }));
            continue;
        }
        // SECURITY: reject privileged auth-owned `User` columns on both Insert
        // and Update (unless unscoped admin), and `.readonly()` fields on
        // Update — matching the REST entity routes. Server code (function
        // handlers) writes through the mutation runtime, not this client
        // route, so it is unaffected. Done BEFORE the op-id claim so a
        // rejected op leaves no in-flight claim.
        if matches!(change.kind, ChangeKind::Insert | ChangeKind::Update) {
            if let Some(data) = change.data.as_ref() {
                if let Err((code, message)) = crate::reject_client_forbidden_fields(
                    manifest,
                    &change.entity,
                    data,
                    ctx.auth_ctx,
                    matches!(change.kind, ChangeKind::Update),
                ) {
                    let kind_label = change_kind_label(&change.kind);
                    errors.push(format!(
                        "{kind_label} {}/{}: {message}",
                        change.entity, change.row_id
                    ));
                    op_results.push(serde_json::json!({
                        "op_id": change.op_id,
                        "entity": change.entity,
                        "row_id": change.row_id,
                        "kind": kind_label,
                        "status": "error",
                        "error": { "code": code, "message": message },
                    }));
                    continue;
                }
            }
        }
        if transiently_blocked_rows.contains(&(change.entity.clone(), change.row_id.clone())) {
            let mut entry = put_off(ctx, &batch_history, change);
            entry["retry_after_ms"] = PUSH_RETRY_AFTER_MS.into();
            op_results.push(entry);
            continue;
        }
        // Tristate op-id state machine:
        //   Proceed       → run the write; on failure forget
        //   InFlight      → concurrent writer mid-flight; respond
        //                   "pending" so the client retries when
        //                   the first writer commits
        //   Replayed{seq} → first write already applied; return
        //                   cached seq so the client's optimistic
        //                   row adopts the canonical seq instead of
        //                   waiting for the WS rebroadcast
        if let Some(ref op_id) = change.op_id {
            match ctx.change_log.claim_op_id(op_id) {
                pylon_sync::OpClaim::Proceed => {}
                pylon_sync::OpClaim::InFlight => {
                    deduped += 1;
                    op_results.push(serde_json::json!({
                        "op_id": op_id,
                        "entity": change.entity,
                        "row_id": change.row_id,
                        "kind": change_kind_label(&change.kind),
                        "status": "pending",
                    }));
                    continue;
                }
                pylon_sync::OpClaim::Replayed { seq } => {
                    deduped += 1;
                    if seq > max_seq {
                        max_seq = seq;
                    }
                    // Only exclude the replayed op's own emitted seq (`seq > 0`)
                    // when the replay matches the original completed operation's
                    // identity. Never credit a prior batch's `verified_for_base`
                    // span from a replay: a partial replay of a batch that
                    // originally excluded an earlier unguarded edit must still
                    // rescan from the submitted `base_seq` against current-batch
                    // exclusions only (an exact retry of the full original batch
                    // still excludes all of its own replayed seqs cleanly).
                    if seq > 0
                        && ctx.change_log.replayed_op_matches(
                            op_id,
                            &change.entity,
                            &change.row_id,
                            &change.kind,
                            change.base_seq,
                        )
                    {
                        record_batch_row_history(
                            &mut batch_history,
                            &change.entity,
                            &change.row_id,
                            None,
                            seq,
                        );
                    }
                    op_results.push(serde_json::json!({
                        "op_id": op_id,
                        "entity": change.entity,
                        "row_id": change.row_id,
                        "kind": change_kind_label(&change.kind),
                        "status": "replayed",
                        "seq": seq,
                    }));
                    continue;
                }
            }
        }
        // RAII guard: if anything below panics or exits early without
        // explicitly completing/forgetting the claimed op_id, `Drop` releases
        // the `Pending` slot so retries are never wedged on `InFlight`.
        let mut op_claim_guard = OpClaimGuard::new(ctx.change_log, change.op_id.as_deref());

        // Serialize Update/Delete on `(entity, row_id)` across concurrent push
        // and REST handlers so a `base_seq` conflict check and the subsequent
        // mutation execute atomically with respect to other writes on this row.
        let _row_guard = if matches!(change.kind, ChangeKind::Update | ChangeKind::Delete) {
            Some(ctx.change_log.lock_row_push(&change.entity, &change.row_id))
        } else {
            None
        };

        let op_id_opt = change.op_id.clone();
        let kind_label = change_kind_label(&change.kind);

        // Wrap BOTH optimistic-concurrency conflict processing and the mutation
        // pipeline inside `catch_unwind` so a panic in any store/policy/hook
        // call becomes a retryable 500 error entry and `op_claim_guard` frees
        // the op_id cleanly.
        enum StepOutcome {
            Applied(crate::mutate::MutationOutcome),
            Error(MutationError),
            ConflictEntry(serde_json::Value),
        }

        let step = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if matches!(change.kind, ChangeKind::Update | ChangeKind::Delete) {
                if let Some(base_seq) = change.base_seq {
                    if !ctx.change_log.supports_conflict_history() {
                        return StepOutcome::Error(MutationError::Hook {
                            status: 501,
                            code: "CONFLICT_DETECTION_UNSUPPORTED".into(),
                            message: "Optimistic concurrency (base_seq) is not supported on ephemeral backends without a persistent change log".into(),
                        });
                    }
                    let known = known_history(ctx, &batch_history, change, base_seq);
                    // The policy runs before the history is read. A row that
                    // no longer exists has no policy to run yet, so checks of
                    // such rows read only a limited part of the log.
                    let row = match ctx.store.get_by_id(&change.entity, &change.row_id) {
                        Ok(row) => row,
                        Err(e) => {
                            return StepOutcome::Error(MutationError::Store {
                                code: e.code,
                                message: e.message,
                            })
                        }
                    };
                    let allowance = if row.is_some() {
                        if let Err(denied) = check_write_policy(ctx, change, row.as_ref()) {
                            return StepOutcome::Error(denied);
                        }
                        usize::MAX
                    } else {
                        delta_scan_budget()
                    };
                    let conflict_check = ctx.change_log.check_row_conflict_in(
                        &change.entity,
                        &change.row_id,
                        known.clean_to,
                        change.base_epoch.as_deref(),
                        &known.own_seqs,
                        &mut conflict_history,
                        allowance,
                    );
                    if !matches!(conflict_check, pylon_sync::RowConflictCheck::Clean) {
                        match evaluate_push_conflict(
                            ctx,
                            manifest,
                            change,
                            op_id_opt.as_deref(),
                            kind_label,
                            base_seq,
                            conflict_check,
                        ) {
                            PushConflictDisposition::Conflict(entry) => {
                                return StepOutcome::ConflictEntry(entry);
                            }
                            PushConflictDisposition::Error(err) => {
                                return StepOutcome::Error(err);
                            }
                        }
                    }
                }
            }
            let mctx = MutationCtx::from_router(ctx);
            match run_push_op(&mctx, change) {
                Ok(out) => StepOutcome::Applied(out),
                Err(err) => StepOutcome::Error(err),
            }
        })) {
            Ok(s) => s,
            Err(_panic) => StepOutcome::Error(MutationError::Hook {
                status: 500,
                code: "INTERNAL_ERROR".into(),
                message: "internal error processing change".into(),
            }),
        };

        let result_envelope = |status: &str,
                               row_id: Option<&str>,
                               seq: Option<u64>,
                               error: Option<(String, String)>|
         -> serde_json::Value {
            let mut e = serde_json::json!({
                "op_id": op_id_opt,
                "entity": change.entity,
                "row_id": row_id.unwrap_or(&change.row_id),
                "kind": kind_label,
                "status": status,
            });
            if let Some(s) = seq {
                e["seq"] = serde_json::Value::from(s);
            }
            if let Some((code, message)) = error {
                e["error"] = serde_json::json!({
                    "code": code,
                    "message": message,
                });
            }
            e
        };

        match step {
            StepOutcome::ConflictEntry(conflict_entry) => {
                let msg = conflict_entry
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("conflict");
                errors.push(format!(
                    "{} {}/{}: {}",
                    kind_label, change.entity, change.row_id, msg
                ));
                op_results.push(conflict_entry);
                // Dropping `op_claim_guard` forgets the pending op_id.
            }
            StepOutcome::Applied(out) => {
                if out.seq > max_seq {
                    max_seq = out.seq;
                }
                applied += 1;
                if out.seq > 0 {
                    // Only Update/Delete actually ran the `base_seq` conflict
                    // check; Inserts still record `out.seq` in `own_seqs` so a
                    // subsequent update in the same batch excludes the batch's
                    // own insert event, without crediting an unchecked base span.
                    let verified_base =
                        if matches!(change.kind, ChangeKind::Update | ChangeKind::Delete) {
                            change.base_seq
                        } else {
                            None
                        };
                    record_batch_row_history(
                        &mut batch_history,
                        &change.entity,
                        &out.row_id,
                        verified_base,
                        out.seq,
                    );
                }
                op_results.push(result_envelope(
                    "applied",
                    Some(&out.row_id),
                    Some(out.seq),
                    None,
                ));
                if let Some(ref op_id) = op_id_opt {
                    ctx.change_log.complete_op_id_for_change(
                        op_id,
                        out.seq,
                        &change.entity,
                        &out.row_id,
                        change.kind.clone(),
                        change.base_seq,
                    );
                    op_claim_guard.disarm();
                }
            }
            StepOutcome::Error(err) => {
                let (_status, code, message) = crate::mutate::error_response(&err);
                // The op did not commit and can pass if tried again: a
                // COMMIT whose result is unknown has another code. Every
                // client keeps a pending op queued and sends it again.
                if crate::store_failure_status(&code) == 503 {
                    tracing::warn!(
                        "[sync] {kind_label} {} put off: {code}: {message}",
                        change.entity
                    );
                    transiently_blocked_rows.insert((change.entity.clone(), change.row_id.clone()));
                    // An insert before this op verified no base. Do it now if
                    // the log can be read, so the result has a `base_seq`
                    // that every server accepts.
                    if let Some(base_seq) = change.base_seq {
                        let known = known_history(ctx, &batch_history, change, base_seq);
                        if let Some(last) = known.own_seqs.iter().max() {
                            let check = ctx.change_log.check_row_conflict_in(
                                &change.entity,
                                &change.row_id,
                                known.clean_to,
                                change.base_epoch.as_deref(),
                                &known.own_seqs,
                                &mut conflict_history,
                                delta_scan_budget(),
                            );
                            if matches!(check, pylon_sync::RowConflictCheck::Clean) {
                                record_batch_row_history(
                                    &mut batch_history,
                                    &change.entity,
                                    &change.row_id,
                                    Some(base_seq),
                                    *last,
                                );
                            }
                        }
                    }
                    let mut entry = put_off(ctx, &batch_history, change);
                    entry["retry_after_ms"] = PUSH_RETRY_AFTER_MS.into();
                    op_results.push(entry);
                    continue;
                }
                let display = format!(
                    "{} {}/{}: {}",
                    kind_label, change.entity, change.row_id, message
                );
                errors.push(display);
                op_results.push(result_envelope("error", None, None, Some((code, message))));
                // Dropping `op_claim_guard` forgets the pending op_id.
            }
        }
    }

    for change in later {
        op_results.push(put_off(ctx, &batch_history, change));
    }

    // `current_seq()` is the authoritative position even when retention
    // has evicted older entries; `len()` would drift below the real
    // cursor as events scroll off the tail.
    let cursor_seq = if max_seq > 0 {
        max_seq
    } else {
        ctx.change_log.current_seq()
    };
    (
        200,
        serde_json::json!({
            "applied": applied,
            "deduped": deduped,
            "errors": errors,
            // Per-op result envelope. Clients should prefer this over
            // the count fields for status mapping. Count fields are
            // kept for backwards compat with older SDKs.
            "results": op_results,
            "cursor": {"last_seq": cursor_seq}
        })
        .to_string(),
    )
}

/// The most ops one push applies. The rest are answered `pending`, which
/// clients keep queued and send again.
const MAX_PUSH_OPS: usize = 10_000;

/// How long a client waits before it sends an op again that met a temporary
/// failure (`retry_after_ms`). A `pending` result without this field is for
/// an op that another push is writing now, or that was over
/// [`MAX_PUSH_OPS`]: the client sends it again at once.
const PUSH_RETRY_AFTER_MS: u64 = 1000;

type BatchHistory = std::collections::HashMap<(String, String), BatchRowHistory>;

/// What is not a conflict for `change` with its `base_seq`: the ops that this
/// push, or the push that put `change` off, committed before it on its row.
fn known_history(
    ctx: &RouterContext,
    batch_history: &BatchHistory,
    change: &pylon_sync::ClientChange,
    base_seq: u64,
) -> pylon_sync::Deferral {
    let mut known = change
        .op_id
        .as_deref()
        .and_then(|op_id| {
            ctx.change_log.deferred_op(
                op_id,
                &change.entity,
                &change.row_id,
                &change.kind,
                base_seq,
            )
        })
        .unwrap_or_default();
    known.clean_to = known.clean_to.max(base_seq);
    if let Some(hist) = batch_history.get(&(change.entity.clone(), change.row_id.clone())) {
        if let Some(clean_to) = hist.verified_for_base.get(&base_seq) {
            known.clean_to = known.clean_to.max(*clean_to);
        }
        let later = hist.own_seqs.iter().filter(|seq| **seq > known.clean_to);
        known.own_seqs.extend(later);
    }
    known
}

/// The most earlier ops of its row that are remembered for a put-off op one
/// by one. With more, the op can conflict with them when it comes again.
const MAX_DEFERRED_OWN_SEQS: usize = 64;

/// The `pending` result of an op that did not run. A client sends the op
/// again with the same `base_seq`, which is below the ops of this push that
/// committed before it on the same row. So that they are not a conflict then,
/// the server remembers them, and the result has the `base_seq` that is
/// after them for a client that takes it.
fn put_off(
    ctx: &RouterContext,
    batch_history: &BatchHistory,
    change: &pylon_sync::ClientChange,
) -> serde_json::Value {
    let mut entry = serde_json::json!({
        "op_id": change.op_id,
        "entity": change.entity,
        "row_id": change.row_id,
        "kind": change_kind_label(&change.kind),
        "status": "pending",
    });
    if let Some(base_seq) = change.base_seq {
        let mut known = known_history(ctx, batch_history, change, base_seq);
        if known.own_seqs.len() > MAX_DEFERRED_OWN_SEQS {
            known.own_seqs.clear();
        }
        if known.clean_to > base_seq {
            entry["base_seq"] = known.clean_to.into();
        }
        if known.clean_to > base_seq || !known.own_seqs.is_empty() {
            if let Some(op_id) = &change.op_id {
                ctx.change_log.defer_op(
                    op_id,
                    &change.entity,
                    &change.row_id,
                    change.kind.clone(),
                    base_seq,
                    known,
                );
            }
        }
    }
    entry
}

fn change_kind_label(kind: &ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Insert => "insert",
        ChangeKind::Update => "update",
        ChangeKind::Delete => "delete",
    }
}

struct OpClaimGuard<'a> {
    log: &'a pylon_sync::ChangeLog,
    op_id: Option<&'a str>,
}

impl<'a> OpClaimGuard<'a> {
    fn new(log: &'a pylon_sync::ChangeLog, op_id: Option<&'a str>) -> Self {
        Self { log, op_id }
    }

    fn disarm(&mut self) {
        self.op_id = None;
    }
}

impl Drop for OpClaimGuard<'_> {
    fn drop(&mut self) {
        if let Some(op_id) = self.op_id {
            self.log.forget_op_id(op_id);
        }
    }
}

#[derive(Default)]
struct BatchRowHistory {
    /// Exact seqs applied or exact-replayed for this row in THIS batch.
    own_seqs: std::collections::HashSet<u64>,
    /// For each exact `base_seq` already verified in this batch, the highest
    /// `seq` proven clean from that exact `base_seq`.
    verified_for_base: std::collections::HashMap<u64, u64>,
}

fn record_batch_row_history(
    batch_history: &mut BatchHistory,
    entity: &str,
    row_id: &str,
    base_seq: Option<u64>,
    seq: u64,
) {
    let entry = batch_history
        .entry((entity.to_string(), row_id.to_string()))
        .or_default();
    entry.own_seqs.insert(seq);
    if let Some(b) = base_seq {
        entry
            .verified_for_base
            .entry(b)
            .and_modify(|s| {
                if seq > *s {
                    *s = seq;
                }
            })
            .or_insert(seq);
    }
}

enum PushConflictDisposition {
    Conflict(serde_json::Value),
    Error(MutationError),
}

/// Evaluate a non-`Clean` conflict check without ever falling through to
/// `run_push_op` (which would risk committing a stale write if a transient
/// read or time-based policy changed between checks).
///
/// - `StoreUnavailable` -> `SYNC_LOG_UNAVAILABLE`, answered as `pending` (no resync).
/// - `PolicyResult::Denied` -> returns `PolicyDenied` (or `NotFound` for a
///   missing or hidden row) directly without re-entering the mutation path.
/// - `Modified` / `HistoryUnavailable` (authorized) -> returns `CONFLICT` with
///   `server_seq`, optional `resync_required: true`, and policy-checked,
///   replication-projected `server_row` when visible.
fn evaluate_push_conflict(
    ctx: &RouterContext,
    manifest: &pylon_kernel::AppManifest,
    change: &pylon_sync::ClientChange,
    op_id: Option<&str>,
    kind_label: &str,
    base_seq: u64,
    check: pylon_sync::RowConflictCheck,
) -> PushConflictDisposition {
    if matches!(change.kind, ChangeKind::Update) && change.data.is_none() {
        return PushConflictDisposition::Error(MutationError::Store {
            code: "INVALID_INPUT".into(),
            message: "update requires data".into(),
        });
    }

    let (server_seq, message, is_modified, resync_required) = match check {
        pylon_sync::RowConflictCheck::Clean => unreachable!("called only on non-Clean check"),
        pylon_sync::RowConflictCheck::StoreUnavailable => {
            return PushConflictDisposition::Error(MutationError::Store {
                code: "SYNC_LOG_UNAVAILABLE".into(),
                message: "Change log temporarily unavailable; retry shortly".into(),
            });
        }
        pylon_sync::RowConflictCheck::Modified { server_seq } => (
            server_seq,
            format!(
                "Row {}/{} was modified at seq {} (base_seq {})",
                change.entity, change.row_id, server_seq, base_seq
            ),
            true,
            false,
        ),
        pylon_sync::RowConflictCheck::HistoryUnavailable { server_seq } => (
            server_seq,
            format!(
                "Conflict check history unavailable for {}/{} at base_seq {} (server_seq {}); resync and retry",
                change.entity, change.row_id, base_seq, server_seq
            ),
            false,
            true,
        ),
    };

    let current_row = match ctx.store.get_by_id(&change.entity, &change.row_id) {
        Ok(row) => row,
        Err(e) => {
            return PushConflictDisposition::Error(MutationError::Store {
                code: e.code,
                message: e.message,
            });
        }
    };

    // Authorize against the authoritative row (or the pre-delete snapshot for
    // this exact `(entity, row_id, server_seq)` when deleted) before disclosing
    // `CONFLICT` or `server_seq`. Unauthorized callers receive the direct
    // `POLICY_DENIED` / `NOT_FOUND` error without re-entering `run_push_op`.
    let auth_target = match &current_row {
        Some(row) => Some(row.clone()),
        None if is_modified => {
            ctx.change_log
                .event_data_at_seq(&change.entity, &change.row_id, server_seq)
        }
        None => None,
    };
    if let Err(denied) = check_write_policy(ctx, change, auth_target.as_ref()) {
        if current_row.is_none() && matches!(change.kind, ChangeKind::Update) {
            return PushConflictDisposition::Error(MutationError::NotFound);
        }
        return PushConflictDisposition::Error(denied);
    }

    let mut entry = serde_json::json!({
        "op_id": op_id,
        "entity": change.entity,
        "row_id": change.row_id,
        "kind": kind_label,
        "status": "error",
        "server_seq": server_seq,
        "error": { "code": "CONFLICT", "message": message },
    });
    if resync_required {
        entry["resync_required"] = serde_json::Value::Bool(true);
    }

    // Include `server_row` ONLY when the row currently exists and passes BOTH
    // read policy and syncScope, projected with replication field stripping
    // (`serverOnly` / `sync: false` fields removed).
    if let Some(row) = current_row {
        let readable = match ctx
            .policy_engine
            .in_replica(&change.entity, ctx.auth_ctx, Some(&row))
        {
            Ok(readable) => readable,
            Err(denied) => {
                rule_unanswered(&change.entity, &denied);
                return PushConflictDisposition::Error(crate::mutate::policy_unchecked());
            }
        };
        if readable {
            let projected = crate::project_row_for_replication(
                manifest,
                &manifest.auth.user,
                &change.entity,
                row,
            );
            entry["server_row"] = projected;
        }
    }

    PushConflictDisposition::Conflict(entry)
}

/// Whether the caller's update or delete policy allows `change` on `row`.
fn check_write_policy(
    ctx: &RouterContext,
    change: &pylon_sync::ClientChange,
    row: Option<&serde_json::Value>,
) -> Result<(), MutationError> {
    let result = match change.kind {
        ChangeKind::Update => ctx.policy_engine.check_entity_update(
            &change.entity,
            ctx.auth_ctx,
            row,
            change.data.as_ref(),
        ),
        ChangeKind::Delete => {
            ctx.policy_engine
                .check_entity_delete(&change.entity, ctx.auth_ctx, row)
        }
        ChangeKind::Insert => unreachable!("an insert has no conflict check"),
    };
    crate::mutate::row_write_denial(
        ctx.policy_engine,
        ctx.auth_ctx,
        &change.entity,
        row,
        change.kind == ChangeKind::Delete,
        result,
    )
    .map_or(Ok(()), Err)
}

fn run_push_op(
    mctx: &MutationCtx,
    change: &pylon_sync::ClientChange,
) -> Result<crate::mutate::MutationOutcome, MutationError> {
    match change.kind {
        ChangeKind::Insert => match change.data.as_ref() {
            Some(data) => apply_mutation(
                mctx,
                MutationOp::Insert {
                    entity: &change.entity,
                    data,
                },
            ),
            None => Err(MutationError::Store {
                code: "INVALID_INPUT".into(),
                message: "insert requires data".into(),
            }),
        },
        ChangeKind::Update => match change.data.as_ref() {
            Some(data) => apply_mutation(
                mctx,
                MutationOp::Update {
                    entity: &change.entity,
                    row_id: &change.row_id,
                    data,
                },
            ),
            None => Err(MutationError::Store {
                code: "INVALID_INPUT".into(),
                message: "update requires data".into(),
            }),
        },
        ChangeKind::Delete => apply_mutation(
            mctx,
            MutationOp::Delete {
                entity: &change.entity,
                row_id: &change.row_id,
            },
        ),
    }
}

#[cfg(test)]
mod page_tests {
    use super::*;

    #[test]
    fn requested_page_rows_is_clamped() {
        assert_eq!(
            requested_page_rows("/api/sync/pull?since=4"),
            DEFAULT_PAGE_ROWS
        );
        assert_eq!(
            requested_page_rows("/api/sync/pull?since=4&limit=4000"),
            4000
        );
        assert_eq!(
            requested_page_rows("/api/sync/pull?limit=999999&since=4"),
            MAX_PAGE_ROWS
        );
        assert_eq!(requested_page_rows("/api/sync/pull?since=4&limit=0"), 1);
        assert_eq!(
            requested_page_rows("/api/sync/pull?since=4&limit=x"),
            DEFAULT_PAGE_ROWS
        );
    }

    fn event(data: serde_json::Value) -> ChangeEvent {
        ChangeEvent {
            seq: 1,
            entity: "Property".into(),
            row_id: "p1".into(),
            kind: ChangeKind::Insert,
            data: Some(data),
            prev_data: None,
            timestamp: String::new(),
        }
    }

    #[test]
    fn a_page_ends_at_its_rows_or_its_bytes() {
        let mut by_rows = PageBudget::with_bytes(3, usize::MAX);
        for n in 1..=3 {
            by_rows.add(&event(serde_json::json!({ "id": "p1" })));
            assert_eq!(by_rows.full(n), n == 3);
        }

        // Wide rows: 1 KB of data each, against a 4 KB budget.
        let wide = serde_json::json!({ "notes": "x".repeat(1000) });
        let mut by_bytes = PageBudget::with_bytes(10_000, 4096);
        let mut rows = 0;
        while !by_bytes.full(rows) {
            by_bytes.add(&event(wide.clone()));
            rows += 1;
        }
        assert_eq!(rows, 4);
    }

    #[test]
    fn snapshot_pull_response_wire_shape_matches_contract() {
        let changes = vec![event(serde_json::json!({ "id": "p1", "title": "Oak" }))];

        let mid_page = SnapshotPullResponse {
            changes: &changes,
            cursor: SyncCursor { last_seq: 0 },
            has_more: true,
            snapshot_after: Some("next-token".into()),
            snapshot: true,
            snapshot_entities: None,
            log_epoch: None,
        };
        let mid_val: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&mid_page).unwrap()).unwrap();
        let mid_obj = mid_val.as_object().unwrap();
        assert!(!mid_obj.contains_key("snapshot_entities"));
        assert_eq!(mid_obj.get("has_more"), Some(&serde_json::json!(true)));
        assert_eq!(mid_obj.get("snapshot"), Some(&serde_json::json!(true)));
        assert_eq!(
            mid_obj.get("cursor"),
            Some(&serde_json::json!({ "last_seq": 0 }))
        );
        assert_eq!(
            mid_obj.get("snapshot_after"),
            Some(&serde_json::json!("next-token"))
        );
        assert_eq!(mid_obj["changes"].as_array().unwrap().len(), 1);

        let final_page = SnapshotPullResponse {
            changes: &changes,
            cursor: SyncCursor { last_seq: 42 },
            has_more: false,
            snapshot_after: None,
            snapshot: true,
            snapshot_entities: Some(vec!["Property", "Unit"]),
            log_epoch: None,
        };
        let final_val: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&final_page).unwrap()).unwrap();
        let final_obj = final_val.as_object().unwrap();
        assert_eq!(
            final_obj.get("snapshot_entities"),
            Some(&serde_json::json!(["Property", "Unit"]))
        );
        assert_eq!(final_obj.get("has_more"), Some(&serde_json::json!(false)));
        assert_eq!(final_obj.get("snapshot"), Some(&serde_json::json!(true)));
        assert_eq!(
            final_obj.get("cursor"),
            Some(&serde_json::json!({ "last_seq": 42 }))
        );
        assert_eq!(
            final_obj.get("snapshot_after"),
            Some(&serde_json::Value::Null)
        );
        assert_eq!(final_obj["changes"].as_array().unwrap().len(), 1);
    }
}

#[cfg(test)]
mod row_chunk_tests {
    use super::next_row_chunk;

    #[test]
    fn a_delta_page_reads_large_rows_one_at_a_time() {
        const MAX: usize = 4 << 20;
        assert_eq!(next_row_chunk(0, 0, MAX, 32), 1);
        assert_eq!(next_row_chunk(1, 3 << 20, MAX, 32), 1);
        assert_eq!(next_row_chunk(3, 3 << 20, MAX, 32), 1);
    }

    #[test]
    fn a_delta_page_reads_small_rows_in_growing_groups() {
        const MAX: usize = 4 << 20;
        assert_eq!(next_row_chunk(1, 200, MAX, 32), 2);
        assert_eq!(next_row_chunk(3, 600, MAX, 32), 6);
        assert_eq!(next_row_chunk(27, 5400, MAX, 32), 32);
        assert_eq!(next_row_chunk(27, 5400, MAX, 1), 1);
        assert_eq!(next_row_chunk(1, 0, 0, 32), 1);
    }
}
