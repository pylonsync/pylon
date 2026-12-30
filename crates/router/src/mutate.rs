//! Shared server-side mutation pipeline.
//!
//! Every write surface (entity REST, `/api/sync/push`, `/api/batch`,
//! `/api/transact`, `/api/link`, `/api/unlink`, function-runtime
//! auto-broadcast store) funnels through [`apply_mutation`] so the
//! same ordering invariants hold uniformly:
//!
//! 1. row preload (Update/Delete/Link/Unlink need the existing row
//!    for policy authz; Insert has no preload)
//! 2. policy check (action-specific: insert / update / delete)
//! 3. plugin `before_*` hook (can deny or mutate the payload)
//! 4. store mutation
//! 5. post-write reread, for the response and the `after_*` hook
//! 6. COMMIT, with the change events the transaction store recorded
//!    (see [`crate::ChangeRecorder`])
//! 7. removal of a deleted user's credentials
//! 8. JSON + CRDT broadcast
//! 9. plugin `after_*` hook
//!
//! Callers receive a [`MutationOutcome`] carrying the assigned seq
//! (0 when the write logged nothing, such as an update that left the
//! row as it was), the full row, and the change kind.
//! Per-op envelopes (`/api/sync/push`, `/api/batch`) map this
//! directly to their wire shape.

use crate::{ChangeNotifier, PluginHookOps, RouterContext};
use pylon_auth::AuthContext;
use pylon_http::DataStore;
use pylon_policy::{PolicyEngine, PolicyResult};
use pylon_sync::{ChangeKind, ChangeLog};

/// One mutation the pipeline knows how to apply. Carries everything
/// the pipeline needs — no further request parsing happens inside.
#[derive(Debug, Clone, Copy)]
pub enum MutationOp<'a> {
    Insert {
        entity: &'a str,
        data: &'a serde_json::Value,
    },
    Update {
        entity: &'a str,
        row_id: &'a str,
        data: &'a serde_json::Value,
    },
    Delete {
        entity: &'a str,
        row_id: &'a str,
    },
    /// FK link: sets `relation` on `entity/row_id` to `target_id`.
    /// Emits an Update change event; the policy gate is
    /// `check_entity_update`, never `check_entity_write` (which
    /// confusingly delegates to EntityAction::Insert).
    Link {
        entity: &'a str,
        row_id: &'a str,
        relation: &'a str,
        target_id: &'a str,
    },
    /// FK unlink: clears `relation` on `entity/row_id`. Same Update
    /// semantics as Link.
    Unlink {
        entity: &'a str,
        row_id: &'a str,
        relation: &'a str,
    },
}

impl<'a> MutationOp<'a> {
    pub fn entity(&self) -> &'a str {
        match self {
            MutationOp::Insert { entity, .. }
            | MutationOp::Update { entity, .. }
            | MutationOp::Delete { entity, .. }
            | MutationOp::Link { entity, .. }
            | MutationOp::Unlink { entity, .. } => entity,
        }
    }

    /// Known row id when supplied up front — everything except
    /// Insert. Insert mints its id during the store call.
    pub fn row_id(&self) -> Option<&'a str> {
        match self {
            MutationOp::Update { row_id, .. }
            | MutationOp::Delete { row_id, .. }
            | MutationOp::Link { row_id, .. }
            | MutationOp::Unlink { row_id, .. } => Some(row_id),
            MutationOp::Insert { .. } => None,
        }
    }

    pub fn change_kind(&self) -> ChangeKind {
        match self {
            MutationOp::Insert { .. } => ChangeKind::Insert,
            MutationOp::Update { .. } | MutationOp::Link { .. } | MutationOp::Unlink { .. } => {
                ChangeKind::Update
            }
            MutationOp::Delete { .. } => ChangeKind::Delete,
        }
    }
}

/// Successful result of a mutation pipeline run.
#[derive(Debug)]
pub struct MutationOutcome {
    /// Sequence number assigned by `ChangeLog::record`. Zero when the
    /// reread missed and no event was appended.
    pub seq: u64,
    /// The id the row landed under. For Insert this is the server-
    /// minted id; for other variants it's the caller-supplied id
    /// echoed back.
    pub row_id: String,
    /// Full row payload. `Some` on Insert/Update success when the
    /// reread caught the row, `Some` on Delete when the pre-delete
    /// snapshot was capturable, `None` only when a reread missed
    /// (concurrent delete or read-side outage).
    pub row: Option<serde_json::Value>,
    /// Echo of the change kind. Per-op envelopes use this when they
    /// surface "what happened" to clients.
    pub kind: ChangeKind,
}

