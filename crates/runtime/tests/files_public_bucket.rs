//! A public S3 bucket: anyone reads, and only the uploader or an unscoped
//! admin deletes. Runs the real upload flow against an in-process bucket.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use pylon_kernel::*;
use pylon_runtime::Runtime;
use serde_json::{json, Value};

type Objects = Arc<Mutex<HashMap<String, Vec<u8>>>>;

/// Path-style S3 that stores what it is sent. Signatures are not checked.
fn bucket() -> (u16, Objects) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let objects: Objects = Arc::default();
    let served = Arc::clone(&objects);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = serve_object(stream, &served);
        }
    });
    (port, objects)
}

fn serve_object(stream: TcpStream, objects: &Objects) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default();
    let key = path.split('?').next().unwrap().replacen("/bucket/", "", 1);
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        if header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let mut objects = objects.lock().unwrap();
    let (status, body) = match method.as_str() {
        "PUT" => {
            objects.insert(key, body);
            ("200 OK", Vec::new())
        }
        "DELETE" => {
            objects.remove(&key);
            ("204 No Content", Vec::new())
        }
        _ => match objects.get(&key) {
            Some(bytes) => ("200 OK", bytes.clone()),
            None => ("404 Not Found", Vec::new()),
        },
    };
    let mut stream = reader.into_inner();
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    if method != "HEAD" {
        stream.write_all(&body)?;
    }
    Ok(())
}

fn http(port: u16, method: &str, path: &str, token: &str, body: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).unwrap();
    let status = out.split(' ').nth(1).unwrap().parse().unwrap();
    let body = out.split_once("\r\n\r\n").unwrap().1;
    (status, serde_json::from_str(body).unwrap_or_default())
}

const ADMIN: &str = "files-public-bucket-admin-token";

struct Fixture {
    port: u16,
    objects: Objects,
}

fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let (s3, objects) = bucket();
        // SAFETY: once per binary, before the server thread starts.
        unsafe {
            for (name, value) in [
                ("PYLON_DEV_MODE", "1"),
                ("PYLON_ADMIN_TOKEN", ADMIN),
                ("PYLON_FILES_PROVIDER", "s3"),
                ("PYLON_S3_BUCKET", "bucket"),
                ("PYLON_S3_ACCESS_KEY", "key"),
                ("PYLON_S3_SECRET_KEY", "secret"),
                ("PYLON_S3_PUBLIC_URL", "https://cdn.example.com"),
            ] {
                std::env::set_var(name, value);
            }
            std::env::set_var("PYLON_S3_ENDPOINT", format!("http://127.0.0.1:{s3}"));
        }
        let port = (24_000..25_000)
            .step_by(4)
            .find(|base| (0..4).all(|off| pylon_runtime::listen::port_is_free(base + off)))
            .expect("no free 4-port block");
        let manifest = AppManifest {
            manifest_version: MANIFEST_VERSION,
            name: "public-bucket".into(),
            version: "0.1.0".into(),
            ..Default::default()
        };
        let runtime = Arc::new(Runtime::in_memory(manifest).unwrap());
        std::thread::spawn(move || {
            let _ = pylon_runtime::server::start(runtime, port);
        });
        let ready = (0..600).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            TcpStream::connect(("127.0.0.1", port)).is_ok()
        });
        assert!(ready, "the server never opened its port");
        Fixture { port, objects }
    })
}

impl Fixture {
    fn sign_in(&self, user: &str) -> String {
        let body = json!({ "user_id": user }).to_string();
        let (status, session) = http(self.port, "POST", "/api/auth/session", "", &body);
        assert_eq!(status, 201, "{session}");
        session["token"].as_str().unwrap().into()
    }

    /// Start an upload and put the bytes in the bucket.
    fn put(&self, token: &str) -> String {
        let body = json!({"filename": "photo.png", "mimeType": "image/png", "size": 4});
        let (status, init) = http(
            self.port,
            "POST",
            "/api/files/init",
            token,
            &body.to_string(),
        );
        assert_eq!(status, 200, "{init}");
        let id = init["assetId"].as_str().unwrap().to_string();
        self.objects
            .lock()
            .unwrap()
            .insert(id.clone(), b"data".to_vec());
        id
    }

    fn confirm(&self, token: &str, id: &str) -> u16 {
        let body = json!({ "assetId": id }).to_string();
        http(self.port, "POST", "/api/files/confirm", token, &body).0
    }

    fn delete(&self, token: &str, id: &str) -> u16 {
        http(self.port, "DELETE", &format!("/api/files/{id}"), token, "").0
    }

    fn has(&self, key: &str) -> bool {
        self.objects.lock().unwrap().contains_key(key)
    }
}

#[test]
fn only_the_uploader_confirms_and_deletes() {
    let f = fixture();
    let (owner, other) = (f.sign_in("user_owner"), f.sign_in("user_other"));
    let id = f.put(&owner);
    assert_eq!(f.confirm(&other, &id), 404);
    assert_eq!(f.confirm(&owner, &id), 200);
    assert_eq!(f.delete(&other, &id), 404);
    assert!(f.has(&id));
    assert_eq!(f.delete(&owner, &id), 204);
    assert!(!f.has(&id) && !f.has(&format!("{id}.owner")));
}

#[test]
fn the_owner_record_in_the_bucket_does_not_name_the_user() {
    let f = fixture();
    let id = f.put(&f.sign_in("user_private_name"));
    let record = f.objects.lock().unwrap()[&format!("{id}.owner")].clone();
    let record = String::from_utf8(record).unwrap();
    assert!(!record.contains("user_private_name"), "{record}");
}

/// Files that Pylon did not create, or created without an owner.
#[test]
fn an_object_without_an_owner_is_the_admins_to_delete() {
    let f = fixture();
    let key = "site-logo.png";
    f.objects
        .lock()
        .unwrap()
        .insert(key.into(), b"data".to_vec());
    let user = f.sign_in("user_nosy");
    assert_eq!(f.confirm(&user, key), 404);
    assert_eq!(f.delete(&user, key), 404);
    assert!(f.has(key));
    assert_eq!(f.delete(ADMIN, key), 204);
    assert!(!f.has(key));
}
