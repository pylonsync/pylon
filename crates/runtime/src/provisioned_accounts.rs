//! What a server does with the User fields that a provisioning system (SCIM)
//! maintains: it refuses accounts with `scimActive: false`, and stores the
//! provisioned email addresses the way sign-in looks them up.

use std::sync::Arc;

use pylon_auth::SessionStore;
use serde_json::{json, Value};

use crate::{Runtime, RuntimeError};

const ACTIVE: &str = "scimActive";
const PAGE: usize = 200;

/// The User entity, if it has a `scimActive` field. An app without the field
/// has no provisioned users.
fn provisioned_entity(runtime: &Runtime) -> Option<String> {
    let manifest = runtime.manifest();
    let users = &manifest.auth.user.entity;
    let entity = manifest.entities.iter().find(|e| e.name == *users)?;
    let declared = entity.fields.iter().any(|f| f.name == ACTIVE);
    declared.then(|| users.clone())
}

/// Have `sessions` refuse deactivated accounts.
pub(crate) fn install(runtime: &Arc<Runtime>, sessions: &SessionStore) {
    let Some(users) = provisioned_entity(runtime) else {
        return;
    };
    let store = Arc::clone(runtime);
    sessions.set_account_check(Arc::new(move |user_id| {
        let row = store.get_by_id(&users, user_id).map_err(|e| e.message)?;
        Ok(row.is_none_or(|row| row.get(ACTIVE) != Some(&Value::Bool(false))))
    }));
}

/// Start the pass over the stored addresses, on a thread of its own. Call it
/// once the runtime captures changes: the writes must reach the change log.
pub(crate) fn normalize_addresses(runtime: &Arc<Runtime>) {
    let Some(entity) = provisioned_entity(runtime) else {
        return;
    };
    let runtime = Arc::clone(runtime);
    let _ = std::thread::Builder::new()
        .name("pylon-provisioned-emails".into())
        .spawn(move || {
            if let Err(e) = normalize_emails(&runtime, &entity) {
                tracing::warn!(
                    "[scim] checking the stored email addresses failed: {}",
                    e.message
                );
            }
        });
}

/// Bring the addresses of provisioned users that were stored as the identity
/// provider typed them into the form that sign-in looks up.
fn normalize_emails(runtime: &Runtime, entity: &str) -> Result<(), RuntimeError> {
    let mut after: Option<String> = None;
    loop {
        let rows = runtime.list_after(entity, after.as_deref(), PAGE)?;
        for row in &rows {
            let text = |name: &str| row.get(name).and_then(Value::as_str);
            let (Some(id), Some(email)) = (text("id"), text("email")) else {
                continue;
            };
            let normalized = pylon_auth::normalize_email(email);
            if row.get(ACTIVE).is_none_or(Value::is_null) || normalized == email {
                continue;
            }
            if runtime.lookup(entity, "email", &normalized)?.is_some() {
                tracing::warn!(
                    "[scim] user {id} has an email address that differs only in letter case from the one of another user; merge or change one of them"
                );
                continue;
            }
            // Another server may do the same, or the user may change it now.
            pylon_http::DataStore::update_if_matches(
                runtime,
                entity,
                id,
                &json!({ "email": email }),
                &json!({ "email": normalized }),
            )
            .map_err(|e| RuntimeError {
                code: e.code,
                message: e.message,
            })?;
        }
        if rows.len() < PAGE {
            return Ok(());
        }
        after = rows
            .last()
            .and_then(|row| row.get("id"))
            .and_then(Value::as_str)
            .map(String::from);
        if after.is_none() {
            return Ok(());
        }
    }
}
