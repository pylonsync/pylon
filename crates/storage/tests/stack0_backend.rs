//! `Stack0FileStorage` against a fake Stack0 API that keeps its files in
//! memory. The fake follows what the real API answered when probed
//! (2026-12-15): an unknown private id answers 200 with `null`, a deleted
//! private file keeps its record with `status: "deleted"`, a PATCH replaces
//! `metadata`, and the confirm calls need a JSON body.

use pylon_storage::files::{FileOwner, FileStorage, Stack0FileStorage, Visibility};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Store {
    /// Records by id, public and private apart.
    assets: HashMap<String, Value>,
    private: HashMap<String, Value>,
    /// Bytes by `<kind>/<id>`.
    bytes: HashMap<String, Vec<u8>>,
    next: u64,
}

struct Fake {
    base: String,
    store: Arc<Mutex<Store>>,
}

fn uuid(n: u64) -> String {
    format!("00000000-0000-4000-8000-{n:012x}")
}

fn start() -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let store = Arc::new(Mutex::new(Store::default()));
    let (s, b) = (Arc::clone(&store), base.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (s, b) = (Arc::clone(&s), b.clone());
            std::thread::spawn(move || serve(stream, &s, &b));
        }
    });
    Fake {
        base: format!("{base}/v1"),
        store,
    }
}

fn serve(stream: TcpStream, store: &Mutex<Store>, base: &str) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let (mut length, mut authed) = (0usize, false);
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 {
            return;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        let (name, value) = h.split_once(':').unwrap();
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.trim().parse().unwrap(),
            "authorization" => authed = value.trim() == "Bearer sk_test",
            _ => {}
        }
    }
    let mut body = vec![0u8; length];
    // A client that sends fewer bytes than it declared closes the connection.
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    let (status, reply) = route(&method, &path, &body, authed, store, base);
    let text = reply.to_string();
    let mut out = stream;
    let _ = write!(
        out,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
}

fn route(
    method: &str,
    path: &str,
    body: &[u8],
    authed: bool,
    store: &Mutex<Store>,
    base: &str,
) -> (u16, Value) {
    let mut s = store.lock().unwrap();
    let json_body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let path = path.split('?').next().unwrap_or(path);
    let seg: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    // Presigned PUTs carry no API key.
    if method == "PUT" && seg[0] == "put" {
        let key = format!("{}/{}", seg[1], seg[2]);
        s.bytes.insert(key, body.to_vec());
        return (200, Value::Null);
    }
    if method == "GET" && seg[0] == "get" {
        let key = format!("{}/{}", seg[1], seg[2]);
        return match s.bytes.get(&key) {
            // Bytes go back as a JSON string; tests decode it.
            Some(b) => (200, Value::String(String::from_utf8_lossy(b).into())),
            None => (404, Value::Null),
        };
    }
    if !authed {
        return (401, json!({ "code": "UNAUTHORIZED" }));
    }
    match (method, &seg[1..]) {
        ("POST", ["cdn", "upload"]) | ("POST", ["cdn", "private", "upload"]) => {
            assert_eq!(json_body["projectSlug"], "films", "projectSlug is required");
            s.next += 1;
            let id = uuid(s.next);
            let private = seg.len() == 4;
            let record = json!({
                "id": id, "status": "pending", "metadata": {},
                "size": json_body["size"], "mimeType": json_body["mimeType"],
                "cdnUrl": format!("{base}/get/assets/{id}"),
            });
            if private {
                s.private.insert(id.clone(), record);
                (
                    200,
                    json!({ "fileId": id, "uploadUrl": format!("{base}/put/private/{id}"), "expiresAt": "2026-12-15T03:58:48.804Z" }),
                )
            } else {
                s.assets.insert(id.clone(), record);
                (
                    200,
                    json!({ "assetId": id, "uploadUrl": format!("{base}/put/assets/{id}"), "cdnUrl": format!("{base}/get/assets/{id}"), "expiresAt": 1800000000 }),
                )
            }
        }
        ("POST", ["cdn", "upload", id, "confirm"])
        | ("POST", ["cdn", "private", "upload", id, "confirm"]) => {
            assert!(json_body.is_object(), "confirm needs a JSON body");
            let private = seg[2] == "private";
            let size = s
                .bytes
                .get(&format!(
                    "{}/{id}",
                    if private { "private" } else { "assets" }
                ))
                .map(|b| b.len());
            let map = if private {
                &mut s.private
            } else {
                &mut s.assets
            };
            let Some(record) = map.get_mut(*id) else {
                return (404, Value::Null);
            };
            let Some(size) = size else {
                return (400, json!({ "code": "NOT_UPLOADED" }));
            };
            record["status"] = json!("ready");
            record["size"] = json!(size);
            (200, record.clone())
        }
        ("GET", ["cdn", "assets", id]) => match s.assets.get(*id) {
            Some(r) => (200, r.clone()),
            None => (404, json!({ "code": "NOT_FOUND" })),
        },
        ("GET", ["cdn", "private", id]) => {
            (200, s.private.get(*id).cloned().unwrap_or(Value::Null))
        }
        ("PATCH", ["cdn", "assets", id]) | ("PATCH", ["cdn", "private", id]) => {
            let map = if seg[2] == "private" {
                &mut s.private
            } else {
                &mut s.assets
            };
            let Some(record) = map.get_mut(*id) else {
                return (404, Value::Null);
            };
            record["metadata"] = json_body["metadata"].clone();
            (200, record.clone())
        }
        ("DELETE", ["cdn", "assets", id]) => match s.assets.remove(*id) {
            Some(_) => (200, json!({ "success": true })),
            None => (404, json!({ "code": "NOT_FOUND" })),
        },
        ("DELETE", ["cdn", "private", id]) => {
            assert_eq!(
                json_body["fileId"], *id,
                "a private delete names the file in its body"
            );
            if let Some(r) = s.private.get_mut(*id) {
                r["status"] = json!("deleted");
            }
            (200, json!({ "success": true }))
        }
        ("POST", ["cdn", "private", id, "download"]) => {
            let ttl = json_body["expiresIn"].as_u64().unwrap_or(0);
            if !(3600..=604800).contains(&ttl) {
                return (400, json!({ "code": "BAD_REQUEST" }));
            }
            match s.private.get(*id) {
                Some(r) if r["status"] != "deleted" => (
                    200,
                    json!({ "downloadUrl": format!("{base}/get/private/{id}?ttl={ttl}") }),
                ),
                _ => (404, json!({ "code": "NOT_FOUND" })),
            }
        }
        _ => (404, json!({ "code": "NO_ROUTE", "path": path })),
    }
}

