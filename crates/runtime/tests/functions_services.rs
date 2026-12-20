//! `ctx.services` through a real function, under `pylon dev` rules: one
//! local process per key, the host adds the instance's token, the response
//! streams, the services token stays out of function code, and deleting a
//! row deletes its instance.

// The local instances are started with bash.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_kernel::*;
use pylon_runtime::Runtime;

fn bun_available() -> bool {
    std::process::Command::new("bun")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn repo_root() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) => PathBuf::from(rest),
        None => p,
    }
}

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "pylon-fn-services-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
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

fn request(port: u16, method: &str, path: &str, token: Option<&str>, body: &str) -> (u16, String) {
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(90)))
        .unwrap();
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).ok();
    let status = raw
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = raw
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (status, body)
}

fn json(body: &str) -> serde_json::Value {
    serde_json::from_str(body).unwrap_or(serde_json::Value::Null)
}

const SERVER: &str = r#"
import json, os, socketserver, sys, time
from http.server import BaseHTTPRequestHandler, HTTPServer
class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def reply(self, code, text, ctype="application/json"):
        data = text.encode()
        self.send_response(code); self.send_header("content-type", ctype)
        self.send_header("content-length", str(len(data))); self.end_headers(); self.wfile.write(data)
    def allowed(self):
        return self.headers.get("authorization") == "Bearer " + os.environ["PYLON_SERVICE_TOKEN"]
    def do_GET(self):
        if self.path == "/health": return self.reply(200, "ok", "text/plain")
        if not self.allowed(): return self.reply(401, "{}")
        if self.path == "/stream":
            self.send_response(200); self.send_header("content-type", "text/plain")
            self.send_header("transfer-encoding", "chunked"); self.end_headers()
            for part in ["one,", "two,", "three"]:
                self.wfile.write(("%x\r\n%s\r\n" % (len(part), part)).encode()); self.wfile.flush(); time.sleep(0.3)
            self.wfile.write(b"0\r\n\r\n"); return
        self.reply(404, "{}")
    def do_POST(self):
        if not self.allowed(): return self.reply(401, "{}")
        body = self.rfile.read(int(self.headers.get("content-length", "0"))).decode()
        seen = os.path.join(os.environ["PYLON_SERVICE_DATA_DIR"], "seen")
        before = open(seen).read() if os.path.exists(seen) else ""
        open(seen, "w").write(before + body + ";")
        self.reply(200, json.dumps({"key": os.environ["PYLON_SERVICE_KEY"], "body": body, "seen": before + body + ";",
            "mark": self.headers.get("x-mark"), "level": os.environ.get("LEVEL")}))
class S(HTTPServer):
    # HTTPServer looks up the host's name when it binds, which takes many seconds on some machines.
    def server_bind(self):
        socketserver.TCPServer.server_bind(self); self.server_name = "localhost"; self.server_port = self.server_address[1]
S(("127.0.0.1", int(os.environ["PORT"])), H).serve_forever()
"#;

