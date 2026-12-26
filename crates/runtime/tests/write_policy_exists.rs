//! A write rule's `exists(...)` reads through the write's own transaction.
//! On an in-memory SQLite database, the outer store's read takes the
//! write connection that transaction holds, so the write hung.
use std::sync::{mpsc, Arc};
use std::time::Duration;

use pylon_auth::AuthContext;
use pylon_kernel::{AppManifest, ManifestEntity, ManifestField, ManifestPolicy};
use pylon_policy::PolicyEngine;
use pylon_router::mutate::{apply_mutation, MutationCtx, MutationOp};
use pylon_runtime::Runtime;
use pylon_sync::ChangeLog;

fn string_field(name: &str) -> ManifestField {
    ManifestField {
        name: name.into(),
        field_type: "string".into(),
        ..Default::default()
    }
}

fn manifest() -> AppManifest {
    AppManifest {
        entities: vec![
            ManifestEntity {
                name: "Member".into(),
                fields: vec![string_field("userId")],
                ..Default::default()
            },
            ManifestEntity {
                name: "Doc".into(),
                fields: vec![string_field("title")],
                sync: true,
                ..Default::default()
            },
            ManifestEntity {
                name: "Note".into(),
                fields: vec![string_field("title")],
                sync: true,
                crdt: true,
                ..Default::default()
            },
        ],
        policies: ["Doc", "Note"]
            .into_iter()
            .map(|entity| ManifestPolicy {
                name: format!("members write {entity}"),
                entity: Some(entity.into()),
                allow: "true".into(),
                allow_insert: Some("exists(Member where userId == auth.userId)".into()),
                allow_update: Some("exists(Member where userId == auth.userId)".into()),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

#[test]
fn an_exists_write_rule_does_not_deadlock_on_in_memory_sqlite() {
    let rt = Arc::new(Runtime::in_memory(manifest()).unwrap());
    rt.insert("Member", &serde_json::json!({ "userId": "alice" }))
        .unwrap();
    let (done, result) = mpsc::channel();
    let worker = Arc::clone(&rt);
    std::thread::spawn(move || {
        let policy = PolicyEngine::from_manifest(worker.manifest());
        policy.set_resolver(Arc::new(pylon_runtime::datastore::DataStoreResolver::new(
            Arc::clone(&worker) as Arc<dyn pylon_http::DataStore>,
        )));
        let change_log = ChangeLog::new();
        let insert = |user: &str| {
            let auth = AuthContext::authenticated(user.into());
            let ctx = MutationCtx {
                store: worker.as_ref(),
                change_log: &change_log,
                notifier: &pylon_router::NoopNotifier,
                policy: &policy,
                plugin_hooks: &pylon_router::NoopPluginHooks,
                auth: &auth,
                bypass_policy: false,
                router: None,
            };
            let data = serde_json::json!({ "title": "t" });
            apply_mutation(
                &ctx,
                MutationOp::Insert {
                    entity: "Doc",
                    data: &data,
                },
            )
            .is_ok()
        };
        done.send((insert("alice"), insert("mallory"))).unwrap();
    });
    let (member, stranger) = result
        .recv_timeout(Duration::from_secs(10))
        .expect("the write hung: exists() took the held write connection");
    assert!(member, "a member may insert");
    assert!(!stranger, "a non-member may not insert");
}

/// The same for a client's CRDT push: its update rule is checked while
/// the push holds the write connection.
#[test]
fn an_exists_rule_on_a_crdt_push_does_not_deadlock_on_in_memory_sqlite() {
    use pylon_http::DataStore;
    let rt = Arc::new(Runtime::in_memory(manifest()).unwrap());
    rt.insert("Member", &serde_json::json!({ "userId": "alice" }))
        .unwrap();
    let id = rt
        .insert("Note", &serde_json::json!({ "title": "a" }))
        .unwrap();
    let snapshot = rt.crdt_snapshot("Note", &id).unwrap().unwrap();
    let editor = pylon_crdt::loro::LoroDoc::new();
    pylon_crdt::apply_update(&editor, &snapshot).unwrap();
    let from = editor.oplog_vv();
    pylon_crdt::root_map(&editor).insert("title", "b").unwrap();
    editor.commit();
    let update = editor
        .export(pylon_crdt::loro::ExportMode::updates(&from))
        .unwrap();

    let (done, result) = mpsc::channel();
    let worker = Arc::clone(&rt);
    let row_id = id.clone();
    std::thread::spawn(move || {
        let id = row_id;
        let policy = PolicyEngine::from_manifest(worker.manifest());
        policy.set_resolver(Arc::new(pylon_runtime::datastore::DataStoreResolver::new(
            Arc::clone(&worker) as Arc<dyn pylon_http::DataStore>,
        )));
        let push = |user: &str| {
            let auth = AuthContext::authenticated(user.into());
            let authorize = |row: &serde_json::Value| {
                if policy
                    .check_entity_update("Note", &auth, Some(row), None)
                    .is_allowed()
                {
                    Ok(())
                } else {
                    Err(pylon_http::DataError {
                        code: "POLICY_DENIED".into(),
                        message: "denied".into(),
                    })
                }
            };
            worker
                .crdt_apply_update("Note", &id, &update, &authorize)
                .is_ok()
        };
        done.send((push("mallory"), push("alice"))).unwrap();
    });
    let (stranger, member) = result
        .recv_timeout(Duration::from_secs(10))
        .expect("the push hung: exists() took the held write connection");
    assert!(!stranger, "a non-member may not push");
    assert!(member, "a member may push");
    assert_eq!(rt.get_by_id("Note", &id).unwrap().unwrap()["title"], "b");
}

#[test]
fn exists_write_rule_supports_not_equal_and_multiple_conditions() {
    let manifest = AppManifest {
        entities: vec![
            ManifestEntity {
                name: "User".into(),
                fields: vec![
                    ManifestField {
                        name: "role".into(),
                        field_type: "string".into(),
                        optional: true,
                        ..Default::default()
                    },
                    ManifestField {
                        name: "isViewer".into(),
                        field_type: "bool".into(),
                        optional: true,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            ManifestEntity {
                name: "Contact".into(),
                fields: vec![string_field("userId"), string_field("name")],
                sync: true,
                ..Default::default()
            },
        ],
        policies: vec![ManifestPolicy {
            name: "contact_owner".into(),
            entity: Some("Contact".into()),
            allow: "".into(),
            allow_read: Some(
                "auth.userId != null && (data.userId == auth.userId || auth.isAdmin)".into(),
            ),
            allow_insert: Some(
                "auth.userId != null && exists(User where id == auth.userId and role != \"viewer\" and role != \"suspended\" and isViewer != true)"
                    .into(),
            ),
            ..Default::default()
        }],
        ..Default::default()
    };

    let rt = Arc::new(Runtime::in_memory(manifest).unwrap());
    let writer_id = rt
        .insert(
            "User",
            &serde_json::json!({ "role": "user", "isViewer": false }),
        )
        .unwrap();
    let viewer_id = rt
        .insert(
            "User",
            &serde_json::json!({ "role": "viewer", "isViewer": false }),
        )
        .unwrap();
    let suspended_id = rt
        .insert(
            "User",
            &serde_json::json!({ "role": "suspended", "isViewer": false }),
        )
        .unwrap();
    let bool_viewer_id = rt
        .insert(
            "User",
            &serde_json::json!({ "role": "user", "isViewer": true }),
        )
        .unwrap();
    let null_role_id = rt
        .insert("User", &serde_json::json!({ "isViewer": false }))
        .unwrap();

    let policy = PolicyEngine::from_manifest(rt.manifest());
    policy.set_resolver(Arc::new(pylon_runtime::datastore::DataStoreResolver::new(
        Arc::clone(&rt) as Arc<dyn pylon_http::DataStore>,
    )));
    let change_log = ChangeLog::new();

    let try_insert = |user_id: &str| {
        let auth = AuthContext::authenticated(user_id.into());
        let ctx = MutationCtx {
            store: rt.as_ref(),
            change_log: &change_log,
            notifier: &pylon_router::NoopNotifier,
            policy: &policy,
            plugin_hooks: &pylon_router::NoopPluginHooks,
            auth: &auth,
            bypass_policy: false,
            router: None,
        };
        let data = serde_json::json!({ "userId": user_id, "name": "Acme" });
        apply_mutation(
            &ctx,
            MutationOp::Insert {
                entity: "Contact",
                data: &data,
            },
        )
        .is_ok()
    };

    assert!(try_insert(&writer_id), "regular user must be allowed");
    assert!(!try_insert(&viewer_id), "viewer role must be denied");
    assert!(!try_insert(&suspended_id), "suspended role must be denied");
    assert!(!try_insert(&bool_viewer_id), "isViewer=true must be denied");
    assert!(
        try_insert(&null_role_id),
        "NULL optional role is distinct from 'viewer'/'suspended' and must be allowed"
    );
}

#[test]
fn exists_write_rule_combines_eq_and_ne_on_same_field() {
    let manifest = AppManifest {
        entities: vec![
            ManifestEntity {
                name: "User".into(),
                fields: vec![string_field("role")],
                ..Default::default()
            },
            ManifestEntity {
                name: "AllowedDoc".into(),
                fields: vec![string_field("title")],
                ..Default::default()
            },
            ManifestEntity {
                name: "ContradictionDoc".into(),
                fields: vec![string_field("title")],
                ..Default::default()
            },
        ],
        policies: vec![
            ManifestPolicy {
                name: "consistent_eq_and_ne".into(),
                entity: Some("AllowedDoc".into()),
                allow: "".into(),
                allow_insert: Some(
                    "exists(User where id == auth.userId and role == \"user\" and role != \"viewer\")"
                        .into(),
                ),
                ..Default::default()
            },
            ManifestPolicy {
                name: "contradictory_eq_and_ne".into(),
                entity: Some("ContradictionDoc".into()),
                allow: "".into(),
                allow_insert: Some(
                    "exists(User where id == auth.userId and role == \"user\" and role != \"user\")"
                        .into(),
                ),
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let rt = Arc::new(Runtime::in_memory(manifest).unwrap());
    let user_id = rt
        .insert("User", &serde_json::json!({ "role": "user" }))
        .unwrap();

    let policy = PolicyEngine::from_manifest(rt.manifest());
    policy.set_resolver(Arc::new(pylon_runtime::datastore::DataStoreResolver::new(
        Arc::clone(&rt) as Arc<dyn pylon_http::DataStore>,
    )));
    let change_log = ChangeLog::new();
    let auth = AuthContext::authenticated(user_id);
    let ctx = MutationCtx {
        store: rt.as_ref(),
        change_log: &change_log,
        notifier: &pylon_router::NoopNotifier,
        policy: &policy,
        plugin_hooks: &pylon_router::NoopPluginHooks,
        auth: &auth,
        bypass_policy: false,
        router: None,
    };
    let data = serde_json::json!({ "title": "t" });

    assert!(
        apply_mutation(
            &ctx,
            MutationOp::Insert {
                entity: "AllowedDoc",
                data: &data,
            },
        )
        .is_ok(),
        "role == 'user' and role != 'viewer' must allow"
    );
    assert!(
        apply_mutation(
            &ctx,
            MutationOp::Insert {
                entity: "ContradictionDoc",
                data: &data,
            },
        )
        .is_err(),
        "role == 'user' and role != 'user' must deny rather than dropping !="
    );
}
