//! A membership that mirrors an upstream org counts only while the identity
//! provider keeps confirming it. A fake provider answers the token and
//! userinfo calls; the store is the real runtime.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pylon_auth::org::{OrgRole, OrgStore};
use pylon_auth::{Account, AccountStore};
use pylon_http::DataStore;
use pylon_kernel::{
    AppManifest, ManifestAuthConfig, ManifestAuthOrgFederation, ManifestEntity, ManifestField,
};
use pylon_router::org_resync::MAX_MIRROR_AGE_SECS;
use pylon_router::OrgResync;
use pylon_runtime::Runtime;
use serde_json::json;

/// What the provider answers.
struct Idp {
    /// The refresh token still works.
    grant: bool,
    reachable: bool,
    orgs: serde_json::Value,
    calls: usize,
}

fn start_idp() -> Arc<Mutex<Idp>> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    // SAFETY: the one test in this binary sets the environment before
    // anything reads it.
    unsafe {
        std::env::set_var("PYLON_DEV_MODE", "1");
        std::env::set_var("PYLON_OAUTH_IDP_OIDC_ISSUER", &origin);
        std::env::set_var("PYLON_OAUTH_IDP_CLIENT_ID", "app");
        std::env::set_var("PYLON_OAUTH_IDP_CLIENT_SECRET", "secret");
        std::env::set_var("PYLON_OAUTH_IDP_REDIRECT", format!("{origin}/callback"));
    }
    let idp = Arc::new(Mutex::new(Idp {
        grant: true,
        reachable: true,
        orgs: json!([{ "id": "up-1", "name": "Acme", "role": "admin" }]),
        calls: 0,
    }));
    let state = Arc::clone(&idp);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let mut bearer = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some((_, token)) = line.split_once("Bearer ") {
                    bearer = token.trim().into();
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
            }
            let mut form = vec![0; length];
            reader.read_exact(&mut form).unwrap();
            let form = String::from_utf8(form).unwrap();
            // The refresh token of `u1` is `rt-u1`, and its access token `u1`.
            let user = form
                .split('&')
                .find_map(|pair| pair.strip_prefix("refresh_token=rt-"))
                .unwrap_or_default();
            let mut idp = state.lock().unwrap();
            let (status, body) = if request.contains("/.well-known/openid-configuration") {
                (
                    200,
                    json!({
                        "issuer": origin,
                        "authorization_endpoint": format!("{origin}/authorize"),
                        "token_endpoint": format!("{origin}/token"),
                        "userinfo_endpoint": format!("{origin}/userinfo"),
                        "scopes_supported": ["openid", "email", "orgs"],
                    }),
                )
            } else if !idp.reachable {
                (503, json!({ "error": "temporarily_unavailable" }))
            } else if request.contains("/token") {
                idp.calls += 1;
                if idp.grant {
                    (
                        200,
                        json!({ "access_token": user, "token_type": "Bearer", "expires_in": 30 }),
                    )
                } else {
                    // The error shape of Pylon's own provider.
                    (
                        400,
                        json!({ "error": { "code": "invalid_grant", "message": "no grant" } }),
                    )
                }
            } else {
                (
                    200,
                    json!({ "sub": format!("sub-{bearer}"), "email": "a@acme.test", "email_verified": true,
                            "orgs": idp.orgs }),
                )
            };
            drop(idp);
            let body = body.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    idp
}