fn app_dir() -> PathBuf {
    let app = tmp_dir("app");
    let fns = app.join("functions");
    let service = app.join("services/editor");
    std::fs::create_dir_all(&fns).unwrap();
    std::fs::create_dir_all(&service).unwrap();
    std::fs::write(service.join("server.py"), SERVER).unwrap();
    let define = repo_root()
        .join("packages/functions/src/define.ts")
        .to_string_lossy()
        .replace('\\', "/");
    let files = [
        (
            "sendToEditor",
            r#"export default action({
  auth: "public",
  handler: async (ctx, args) => {
    const editor = await ctx.services.instance("editor", args.key);
    const res = await editor.fetch("/echo", {
      method: "POST",
      headers: { "x-mark": "from-the-app", authorization: "Bearer from-the-app" },
      body: args.text,
    });
    return { status: res.status, type: res.headers.get("content-type"), ...(await res.json()) };
  },
});"#,
        ),
        (
            "streamFromEditor",
            r#"export default action({
  auth: "public",
  handler: async (ctx, args) => {
    const editor = await ctx.services.instance("editor", args.key);
    const res = await editor.fetch("/stream");
    const parts = [];
    const times = [];
    const decoder = new TextDecoder();
    for await (const chunk of res.body) {
      parts.push(decoder.decode(chunk));
      times.push(Date.now());
    }
    return { status: res.status, parts, spread: times[times.length - 1] - times[0] };
  },
});"#,
        ),
        (
            "probe",
            r#"export default action({
  auth: "public",
  handler: async (ctx) => {
    const code = async (run) => {
      try { await run(); return "ok"; } catch (e) { return e.code ?? String(e); }
    };
    return {
      ctxEnv: ctx.env.PYLON_SERVICES_TOKEN ?? null,
      processEnv: process.env.PYLON_SERVICES_TOKEN ?? null,
      handleKeys: Object.keys(await ctx.services.instance("editor", "probe")).sort(),
      badKey: await code(() => ctx.services.instance("editor", "a/b")),
      unknown: await code(() => ctx.services.instance("nope", "a")),
      badPath: await code(async () => (await ctx.services.instance("editor", "probe")).fetch("https://example.com/")),
      limit: await code(async () => {
        await ctx.services.instance("editor", "second");
        await ctx.services.instance("editor", "third");
        await ctx.services.instance("editor", "fourth");
      }),
    };
  },
});"#,
        ),
        (
            "destroyEditor",
            r#"export default action({
  auth: "public",
  handler: async (ctx, args) => ({
    first: await ctx.services.destroy("editor", args.key),
    second: await ctx.services.destroy("editor", args.key),
  }),
});"#,
        ),
        (
            "fromMutation",
            r#"export default mutation({
  auth: "public",
  handler: async (ctx) => {
    try { await ctx.services.instance("editor", "a"); return { code: "ok" }; }
    catch (e) { return { code: e.code ?? String(e) }; }
  },
});"#,
        ),
    ];
    for (name, body) in files {
        std::fs::write(
            fns.join(format!("{name}.ts")),
            format!("import {{ action, mutation }} from \"{define}\";\n{body}\n"),
        )
        .unwrap();
    }
    app
}

fn manifest() -> AppManifest {
    AppManifest {
        manifest_version: MANIFEST_VERSION,
        name: "fn-services".into(),
        version: "0.1.0".into(),
        entities: vec![ManifestEntity {
            name: "Film".into(),
            fields: vec![ManifestField {
                name: "title".into(),
                field_type: "string".into(),
                optional: false,
                ..Default::default()
            }],
            ..Default::default()
        }],
        services: serde_json::from_value(serde_json::json!([{
            "name": "editor", "dir": "services/editor", "start": "exec python3 server.py",
            "healthPath": "/health", "per": "Film", "maxInstances": 4, "vars": { "LEVEL": "info" }
        }]))
        .unwrap(),
        ..Default::default()
    }
}

fn call(port: u16, name: &str, args: serde_json::Value) -> serde_json::Value {
    let (status, body) = request(
        port,
        "POST",
        &format!("/api/fn/{name}"),
        None,
        &args.to_string(),
    );
    assert_eq!(status, 200, "{name}: {body}");
    json(&body)
}