fn storage(fake: &Fake) -> Stack0FileStorage {
    Stack0FileStorage::new("sk_test", "films").with_base_url(fake.base.clone())
}

fn owner(user: &str, public: bool) -> FileOwner {
    FileOwner {
        user_id: user.into(),
        tenant_id: None,
        public,
    }
}

/// The fake serves bytes as a JSON string.
fn unjson(bytes: Vec<u8>) -> String {
    serde_json::from_slice::<String>(&bytes).unwrap()
}

#[test]
fn a_private_file_lives_in_the_private_store_and_is_served_through_pylon() {
    let fake = start();
    let s = storage(&fake);
    let stored = s
        .store("take.mp4", b"take", "video/mp4", Visibility::Private)
        .unwrap();
    assert!(stored.id.starts_with("private_"), "{}", stored.id);
    assert_eq!(stored.url, format!("/api/files/{}", stored.id));
    assert_eq!(stored.size, 4);
    let raw = stored.id.trim_start_matches("private_");
    assert!(fake.store.lock().unwrap().private.contains_key(raw));
    assert!(fake.store.lock().unwrap().assets.is_empty());

    // The owner check fails closed until an owner is recorded.
    assert!(s.requires_owner_check());
    assert!(s.owner_of(&stored.id).unwrap().is_none());
    s.record_owner(&stored.id, &owner("u1", false)).unwrap();
    let o = s.owner_of(&stored.id).unwrap().unwrap();
    assert_eq!((o.user_id.as_str(), o.public), ("u1", false));
    // ctx.files.info reports the type declared at upload.
    assert_eq!(s.content_type(&stored.id).as_deref(), Some("video/mp4"));

    // Reads go through presigned URLs.
    assert_eq!(unjson(s.get(&stored.id).unwrap()), "take");
    let direct = s.direct_url(&stored.id).unwrap().unwrap();
    assert!(
        direct.contains("/get/private/") && direct.ends_with("ttl=3600"),
        "{direct}"
    );
    // External URLs: at least Stack0's 1 hour, at most 7 days.
    assert!(s
        .external_url(&stored.id, 60)
        .unwrap()
        .unwrap()
        .ends_with("ttl=3600"));
    assert!(s
        .external_url(&stored.id, 86400)
        .unwrap()
        .unwrap()
        .ends_with("ttl=86400"));
    assert!(s
        .external_url(&stored.id, 30 * 86400)
        .unwrap()
        .unwrap()
        .ends_with("ttl=604800"));

    // Delete: the record stays as "deleted" at Stack0, which reads as gone.
    assert!(s.delete(&stored.id).unwrap());
    assert!(s.owner_of(&stored.id).unwrap().is_none());
    assert!(s.external_url(&stored.id, 3600).unwrap().is_none());
    assert!(s.content_type(&stored.id).is_none());
    assert!(!s.delete(&stored.id).unwrap());
    // An id Stack0 never issued.
    assert!(s
        .owner_of("private_00000000-0000-4000-8000-00000000ffff")
        .unwrap()
        .is_none());
}

