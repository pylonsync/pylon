//! A delta pull with more changed rows than `PYLON_QUERY_MAX_LIMIT` allows in
//! one query sends each of them as a row, not as a delete. In its own binary:
//! the limit is read once per process.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_kernel::{AppManifest, ManifestEntity, ManifestField, ManifestPolicy};
use pylon_runtime::Runtime;
use serde_json::Value;

fn manifest() -> AppManifest {
    AppManifest {
        manifest_version: 1,
        name: "low-query-limit".into(),
        version: "0.1.0".into(),
        entities: vec![ManifestEntity {
            name: "Note".into(),
            fields: vec![ManifestField {
                name: "title".into(),
                field_type: "string".into(),
                ..Default::default()
            }],
            ..Default::default()
        }],
        policies: vec![ManifestPolicy {
            name: "note_public".into(),
            entity: Some("Note".into()),
            allow: "true".into(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn http(
    port: u16,
    method: &str,
    path: &str,
    auth: Option<&str>,
    body: Option<&str>,
) -> (u16, String) {
    let body_str = body.unwrap_or("");
    let mut hdrs = format!(
        "Host: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body_str.len()
    );
    if let Some(t) = auth {
        hdrs.push_str(&format!("Authorization: Bearer {t}\r\n"));
    }
    let req = format!("{method} {path} HTTP/1.1\r\n{hdrs}\r\n{body_str}");
    let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(5))).ok();
    s.write_all(req.as_bytes()).unwrap();
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf).to_string();
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let (headers, raw_body) = match text.find("\r\n\r\n") {
        Some(i) => (text[..i].to_string(), text[i + 4..].to_string()),
        None => (String::new(), String::new()),
    };
    // De-chunk when the server used chunked transfer encoding — large
    // bodies (1000-row snapshot pages) arrive framed, and parsing the
    // raw text as JSON sees chunk-size lines interleaved with content.
    let body = if headers
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        let mut out = String::new();
        let mut rest = raw_body.as_str();
        loop {
            let Some(nl) = rest.find("\r\n") else { break };
            let size = usize::from_str_radix(rest[..nl].trim(), 16).unwrap_or(0);
            if size == 0 {
                break;
            }
            let start = nl + 2;
            let end = (start + size).min(rest.len());
            out.push_str(&rest[start..end]);
            rest = rest.get(end + 2..).unwrap_or("");
        }
        out
    } else {
        raw_body
    };
    (status, body)
}

#[test]
fn a_delta_pull_reads_every_changed_row_under_a_low_query_limit() {
    // SAFETY: set before the server thread starts; this binary has one test.
    unsafe {
        std::env::set_var("PYLON_DEV_MODE", "1");
        std::env::set_var("PYLON_QUERY_MAX_LIMIT", "5");
    }
    let rt = Arc::new(Runtime::in_memory(manifest()).unwrap());
    let port = (24_000..25_000)
        .step_by(4)
        .find(|base| (0..4).all(|off| pylon_runtime::listen::port_is_free(base + off)))
        .unwrap();
    std::thread::spawn(move || pylon_runtime::server::start(rt, port));
    let deadline = Instant::now() + Duration::from_secs(15);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < deadline, "the server never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    let (_, body) = http(port, "POST", "/api/auth/guest", None, None);
    let guest: Value = serde_json::from_str(&body).unwrap();
    let token = guest["token"].as_str().unwrap();
    let insert = |title: &str| {
        let body = serde_json::json!({ "title": title }).to_string();
        let (status, answer) = http(port, "POST", "/api/entities/Note", Some(token), Some(&body));
        assert_eq!(status, 201, "{answer}");
    };
    let pull = |since: u64| -> Value {
        let path = format!("/api/sync/pull?since={since}");
        let (status, body) = http(port, "GET", &path, Some(token), None);
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    };
    insert("first");
    let since = pull(0)["cursor"]["last_seq"].as_u64().unwrap();
    for n in 0..13 {
        insert(&format!("note {n}"));
    }
    let page = pull(since);
    let changes = page["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 13, "{page}");
    assert!(changes.iter().all(|c| c["kind"] == "insert"), "{page}");
}
