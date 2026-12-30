//! Uploaded files are served so they cannot run script on the app's origin.
//!
//! `/api/files/<id>` is on the app's own origin. An uploader chooses the
//! file's bytes and its declared type, so a file declared `text/html` (or
//! SVG, XML, JavaScript) would run its script with the app's cookies the
//! moment someone opened the link. These tests upload through the real
//! three-step flow (init, PUT, confirm) and check what the download
//! response tells the browser.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use pylon_kernel::*;
use pylon_runtime::Runtime;
use serde_json::{json, Value};

struct Reply {
    status: u16,
    headers: HashMap<String, String>,
    body: String,
}

fn request(
    port: u16,
    method: &str,
    path: &str,
    body: &[u8],
    token: Option<&str>,
    ct: &str,
) -> Reply {
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\n{auth}Connection: close\r\n\r\n",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).ok();
    let text = String::from_utf8_lossy(&raw).to_string();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    Reply {
        status,
        headers,
        body: body.to_string(),
    }
}

fn free_port() -> u16 {
    for _ in 0..200 {
        let base = 20_000 + rand::random::<u16>() % 8_000;
        if (0..4).all(|o| pylon_runtime::listen::port_is_free(base + o)) {
            return base;
        }
    }
    panic!("no free port block");
}

/// One server for the whole file: `PYLON_FILES_DIR` is process-wide.
fn entity(name: &str, fields: &[&str]) -> ManifestEntity {
    let field = |name: &&str| ManifestField {
        name: name.to_string(),
        field_type: "string".into(),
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
    };
    ManifestEntity {
        name: name.into(),
        fields: fields.iter().map(field).collect(),
        crdt: false,
        ..Default::default()
    }
}