#[test]
fn a_public_file_lives_on_the_cdn() {
    let fake = start();
    let s = storage(&fake);
    let stored = s
        .store("poster.jpg", b"jpeg", "image/jpeg", Visibility::Public)
        .unwrap();
    assert!(!stored.id.starts_with("private_"));
    assert!(stored.url.contains("/get/assets/"), "{}", stored.url);
    s.record_owner(&stored.id, &owner("u1", true)).unwrap();
    let o = s.owner_of(&stored.id).unwrap().unwrap();
    assert_eq!((o.user_id.as_str(), o.public), ("u1", true));
    assert_eq!(
        s.direct_url(&stored.id).unwrap().as_deref(),
        Some(stored.url.as_str())
    );
    assert_eq!(
        s.external_url(&stored.id, 60).unwrap().as_deref(),
        Some(stored.url.as_str())
    );
    assert_eq!(s.content_type(&stored.id).as_deref(), Some("image/jpeg"));
    assert!(s.delete(&stored.id).unwrap());
    assert!(s.owner_of(&stored.id).unwrap().is_none());
    assert!(!s.delete(&stored.id).unwrap());
}

#[test]
fn an_asset_stored_before_owners_were_recorded_is_public_and_unowned() {
    let fake = start();
    let s = storage(&fake);
    let stored = s
        .store("old.jpg", b"old", "image/jpeg", Visibility::Public)
        .unwrap();
    // No record_owner: what every Stack0 upload looked like before.
    let o = s.owner_of(&stored.id).unwrap().unwrap();
    assert!(o.public);
    assert_eq!(o.user_id, "");
}

#[test]
fn a_public_record_cannot_claim_to_be_private_or_the_reverse() {
    let fake = start();
    let s = storage(&fake);
    let public = s
        .store("a.jpg", b"a", "image/jpeg", Visibility::Public)
        .unwrap();
    s.record_owner(&public.id, &owner("u1", false)).unwrap();
    assert!(
        s.owner_of(&public.id).unwrap().unwrap().public,
        "it is on the public CDN"
    );
    let private = s
        .store("b.jpg", b"b", "image/jpeg", Visibility::Private)
        .unwrap();
    s.record_owner(&private.id, &owner("u1", true)).unwrap();
    assert!(
        !s.owner_of(&private.id).unwrap().unwrap().public,
        "it has no public URL"
    );
}

#[test]
fn the_two_step_upload_returns_the_ids_the_confirm_takes() {
    let fake = start();
    let s = storage(&fake);
    for visibility in [Visibility::Private, Visibility::Public] {
        let init = s
            .init_upload("clip.mp4", "video/mp4", 5, visibility)
            .unwrap();
        assert_eq!(
            init.asset_id.starts_with("private_"),
            visibility == Visibility::Private
        );
        assert!(init.expires_at > 1_700_000_000);
        ureq::put(&init.upload_url).send_bytes(b"12345").unwrap();
        let stored = s.confirm_upload(&init.asset_id).unwrap();
        assert_eq!((stored.id, stored.size), (init.asset_id, 5));
    }
}

#[test]
fn a_streamed_store_refuses_a_reader_of_the_wrong_length() {
    let fake = start();
    let s = storage(&fake);
    let mut short: &[u8] = b"abc";
    let err = s
        .store_reader(
            "a.bin",
            &mut short,
            5,
            "application/octet-stream",
            Visibility::Private,
        )
        .unwrap_err();
    assert_eq!(err.code, "SIZE_MISMATCH");
    let mut long: &[u8] = b"abcdefg";
    let err = s
        .store_reader(
            "a.bin",
            &mut long,
            5,
            "application/octet-stream",
            Visibility::Private,
        )
        .unwrap_err();
    assert_eq!(err.code, "SIZE_MISMATCH");
    // The failed uploads leave no pending file behind.
    let store = fake.store.lock().unwrap();
    assert!(store.private.values().all(|r| r["status"] == "deleted"));

    drop(store);
    let mut exact: &[u8] = b"abcde";
    let stored = s
        .store_reader(
            "a.bin",
            &mut exact,
            5,
            "application/octet-stream",
            Visibility::Private,
        )
        .unwrap();
    assert_eq!(unjson(s.get(&stored.id).unwrap()), "abcde");
}

#[test]
fn ids_that_would_change_the_request_are_refused() {
    let fake = start();
    let s = storage(&fake);
    for id in [
        "private_",
        "private_a/b",
        "private_..",
        "a?b",
        "a#b",
        "../x",
    ] {
        assert_eq!(s.owner_of(id).unwrap_err().code, "INVALID_ID", "{id:?}");
        assert_eq!(s.delete(id).unwrap_err().code, "INVALID_ID", "{id:?}");
    }
}