/// Failure modes. Each maps to an HTTP status + JSON error envelope
/// at the route layer via [`error_response`].
#[derive(Debug)]
pub enum MutationError {
    /// Policy gate denied. Caller maps to 403.
    PolicyDenied { policy: String, reason: String },
    /// Plugin `before_*` hook denied. Caller maps to the hook's
    /// returned status (typically 400/403).
    Hook {
        status: u16,
        code: String,
        message: String,
    },
    /// Row id didn't resolve. Caller maps to 404. Used by Update,
    /// Delete, Link, Unlink — Insert never hits this.
    NotFound,
    /// Store-layer error. Caller maps to 400/500 based on the code.
    Store { code: String, message: String },
}

impl From<pylon_http::DataError> for MutationError {
    fn from(e: pylon_http::DataError) -> Self {
        MutationError::Store {
            code: e.code,
            message: e.message,
        }
    }
}

/// Slice of [`RouterContext`] the pipeline actually touches.
/// Constructed at the call site instead of taking the full context so
/// lower-level callers (workflow runner, transact fanout, function
/// runtime auto-broadcast store) can drive the pipeline without a
/// full router setup.
pub struct MutationCtx<'a> {
    pub store: &'a dyn DataStore,
    pub change_log: &'a ChangeLog,
    pub notifier: &'a dyn ChangeNotifier,
    pub policy: &'a PolicyEngine,
    pub plugin_hooks: &'a dyn PluginHookOps,
    pub auth: &'a AuthContext,
    /// Skip the per-op policy gate. Set by admin-bypass surfaces
    /// (`/api/batch`, server-side migrations driven by ops tools)
    /// that have already established trust at the route layer
    /// via `require_admin`. Plugin hooks + reread + broadcast still
    /// run unchanged — only the `check_entity_*` step is skipped.
    pub bypass_policy: bool,
    /// The request, for the credentials of a user whose row it deletes.
    /// `None` outside a request.
    pub router: Option<&'a RouterContext<'a>>,
}

impl<'a> MutationCtx<'a> {
    pub fn from_router(ctx: &'a RouterContext<'a>) -> Self {
        Self {
            store: ctx.store,
            change_log: ctx.change_log,
            notifier: ctx.notifier,
            policy: ctx.policy_engine,
            plugin_hooks: ctx.plugin_hooks,
            auth: ctx.auth_ctx,
            bypass_policy: false,
            router: Some(ctx),
        }
    }

    /// Variant for admin-bypass paths (`/api/batch`, transact). Skips
    /// the per-op policy gate; everything else (plugin hooks, reread,
    /// broadcast, after-hooks) runs identically to the standard
    /// pipeline.
    pub fn from_router_admin(ctx: &'a RouterContext<'a>) -> Self {
        Self {
            bypass_policy: true,
            ..Self::from_router(ctx)
        }
    }
}