fn entity(name: &str, fields: &[&str]) -> ManifestEntity {
    ManifestEntity {
        name: name.into(),
        fields: fields
            .iter()
            .map(|field| ManifestField {
                name: (*field).into(),
                field_type: "string".into(),
                optional: true,
                unique: *field == "externalId",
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
    let mut auth = ManifestAuthConfig::default();
    auth.org.federation = Some(ManifestAuthOrgFederation {
        provider: "idp".into(),
        external_id_field: "externalId".into(),
        remove_missing: true,
        role_map: Default::default(),
        disable_local_create: false,
        slug_field: None,
    });
    AppManifest {
        manifest_version: 1,
        name: "org-mirror-age".into(),
        version: "0.1.0".into(),
        entities: vec![
            entity("User", &["email"]),
            entity("Org", &["name", "createdBy", "createdAt", "externalId"]),
            entity("OrgMember", &["orgId", "userId", "role", "joinedAt"]),
        ],
        auth,
        ..Default::default()
    }
}

struct App {
    rt: Arc<Runtime>,
    orgs: Arc<OrgStore>,
    accounts: Arc<AccountStore>,
}

impl App {
    fn new() -> Self {
        let rt = Arc::new(Runtime::in_memory(manifest()).unwrap());
        let store: Arc<dyn DataStore> = rt.clone();
        let orgs = Arc::new(OrgStore::new(store, rt.manifest().auth.org.clone()));
        Self {
            rt,
            orgs,
            accounts: Arc::new(AccountStore::new()),
        }
    }

    /// A user who signs in through the provider.
    fn link(&self, user: &str) {
        self.accounts.upsert(&Account {
            id: format!("acc-{user}"),
            user_id: user.into(),
            provider_id: "idp".into(),
            account_id: format!("sub-{user}"),
            access_token: Some("old".into()),
            refresh_token: Some(format!("rt-{user}")),
            id_token: None,
            access_token_expires_at: Some(1),
            refresh_token_expires_at: None,
            scope: None,
            password: None,
            avatar_url: None,
            external_orgs: None,
            created_at: 1,
            updated_at: 1,
        });
    }

    /// A process that has just started: nothing about the user is remembered.
    fn resync(&self) -> OrgResync {
        OrgResync::new(Arc::clone(&self.orgs), Arc::clone(&self.accounts))
    }

    fn mirror(&self, user: &str) -> String {
        self.resync().run_now(user).unwrap();
        self.orgs
            .find_by_external_id("externalId", "up-1")
            .unwrap()
            .expect("mirrored")
            .id
    }

    /// Move the last confirmation `secs` into the past.
    fn age(&self, user: &str, secs: u64) {
        let row = self
            .rt
            .query_filtered("_OrgMirror", &json!({ "userId": user }))
            .unwrap()
            .remove(0);
        let at = self.orgs.mirrored_at(user).unwrap().unwrap();
        self.rt
            .update(
                "_OrgMirror",
                row["id"].as_str().unwrap(),
                &json!({ "mirroredAt": at - secs }),
            )
            .unwrap();
    }
}

#[test]
fn a_mirrored_membership_ends_when_the_provider_stops_confirming_it() {
    let idp = start_idp();
    let app = App::new();
    let set = |change: &dyn Fn(&mut Idp)| change(&mut idp.lock().unwrap());
    let calls = || idp.lock().unwrap().calls;

    // Confirmed: checking the active org is enough to start the next check,
    // and a claim without the org removes the member.
    app.link("u1");
    let org = app.mirror("u1");
    assert_eq!(app.orgs.role_of(&org, "u1"), Some(OrgRole::Admin));
    set(&|idp| idp.orgs = json!([]));
    let resync = app.resync();
    assert!(resync.is_member(&org, "u1"), "served while the check runs");
    for _ in 0..200 {
        if !resync.is_member(&org, "u1") {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(app.orgs.role_of(&org, "u1"), None);

    // The provider ended the grant.
    set(&|idp| idp.orgs = json!([{ "id": "up-1", "name": "Acme", "role": "admin" }]));
    app.link("u2");
    app.mirror("u2");
    set(&|idp| idp.grant = false);
    let err = app.resync().run_now("u2").unwrap_err();
    assert_eq!(err.code, "REFRESH_FAILED", "{err}");
    assert_eq!(app.orgs.role_of(&org, "u2"), None);

    // The provider cannot be asked. The membership counts until the last
    // confirmation is too old, and again once the provider confirms it.
    set(&|idp| idp.grant = true);
    app.link("u3");
    app.mirror("u3");
    set(&|idp| idp.reachable = false);
    app.age("u3", MAX_MIRROR_AGE_SECS - 60);
    assert!(app.resync().is_member(&org, "u3"));
    app.age("u3", 120);
    let resync = app.resync();
    assert!(!resync.is_member(&org, "u3"));
    set(&|idp| idp.reachable = true);
    let before = calls();
    assert!(!resync.is_member(&org, "u3"), "asked again too soon");
    assert_eq!(calls(), before);
    assert!(app.resync().is_member(&org, "u3"));

    // An answer without the orgs claim confirms nothing.
    set(&|idp| idp.orgs = json!(null));
    app.age("u3", MAX_MIRROR_AGE_SECS + 60);
    assert!(!app.resync().is_member(&org, "u3"));

    // A removal the store refused is not a confirmation either.
    set(&|idp| idp.orgs = json!([]));
    let sql = |sql: &str| {
        let conn = app.rt.lock_conn_pub().unwrap();
        conn.execute_batch(sql).unwrap();
    };
    sql(
        "CREATE TRIGGER keep_members BEFORE DELETE ON \"OrgMember\" \
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    );
    let confirmed = app.orgs.mirrored_at("u3").unwrap();
    assert_eq!(app.resync().run_now("u3").unwrap().failed, 1);
    assert_eq!(app.orgs.mirrored_at("u3").unwrap(), confirmed);
    assert!(
        app.orgs.role_of(&org, "u3").is_some(),
        "the row is still there"
    );
    assert!(!app.resync().is_member(&org, "u3"));
    sql("DROP TRIGGER keep_members;");
    set(&|idp| idp.orgs = json!([{ "id": "up-1", "name": "Acme", "role": "admin" }]));
    assert!(app.resync().is_member(&org, "u3"));

    // Nor is a join it refused counted as one.
    app.link("u8");
    sql("CREATE TRIGGER no_members BEFORE INSERT ON \"OrgMember\" \
         BEGIN SELECT RAISE(ABORT, 'refused'); END;");
    let report = app.resync().run_now("u8").unwrap();
    assert_eq!((report.joined, report.failed), (0, 1));
    sql("DROP TRIGGER no_members;");
    assert_eq!(app.resync().run_now("u8").unwrap().joined, 1);

    // The same for a user the provider answers for the first time.
    app.link("u5");
    app.orgs.add_member(&org, "u5", OrgRole::Admin).unwrap();
    set(&|idp| idp.orgs = json!([]));
    sql(
        "CREATE TRIGGER keep_members BEFORE DELETE ON \"OrgMember\" \
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    );
    let resync = app.resync();
    assert!(!resync.is_member(&org, "u5"));
    assert!(!resync.is_member(&org, "u5"), "nor on the next request");
    app.link("u6");
    app.orgs.add_member(&org, "u6", OrgRole::Admin).unwrap();
    set(&|idp| idp.grant = false);
    let resync = app.resync();
    assert!(
        !resync.is_member(&org, "u6"),
        "the provider ended the grant"
    );
    assert!(!resync.is_member(&org, "u6"));
    assert_eq!(app.orgs.mirrored_at("u6").unwrap(), Some(0));
    // Not even the failure can be stored.
    app.link("u7");
    app.orgs.add_member(&org, "u7", OrgRole::Admin).unwrap();
    sql("CREATE TRIGGER no_mirror BEFORE INSERT ON \"_OrgMirror\" \
         BEGIN SELECT RAISE(ABORT, 'refused'); END;");
    for grant in [false, true] {
        set(&|idp| idp.grant = grant);
        let resync = app.resync();
        assert!(!resync.is_member(&org, "u7"));
        assert!(!resync.is_member(&org, "u7"), "nor on the next request");
    }
    sql("DROP TRIGGER no_mirror; DROP TRIGGER keep_members;");
    set(&|idp| idp.orgs = json!([{ "id": "up-1", "name": "Acme", "role": "admin" }]));

    // An org made here, and a member added here who never signed in through
    // the provider, have nothing to confirm.
    set(&|idp| idp.reachable = false);
    let local = app.orgs.create("Local", "u3").unwrap().id;
    app.age("u3", MAX_MIRROR_AGE_SECS + 60);
    assert!(app.resync().is_member(&local, "u3"));
    app.orgs.add_member(&org, "u4", OrgRole::Member).unwrap();
    assert!(app.resync().is_member(&org, "u4"));
}
