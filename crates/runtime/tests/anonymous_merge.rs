//! End-to-end coverage for `pylon_router::merge::transfer_user_ownership`
//! against a real `Runtime` (in-memory SQLite + manifest with cross-entity
//! `id(User)` references). Companion to the unit tests in
//! `crates/router/src/merge.rs::tests` which only cover the pure
//! field-discovery logic.
//!
//! Each test stands up a tiny manifest with `User`, `Cart`, and `Order`
//! entities and inserts seed rows owned by a guest user. The merge then
//! has to rewrite the owner column on every entity that actually
//! references `User`. Asserting against a real store catches integration
//! bugs the unit tests can't (e.g. wrong filter shape, accidentally
//! triggering CRDT writes that drop the field).

use pylon_http::DataStore;
use pylon_kernel::*;
use pylon_router::merge::{find_user_referencing_fields, transfer_user_ownership};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

/// How many rows one query returns in this test binary.
const QUERY_LIMIT: usize = 10;

fn set_env() {
    static ENV: std::sync::Once = std::sync::Once::new();
    ENV.call_once(|| {
        // SAFETY: once per binary, before the first runtime exists.
        unsafe {
            std::env::set_var("PYLON_QUERY_MAX_LIMIT", QUERY_LIMIT.to_string());
            std::env::set_var("PYLON_DEV_MODE", "1");
            std::env::set_var("PYLON_AUTH_SEND_IP_PER_MIN", "1000");
        }
    });
}

fn in_memory(manifest: AppManifest) -> pylon_runtime::Runtime {
    set_env();
    pylon_runtime::Runtime::in_memory(manifest).unwrap()
}

/// Records the events a merge broadcasts.
#[derive(Default)]
struct Events(std::sync::Mutex<Vec<pylon_sync::ChangeEvent>>);

impl pylon_router::ChangeNotifier for Events {
    fn notify(&self, event: &pylon_sync::ChangeEvent) {
        self.0.lock().unwrap().push(event.clone());
    }
    fn notify_presence(&self, _json: &str) {}
}