/// Run a mutation through the full pipeline.
///
/// On success: store written, change log appended, broadcasts emitted
/// (JSON + CRDT for insert/update), after-hook fired. On error:
/// nothing was broadcast; the store may or may not have been written
/// depending on which step failed.
pub fn apply_mutation(ctx: &MutationCtx, op: MutationOp) -> Result<MutationOutcome, MutationError> {
    let (written, events) = crate::write_logged(ctx.store, ctx.change_log, |tx| {
        write_one(&MutationCtx { store: tx, ..*ctx }, op)
    })?;
    let Written {
        entity,
        row_id,
        kind,
        post_row,
        after_fallback,
        ..
    } = written;

    if let (ChangeKind::Delete, Some(router)) = (&kind, ctx.router) {
        router.user_row_deleted(&entity, &row_id);
    }

    // after_* hook: prefer the post-write row, fall back to the hook_data
    // (post-`before_*`-hook caller payload) so plugins still observe
    // SOMETHING after a successful write even when the reread missed.
    // Delete after-hook doesn't take a row.
    let hook_payload = post_row.as_ref().or(after_fallback.as_ref());
    let after_hooks = || match kind {
        ChangeKind::Insert => {
            if let Some(row) = hook_payload {
                ctx.plugin_hooks
                    .after_insert(&entity, &row_id, row, ctx.auth);
            }
        }
        ChangeKind::Update => {
            if let Some(row) = hook_payload {
                ctx.plugin_hooks
                    .after_update(&entity, &row_id, row, ctx.auth);
            }
        }
        ChangeKind::Delete => {
            ctx.plugin_hooks.after_delete(&entity, &row_id, ctx.auth);
        }
    };

    // A `before_*` hook may write other rows: every event is broadcast,
    // and the outcome takes this row's.
    crate::broadcast_events(ctx.notifier, ctx.store, &events);
    let Some(event) = events
        .into_iter()
        .rev()
        .find(|e| e.entity == entity && e.row_id == row_id)
    else {
        // No event: an update that changed nothing, or an insert/update
        // whose reread missed (a concurrent delete fires its own event).
        // The write succeeded, so the after-hook still fires. `seq: 0`
        // never advances a client cursor.
        if post_row.is_some() || after_fallback.is_some() {
            after_hooks();
        }
        let row = if kind == ChangeKind::Update {
            post_row
        } else {
            None
        };
        return Ok(MutationOutcome {
            seq: 0,
            row_id,
            row,
            kind,
        });
    };
    after_hooks();
    Ok(MutationOutcome {
        seq: event.seq,
        row_id,
        row: post_row,
        kind: event.kind,
    })
}

/// What [`write_one`] wrote, for the post-commit broadcast and hooks.
struct Written {
    entity: String,
    row_id: String,
    kind: ChangeKind,
    post_row: Option<serde_json::Value>,
    after_fallback: Option<serde_json::Value>,
}

