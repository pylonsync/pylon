//! The check a scheduled job runs before it acts as the user who scheduled it.
//!
//! A job can run days after it was scheduled. By then the account may be
//! deleted, may have left the organization, or may no longer be an admin.

use std::sync::Arc;

use pylon_auth::{operator, AccountStore, AuthContext};
use pylon_router::OrgResync;

use crate::datastore::JobIdentityCheck;
use crate::jobs::JobAuth;
use crate::Runtime;

/// `external_users` says that the server accepts JWTs of another issuer. The
/// users, organizations and admins of such a token may have no row here, so
/// what the database does not know is not a reason to refuse the job.
pub(crate) fn check(
    runtime: Arc<Runtime>,
    accounts: Arc<AccountStore>,
    members: OrgResync,
    orgs_enabled: bool,
    external_users: bool,
) -> JobIdentityCheck {
    Arc::new(move |auth: &mut JobAuth| {
        // The system, a guest and the admin token have no account.
        let Some(user_id) = auth.user_id.clone().filter(|_| !auth.is_guest) else {
            return Ok(());
        };
        if AuthContext::admin().user_id.as_deref() == Some(user_id.as_str()) {
            return Ok(());
        }
        if operator::find_by_user_id(&accounts, &user_id).is_some() {
            return Ok(());
        }
        let users = &runtime.manifest().auth.user.entity;
        if !runtime.manifest().entities.iter().any(|e| &e.name == users) {
            return Ok(());
        }
        let row = runtime
            .get_by_id(users, &user_id)
            .map_err(|e| format!("{}: {}", e.code, e.message))?;
        match row {
            Some(row) if row.get("scimActive") == Some(&serde_json::Value::Bool(false)) => {
                return Err(format!(
                    "USER_DEACTIVATED: the user {user_id} who scheduled this job is deactivated"
                ));
            }
            Some(_) => {}
            None if external_users => return Ok(()),
            None => {
                return Err(format!(
                    "USER_NOT_FOUND: the user {user_id} who scheduled this job no longer exists"
                ));
            }
        }
        if let Some(org) = auth.tenant_id.as_deref() {
            if orgs_enabled && !external_users && !members.is_member(org, &user_id) {
                return Err(format!(
                    "NOT_A_MEMBER: the user {user_id} who scheduled this job is no longer a member of {org}"
                ));
            }
        }
        if auth.account_admin && !external_users {
            let mut now = AuthContext::authenticated(user_id);
            crate::server::lift_admin(&runtime, &mut now);
            auth.is_admin = now.is_admin;
            auth.account_admin = now.is_admin;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_auth::org::OrgStore;
    use serde_json::json;

    fn runtime() -> Arc<Runtime> {
        let field = |name: &str, ty: &str| json!({ "name": name, "type": ty, "optional": true, "unique": false });
        let entity = |name: &str, fields: Vec<serde_json::Value>| json!({ "name": name, "fields": fields, "indexes": [], "crdt": false });
        let manifest: pylon_kernel::AppManifest = serde_json::from_value(json!({
            "manifest_version": 1, "name": "jobs", "version": "1",
            "entities": [
                entity("User", vec![field("email", "string"), field("isAdmin", "bool"),
                    field("scimActive", "bool")]),
                entity("Org", vec![field("name", "string")]),
                entity("OrgMember", vec![field("orgId", "string"), field("userId", "string"),
                    field("role", "string")]),
            ],
            "routes": [], "queries": [], "actions": [], "policies": [],
            "auth": { "user": { "entity": "User", "admin_field": "isAdmin" } },
        }))
        .unwrap();
        Arc::new(Runtime::in_memory(manifest).unwrap())
    }

    fn check_for(rt: &Arc<Runtime>, external_users: bool) -> JobIdentityCheck {
        let store: Arc<dyn pylon_http::DataStore> = Arc::clone(rt) as _;
        let orgs = Arc::new(OrgStore::new(store, rt.manifest().auth.org.clone()));
        assert!(orgs.enabled());
        let accounts = Arc::new(AccountStore::new());
        let members = OrgResync::new(orgs, Arc::clone(&accounts));
        check(Arc::clone(rt), accounts, members, true, external_users)
    }

    fn job(user: &str) -> JobAuth {
        JobAuth {
            user_id: Some(user.into()),
            ..Default::default()
        }
    }

    #[test]
    fn a_job_needs_the_account_and_the_membership_it_was_scheduled_with() {
        let rt = runtime();
        let check = check_for(&rt, false);
        let user = rt.insert("User", &json!({ "email": "a@x.test" })).unwrap();
        let org = rt.insert("Org", &json!({ "name": "A" })).unwrap();
        let member = rt
            .insert(
                "OrgMember",
                &json!({ "orgId": org, "userId": user, "role": "admin" }),
            )
            .unwrap();
        let mut auth = JobAuth {
            tenant_id: Some(org),
            ..job(&user)
        };
        assert_eq!(check(&mut auth), Ok(()));

        rt.delete("OrgMember", &member).unwrap();
        assert!(check(&mut auth).unwrap_err().starts_with("NOT_A_MEMBER"));

        let mut auth = job(&user);
        assert_eq!(check(&mut auth), Ok(()));
        rt.update("User", &user, &json!({ "scimActive": false }))
            .unwrap();
        assert!(check(&mut auth)
            .unwrap_err()
            .starts_with("USER_DEACTIVATED"));
        rt.delete("User", &user).unwrap();
        assert!(check(&mut auth).unwrap_err().starts_with("USER_NOT_FOUND"));
        // The account may live at the issuer of a JWT.
        assert_eq!(check_for(&rt, true)(&mut auth), Ok(()));
    }

    #[test]
    fn a_lost_admin_right_is_taken_away_and_a_granted_one_stays() {
        let rt = runtime();
        let check = check_for(&rt, false);
        let user = rt
            .insert("User", &json!({ "email": "a@x.test", "isAdmin": true }))
            .unwrap();
        let by_account = JobAuth {
            is_admin: true,
            account_admin: true,
            ..job(&user)
        };
        let by_server_code = JobAuth {
            is_admin: true,
            ..job(&user)
        };
        let mut auth = by_account.clone();
        check(&mut auth).unwrap();
        assert!(auth.is_admin);

        rt.update("User", &user, &json!({ "isAdmin": false }))
            .unwrap();
        let mut auth = by_account.clone();
        check(&mut auth).unwrap();
        assert!(!auth.is_admin);
        let mut auth = by_server_code.clone();
        check(&mut auth).unwrap();
        assert!(auth.is_admin);
    }

    #[test]
    fn jobs_of_guests_the_system_and_the_admin_token_have_no_account_to_check() {
        let rt = runtime();
        let check = check_for(&rt, false);
        let guest = JobAuth {
            is_guest: true,
            ..job("guest_1")
        };
        let system = JobAuth {
            is_admin: true,
            ..Default::default()
        };
        let token = JobAuth {
            is_admin: true,
            account_admin: true,
            ..job(&AuthContext::admin().user_id.unwrap())
        };
        for auth in [guest, system, JobAuth::default(), token] {
            let mut checked = auth.clone();
            assert_eq!(check(&mut checked), Ok(()));
            assert_eq!(checked.is_admin, auth.is_admin);
        }
    }
}
