//! SCIM provisioning. A deactivated user is refused by every credential on
//! every server, and what they have open ends. Runs on SQLite, and on Postgres
//! with two servers when `PYLON_TEST_PG_URL` is set.

use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_kernel::{AppManifest, ManifestEntity, ManifestField, MANIFEST_VERSION};
use pylon_runtime::Runtime;
use serde_json::{json, Value};
use tungstenite::client::IntoClientRequest;

const SCIM_TOKEN: &str = "scim-test-token-with-enough-bytes";
const ADMIN_TOKEN: &str = "scim-test-admin-token";
const TIMEOUT: Duration = Duration::from_secs(10);

fn field(name: &str, field_type: &str) -> ManifestField {
    ManifestField {
        name: name.into(),
        field_type: field_type.into(),
        optional: true,
        unique: name == "email",
        ..Default::default()
    }
}

fn manifest() -> AppManifest {
    AppManifest {
        manifest_version: MANIFEST_VERSION,
        name: "scim-provisioning".into(),
        version: "0.1.0".into(),
        entities: vec![ManifestEntity {
            name: "User".into(),
            fields: vec![
                field("email", "string"),
                field("displayName", "string"),
                field("passwordHash", "string"),
                field("emailVerified", "datetime"),
                field("scimActive", "bool"),
                field("scimExternalId", "string"),
            ],
            crdt: false,
            sync: true,
            ..Default::default()
        }],
        ..Default::default()
    }
}

struct Server {
    port: u16,
    runtime: Arc<Runtime>,
}

