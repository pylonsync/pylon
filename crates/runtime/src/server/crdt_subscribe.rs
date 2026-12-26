//! The first document frame of a CRDT subscription.

use pylon_auth::AuthContext;
use pylon_http::DataStore;
use pylon_policy::{PolicyEngine, PolicyResult};

/// The document frame a client gets when it subscribes to a CRDT row, or
/// `None` when it may not read the row.
pub(super) fn subscribe_frame(
    store: &dyn DataStore,
    policy: &PolicyEngine,
    auth: &AuthContext,
    entity: &str,
    row_id: &str,
) -> Option<Vec<u8>> {
    frame_of(store, policy, auth, entity, row_id, || {
        store.crdt_snapshot(entity, row_id).ok().flatten()
    })
}

fn frame_of(
    store: &dyn DataStore,
    policy: &PolicyEngine,
    auth: &AuthContext,
    entity: &str,
    row_id: &str,
    load: impl FnOnce() -> Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    // Framework entities have no policies of their own; the entity
    // routes refuse them to everyone but admins, and so does this.
    if entity.starts_with('_') && !auth.is_admin {
        return None;
    }
    // Raw snapshots include document history. Entity-level denial
    // also protects documents stored before a field became private.
    let manifest = store.manifest();
    if store.has_private_crdt_history(entity)
        || !pylon_router::supports_crdt_replication(manifest, &manifest.auth.user, entity)
    {
        return None;
    }
    // A missing row is a silent no: the client can't probe existence.
    let readable = || {
        let Ok(Some(row)) = store.get_by_id(entity, row_id) else {
            return false;
        };
        matches!(
            policy.check_entity_read(entity, auth, Some(&row)),
            PolicyResult::Allowed
        )
    };
    if !readable() {
        return None;
    }
    let snapshot = load()?;
    // The row can change while the document loads. The rules must hold for a
    // row at least as new as the document.
    if !readable() {
        return None;
    }
    pylon_router::encode_crdt_frame(pylon_router::CRDT_FRAME_SNAPSHOT, entity, row_id, &snapshot)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_that_becomes_private_while_the_document_loads_is_not_sent() {
        let manifest: pylon_kernel::AppManifest = serde_json::from_value(serde_json::json!({
            "manifest_version": 1,
            "name": "crdt-subscribe",
            "version": "1.0.0",
            "entities": [{
                "name": "Doc",
                "crdt": true,
                "fields": [
                    { "name": "ownerId", "type": "string", "optional": false, "unique": false },
                    { "name": "body", "type": "string", "optional": false, "unique": false }
                ],
                "indexes": [],
                "relations": []
            }],
            "routes": [],
            "queries": [],
            "actions": [],
            "policies": [{
                "name": "owner_reads",
                "entity": "Doc",
                "allowRead": "data.ownerId == auth.userId"
            }]
        }))
        .unwrap();
        let store = crate::Runtime::in_memory(manifest.clone()).unwrap();
        let policy = PolicyEngine::from_manifest(&manifest);
        let alice = AuthContext::authenticated("alice".into());
        let id = store
            .insert(
                "Doc",
                &serde_json::json!({ "ownerId": "alice", "body": "hers" }),
            )
            .unwrap();
        assert!(subscribe_frame(&store, &policy, &alice, "Doc", &id).is_some());

        let frame = frame_of(&store, &policy, &alice, "Doc", &id, || {
            store
                .update(
                    "Doc",
                    &id,
                    &serde_json::json!({ "ownerId": "bob", "body": "his" }),
                )
                .unwrap();
            DataStore::crdt_snapshot(&store, "Doc", &id).unwrap()
        });
        assert!(frame.is_none());
    }
}
