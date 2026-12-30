//! Anonymous → authenticated user data merge.
//!
//! When a guest accumulates state (cart items, drafts, settings) under an
//! anonymous session, then signs in via magic-code or OAuth, the natural
//! expectation is that their work moves with them. Without this, the
//! authenticated session sees an empty cart and the guest user_id ends
//! up with orphan rows that no one can reach.
//!
//! This module exposes a single helper, [`transfer_user_ownership`], that
//! walks the manifest and rewrites every `id(<user_entity>)` field on
//! every entity from `from_user_id` → `to_user_id`. Cart-level granularity
//! (i.e. "move only carts, not audit rows") would require app-level config
//! that's not in the manifest today; the universal default is correct for
//! the vast majority of apps because anonymous sessions don't generate
//! audit rows in the first place.
//!
//! Called from `/api/auth/magic/verify` and the OAuth callback when the
//! request arrives carrying a guest session and lands on a real user_id.
//!
//! Performance: walks N entities × M rows-per-entity worst case, a page of
//! rows per transaction. Anonymous merges happen at most once per user
//! lifetime, so the per-row update loop is fine. A bulk SQL `UPDATE … WHERE userId = ?`
//! would be faster but would force every backend (`Runtime`, `D1DataStore`,
//! future Workers backends) to implement a new trait method just for this
//! cold path.

use pylon_http::{DataError, DataStore};
use pylon_sync::ChangeLog;

use crate::ChangeNotifier;
use pylon_kernel::AppManifest;
use serde_json::json;

/// Outcome of a single merge run. Surfaced in the audit log so an operator
/// can answer "did the user's cart actually move?" without spelunking
/// through SQL.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeResult {
    /// Total rows whose owner field was rewritten across all entities.
    pub rows_updated: usize,
    /// Per-entity breakdown: `(entity_name, field_name, rows_updated)`.
    /// Empty when no entity references the user entity.
    pub touched: Vec<(String, String, usize)>,
    /// Rows that stay with the old owner: the new owner already has a row
    /// that a unique constraint allows once.
    pub rows_kept: usize,
}

/// Rows that move in one transaction.
const PAGE: usize = 500;