fn start(runtime: Runtime) -> Server {
    // SAFETY: every test sets the same values.
    unsafe {
        std::env::set_var("PYLON_DEV_MODE", "1");
        std::env::set_var("PYLON_SCIM_TOKEN", SCIM_TOKEN);
        std::env::set_var("PYLON_ADMIN_TOKEN", ADMIN_TOKEN);
        std::env::set_var("PYLON_JWT_SECRET", "a-test-secret-with-enough-bytes-in-it");
        std::env::set_var("PYLON_JWT_ISSUER", "scim-test");
        std::env::set_var("PYLON_AUTH_VERIFY_IP_PER_MIN", "1000");
        std::env::set_var("PYLON_AUTH_LOGIN_IP_PER_MIN", "1000");
    }
    let port = loop {
        let base = 30_000 + rand::random::<u16>() % 8_000;
        if (0..4).all(|o| pylon_runtime::listen::port_is_free(base + o)) {
            break base;
        }
    };
    let runtime = Arc::new(runtime);
    let served = Arc::clone(&runtime);
    std::thread::spawn(move || {
        let _ = pylon_runtime::server::start(served, port);
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    for off in 0..2 {
        while TcpStream::connect(("127.0.0.1", port + off)).is_err() {
            assert!(Instant::now() < deadline, "the server did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Server { port, runtime }
}

fn sqlite() -> Server {
    start(Runtime::in_memory(manifest()).unwrap())
}

/// Two servers on one Postgres database.
fn postgres() -> Option<[Server; 2]> {
    let url = std::env::var("PYLON_TEST_PG_URL").ok()?;
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    let _ = adapter.exec_raw("DROP TABLE IF EXISTS \"User\" CASCADE");
    let plan = adapter.plan_from_live(&manifest()).unwrap();
    adapter.apply_plan(&plan).unwrap();
    // SAFETY: tests with a database run one at a time.
    unsafe { std::env::set_var("PYLON_CLUSTER_BUS", &url) };
    let open = || start(Runtime::open_postgres(&url, manifest()).unwrap());
    let servers = [open(), open()];
    unsafe { std::env::remove_var("PYLON_CLUSTER_BUS") };
    Some(servers)
}

impl Server {
    fn call(&self, method: &str, path: &str, token: &str, body: Value) -> (u16, Value) {
        let body = match body {
            Value::Null => String::new(),
            body => body.to_string(),
        };
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        s.set_read_timeout(Some(TIMEOUT)).unwrap();
        write!(
            s,
            "{method} {path} HTTP/1.1\r\nHost: localhost:{}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.port,
            body.len()
        )
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        let status = out.split(' ').nth(1).unwrap().parse().unwrap();
        let body = out.split_once("\r\n\r\n").unwrap().1;
        (status, serde_json::from_str(body).unwrap_or_default())
    }

    fn scim(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        self.call(method, &format!("/scim/v2{path}"), SCIM_TOKEN, body)
    }

    fn provision(&self, email: &str) -> String {
        let (status, user) = self.scim(
            "POST",
            "/Users",
            json!({ "userName": email, "externalId": format!("ext-{email}") }),
        );
        assert_eq!(status, 201, "{user}");
        user["id"].as_str().unwrap().to_string()
    }

    fn sign_in(&self, user: &str) -> (u16, Value) {
        self.call("POST", "/api/auth/session", "", json!({ "user_id": user }))
    }

    fn sync_socket(&self, token: &str) -> tungstenite::WebSocket<TcpStream> {
        let port = self.port + 1;
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut req = format!("ws://127.0.0.1:{port}/")
            .into_client_request()
            .unwrap();
        req.headers_mut()
            .insert("Authorization", format!("Bearer {token}").parse().unwrap());
        let (ws, _) = tungstenite::client(req, stream).unwrap();
        ws.get_ref()
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        ws
    }
}

fn ends_within(ws: &mut tungstenite::WebSocket<TcpStream>, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        match ws.read() {
            Ok(message) if message.is_close() => return true,
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return true,
        }
    }
    false
}

/// `here` gets the SCIM requests; the user is signed in on `there`.
fn a_deactivated_user_is_out(here: &Server, there: &Server) {
    let email = format!("ann-{:x}@example.com", rand::random::<u32>());
    let id = here.provision(&email);
    let hash = pylon_auth::password::hash_password("a long enough password");
    here.runtime
        .update(
            "User",
            &id,
            &json!({ "passwordHash": hash, "emailVerified": "2026-01-01T00:00:00Z" }),
        )
        .unwrap();
    let (status, session) = there.sign_in(&id);
    assert_eq!(status, 201, "{session}");
    let session = session["token"].as_str().unwrap().to_string();
    let (status, key) = there.call(
        "POST",
        "/api/auth/api-keys",
        &session,
        json!({ "name": "k" }),
    );
    assert!(status < 300, "{key}");
    let key = key["key"].as_str().or(key["token"].as_str()).unwrap();
    let (status, jwt) = there.call("POST", "/api/auth/jwt", &session, Value::Null);
    assert_eq!(status, 200, "{jwt}");
    let jwt = jwt["token"].as_str().unwrap();
    let user_of = |token: &str| there.call("GET", "/api/auth/me", token, Value::Null);
    for token in [&session, key, jwt] {
        assert_eq!(user_of(token).1["user_id"], id.as_str());
    }
    let mut sockets = [there.sync_socket(&session), there.sync_socket(key)];
    for socket in &mut sockets {
        assert!(!ends_within(socket, Duration::from_millis(500)));
    }

    // The form Okta sends: no path, an object of attributes.
    let (status, user) = here.scim(
        "PATCH",
        &format!("/Users/{id}"),
        json!({ "Operations": [{ "op": "replace", "value": { "active": false } }] }),
    );
    assert_eq!((status, &user["active"]), (200, &json!(false)), "{user}");

    for token in [&session, key, jwt] {
        let (_, me) = user_of(token);
        assert_ne!(me["user_id"], id.as_str(), "{me}");
    }
    for socket in &mut sockets {
        assert!(ends_within(socket, TIMEOUT), "a connection stayed open");
    }
    let password = json!({ "email": email, "password": "a long enough password" });
    let password_login =
        |body: &Value| there.call("POST", "/api/auth/password/login", "", body.clone());
    for (status, answer) in [there.sign_in(&id), password_login(&password)] {
        assert_eq!(status, 403, "{answer}");
        assert_eq!(answer["error"]["code"], "ACCOUNT_DEACTIVATED");
    }
    let wrong = json!({ "email": email, "password": "not the password" });
    assert_eq!(password_login(&wrong).0, 401);

    // A reactivation brings back what is stored, not the old sessions.
    let (status, user) = here.scim(
        "PUT",
        &format!("/Users/{id}"),
        json!({ "userName": email, "active": true }),
    );
    assert_eq!((status, &user["active"]), (200, &json!(true)));
    assert_ne!(user_of(&session).1["user_id"], id.as_str());
    assert_eq!(user_of(key).1["user_id"], id.as_str());
    assert_eq!(password_login(&password).0, 200);

    // DELETE deactivates, also when it is sent twice.
    for _ in 0..2 {
        assert_eq!(
            here.scim("DELETE", &format!("/Users/{id}"), Value::Null).0,
            204
        );
    }
    assert_eq!(there.sign_in(&id).0, 403);
    // A replacement that says nothing about `active` does not reactivate.
    let (_, user) = here.scim("PUT", &format!("/Users/{id}"), json!({ "userName": email }));
    assert_eq!(user["active"], false);
}

fn requests_say_what_happened(server: &Server) {
    let tag = format!("{:x}", rand::random::<u32>());
    let ids: Vec<String> = (0..5)
        .map(|i| server.provision(&format!("u{i}-{tag}@example.com")))
        .collect();
    let (_, all) = server.scim("GET", "/Users?count=0", Value::Null);
    let total = all["totalResults"].as_u64().unwrap();
    assert!(total >= 5 && all["Resources"].as_array().unwrap().is_empty());
    let mut seen = Vec::new();
    let mut start = 1;
    while start <= total {
        let path = format!("/Users?startIndex={start}&count=2");
        let (_, page) = server.scim("GET", &path, Value::Null);
        assert_eq!(page["totalResults"], total);
        assert_eq!(page["startIndex"], start);
        let users = page["Resources"].as_array().unwrap();
        assert!(!users.is_empty() && users.len() <= 2);
        seen.extend(users.iter().map(|u| u["id"].as_str().unwrap().to_string()));
        start += users.len() as u64;
    }
    assert!(ids.iter().all(|id| seen.contains(id)));

    let find = |filter: String| {
        server.scim(
            "GET",
            &format!(
                "/Users?filter={}",
                filter.replace(' ', "%20").replace('"', "%22")
            ),
            Value::Null,
        )
    };
    for filter in [
        format!(r#"userName eq "U1-{tag}@Example.com""#),
        format!(r#"externalId eq "ext-u1-{tag}@example.com""#),
        format!(r#"id eq "{}""#, ids[1]),
    ] {
        let (_, found) = find(filter);
        assert_eq!(found["totalResults"], 1, "{found}");
        assert_eq!(found["Resources"][0]["id"], ids[1].as_str());
    }
    let (status, refused) = find(r#"userName co "u""#.into());
    assert_eq!(
        (status, &refused["scimType"]),
        (400, &json!("invalidFilter"))
    );

    // An account that the app stored with the address as it was typed.
    let typed = json!({ "email": format!("Own_1-{tag}@Example.com") });
    let own = server.runtime.insert("User", &typed).unwrap();
    let (_, found) = find(format!(r#"userName eq "own_1-{tag}@example.com""#));
    assert_eq!(found["totalResults"], 1, "{found}");
    assert_eq!(found["Resources"][0]["id"], own.as_str());
    let (_, none) = find(format!(r#"userName eq "ownx1-{tag}@example.com""#));
    assert_eq!(none["totalResults"], 0, "{none}");
    let again = json!({ "userName": format!("own_1-{tag}@example.com") });
    let (status, refused) = server.scim("POST", "/Users", again);
    assert_eq!((status, &refused["scimType"]), (409, &json!("uniqueness")));

    // Accounts without an address are neither counted nor listed.
    for row in [json!({ "displayName": "Phone" }), json!({ "email": "" })] {
        let id = server.runtime.insert("User", &row).unwrap();
        let (_, all) = server.scim("GET", "/Users", Value::Null);
        assert_eq!(all["totalResults"], total + 1);
        let users = all["Resources"].as_array().unwrap();
        assert_eq!(users.len() as u64, total + 1);
        assert!(users.iter().all(|u| u["id"] != id.as_str()));
        let (_, none) = find(r#"userName eq """#.into());
        assert_eq!(none["totalResults"], 0, "{none}");
        server.runtime.delete("User", &id).unwrap();
    }

    let taken = json!({ "userName": format!("U1-{tag}@example.com") });
    let path = format!("/Users/{}", ids[2]);
    for (method, path) in [("POST", "/Users"), ("PUT", &path)] {
        let (status, refused) = server.scim(method, path, taken.clone());
        assert_eq!((status, &refused["scimType"]), (409, &json!("uniqueness")));
    }
    for (method, body) in [
        ("GET", Value::Null),
        ("DELETE", Value::Null),
        (
            "PATCH",
            json!({ "Operations": [{ "op": "replace", "path": "active", "value": false }] }),
        ),
        ("PUT", json!({ "userName": "nobody@example.com" })),
    ] {
        assert_eq!(
            server.scim(method, "/Users/missing", body).0,
            404,
            "{method}"
        );
    }
    let half = json!({ "Operations": [
        { "op": "replace", "path": "displayName", "value": "New" },
        { "op": "replace", "path": "active", "value": "maybe" },
    ] });
    assert_eq!(server.scim("PATCH", &path, half).0, 400);
    let row = server.runtime.get_by_id("User", &ids[2]).unwrap().unwrap();
    assert_ne!(row["displayName"], "New");
}

#[test]
fn on_sqlite() {
    let server = sqlite();
    a_deactivated_user_is_out(&server, &server);
    requests_say_what_happened(&server);
}

#[test]
fn on_postgres_with_two_servers() {
    let Some([a, b]) = postgres() else {
        eprintln!("PYLON_TEST_PG_URL is not set; skipped");
        return;
    };
    a_deactivated_user_is_out(&a, &b);
    requests_say_what_happened(&b);
}

/// The table is gone, so nothing can be stored: a DELETE must not say 204.
#[test]
fn a_failed_deactivation_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.db");
    let path = path.to_str().unwrap();
    let server = start(Runtime::open(path, manifest()).unwrap());
    let id = server.provision("gone@example.com");
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.busy_timeout(TIMEOUT).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER no_updates BEFORE UPDATE ON \"User\"
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .unwrap();
    let (status, error) = server.scim("DELETE", &format!("/Users/{id}"), Value::Null);
    assert!(status >= 500, "{status} {error}");
    let (_, user) = server.scim("GET", &format!("/Users/{id}"), Value::Null);
    assert_eq!(user["active"], true);
}

/// An address stored as it was typed is brought into the form that sign-in
/// looks up, unless another user has it.
#[test]
fn stored_addresses_are_normalized_at_start() {
    let runtime = Runtime::in_memory(manifest()).unwrap();
    let insert = |email: &str, active: Option<bool>| {
        runtime
            .insert("User", &json!({ "email": email, "scimActive": active }))
            .unwrap()
    };
    let typed = insert("Typed@Example.com", Some(true));
    let taken = insert("Taken@Example.com", Some(true));
    insert("taken@example.com", None);
    let own = insert("Own@Example.com", None);
    let server = start(runtime);
    let email = |id: &str| {
        let row = server.runtime.get_by_id("User", id).unwrap().unwrap();
        row["email"].as_str().unwrap().to_string()
    };
    let deadline = Instant::now() + TIMEOUT;
    while email(&typed) != "typed@example.com" {
        assert!(Instant::now() < deadline, "not normalized");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(email(&taken), "Taken@Example.com");
    assert_eq!(email(&own), "Own@Example.com");

    // Clients that already have the row learn the new address.
    let pull = |since: u64| {
        let path = format!("/api/sync/pull?since={since}");
        let (status, pulled) = server.call("GET", &path, ADMIN_TOKEN, Value::Null);
        assert_eq!(status, 200, "{pulled}");
        pulled
    };
    let last = pull(0)["cursor"]["last_seq"].as_u64().unwrap();
    let pulled = pull(last - 1);
    let changes = pulled["changes"].as_array().unwrap();
    assert!(
        changes.iter().any(|c| c["row_id"] == typed.as_str()
            && c["kind"] == "update"
            && c["data"]["email"] == "typed@example.com"),
        "{pulled}"
    );
}
