//! Which frame of a change a live client gets. The WebSocket hub and the SSE
//! hub both ask here, so the two decide the same way.

use pylon_auth::AuthContext;
use pylon_policy::{PolicyEngine, PolicyResult};
use pylon_sync::{ChangeEvent, ChangeKind};

/// The frame of a change for one client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChangeFrame {
    /// The change as it is.
    Full,
    /// A delete that carries the row as it was before the update: the client
    /// had the row, and may no longer see it.
    SynthDelete,
    /// A delete that carries only the row id.
    IdOnlyDelete,
}

/// The frame of `event` that a client signed in as `auth` gets, or `None`
/// when the event does not concern it. `Err` when a rule could not be
/// answered: a client that is told nothing would keep a wrong replica, so
/// the hub ends the connection, and the client connects again and pulls.
pub(crate) fn change_frame(
    policy: &PolicyEngine,
    event: &ChangeEvent,
    auth: &AuthContext,
) -> Result<Option<ChangeFrame>, PolicyResult> {
    let read_allowed = |row: Option<&serde_json::Value>| {
        if auth.is_unscoped_admin() {
            return Ok(true);
        }
        policy.check_entity_read(&event.entity, auth, row).decided()
    };
    let in_scope = |row: Option<&serde_json::Value>| {
        policy.check_sync_scope(&event.entity, auth, row).decided()
    };
    let row_visible = |row: Option<&serde_json::Value>| Ok(read_allowed(row)? && in_scope(row)?);
    let is_dynamic = || policy.sync_scope_is_dynamic(&event.entity);

    if matches!(event.kind, ChangeKind::Delete) {
        if event.data.is_none() {
            // The deleted row is gone from the log too (a purged user):
            // nothing decides who had it. The frame holds only its id.
            let may_scan = policy.check_entity_scan(&event.entity, auth).decided()?;
            return Ok(may_scan.then_some(ChangeFrame::Full));
        }
        if !read_allowed(event.data.as_ref())? {
            return Ok(None);
        }
        // A DB- or clock-dependent syncScope (e.g. `exists(...)` or
        // `ago(...)`) can evaluate false *after* deletion even though the
        // row was in scope while alive. Deliver a safe ID-only delete so
        // the replica drops any cached row without leaking row fields.
        return Ok(if in_scope(event.data.as_ref())? {
            Some(ChangeFrame::Full)
        } else {
            is_dynamic().then_some(ChangeFrame::IdOnlyDelete)
        });
    }
    if row_visible(event.data.as_ref())? {
        return Ok(Some(ChangeFrame::Full));
    }
    if !matches!(event.kind, ChangeKind::Update) {
        return Ok(None);
    }
    // Was the row visible before the update (both read policy and
    // syncScope)? Then this client HAD the row: send the delete so its
    // replica drops it. When syncScope is dynamic, checking `prev_data`
    // against post-update DB/clock state can also fail even though the
    // client previously held the row; send an ID-only delete to
    // read-authorized clients so stale rows are evicted without leaking row
    // fields.
    if event.prev_data.is_some() && row_visible(event.prev_data.as_ref())? {
        return Ok(Some(ChangeFrame::SynthDelete));
    }
    if (is_dynamic() || event.prev_data.is_none())
        && read_allowed(event.prev_data.as_ref().or(event.data.as_ref()))?
    {
        return Ok(Some(ChangeFrame::IdOnlyDelete));
    }
    Ok(None)
}

/// May a client signed in as `auth` read one of `rows` of `source`?
pub(crate) fn reads_any(
    policy: &PolicyEngine,
    source: &str,
    auth: &AuthContext,
    rows: &[serde_json::Value],
) -> Result<bool, PolicyResult> {
    if auth.is_unscoped_admin() {
        return Ok(true);
    }
    let mut failed = None;
    for row in rows {
        match policy.check_entity_read(source, auth, Some(row)).decided() {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err(denied) => failed = Some(denied),
        }
    }
    match failed {
        Some(denied) => Err(denied),
        None => Ok(false),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use pylon_kernel::{AppManifest, ManifestPolicy};
    use pylon_policy::{ExistsOp, LookupError, PolicyDataResolver};

    use super::*;

    /// A policy on `Doc` that asks a database that does not answer.
    pub(crate) fn unanswered_policy() -> PolicyEngine {
        struct Down;
        impl PolicyDataResolver for Down {
            fn entity_exists(
                &self,
                _: &str,
                _: &[(Vec<String>, ExistsOp, serde_json::Value)],
            ) -> Result<bool, LookupError> {
                Err("the connection closed".into())
            }
        }
        let policy = PolicyEngine::from_manifest(&AppManifest {
            policies: vec![ManifestPolicy {
                name: "members".into(),
                entity: Some("Doc".into()),
                allow_read: Some("exists(Member where userId == auth.userId)".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        policy.set_resolver(Arc::new(Down));
        policy
    }

    /// Every kind of change of a `Doc` row.
    pub(crate) fn doc_events(row: &serde_json::Value) -> Vec<ChangeEvent> {
        [
            (ChangeKind::Insert, Some(row), None),
            (ChangeKind::Update, Some(row), Some(row)),
            (ChangeKind::Delete, Some(row), None),
            (ChangeKind::Delete, None, None),
        ]
        .into_iter()
        .map(|(kind, data, prev_data)| ChangeEvent {
            seq: 1,
            entity: "Doc".into(),
            row_id: "d1".into(),
            kind,
            data: data.cloned(),
            prev_data: prev_data.cloned(),
            timestamp: String::new(),
        })
        .collect()
    }
}