impl MergeResult {
    /// Compact CSV summary for audit-log metadata. Format:
    /// `Cart.userId:3,Order.buyerId:1`. Empty string when nothing moved.
    pub fn entities_csv(&self) -> String {
        self.touched
            .iter()
            .map(|(entity, field, rows)| format!("{entity}.{field}:{rows}"))
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// Find all `(entity, field)` pairs in `manifest` where the field's type
/// is exactly `id(<user_entity>)`. Pure — no I/O. Exposed for tests and
/// for the audit metadata so an operator can see what surface the merge
/// will touch before triggering it.
pub fn find_user_referencing_fields(
    manifest: &AppManifest,
    user_entity: &str,
) -> Vec<(String, String)> {
    let needle = format!("id({user_entity})");
    let mut out = Vec::new();
    for entity in &manifest.entities {
        // Skip the user entity itself — a User row pointing at another
        // User is "manager" / "invitedBy" / similar relational data, not
        // ownership. Rewriting those would corrupt the org chart on
        // every login.
        if entity.name == user_entity {
            continue;
        }
        for field in &entity.fields {
            if field.field_type == needle {
                out.push((entity.name.clone(), field.name.clone()));
            }
        }
    }
    out
}

/// Rewrite every `id(<user_entity>)` field whose value equals `from_user_id`
/// to `to_user_id`.
///
/// Rows move in pages, each in one transaction with its change-log events,
/// so every device of the new owner receives them. A row that the database
/// refuses, because the new owner already has one like it, stays.
///
/// `Err` when a read or a write failed. The pages before it have moved, and
/// a second call moves the rest.
///
/// Returns a [`MergeResult`] describing what moved. Caller is responsible
/// for the audit-log entry and for deciding whether to delete the (now
/// empty) guest user row.
pub fn transfer_user_ownership(
    store: &dyn DataStore,
    change_log: &ChangeLog,
    notifier: &dyn ChangeNotifier,
    from_user_id: &str,
    to_user_id: &str,
    user_entity: &str,
) -> Result<MergeResult, DataError> {
    let mut result = MergeResult::default();
    if from_user_id == to_user_id {
        return Ok(result);
    }
    for (entity, field) in find_user_referencing_fields(store.manifest(), user_entity) {
        let move_rows = |ids: &[String]| {
            let patch = json!({ &field: to_user_id });
            let (moved, events) = crate::write_logged(store, change_log, |tx| {
                let mut moved = 0;
                for id in ids {
                    // The row may have changed or gone since the page was read.
                    let row = tx.get_by_id(&entity, id)?;
                    if row.is_some_and(|row| row[&field] == from_user_id) {
                        let updated = tx.update(&entity, id, &patch);
                        moved += usize::from(updated.map_err(MoveError::Write)?);
                    }
                }
                Ok::<usize, MoveError>(moved)
            })?;
            crate::broadcast_events(notifier, store, &events);
            Ok::<usize, MoveError>(moved)
        };
        let mut moved = 0;
        let mut after = String::new();
        loop {
            let filter = json!({
                &field: from_user_id,
                "id": { "$gt": after },
                "$order": { "id": "asc" },
                "$limit": PAGE,
            });
            let page = store.query_filtered(&entity, &filter)?;
            let ids: Vec<String> = page
                .iter()
                .filter_map(|row| Some(row.get("id")?.as_str()?.to_string()))
                .collect();
            let Some(last) = ids.last() else {
                break;
            };
            after = last.clone();
            match move_rows(&ids) {
                Err(e) if e.refuses_row() => {}
                rows => {
                    moved += rows?;
                    continue;
                }
            }
            // One of the rows cannot move. Find it, and move the others.
            for id in &ids {
                match move_rows(std::slice::from_ref(id)) {
                    Err(e) if e.refuses_row() => {
                        tracing::warn!(
                            "[merge] {entity} {id} stays with the guest: {}",
                            DataError::from(e).message
                        );
                        result.rows_kept += 1;
                    }
                    rows => moved += rows?,
                }
            }
        }
        if moved > 0 {
            result.rows_updated += moved;
            result.touched.push((entity, field, moved));
        }
    }
    Ok(result)
}

enum MoveError {
    /// The update of a row failed.
    Write(DataError),
    Other(DataError),
}

impl MoveError {
    /// Whether the new owner already has a row like this one. Every other
    /// failure can pass later: a busy database, or a migration that is under
    /// way.
    fn refuses_row(&self) -> bool {
        match self {
            Self::Write(e) => {
                e.message.contains("UNIQUE constraint failed")
                    || e.message
                        .contains("duplicate key value violates unique constraint")
            }
            Self::Other(_) => false,
        }
    }
}

impl From<DataError> for MoveError {
    fn from(e: DataError) -> Self {
        Self::Other(e)
    }
}

impl From<MoveError> for DataError {
    fn from(e: MoveError) -> Self {
        match e {
            MoveError::Write(e) | MoveError::Other(e) => e,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_kernel::{
        AppManifest, ManifestAuthConfig, ManifestAuthUserConfig, ManifestEntity, ManifestField,
    };

    /// Skipping a row is for good, so only a duplicate does it.
    #[test]
    fn only_a_duplicate_leaves_a_row_behind() {
        let refused = |code: &str, message: &str| {
            MoveError::Write(DataError {
                code: code.into(),
                message: message.into(),
            })
            .refuses_row()
        };
        let pg = "Postgres query in transaction failed: db error: ERROR: ";
        for (keeps, code, message) in [
            (
                true,
                "UPDATE_FAILED",
                "UNIQUE constraint failed: Cart.userId".to_string(),
            ),
            (
                true,
                "PG_REJECTED",
                format!("{pg}duplicate key value violates unique constraint \"u\""),
            ),
            (
                false,
                "PG_REJECTED",
                format!("{pg}new row violates check constraint \"c\""),
            ),
            (
                false,
                "PG_REJECTED",
                format!("{pg}relation \"audit\" does not exist"),
            ),
            (
                false,
                "PG_TX_QUERY_FAILED",
                format!("{pg}deadlock detected"),
            ),
            (false, "UPDATE_FAILED", "database is locked".to_string()),
        ] {
            assert_eq!(refused(code, &message), keeps, "{message}");
        }
    }

    fn field(name: &str, ty: &str) -> ManifestField {
        ManifestField {
            name: name.into(),
            field_type: ty.into(),
            optional: false,
            unique: false,
            crdt: None,
            server_only: false,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        }
    }

    fn entity(name: &str, fields: Vec<ManifestField>) -> ManifestEntity {
        ManifestEntity {
            name: name.into(),
            fields,
            indexes: vec![],
            relations: vec![],
            search: None,
            crdt: true,
            sync: true,
            ..Default::default()
        }
    }

    fn manifest(entities: Vec<ManifestEntity>) -> AppManifest {
        AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: 1,
            name: "test".into(),
            version: "0".into(),
            entities,
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![],
            auth: ManifestAuthConfig {
                user: ManifestAuthUserConfig {
                    entity: "User".into(),
                    expose: vec![],
                    hide: vec![],
                    admin_field: None,
                },
                ..Default::default()
            },
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        }
    }

    #[test]
    fn finds_id_user_fields_across_entities() {
        let m = manifest(vec![
            entity(
                "Cart",
                vec![field("userId", "id(User)"), field("createdAt", "datetime")],
            ),
            entity(
                "Order",
                vec![field("buyerId", "id(User)"), field("total", "int")],
            ),
            entity("Product", vec![field("name", "string")]),
        ]);
        let mut found = find_user_referencing_fields(&m, "User");
        found.sort();
        assert_eq!(
            found,
            vec![
                ("Cart".to_string(), "userId".to_string()),
                ("Order".to_string(), "buyerId".to_string()),
            ]
        );
    }

    #[test]
    fn skips_self_reference_on_user_entity() {
        // A User.invitedBy field referencing another User is not an
        // ownership relationship — rewriting it on anonymous merge would
        // corrupt invite chains.
        let m = manifest(vec![entity(
            "User",
            vec![field("invitedBy", "id(User)"), field("email", "string")],
        )]);
        assert!(find_user_referencing_fields(&m, "User").is_empty());
    }

    #[test]
    fn ignores_unrelated_id_references() {
        let m = manifest(vec![entity(
            "Comment",
            vec![field("postId", "id(Post)"), field("author", "id(User)")],
        )]);
        let found = find_user_referencing_fields(&m, "User");
        assert_eq!(found, vec![("Comment".to_string(), "author".to_string())]);
    }

    #[test]
    fn respects_user_entity_override() {
        // App configured `auth.user.entity = "Account"` — the User name
        // is the manifest's call.
        let m = manifest(vec![
            entity("Cart", vec![field("ownerId", "id(Account)")]),
            entity("Decoy", vec![field("uid", "id(User)")]),
        ]);
        let found = find_user_referencing_fields(&m, "Account");
        assert_eq!(found, vec![("Cart".to_string(), "ownerId".to_string())]);
    }
}