#[test]
fn an_action_uses_one_instance_per_row() {
    let python = std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok();
    if !bun_available() || !python {
        eprintln!("skipped: bun and python3 must be on PATH");
        return;
    }
    let app = app_dir();
    // SAFETY: set before the server thread starts; this binary has one test.
    unsafe {
        std::env::set_current_dir(&app).unwrap();
        std::env::set_var("PYLON_DEV_MODE", "1");
        std::env::set_var("PYLON_FUNCTIONS_DIR", app.join("functions"));
        std::env::set_var(
            "PYLON_FUNCTIONS_RUNTIME",
            repo_root().join("packages/functions/src/runtime.ts"),
        );
        std::env::set_var("PYLON_FN_POOL_SIZE", "1");
        std::env::set_var("PYLON_JOBS_IN_MEMORY", "1");
        // A host on Cloud has this. Function code must never see it. With
        // no PYLON_CLOUD_URL the instances are local processes.
        std::env::remove_var("PYLON_CLOUD_URL");
        std::env::set_var("PYLON_SERVICES_TOKEN", "the-project-services-token");
    }
    let rt = Arc::new(Runtime::in_memory(manifest()).unwrap());
    let port = free_port();
    let server_rt = Arc::clone(&rt);
    std::thread::spawn(move || {
        let _ = pylon_runtime::server::start(server_rt, port);
    });
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        if TcpStream::connect(("127.0.0.1", port)).is_ok()
            && request(port, "GET", "/health", None, "").0 == 200
        {
            break;
        }
        assert!(Instant::now() < deadline, "server never came up");
        std::thread::sleep(Duration::from_millis(100));
    }

    let film = rt
        .insert("Film", &serde_json::json!({ "title": "Dune" }))
        .unwrap();
    let other = rt
        .insert("Film", &serde_json::json!({ "title": "Heat" }))
        .unwrap();

    // The functions pool may still be loading: retry the first call.
    let first = loop {
        let args = serde_json::json!({ "key": film, "text": "cut 1" }).to_string();
        let (status, body) = request(port, "POST", "/api/fn/sendToEditor", None, &args);
        if status == 200 {
            break json(&body);
        }
        assert!(
            Instant::now() < deadline,
            "sendToEditor never succeeded: {status} {body}"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    // The instance got the host's token (it answers 401 without it), not
    // the Authorization header the function set.
    assert_eq!(first["status"], 200, "{first}");
    assert_eq!(first["key"], film.as_str(), "{first}");
    assert_eq!(first["body"], "cut 1");
    assert_eq!(first["mark"], "from-the-app");
    assert_eq!(first["level"], "info");
    assert_eq!(first["type"], "application/json");

    // The same row again is the same instance, with its files; another row
    // has its own.
    let again = call(
        port,
        "sendToEditor",
        serde_json::json!({ "key": film, "text": "cut 2" }),
    );
    assert_eq!(again["seen"], "cut 1;cut 2;", "{again}");
    let apart = call(
        port,
        "sendToEditor",
        serde_json::json!({ "key": other, "text": "x" }),
    );
    assert_eq!(apart["seen"], "x;", "{apart}");
    assert_eq!(apart["key"], other.as_str());
    let data = app.join(".pylon/services/editor");
    assert!(data.join(&film).join("seen").is_file());

    // The response body arrives in pieces while the instance still writes.
    let stream = call(port, "streamFromEditor", serde_json::json!({ "key": film }));
    assert_eq!(stream["status"], 200, "{stream}");
    assert_eq!(
        stream["parts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap())
            .collect::<String>(),
        "one,two,three"
    );
    assert!(
        stream["parts"].as_array().unwrap().len() >= 2,
        "not buffered: {stream}"
    );
    assert!(
        stream["spread"].as_i64().unwrap() >= 250,
        "not buffered: {stream}"
    );

    // Deleting a row deletes its instance and its files.
    assert!(rt.delete("Film", &film).unwrap());
    let gone = Instant::now() + Duration::from_secs(60);
    while data.join(&film).exists() {
        assert!(
            Instant::now() < gone,
            "the instance of the deleted row is still there"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(
        data.join(&other).is_dir(),
        "the other row keeps its instance"
    );

    // Explicit destroy, safe to call twice.
    let destroyed = call(port, "destroyEditor", serde_json::json!({ "key": other }));
    assert_eq!(
        destroyed,
        serde_json::json!({ "first": true, "second": false })
    );
    assert!(!data.join(&other).exists());

    // What function code can see and do.
    let probe = call(port, "probe", serde_json::json!({}));
    assert_eq!(probe["ctxEnv"], serde_json::Value::Null, "{probe}");
    assert_eq!(probe["processEnv"], serde_json::Value::Null, "{probe}");
    assert_eq!(
        probe["handleKeys"],
        serde_json::json!(["fetch", "key", "name", "store"]),
        "no URL or token on the handle: two methods and two names"
    );
    assert_eq!(probe["badKey"], "INVALID_KEY", "{probe}");
    assert_eq!(probe["unknown"], "SERVICE_NOT_FOUND", "{probe}");
    assert_eq!(probe["badPath"], "INVALID_ARGS", "{probe}");
    // probe, second, third and fourth make 4; maxInstances is 4, so a fifth is refused.
    assert_eq!(probe["limit"], "ok", "{probe}");
    let args = serde_json::json!({ "key": "fifth", "text": "x" }).to_string();
    let (status, over) = request(port, "POST", "/api/fn/sendToEditor", None, &args);
    assert_eq!(status, 400, "{over}");
    assert_eq!(
        json(&over)["error"]["code"],
        "SERVICE_INSTANCE_LIMIT",
        "{over}"
    );
    assert!(over.contains("maxInstances is 4"), "{over}");

    let from_mutation = call(port, "fromMutation", serde_json::json!({}));
    assert_eq!(
        from_mutation["code"], "SERVICES_ACTIONS_ONLY",
        "{from_mutation}"
    );
}