fn server() -> (u16, String) {
    static SERVER: std::sync::OnceLock<(u16, String)> = std::sync::OnceLock::new();
    SERVER
        .get_or_init(|| {
            let dir =
                std::env::temp_dir().join(format!("pylon-file-serving-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            // SAFETY: once per binary, before the server thread starts.
            unsafe {
                std::env::set_var("PYLON_DEV_MODE", "1");
                std::env::set_var("PYLON_FILES_DIR", &dir);
            }
            let manifest = AppManifest {
                manifest_version: MANIFEST_VERSION,
                name: "file-serving".into(),
                version: "0.1.0".into(),
                entities: vec![
                    entity("Org", &["name", "createdBy", "createdAt"]),
                    entity("OrgMember", &["orgId", "userId", "role", "joinedAt"]),
                ],
                ..Default::default()
            };
            let port = free_port();
            let runtime = Arc::new(Runtime::in_memory(manifest).unwrap());
            std::thread::spawn(move || {
                let _ = pylon_runtime::server::start(runtime, port);
            });
            let ready = (0..600).any(|_| {
                if TcpStream::connect(("127.0.0.1", port)).is_ok()
                    && request(port, "GET", "/health", b"", None, "text/plain").status == 200
                {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(50));
                false
            });
            assert!(ready, "server never answered /health");
            let r = request(
                port,
                "POST",
                "/api/auth/session",
                br#"{"user_id":"uploader"}"#,
                None,
                "application/json",
            );
            assert!(r.status == 200 || r.status == 201, "session: {}", r.body);
            let token = serde_json::from_str::<Value>(&r.body).unwrap()["token"]
                .as_str()
                .unwrap()
                .to_string();
            (port, token)
        })
        .clone()
}

fn init(mime: &str, size: usize) -> Reply {
    init_with_visibility(mime, size, "public")
}

fn init_with_visibility(mime: &str, size: usize, visibility: &str) -> Reply {
    let (port, token) = server();
    let body = json!({"filename": "f", "mimeType": mime, "size": size, "visibility": visibility});
    request(
        port,
        "POST",
        "/api/files/init",
        body.to_string().as_bytes(),
        Some(&token),
        "application/json",
    )
}

/// Upload `bytes` declared as `mime` and return the file's download path.
fn upload(mime: &str, bytes: &[u8], visibility: &str) -> String {
    let (port, token) = server();
    let r = init_with_visibility(mime, bytes.len(), visibility);
    assert_eq!(r.status, 200, "init {mime}: {}", r.body);
    let init: Value = serde_json::from_str(&r.body).unwrap();
    let asset = init["assetId"].as_str().unwrap();
    let upload_path = init["uploadUrl"]
        .as_str()
        .unwrap()
        .trim_start_matches(&format!("http://127.0.0.1:{port}"))
        .to_string();
    let r = request(port, "PUT", &upload_path, bytes, Some(&token), mime);
    assert!(r.status < 300, "put: {} {}", r.status, r.body);
    let r = request(
        port,
        "POST",
        "/api/files/confirm",
        json!({"assetId": asset}).to_string().as_bytes(),
        Some(&token),
        "application/json",
    );
    assert_eq!(r.status, 200, "confirm: {}", r.body);
    format!("/api/files/{asset}")
}

/// `GET path` with extra request headers, each given as `Name: value`.
fn get_with(path: &str, token: Option<&str>, headers: &[&str]) -> Reply {
    let (port, _) = server();
    let extra: String = headers.iter().map(|h| format!("\r\n{h}")).collect();
    request(port, "GET", path, b"", token, &format!("text/plain{extra}"))
}

/// Upload `bytes` declared as `mime` and return the download response.
fn upload_and_fetch(mime: &str, bytes: &[u8]) -> Reply {
    let (port, token) = server();
    let r = init(mime, bytes.len());
    assert_eq!(r.status, 200, "init {mime}: {}", r.body);
    let init: Value = serde_json::from_str(&r.body).unwrap();
    let asset = init["assetId"].as_str().unwrap();
    let upload_path = init["uploadUrl"]
        .as_str()
        .unwrap()
        .trim_start_matches(&format!("http://127.0.0.1:{port}"))
        .to_string();
    let r = request(port, "PUT", &upload_path, bytes, Some(&token), mime);
    assert!(r.status < 300, "put: {} {}", r.status, r.body);
    let r = request(
        port,
        "POST",
        "/api/files/confirm",
        json!({"assetId": asset}).to_string().as_bytes(),
        Some(&token),
        "application/json",
    );
    assert_eq!(r.status, 200, "confirm: {}", r.body);
    // Fetched by someone else: the file is public.
    request(
        port,
        "GET",
        &format!("/api/files/{asset}"),
        b"",
        None,
        "text/plain",
    )
}

/// An upload stored for one user is not started or finished for another.
#[test]
fn an_upload_for_another_user_is_refused() {
    let (port, token) = server();
    let send = |path: &str, body: Value| {
        let r = request(
            port,
            "POST",
            path,
            body.to_string().as_bytes(),
            Some(&token),
            "application/json",
        );
        (r.status, r.body)
    };
    let file = |user: Value| json!({"filename": "f", "mimeType": "text/plain", "size": 1, "expected_user": user});
    for user in [json!("someone_else"), Value::Null] {
        let (status, body) = send("/api/files/init", file(user.clone()));
        assert_eq!(status, 409, "{body}");
        assert!(body.contains("SESSION_CHANGED"), "{body}");
        let confirm = json!({"assetId": "none", "expected_user": user});
        let (status, body) = send("/api/files/confirm", confirm);
        assert_eq!(status, 409, "{body}");
    }
    let me = request(port, "GET", "/api/auth/me", b"", Some(&token), "text/plain");
    let me: Value = serde_json::from_str(&me.body).unwrap();
    let (status, body) = send("/api/files/init", file(me["user_id"].clone()));
    assert_eq!(status, 200, "{body}");

    // The PUT carries the user in its URL.
    let init: Value = serde_json::from_str(&body).unwrap();
    let url = init["uploadUrl"].as_str().unwrap();
    let path = &url[url.find("/api/files/").unwrap()..];
    let me = me["user_id"].as_str().unwrap();
    assert!(path.ends_with(&format!("?expected_user={me}")), "{path}");
    let put = |path: &str, token: Option<&str>| {
        let r = request(port, "PUT", path, b"x", token, "text/plain");
        (r.status, r.body)
    };
    for (path, token) in [
        (path.replace(me, "someone_else"), Some(token.as_str())),
        // The signed-in user does not own the file.
        (
            "/api/files/local-put/none?expected_user=a%26b".into(),
            Some(&token),
        ),
        // The user signed out.
        (path.to_string(), None),
    ] {
        let (status, body) = put(&path, token);
        assert_eq!(status, 409, "{path}: {body}");
        assert!(body.contains("SESSION_CHANGED"), "{body}");
    }
    assert_eq!(put(path, Some(&token)).0, 204);
}

/// The user can select another organization between init, PUT and confirm.
#[test]
fn an_upload_for_another_organization_is_refused() {
    let (port, _) = server();
    let send = |path: &str, token: Option<&str>, body: Value| {
        let body = body.to_string();
        let r = request(
            port,
            "POST",
            path,
            body.as_bytes(),
            token,
            "application/json",
        );
        let json: Value = serde_json::from_str(&r.body).unwrap_or(Value::Null);
        (r.status, json)
    };
    let sign_in = |user: &str| {
        let (_, session) = send("/api/auth/session", None, json!({ "user_id": user }));
        session["token"].as_str().unwrap().to_string()
    };
    let token = sign_in("two_orgs");
    let token = Some(token.as_str());
    let put = |path: &str, token: Option<&str>| {
        let r = request(port, "PUT", path, b"x", token, "text/plain");
        let json: Value = serde_json::from_str(&r.body).unwrap_or(Value::Null);
        (r.status, json)
    };
    let refused = |(status, body): (u16, Value)| {
        assert_eq!(status, 409, "{body}");
        assert_eq!(body["error"]["code"], "SESSION_CHANGED", "{body}");
    };
    let init = |expected: Option<Value>| {
        let mut body = json!({"filename": "f", "mimeType": "text/plain", "size": 1});
        if let Some(tenant) = expected {
            body["expected_tenant"] = tenant;
        }
        send("/api/files/init", token, body)
    };
    let started = |(status, body): (u16, Value)| {
        assert_eq!(status, 200, "{body}");
        let url = body["uploadUrl"].as_str().unwrap();
        let path = url[url.find("/api/files/").unwrap()..].to_string();
        (path, body["assetId"].as_str().unwrap().to_string())
    };
    let select = |org: &str| {
        let (status, body) = send("/api/auth/select-org", token, json!({ "orgId": org }));
        assert_eq!(status, 200, "{body}");
    };

    // No organization is active.
    refused(init(Some(json!("org_x"))));
    let (path, _) = started(init(Some(Value::Null)));
    assert!(path.ends_with("?expected_tenant="), "{path}");
    assert_eq!(put(&path, token).0, 204);

    let orgs: Vec<String> = ["A", "B"]
        .iter()
        .map(|name| {
            let (status, org) = send("/api/auth/orgs", token, json!({ "name": name }));
            assert!(status == 200 || status == 201, "{org}");
            org["id"].as_str().unwrap().to_string()
        })
        .collect();
    let (a, b) = (orgs[0].as_str(), orgs[1].as_str());

    select(a);
    refused(init(Some(json!(b))));
    refused(init(Some(Value::Null)));
    let (path, asset) = started(init(Some(json!(a))));
    assert!(path.ends_with(&format!("?expected_tenant={a}")), "{path}");
    let (old_path, old_asset) = started(init(None));
    assert!(!old_path.contains('?'), "{old_path}");
    let confirm = |asset: &str, expected: Option<Value>| {
        let mut body = json!({ "assetId": asset });
        if let Some(tenant) = expected {
            body["expected_tenant"] = tenant;
        }
        send("/api/files/confirm", token, body)
    };

    select(b);
    refused(put(&path, token));
    refused(put(&old_path, token));
    refused(confirm(&asset, Some(json!(a))));
    refused(confirm(&old_asset, None));
    // Another user learns nothing about the file.
    let other = sign_in("not_the_owner");
    assert_eq!(put(&old_path, Some(&other)).0, 404);

    // Back in the first organization, both uploads finish.
    select(a);
    for (path, asset, expected) in [
        (&path, &asset, Some(json!(a))),
        (&old_path, &old_asset, None),
    ] {
        assert_eq!(put(path, token).0, 204);
        let (status, body) = confirm(asset, expected);
        assert_eq!(status, 200, "{body}");
    }
}

fn assert_contained(r: &Reply) {
    assert_eq!(
        r.headers.get("x-content-type-options").map(String::as_str),
        Some("nosniff"),
        "{:?}",
        r.headers
    );
    let csp = r
        .headers
        .get("content-security-policy")
        .cloned()
        .unwrap_or_default();
    assert!(csp.contains("sandbox"), "no sandbox CSP: {:?}", r.headers);
}

const SCRIPT: &[u8] = b"<html><body><script>fetch('/api/auth/session')</script></body></html>";

#[test]
fn an_uploaded_html_file_is_a_download_not_a_page() {
    let r = upload_and_fetch("text/html", SCRIPT);
    assert_eq!(r.status, 200);
    assert_ne!(
        r.headers.get("content-type").map(String::as_str),
        Some("text/html"),
        "served as a page on the app origin: {:?}",
        r.headers
    );
    let disposition = r
        .headers
        .get("content-disposition")
        .cloned()
        .unwrap_or_default();
    assert!(disposition.starts_with("attachment"), "{:?}", r.headers);
    assert_contained(&r);
}

#[test]
fn svg_xml_and_javascript_are_downloads_too() {
    for mime in [
        "image/svg+xml",
        "application/xhtml+xml",
        "text/xml",
        "application/javascript",
        "TEXT/HTML; charset=utf-8",
    ] {
        let r = upload_and_fetch(mime, SCRIPT);
        let disposition = r
            .headers
            .get("content-disposition")
            .cloned()
            .unwrap_or_default();
        assert!(
            disposition.starts_with("attachment"),
            "{mime}: {:?}",
            r.headers
        );
        assert_eq!(
            r.headers.get("content-type").map(String::as_str),
            Some("application/octet-stream"),
            "{mime}"
        );
        assert_contained(&r);
    }
}

#[test]
fn images_audio_video_pdf_and_text_still_display_inline() {
    for mime in [
        "image/png",
        "image/jpeg",
        "video/mp4",
        "audio/mpeg",
        "text/plain",
    ] {
        let r = upload_and_fetch(mime, b"bytes");
        assert_eq!(r.status, 200);
        assert_eq!(
            r.headers.get("content-type").map(String::as_str),
            Some(mime),
            "{mime}"
        );
        assert!(
            !r.headers.contains_key("content-disposition"),
            "{mime}: {:?}",
            r.headers
        );
        assert_contained(&r);
    }
    // PDF keeps working in the browser's viewer, so no sandbox, but nosniff.
    let r = upload_and_fetch("application/pdf", b"%PDF-1.4");
    assert_eq!(
        r.headers.get("content-type").map(String::as_str),
        Some("application/pdf")
    );
    assert_eq!(
        r.headers.get("x-content-type-options").map(String::as_str),
        Some("nosniff")
    );
}

/// The declared type became a response header as is, so a line break in it
/// added headers of the uploader's choosing (Set-Cookie) to every download.
#[test]
fn a_declared_type_that_is_not_a_media_type_is_refused() {
    for mime in [
        "text/plain\r\nSet-Cookie: pwned=1",
        "text/plain\nX-Injected: 1",
        "image/pngé",
        "not a type",
        "",
    ] {
        let r = init(mime, 5);
        assert_eq!(r.status, 400, "{mime:?}: {}", r.body);
        assert!(r.body.contains("INVALID_MIME_TYPE"), "{mime:?}: {}", r.body);
    }
}

#[test]
fn a_public_file_is_cacheable_and_revalidates_with_its_entity_tag() {
    let path = upload("image/webp", b"RIFF....WEBP", "public");
    let first = get_with(&path, None, &[]);
    assert_eq!(first.status, 200);
    assert_eq!(
        first.headers.get("cache-control").map(String::as_str),
        Some("public, max-age=3600")
    );
    let etag = first.headers.get("etag").expect("etag").clone();
    assert!(etag.starts_with('"') && etag.ends_with('"'), "{etag}");

    let again = get_with(&path, None, &[&format!("If-None-Match: {etag}")]);
    assert_eq!(again.status, 304);
    assert!(again.body.is_empty());
    assert_eq!(again.headers.get("etag"), Some(&etag));
    assert_eq!(
        again.headers.get("cache-control").map(String::as_str),
        Some("public, max-age=3600")
    );
    // A shared cache revalidates with the weak form after it compresses.
    let weak = get_with(
        &path,
        None,
        &[&format!("If-None-Match: \"other\", W/{etag}")],
    );
    assert_eq!(weak.status, 304);

    let stale = get_with(&path, None, &["If-None-Match: \"other\""]);
    assert_eq!(stale.status, 200);
    assert_eq!(stale.body, "RIFF....WEBP");
}

#[test]
fn an_entity_tag_does_not_open_a_private_file() {
    let (_, token) = server();
    let path = upload("image/webp", b"private bytes", "private");
    let owner = get_with(&path, Some(&token), &[]);
    assert_eq!(owner.status, 200);
    assert_eq!(
        owner.headers.get("cache-control").map(String::as_str),
        Some("private, max-age=0, must-revalidate")
    );
    let etag = owner.headers.get("etag").expect("etag").clone();

    let stranger = get_with(&path, None, &[&format!("If-None-Match: {etag}")]);
    assert_eq!(stranger.status, 401);
    let wildcard = get_with(&path, None, &["If-None-Match: *"]);
    assert_eq!(wildcard.status, 401);

    let owner_again = get_with(&path, Some(&token), &[&format!("If-None-Match: {etag}")]);
    assert_eq!(owner_again.status, 304);
    assert_eq!(
        owner_again.headers.get("cache-control").map(String::as_str),
        Some("private, max-age=0, must-revalidate")
    );
}

#[test]
fn a_range_request_for_another_version_gets_the_whole_file() {
    let path = upload("image/webp", b"0123456789", "public");
    let etag = get_with(&path, None, &[])
        .headers
        .get("etag")
        .expect("etag")
        .clone();

    let current = get_with(
        &path,
        None,
        &["Range: bytes=2-4", &format!("If-Range: {etag}")],
    );
    assert_eq!(current.status, 206);
    assert_eq!(current.body, "234");
    assert_eq!(current.headers.get("etag"), Some(&etag));

    let replaced = get_with(&path, None, &["Range: bytes=2-4", "If-Range: \"other\""]);
    assert_eq!(replaced.status, 200);
    assert_eq!(replaced.body, "0123456789");

    let dated = get_with(
        &path,
        None,
        &[
            "Range: bytes=2-4",
            "If-Range: Tue, 17 Nov 2026 17:00:00 GMT",
        ],
    );
    assert_eq!(dated.status, 200);
}

#[test]
fn a_range_in_the_middle_of_a_large_file_returns_those_bytes() {
    let bytes: Vec<u8> = (0..1_000_000u32).map(|i| b'a' + (i % 26) as u8).collect();
    let path = upload("text/plain", &bytes, "public");

    // The server sends a known-length file with Content-Length.
    let whole = get_with(&path, None, &[]);
    assert_eq!(whole.status, 200);
    assert_eq!(
        whole.headers.get("content-length").map(String::as_str),
        Some("1000000")
    );
    assert_eq!(whole.body.as_bytes(), &bytes[..]);

    let part = get_with(&path, None, &["Range: bytes=700000-700009"]);
    assert_eq!(part.status, 206);
    assert_eq!(part.body.as_bytes(), &bytes[700_000..700_010]);
    assert_eq!(
        part.headers.get("content-range").map(String::as_str),
        Some("bytes 700000-700009/1000000")
    );

    let tail = get_with(&path, None, &["Range: bytes=-5"]);
    assert_eq!(tail.status, 206);
    assert_eq!(tail.body.as_bytes(), &bytes[999_995..]);
}

#[test]
fn a_confirmed_file_cannot_be_replaced() {
    let (port, token) = server();
    let r = init("text/plain", 3);
    assert_eq!(r.status, 200, "{}", r.body);
    let init: Value = serde_json::from_str(&r.body).unwrap();
    let asset = init["assetId"].as_str().unwrap();
    let put = |bytes: &[u8]| {
        request(
            port,
            "PUT",
            &format!("/api/files/local-put/{asset}"),
            bytes,
            Some(&token),
            "text/plain",
        )
    };
    assert_eq!(put(b"one").status, 204);
    assert_eq!(put(b"two").status, 204);
    let confirm = || {
        request(
            port,
            "POST",
            "/api/files/confirm",
            json!({"assetId": asset}).to_string().as_bytes(),
            Some(&token),
            "application/json",
        )
        .status
    };
    assert_eq!(confirm(), 200);
    assert_eq!(confirm(), 200);
    let r = put(b"bad");
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(r.body.contains("ALREADY_STORED"));
    let r = get_with(&format!("/api/files/{asset}"), Some(&token), &[]);
    assert_eq!(r.body, "two");
}
