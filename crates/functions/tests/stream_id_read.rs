//! `ctx.stream.id` reads through the real Bun runtime
//! (`packages/functions`). The host keeps the resumable stream of a call
//! that never wrote to it only when the handler read the id, so the
//! runtime must report the first read, and only a read.
//!
//! Skipped (with a message) when `bun` is not on PATH.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pylon_functions::protocol::{AuthInfo, FnType};
use pylon_functions::runner::{FnRunner, StreamEvent};
use pylon_http::{DataError, DataStore};

fn bun_available() -> bool {
    std::process::Command::new("bun")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn runtime_ts() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/functions/src/runtime.ts")
        .canonicalize()
        .expect("packages/functions/src/runtime.ts");
    // `canonicalize` returns a `\\?\` verbatim path on Windows, which bun
    // cannot resolve as a module path.
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) => PathBuf::from(rest),
        None => p,
    }
}

const FUNCTIONS: &[(&str, &str)] = &[
    (
        "reader",
        r#"
export default {
  type: "action",
  handler: async (ctx) => {
    const first = ctx.stream.id;
    const second = ctx.stream.id;
    return { same: first === second, id: first ?? null };
  },
};
"#,
    ),
    (
        "ignorer",
        r#"
export default {
  type: "action",
  handler: async (ctx) => {
    ctx.stream.write("x");
    return { ok: true };
  },
};
"#,
    ),
];

fn start_runner() -> FnRunner {
    let dir = std::env::temp_dir().join(format!(
        "pylon-stream-id-read-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("functions")).unwrap();
    for (name, src) in FUNCTIONS {
        std::fs::write(dir.join("functions").join(format!("{name}.ts")), src).unwrap();
    }
    let runner = FnRunner::new(16);
    let runtime = runtime_ts();
    runner
        .start(
            "bun",
            &[
                "--cwd",
                dir.to_str().unwrap(),
                runtime.to_str().unwrap(),
                "functions",
            ],
        )
        .expect("bun runtime starts");
    runner
}

fn auth() -> AuthInfo {
    AuthInfo {
        user_id: Some("u1".into()),
        is_admin: false,
        tenant_id: None,
        roles: vec![],
        is_guest: false,
    }
}

/// What `on_stream` saw: "id" for each id read, the data for each chunk.
fn call(
    runner: &FnRunner,
    name: &str,
    stream_id: Option<&str>,
) -> (serde_json::Value, Vec<String>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let (value, _) = runner
        .call(
            &NullStore,
            name,
            FnType::Action,
            serde_json::json!({}),
            auth(),
            Some(Box::new(move |event: StreamEvent<'_>| {
                sink.lock().unwrap().push(match event {
                    StreamEvent::IdRead => "id".to_string(),
                    StreamEvent::Chunk(chunk) => chunk.data.to_string(),
                });
            })),
            None,
            stream_id.map(str::to_string),
        )
        .expect("call succeeds");
    let seen = seen.lock().unwrap().clone();
    (value, seen)
}

#[test]
fn the_first_read_of_the_stream_id_is_reported_once() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let runner = start_runner();

    let (value, seen) = call(&runner, "reader", Some("st_1"));
    assert_eq!(value["same"], true);
    assert_eq!(value["id"], "st_1");
    assert_eq!(seen, ["id"], "one report for two reads");

    // A handler that writes but never reads the id reports no read.
    let (_, seen) = call(&runner, "ignorer", Some("st_2"));
    assert_eq!(seen, ["x"]);

    // Without a stream id (a plain JSON call), reading it reports nothing.
    let (value, seen) = call(&runner, "reader", None);
    assert_eq!(value["id"], serde_json::Value::Null);
    assert!(seen.is_empty(), "{seen:?}");
}

/// A runtime from before read reports: its ready handshake has no
/// `reports_stream_id_read`, and it never sends `stream_id_read`, also when
/// the handler stores the id.
const OLD_RUNTIME: &str = r#"
const readline = require("readline");
const out = (m) => process.stdout.write(JSON.stringify(m) + "\n");
out({ type: "ready", functions: [] });
readline.createInterface({ input: process.stdin }).on("line", (line) => {
  const m = JSON.parse(line);
  if (m.type === "call") {
    out({ type: "return", call_id: m.call_id, value: { id: m.stream_id ?? null } });
  }
});
"#;