/// Pre-read, policy gate, `before_*` hook, write, and reread, all through
/// `ctx.store`: the write transaction, which records the change event.
fn write_one(ctx: &MutationCtx, op: MutationOp) -> Result<Written, MutationError> {
    let entity = op.entity().to_string();
    let kind = op.change_kind();

    // Pre-load the existing row when policy needs to authorize
    // against authoritative state. Pre-delete snapshot lives here
    // too — it's the data we emit on the change event for row-scoped
    // read policies on subscribers. The row stays locked until the commit, so
    // the rule holds for the row that the write changes.
    //
    // Update/Link/Unlink: row missing → NotFound short-circuit; you
    // can't authorize against a row that doesn't exist.
    //
    // Delete: row missing is NOT short-circuited here. The store's
    // delete may be idempotent (returns Ok(true) for a missing row),
    // and the route layer already gated policy. Run the delete and
    // let `store.delete`'s result drive NotFound.
    let pre_row: Option<serde_json::Value> = match &op {
        MutationOp::Insert { .. } => None,
        MutationOp::Update { row_id, .. }
        | MutationOp::Link { row_id, .. }
        | MutationOp::Unlink { row_id, .. } => match lock_row(ctx.store, &entity, row_id) {
            Ok(Some(row)) => Some(row),
            Ok(None) => return Err(missing_row(ctx, &op)),
            Err(e) => {
                return Err(MutationError::Store {
                    code: e.code,
                    message: e.message,
                });
            }
        },
        MutationOp::Delete { row_id, .. } => match lock_row(ctx.store, &entity, row_id) {
            Ok(Some(row)) => Some(row),
            Ok(None) => None,
            Err(e) => {
                return Err(MutationError::Store {
                    code: e.code,
                    message: e.message,
                });
            }
        },
    };

    // Policy gate. Insert sees the caller's data; everything else
    // sees the authoritative pre_row. Delete uses
    // `check_entity_delete` so the action-specific predicate runs.
    //
    // Skipped entirely for admin-bypass surfaces (see
    // `MutationCtx::bypass_policy`) — those have already established
    // trust at the route layer via `require_admin`.
    if !ctx.bypass_policy {
        // The columns an update-shaped op writes. The update rule is
        // checked against the stored row and against the stored row with
        // these columns applied, so no update path can move a row out of
        // the caller's scope (see `PolicyEngine::check_entity_update`).
        let update_patch: Option<serde_json::Value> = match &op {
            MutationOp::Update { data, .. } => Some((*data).clone()),
            MutationOp::Link {
                relation,
                target_id,
                ..
            } => relation_field(ctx.store, &entity, relation)
                .map(|f| serde_json::json!({ f: target_id })),
            MutationOp::Unlink { relation, .. } => relation_field(ctx.store, &entity, relation)
                .map(|f| serde_json::json!({ f: serde_json::Value::Null })),
            _ => None,
        };
        // Link/Unlink write one FK column. Enforce the same privileged-User
        // and readonly field guards here as on PATCH and sync push.
        if matches!(op, MutationOp::Link { .. } | MutationOp::Unlink { .. }) {
            if let Some(patch) = update_patch.as_ref() {
                if let Err((code, message)) = crate::reject_client_forbidden_fields(
                    ctx.store.manifest(),
                    &entity,
                    patch,
                    ctx.auth,
                    true,
                ) {
                    return Err(MutationError::Hook {
                        status: if code == "FORBIDDEN_FIELD" { 403 } else { 400 },
                        code: code.to_string(),
                        message,
                    });
                }
            }
        }
        let policy_result = match &op {
            MutationOp::Insert { data, .. } => {
                ctx.policy
                    .check_entity_insert(&entity, ctx.auth, Some(data))
            }
            MutationOp::Update { .. } | MutationOp::Link { .. } | MutationOp::Unlink { .. } => ctx
                .policy
                .check_entity_update(&entity, ctx.auth, pre_row.as_ref(), update_patch.as_ref()),
            MutationOp::Delete { .. } => {
                ctx.policy
                    .check_entity_delete(&entity, ctx.auth, pre_row.as_ref())
            }
        };
        if let Some(denied) = match op {
            MutationOp::Insert { .. } => write_denial(&entity, None, policy_result),
            _ => row_write_denial(
                ctx.policy,
                ctx.auth,
                &entity,
                pre_row.as_ref(),
                kind == ChangeKind::Delete,
                policy_result,
            ),
        } {
            return Err(denied);
        }
    }

    // before_* hook + store mutation. Each arm returns
    // (row_id, post_row, after_hook_fallback). `post_row` drives the
    // broadcast — when the reread misses, post_row is None and we
    // skip the broadcast. `after_hook_fallback` is the data we pass
    // to the plugin's `after_*` callback when post_row is missing:
    // for insert/update this is the post-hook caller payload so
    // plugins still observe SOMETHING after a write, matching the
    // pre-pipeline contract.
    let (row_id, post_row, after_fallback): (
        String,
        Option<serde_json::Value>,
        Option<serde_json::Value>,
    ) = match op {
        MutationOp::Insert { entity: ent, data } => {
            let mut hook_data = data.clone();
            if let Err((status, code, message)) =
                ctx.plugin_hooks
                    .before_insert(ent, &mut hook_data, ctx.auth)
            {
                return Err(MutationError::Hook {
                    status,
                    code,
                    message,
                });
            }
            // The store returns the row it recorded the event from, so the
            // response and hook need no second read.
            let (id, post) =
                ctx.store
                    .insert_returning(ent, &hook_data)
                    .map_err(|e| MutationError::Store {
                        code: e.code,
                        message: e.message,
                    })?;
            (id, post, Some(hook_data))
        }
        MutationOp::Update {
            entity: ent,
            row_id,
            data,
        } => {
            let mut hook_data = data.clone();
            if let Err((status, code, message)) =
                ctx.plugin_hooks
                    .before_update(ent, row_id, &mut hook_data, ctx.auth)
            {
                return Err(MutationError::Hook {
                    status,
                    code,
                    message,
                });
            }
            match ctx.store.update_returning(ent, row_id, &hook_data) {
                Ok(Some(written)) => (row_id.to_string(), written.after, Some(hook_data)),
                Ok(None) => return Err(MutationError::NotFound),
                Err(e) => {
                    return Err(MutationError::Store {
                        code: e.code,
                        message: e.message,
                    });
                }
            }
        }
        MutationOp::Delete {
            entity: ent,
            row_id,
        } => {
            if let Err((status, code, message)) =
                ctx.plugin_hooks.before_delete(ent, row_id, ctx.auth)
            {
                return Err(MutationError::Hook {
                    status,
                    code,
                    message,
                });
            }
            match ctx.store.delete(ent, row_id) {
                Ok(true) => (row_id.to_string(), pre_row.clone(), None),
                Ok(false) => return Err(MutationError::NotFound),
                Err(e) => {
                    return Err(MutationError::Store {
                        code: e.code,
                        message: e.message,
                    });
                }
            }
        }
        MutationOp::Link {
            entity: ent,
            row_id,
            relation,
            target_id,
        } => {
            // Plugins observe FK mutations as Updates; pass a
            // structured marker so plugins that want to special-case
            // can. Most just treat it as any other update.
            let mut hook_data = serde_json::json!({
                "_pylon_link": { "relation": relation, "target_id": target_id },
            });
            if let Err((status, code, message)) =
                ctx.plugin_hooks
                    .before_update(ent, row_id, &mut hook_data, ctx.auth)
            {
                return Err(MutationError::Hook {
                    status,
                    code,
                    message,
                });
            }
            match ctx.store.link(ent, row_id, relation, target_id) {
                Ok(true) => {
                    let post = reread(ctx.store, ent, row_id)?;
                    (row_id.to_string(), post, Some(hook_data))
                }
                Ok(false) => return Err(MutationError::NotFound),
                Err(e) => {
                    return Err(MutationError::Store {
                        code: e.code,
                        message: e.message,
                    });
                }
            }
        }
        MutationOp::Unlink {
            entity: ent,
            row_id,
            relation,
        } => {
            let mut hook_data = serde_json::json!({
                "_pylon_unlink": { "relation": relation },
            });
            if let Err((status, code, message)) =
                ctx.plugin_hooks
                    .before_update(ent, row_id, &mut hook_data, ctx.auth)
            {
                return Err(MutationError::Hook {
                    status,
                    code,
                    message,
                });
            }
            match ctx.store.unlink(ent, row_id, relation) {
                Ok(true) => {
                    let post = reread(ctx.store, ent, row_id)?;
                    (row_id.to_string(), post, Some(hook_data))
                }
                Ok(false) => return Err(MutationError::NotFound),
                Err(e) => {
                    return Err(MutationError::Store {
                        code: e.code,
                        message: e.message,
                    });
                }
            }
        }
    };

    Ok(Written {
        entity,
        row_id,
        kind,
        post_row,
        after_fallback,
    })
}

