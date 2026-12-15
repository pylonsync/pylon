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