/// Run the merge with a fresh change log; returns the broadcast events too.
fn merge(
    store: &dyn DataStore,
    from: &str,
    to: &str,
) -> (
    pylon_router::merge::MergeResult,
    Vec<pylon_sync::ChangeEvent>,
) {
    let change_log = pylon_sync::ChangeLog::new();
    let events = Events::default();
    let result = transfer_user_ownership(store, &change_log, &events, from, to, "User").unwrap();
    (result, events.0.into_inner().unwrap())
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

fn merge_manifest() -> AppManifest {
    AppManifest {
        required_env: Vec::new(),
        build: Default::default(),
        shards: Vec::new(),
        services: Vec::new(),
        offline: None,
        manifest_version: 1,
        name: "merge-test".into(),
        version: "0.1.0".into(),
        entities: vec![
            entity(
                "User",
                vec![field("email", "string"), field("displayName", "string")],
            ),
            entity(
                "Cart",
                vec![field("userId", "id(User)"), field("note", "string")],
            ),
            entity(
                "Order",
                vec![field("buyerId", "id(User)"), field("amount", "int")],
            ),
            // Decoy: same field NAME but different referenced entity. Must
            // not be touched by the merge.
            entity("Doc", vec![field("ownerId", "id(Project)")]),
        ],
        routes: vec![],
        queries: vec![],
        actions: vec![],
        policies: vec![],
        auth: Default::default(),
        llm: Default::default(),
        connections: vec![],
        crons: vec![],
        fonts: vec![],
    }
}

#[test]
fn transfer_moves_rows_across_entities_and_skips_decoys() {
    let runtime = in_memory(merge_manifest());
    let store: &dyn DataStore = &runtime;

    let guest_id = store
        .insert(
            "User",
            &json!({ "email": "guest@x", "displayName": "Guest" }),
        )
        .unwrap();
    let real_id = store
        .insert("User", &json!({ "email": "real@x", "displayName": "Real" }))
        .unwrap();

    // Guest accumulates state.
    let cart_a = store
        .insert("Cart", &json!({ "userId": &guest_id, "note": "thing 1" }))
        .unwrap();
    let cart_b = store
        .insert("Cart", &json!({ "userId": &guest_id, "note": "thing 2" }))
        .unwrap();
    // Cart owned by someone else — must NOT be touched.
    let cart_other_owner = "user-other".to_string();
    let cart_c = store
        .insert(
            "Cart",
            &json!({ "userId": &cart_other_owner, "note": "someone else" }),
        )
        .unwrap();
    let order_a = store
        .insert("Order", &json!({ "buyerId": &guest_id, "amount": 99 }))
        .unwrap();
    // Doc references id(Project), not id(User). Must NOT be touched even
    // though `ownerId == guest_id` happens to match by string.
    let doc = store
        .insert("Doc", &json!({ "ownerId": &guest_id }))
        .unwrap();

    let (result, events) = merge(store, &guest_id, &real_id);
    assert_eq!(result.rows_updated, 3, "2 carts + 1 order should move");
    // Every moved row reaches the change log and live subscribers, with
    // the old owner as `prev_data`, so the guest's devices drop it.
    assert_eq!(events.len(), 3, "{events:?}");
    for event in &events {
        assert_eq!(event.kind, pylon_sync::ChangeKind::Update);
        assert!(event.seq > 0, "a logged event has a number");
        let field = if event.entity == "Order" {
            "buyerId"
        } else {
            "userId"
        };
        assert_eq!(event.data.as_ref().unwrap()[field], json!(real_id));
        assert_eq!(event.prev_data.as_ref().unwrap()[field], json!(guest_id));
    }
    // Touched entries are sorted by manifest order: Cart, Order.
    assert_eq!(
        result.touched,
        vec![
            ("Cart".to_string(), "userId".to_string(), 2),
            ("Order".to_string(), "buyerId".to_string(), 1),
        ]
    );

    // Guest carts now belong to the real user.
    let a = store.get_by_id("Cart", &cart_a).unwrap().unwrap();
    let b = store.get_by_id("Cart", &cart_b).unwrap().unwrap();
    assert_eq!(a["userId"], real_id);
    assert_eq!(b["userId"], real_id);

    // Other user's cart untouched.
    let c = store.get_by_id("Cart", &cart_c).unwrap().unwrap();
    assert_eq!(c["userId"], cart_other_owner);

    // Order moved.
    let o = store.get_by_id("Order", &order_a).unwrap().unwrap();
    assert_eq!(o["buyerId"], real_id);

    // Decoy Doc untouched — its field references Project, not User.
    let d = store.get_by_id("Doc", &doc).unwrap().unwrap();
    assert_eq!(d["ownerId"], guest_id);
}

#[test]
fn self_merge_is_a_noop() {
    let runtime = in_memory(merge_manifest());
    let store: &dyn DataStore = &runtime;
    let id = store
        .insert("User", &json!({ "email": "a@x", "displayName": "A" }))
        .unwrap();
    store
        .insert("Cart", &json!({ "userId": &id, "note": "n" }))
        .unwrap();
    let (result, _) = merge(store, &id, &id);
    assert_eq!(result.rows_updated, 0);
    assert!(result.touched.is_empty());
}

#[test]
fn empty_merge_returns_no_touched_entries() {
    let runtime = in_memory(merge_manifest());
    let store: &dyn DataStore = &runtime;
    // Guest has no rows anywhere.
    let (result, _) = merge(store, "ghost-guest", "real-id");
    assert_eq!(result.rows_updated, 0);
    assert!(result.touched.is_empty());
    assert_eq!(result.entities_csv(), "");
}

#[test]
fn entities_csv_format() {
    let runtime = in_memory(merge_manifest());
    let store: &dyn DataStore = &runtime;
    let guest = store
        .insert("User", &json!({ "email": "g@x", "displayName": "G" }))
        .unwrap();
    let real = store
        .insert("User", &json!({ "email": "r@x", "displayName": "R" }))
        .unwrap();
    store
        .insert("Cart", &json!({ "userId": &guest, "note": "c1" }))
        .unwrap();
    store
        .insert("Cart", &json!({ "userId": &guest, "note": "c2" }))
        .unwrap();
    store
        .insert("Order", &json!({ "buyerId": &guest, "amount": 5 }))
        .unwrap();
    let (result, _) = merge(store, &guest, &real);
    assert_eq!(result.entities_csv(), "Cart.userId:2,Order.buyerId:1");
}

#[test]
fn find_user_referencing_fields_matches_runtime_manifest() {
    // Sanity: the field-discovery helper agrees with what the merge will
    // actually rewrite.
    let m = merge_manifest();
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

/// The new owner already has the one row that a unique constraint allows.
/// The guest's stays, and every other row moves.
#[test]
fn a_row_the_new_owner_already_has_does_not_stop_the_others() {
    let mut manifest = merge_manifest();
    let mut owner = field("userId", "id(User)");
    owner.unique = true;
    let settings = entity("Settings", vec![owner, field("theme", "string")]);
    manifest.entities.insert(1, settings);
    let run = |store: &dyn DataStore| {
        for (user, theme) in [("guest", "dark"), ("real", "light")] {
            store
                .insert("Settings", &json!({ "userId": user, "theme": theme }))
                .unwrap();
        }
        for n in 0..2 * QUERY_LIMIT + 5 {
            store
                .insert("Cart", &json!({ "userId": "guest", "note": n.to_string() }))
                .unwrap();
        }
        let (result, _) = merge(store, "guest", "real");
        assert_eq!(result.rows_updated, 2 * QUERY_LIMIT + 5);
        assert_eq!(result.rows_kept, 1);
        let kept = store.lookup("Settings", "userId", "real").unwrap().unwrap();
        assert_eq!(kept["theme"], "light");
    };
    run(&in_memory(manifest.clone()));
    if let Some((runtime, _)) = postgres(manifest) {
        run(&runtime);
    }
}

/// A runtime on an empty Postgres database, when `PYLON_TEST_PG_URL` is set.
fn postgres(manifest: AppManifest) -> Option<(pylon_runtime::Runtime, String)> {
    set_env();
    let url = std::env::var("PYLON_TEST_PG_URL").ok()?;
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    for table in ["User", "Cart", "Order", "Order_off", "Doc", "Settings"] {
        let _ = adapter.exec_raw(&format!("DROP TABLE IF EXISTS \"{table}\" CASCADE"));
    }
    let plan = adapter.plan_from_live(&manifest).unwrap();
    adapter.apply_plan(&plan).unwrap();
    let runtime = pylon_runtime::Runtime::open_postgres(&url, manifest).unwrap();
    Some((runtime, url))
}

struct Server {
    port: u16,
    runtime: Arc<pylon_runtime::Runtime>,
}

impl Server {
    fn start(runtime: pylon_runtime::Runtime) -> Self {
        let port = loop {
            let base = 20_000 + rand::random::<u16>() % 8_000;
            if (0..4).all(|o| pylon_runtime::listen::port_is_free(base + o)) {
                break base;
            }
        };
        let runtime = Arc::new(runtime);
        let served = Arc::clone(&runtime);
        std::thread::spawn(move || {
            let _ = pylon_runtime::server::start(served, port);
        });
        for _ in 0..200 {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return Self { port, runtime };
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("the server did not start");
    }

    fn call(&self, method: &str, path: &str, body: Value, token: Option<&str>) -> Value {
        let body = body.to_string();
        let auth = token.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: localhost:{}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n{auth}Connection: close\r\n\r\n{body}",
            self.port,
            body.len()
        )
        .unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 2"), "{method} {path}: {raw}");
        serde_json::from_str(body).unwrap()
    }

    fn me(&self, token: &str) -> Value {
        self.call("GET", "/api/auth/me", Value::Null, Some(token))
    }

    /// Sign the guest in to the account with `email`; returns the token.
    fn sign_in(&self, email: &str, guest: &str) -> String {
        let sent = self.call(
            "POST",
            "/api/auth/magic/send",
            json!({ "email": email }),
            None,
        );
        let body = json!({ "email": email, "code": sent["dev_code"] });
        let session = self.call("POST", "/api/auth/magic/verify", body, Some(guest));
        session["token"].as_str().unwrap().to_string()
    }
}

/// A merge that fails part way is not reported as done and does not end the
/// guest's session. The account's next `/api/auth/me`, or the guest's next
/// sign-in, moves the rest.
fn a_failed_merge_is_finished_later(server: &Server, sql: &dyn Fn(&str)) {
    let count = |entity: &str, field: &str, user: &str| {
        let filter = json!({ field: user });
        server.runtime.count_matching(entity, &filter).unwrap() as usize
    };
    for by_sign_in in [false, true] {
        let guest = server.call("POST", "/api/auth/guest", json!({}), None);
        let guest_token = guest["token"].as_str().unwrap();
        let guest_id = guest["user_id"].as_str().unwrap();
        let carts = 2 * QUERY_LIMIT + 5;
        for n in 0..carts {
            let cart = json!({ "userId": guest_id, "note": n.to_string() });
            server.runtime.insert("Cart", &cart).unwrap();
        }
        let order = json!({ "buyerId": guest_id, "amount": 5 });
        server.runtime.insert("Order", &order).unwrap();

        sql("ALTER TABLE \"Order\" RENAME TO \"Order_off\"");
        let email = format!("merge-{by_sign_in}@example.com");
        let first = server.sign_in(&email, guest_token);
        let me = server.me(&first);
        let account = me["user_id"].as_str().unwrap();
        assert_eq!(me["merged_guest_id"], Value::Null);
        assert_eq!(server.me(guest_token)["user_id"], guest_id);
        assert_eq!(count("Cart", "userId", account), carts);

        sql("ALTER TABLE \"Order_off\" RENAME TO \"Order\"");
        let token = match by_sign_in {
            true => server.sign_in(&email, guest_token),
            false => first,
        };
        assert_eq!(server.me(&token)["merged_guest_id"], guest_id);
        assert_eq!(count("Order", "buyerId", account), 1);
        assert_eq!(count("Order", "buyerId", guest_id), 0);
        assert_eq!(server.me(guest_token)["user_id"], Value::Null);
    }
}

#[test]
fn a_failed_merge_is_finished_later_on_sqlite() {
    let server = Server::start(in_memory(merge_manifest()));
    a_failed_merge_is_finished_later(&server, &|sql| {
        let conn = server.runtime.lock_conn_pub().unwrap();
        conn.execute_batch(sql).unwrap();
    });
}

#[test]
fn a_failed_merge_is_finished_later_on_postgres() {
    let Some((runtime, url)) = postgres(merge_manifest()) else {
        eprintln!("PYLON_TEST_PG_URL is not set; skipped");
        return;
    };
    let server = Server::start(runtime);
    a_failed_merge_is_finished_later(&server, &|sql| {
        pylon_storage::postgres::live::LivePostgresAdapter::connect(&url)
            .unwrap()
            .exec_raw(sql)
            .unwrap();
    });
}