/// Read a row for a write, locked where the store can lock it.
pub(crate) fn lock_row(
    store: &dyn DataStore,
    entity: &str,
    id: &str,
) -> Result<Option<serde_json::Value>, pylon_http::DataError> {
    match store.lock_row(entity, id) {
        Err(e) if e.code == "ROW_LOCK_UNSUPPORTED" => store.get_by_id(entity, id),
        read => read,
    }
}

pub use pylon_kernel::errors::POLICY_CHECK_FAILED;

/// The error for a denied write. `None` when `result` allows it.
fn write_denial(entity: &str, row_id: Option<&str>, result: PolicyResult) -> Option<MutationError> {
    let failed = result.is_lookup_failure();
    let PolicyResult::Denied {
        policy_name: policy,
        reason,
    } = result
    else {
        return None;
    };
    tracing::warn!(
        "[policy] write to {entity}/{} denied by \"{policy}\": {reason}",
        row_id.unwrap_or("(new)")
    );
    Some(if failed {
        policy_unchecked()
    } else {
        MutationError::PolicyDenied { policy, reason }
    })
}

/// The error of a write whose rule could not be checked.
pub(crate) fn policy_unchecked() -> MutationError {
    MutationError::Store {
        code: POLICY_CHECK_FAILED.into(),
        message: POLICY_CHECK_FAILED_MESSAGE.into(),
    }
}

const POLICY_CHECK_FAILED_MESSAGE: &str =
    "The server could not check the access policy. Try again.";