#[test]
fn a_runtime_that_does_not_report_reads_has_every_stream_id_counted_as_read() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = std::env::temp_dir().join(format!(
        "pylon-stream-id-old-runtime-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("old-runtime.js");
    std::fs::write(&script, OLD_RUNTIME).unwrap();
    let runner = FnRunner::new(16);
    runner
        .start("bun", &[script.to_str().unwrap()])
        .expect("old runtime starts");

    // The host cannot know whether the handler stored the id, so the id
    // counts as read and the stream is kept.
    let (value, seen) = call(&runner, "anything", Some("st_old"));
    assert_eq!(value["id"], "st_old");
    assert_eq!(seen, ["id"]);
    // Without a stream id there is nothing to keep.
    let (_, seen) = call(&runner, "anything", None);
    assert!(seen.is_empty(), "{seen:?}");
    runner.kill();
}

/// A runtime that reports reads but does not say so in its handshake (the
/// release between read reports and the handshake field).
const UNANNOUNCED_REPORTS_RUNTIME: &str = r#"
const readline = require("readline");
const out = (m) => process.stdout.write(JSON.stringify(m) + "\n");
out({ type: "ready", functions: [] });
readline.createInterface({ input: process.stdin }).on("line", (line) => {
  const m = JSON.parse(line);
  if (m.type === "call") {
    if (m.stream_id) {
      out({ type: "stream_id_read", call_id: m.call_id });
      out({ type: "stream_id_read", call_id: m.call_id });
    }
    out({ type: "return", call_id: m.call_id, value: { id: m.stream_id ?? null } });
  }
});
"#;

#[test]
fn a_read_is_reported_once_when_the_runtime_reports_reads_unannounced() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = std::env::temp_dir().join(format!(
        "pylon-stream-id-unannounced-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("unannounced-runtime.js");
    std::fs::write(&script, UNANNOUNCED_REPORTS_RUNTIME).unwrap();
    let runner = FnRunner::new(16);
    runner
        .start("bun", &[script.to_str().unwrap()])
        .expect("runtime starts");
    let (_, seen) = call(&runner, "anything", Some("st_1"));
    assert_eq!(seen, ["id"], "one report per call");
    runner.kill();
}

struct NullStore;

impl DataStore for NullStore {
    fn manifest(&self) -> &pylon_kernel::AppManifest {
        static M: std::sync::OnceLock<pylon_kernel::AppManifest> = std::sync::OnceLock::new();
        M.get_or_init(pylon_kernel::AppManifest::default)
    }
    fn insert(&self, _: &str, _: &serde_json::Value) -> Result<String, DataError> {
        unreachable!()
    }
    fn get_by_id(&self, _: &str, _: &str) -> Result<Option<serde_json::Value>, DataError> {
        Ok(None)
    }
    fn list(&self, _: &str) -> Result<Vec<serde_json::Value>, DataError> {
        Ok(vec![])
    }
    fn list_after(
        &self,
        _: &str,
        _: Option<&str>,
        _: usize,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        Ok(vec![])
    }
    fn update(&self, _: &str, _: &str, _: &serde_json::Value) -> Result<bool, DataError> {
        unreachable!()
    }
    fn delete(&self, _: &str, _: &str) -> Result<bool, DataError> {
        unreachable!()
    }
    fn lookup(&self, _: &str, _: &str, _: &str) -> Result<Option<serde_json::Value>, DataError> {
        Ok(None)
    }
    fn link(&self, _: &str, _: &str, _: &str, _: &str) -> Result<bool, DataError> {
        unreachable!()
    }
    fn unlink(&self, _: &str, _: &str, _: &str) -> Result<bool, DataError> {
        unreachable!()
    }
    fn query_filtered(
        &self,
        _: &str,
        _: &serde_json::Value,
    ) -> Result<Vec<serde_json::Value>, DataError> {
        Ok(vec![])
    }
    fn query_graph(&self, _: &serde_json::Value) -> Result<serde_json::Value, DataError> {
        Ok(serde_json::json!({}))
    }
    fn transact(
        &self,
        _: &[serde_json::Value],
    ) -> Result<(bool, Vec<serde_json::Value>), DataError> {
        unreachable!()
    }
}
