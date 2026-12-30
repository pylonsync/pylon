//! The rows that belong to one user, for the data export and the purge.

use pylon_http::{DataError, DataStore};
use pylon_kernel::{AppManifest, ManifestEntity};
use serde_json::Value;

/// Field names that link a row to a user, so apps need not annotate their
/// schema. An app that uses other names must export and delete those rows
/// itself.
pub(crate) const USER_REF_FIELDS: &[&str] = &[
    "userId",
    "user_id",
    "authorId",
    "author_id",
    "ownerId",
    "owner_id",
    "createdBy",
    "created_by",
];

/// The fields of [`USER_REF_FIELDS`] that only say who made the row.
const CREATOR_FIELDS: &[&str] = &["createdBy", "created_by"];

/// What the purge did with one row.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Purged {
    Deleted,
    /// The row does not exist, or no longer names the user.
    NotTheirs,
    /// The row stays, for this reason.
    Kept(&'static str),
}

/// Delete the row of `entity` with this id when it is the user's alone. Call
/// this in a write transaction: it locks the row and then decides, so a row
/// that is given to another user meanwhile stays. The lock of an org row also
/// holds back new members (see `OrgStore`).
pub(crate) fn purge_locked(
    tx: &dyn DataStore,
    manifest: &AppManifest,
    entity: &str,
    id: &str,
    user_id: &str,
) -> Result<Purged, DataError> {
    let Some(row) = crate::mutate::lock_row(tx, entity, id)? else {
        return Ok(Purged::NotTheirs);
    };
    let names_user = |field: &&str| row.get(*field).and_then(Value::as_str) == Some(user_id);
    if !USER_REF_FIELDS.iter().any(names_user) {
        return Ok(Purged::NotTheirs);
    }
    if let Some(reason) = reason_to_keep(tx, manifest, entity, &row, user_id)? {
        return Ok(Purged::Kept(reason));
    }
    Ok(if tx.delete(entity, id)? {
        Purged::Deleted
    } else {
        Purged::NotTheirs
    })
}

/// Why the purge leaves a row that names the user: it is not theirs alone.
/// `None` when the purge deletes it.
fn reason_to_keep(
    store: &dyn DataStore,
    manifest: &AppManifest,
    entity: &str,
    row: &Value,
    user_id: &str,
) -> Result<Option<&'static str>, DataError> {
    let org = &manifest.auth.org;
    if entity == org.entity && has_other_members(store, manifest, row, user_id)? {
        return Ok(Some("ORG_HAS_OTHER_MEMBERS"));
    }
    let person = |field: &str| row.get(field)?.as_str().filter(|id| !id.is_empty());
    let mut owners = USER_REF_FIELDS
        .iter()
        .filter(|field| !CREATOR_FIELDS.contains(field))
        .filter_map(|field| person(field))
        .peekable();
    let of_someone_else = owners.peek().is_some() && owners.all(|owner| owner != user_id);
    Ok(of_someone_else.then_some("BELONGS_TO_ANOTHER_USER"))
}

fn has_other_members(
    store: &dyn DataStore,
    manifest: &AppManifest,
    org_row: &Value,
    user_id: &str,
) -> Result<bool, DataError> {
    let members = &manifest.auth.org.member_entity;
    if !manifest.entities.iter().any(|e| &e.name == members) {
        return Ok(false);
    }
    let Some(org_id) = org_row.get("id").and_then(Value::as_str) else {
        return Ok(false);
    };
    let others = serde_json::json!({
        "orgId": org_id,
        "userId": { "$not": user_id },
        "$limit": 1,
    });
    Ok(!store.query_filtered(members, &others)?.is_empty())
}

/// Pages of one read where the store cannot count the rows first.
const UNCOUNTED_PAGES: u64 = 1_000;

/// Rows read at a time.
const PAGE_ROWS: u64 = 500;

/// Pass every row of `entity` that names the user in any of
/// [`USER_REF_FIELDS`] to `each`, a page at a time. A row that names the user
/// in two fields comes twice. `each` may delete the rows it gets. The read
/// ends at the highest id at its start, or after as many pages as its rows
/// took then. Returns whether it reached the highest id: rows that are added
/// during the read can keep it from that.
pub(crate) fn for_each_page(
    store: &dyn DataStore,
    entity: &ManifestEntity,
    user_id: &str,
    mut each: impl FnMut(Vec<Value>),
) -> Result<bool, DataError> {
    let page_rows = PAGE_ROWS.min(pylon_kernel::util::query_max_limit());
    let fields = entity
        .fields
        .iter()
        .filter(|field| USER_REF_FIELDS.contains(&field.name.as_str()));
    let mut complete = true;
    for field in fields {
        let last_id = store.query_filtered(
            &entity.name,
            &serde_json::json!({
                &field.name: user_id,
                "$order": { "id": "desc" },
                "$limit": 1,
            }),
        )?;
        let Some(last_id) = last_id.first().and_then(|row| row.get("id")) else {
            continue;
        };
        let named = serde_json::json!({ &field.name: user_id, "id": { "$lte": last_id } });
        let mut pages_left = match store.count_matching(&entity.name, &named) {
            Ok(count) => count / page_rows + 1,
            Err(e) if e.code == "NOT_SUPPORTED" => UNCOUNTED_PAGES,
            Err(e) => return Err(e),
        };
        let mut after: Option<String> = None;
        loop {
            if pages_left == 0 {
                complete = false;
                break;
            }
            pages_left -= 1;
            let mut filter = serde_json::json!({
                &field.name: user_id,
                "id": { "$lte": last_id },
                "$order": { "id": "asc" },
                "$limit": page_rows,
            });
            if let Some(after) = &after {
                filter["id"]["$gt"] = after.as_str().into();
            }
            let rows = store.query_filtered(&entity.name, &filter)?;
            let full = rows.len() as u64 >= page_rows;
            let last = rows
                .last()
                .and_then(|row| row.get("id"))
                .and_then(Value::as_str)
                .map(str::to_string);
            if !rows.is_empty() {
                each(rows);
            }
            // The same last id would repeat the page for ever.
            if !full || last.is_none() || last == after {
                break;
            }
            after = last;
        }
    }
    Ok(complete)
}