/// The error for a denied update or `delete` of a row. A caller who may not
/// read the row gets the answer for a missing row. A caller who may not write
/// any row of the entity is told so in both cases.
pub(crate) fn row_write_denial(
    policy: &PolicyEngine,
    auth: &AuthContext,
    entity: &str,
    row: Option<&serde_json::Value>,
    delete: bool,
    result: PolicyResult,
) -> Option<MutationError> {
    let row_id = row.and_then(|r| r["id"].as_str());
    let denial = write_denial(entity, row_id, result)?;
    if !matches!(denial, MutationError::PolicyDenied { .. })
        || policy.write_denied_for_every_row(entity, auth, delete)
    {
        return Some(denial);
    }
    let Some(row) = row else {
        return Some(MutationError::NotFound);
    };
    let read = policy.check_entity_read(entity, auth, Some(row));
    Some(if read.is_lookup_failure() {
        write_denial(entity, row_id, read).unwrap_or(MutationError::NotFound)
    } else if read.is_allowed() {
        denial
    } else {
        MutationError::NotFound
    })
}

/// The error for an update of a row that does not exist: the one a caller gets
/// for a row that is hidden from them.
fn missing_row(ctx: &MutationCtx, op: &MutationOp) -> MutationError {
    if ctx.bypass_policy {
        return MutationError::NotFound;
    }
    let result = ctx
        .policy
        .check_entity_update(op.entity(), ctx.auth, None, None);
    row_write_denial(ctx.policy, ctx.auth, op.entity(), None, false, result)
        .unwrap_or(MutationError::NotFound)
}

/// The response for a read or a write that a policy refuses. The rule goes to
/// the server log only.
pub(crate) fn denied_response(what: &str, denied: &PolicyResult) -> (u16, String) {
    if let PolicyResult::Denied {
        policy_name,
        reason,
    } = denied
    {
        tracing::warn!("[policy] {what} denied by \"{policy_name}\": {reason}");
    }
    if denied.is_lookup_failure() {
        return (
            503,
            crate::json_error(POLICY_CHECK_FAILED, POLICY_CHECK_FAILED_MESSAGE),
        );
    }
    (
        403,
        crate::json_error_with_hint(
            "POLICY_DENIED",
            "Access denied by policy",
            "Check your auth token or the policy rules in your schema",
        ),
    )
}

/// The FK column `relation` sets on `entity`, from the manifest. `None` when
/// the entity or relation is unknown; the store call then fails with its own
/// error.
fn relation_field(store: &dyn DataStore, entity: &str, relation: &str) -> Option<String> {
    store
        .manifest()
        .entities
        .iter()
        .find(|e| e.name == entity)?
        .relations
        .iter()
        .find(|r| r.name == relation)
        .map(|r| r.field.clone())
}

/// Re-read a row after a successful insert/update, for the response and
/// the `after_*` hook. `None` when the row is gone (a `before_*` hook's
/// own write, say); a failed read fails the write, as the store's event
/// capture would.
fn reread(
    store: &dyn DataStore,
    entity: &str,
    id: &str,
) -> Result<Option<serde_json::Value>, MutationError> {
    store
        .get_by_id(entity, id)
        .map_err(|e| MutationError::Store {
            code: e.code,
            message: e.message,
        })
}

/// Map a [`MutationError`] to a (status, error code, message) triple
/// for the route-layer error envelope. Routes that want richer
/// behavior (e.g. include the deny policy name) can read the
/// `MutationError` directly instead.
pub fn error_response(err: &MutationError) -> (u16, String, String) {
    match err {
        MutationError::PolicyDenied { .. } => (
            403,
            "POLICY_DENIED".to_string(),
            "Access denied by policy".to_string(),
        ),
        MutationError::Hook {
            status,
            code,
            message,
        } => (*status, code.clone(), message.clone()),
        MutationError::NotFound => (404, "NOT_FOUND".to_string(), "Row not found".to_string()),
        MutationError::Store { code, message } => {
            let status = match code.as_str() {
                "ENTITY_NOT_FOUND" | "ROW_NOT_FOUND" => 404,
                crate::CHANGE_CAPTURE_FAILED => 500,
                "NOT_SUPPORTED" | "INVALID_INPUT" => 400,
                code => crate::query_failure_status(code),
            };
            (status, code.clone(), message.clone())
        }
    }
}
