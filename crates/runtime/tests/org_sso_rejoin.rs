//! A member who was demoted or removed gets no role back by signing in
//! through the org's SSO again. Runs on SQLite, and on Postgres when
//! `PYLON_TEST_PG_URL` is set.

use std::sync::Arc;

use pylon_auth::org::{OrgRole, OrgStore};
use pylon_http::DataStore;
use pylon_kernel::{AppManifest, ManifestEntity, ManifestField};
use pylon_runtime::Runtime;

fn entity(name: &str, fields: &[&str]) -> ManifestEntity {
    ManifestEntity {
        name: name.into(),
        fields: fields
            .iter()
            .map(|field| ManifestField {
                name: (*field).into(),
                field_type: "string".into(),
                optional: true,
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
            })
            .collect(),
        crdt: false,
        ..Default::default()
    }
}

fn manifest() -> AppManifest {
    let mut manifest = AppManifest {
        manifest_version: 1,
        name: "org-sso-rejoin".into(),
        version: "0.1.0".into(),
        entities: vec![
            entity("RejoinUser", &["email"]),
            entity("RejoinOrg", &["name", "createdBy", "createdAt"]),
            entity("RejoinMember", &["orgId", "userId", "role", "joinedAt"]),
        ],
        ..Default::default()
    };
    manifest.auth.user.entity = "RejoinUser".into();
    manifest.auth.org.entity = "RejoinOrg".into();
    manifest.auth.org.member_entity = "RejoinMember".into();
    manifest
}

fn postgres(url: &str) -> Runtime {
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(url).unwrap();
    for table in [
        "RejoinUser",
        "RejoinOrg",
        "RejoinMember",
        "_OrgFormerMember",
    ] {
        adapter
            .exec_raw(&format!("DROP TABLE IF EXISTS \"{table}\" CASCADE"))
            .unwrap();
    }
    let plan = adapter.plan_from_live(&manifest()).unwrap();
    adapter.apply_plan(&plan).unwrap();
    // A second open finds the framework's tables in place.
    drop(Runtime::open_postgres(url, manifest()).unwrap());
    Runtime::open_postgres(url, manifest()).unwrap()
}

fn check(rt: Runtime) {
    let store: Arc<dyn DataStore> = Arc::new(rt);
    let auth = store.manifest().auth.org.clone();
    let orgs = OrgStore::new(Arc::clone(&store), auth);
    let org = orgs.create("Acme", "owner").unwrap().id;
    let join = |user: &str| orgs.join_by_sso(&org, user, OrgRole::Admin).unwrap();

    assert_eq!(join("ann"), OrgRole::Admin, "a new member gets the default");
    orgs.change_role(&org, "owner", "ann", &OrgRole::Member)
        .unwrap();
    assert_eq!(join("ann"), OrgRole::Member, "a member keeps their role");
    orgs.remove_member(&org, "owner", "ann").unwrap();
    assert_eq!(join("ann"), OrgRole::Member, "the last role comes back");

    // A manager who adds them again decides the role.
    orgs.remove_member(&org, "owner", "ann").unwrap();
    orgs.add_member(&org, "ann", OrgRole::Admin).unwrap();
    assert_eq!(join("ann"), OrgRole::Admin);

    // Of syncs that add the same person at once, one does.
    let barrier = std::sync::Barrier::new(6);
    let joined = std::thread::scope(|scope| {
        let tries: Vec<_> = (0..6)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    orgs.add_member(&org, "bea", OrgRole::Member).unwrap()
                })
            })
            .collect();
        tries
            .into_iter()
            .map(|t| t.join().unwrap())
            .filter(|j| *j)
            .count()
    });
    assert_eq!(joined, 1);
    let rows = store
        .query_filtered("RejoinMember", &serde_json::json!({ "userId": "bea" }))
        .unwrap();
    assert_eq!(rows.len(), 1);

    // Deleting the org deletes its records.
    orgs.delete(&org, "owner").unwrap();
    assert!(store.list("_OrgFormerMember").unwrap().is_empty());
}

#[test]
fn signing_in_again_restores_no_role_that_was_taken_away() {
    check(Runtime::in_memory(manifest()).unwrap());
    if let Ok(url) = std::env::var("PYLON_TEST_PG_URL") {
        check(postgres(&url));
    }
}
