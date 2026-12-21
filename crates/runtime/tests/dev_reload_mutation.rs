//! A mutation that arrives while `pylon dev` swaps the function runtime
//! waits for the swap before it takes the write connection. An action on the
//! old child that calls `ctx.runMutation` during the swap then gets the
//! connection and finishes. Before, the waiting mutation held the
//! connection, the nested mutation waited for it until the drain ended, and
//! the action failed with RUNNER_EXITED.
//!
//! Needs `bun` on PATH (skipped with a message otherwise).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_kernel::*;
use pylon_runtime::Runtime;

const ADMIN: &str = "testadmin_dev_reload_mutation";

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
        "pylon-dev-reload-mutation-{tag}-{}-{}",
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

fn post(port: u16, path: &str, body: &str) -> (u16, String) {
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {ADMIN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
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

fn get_status(port: u16, path: &str) -> u16 {
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else {
        return 0;
    };
    let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).ok();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).ok();
    raw.split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

/// True when `path` answers within `wait`. A request still waiting at the
/// swap gate does not.
fn answers_within(port: u16, path: &str, wait: Duration) -> bool {
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {ADMIN}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
    );
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    stream.set_read_timeout(Some(wait)).unwrap();
    stream.write_all(req.as_bytes()).unwrap();
    let mut first = [0u8; 12];
    stream.read_exact(&mut first).is_ok()
}

#[test]
fn a_nested_mutation_of_a_draining_action_is_not_blocked_by_a_waiting_mutation() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let define = repo_root()
        .join("packages/functions/src/define.ts")
        .to_string_lossy()
        .replace('\\', "/");
    let fns = tmp_dir("fns").join("functions");
    std::fs::create_dir_all(&fns).unwrap();
    // Waits long enough for the swap gate to close and a mutation to arrive,
    // then calls a mutation. It runs well inside the 5 s drain.
    std::fs::write(
        fns.join("outer.ts"),
        format!(
            r#"import {{ action }} from "{define}";
export default action({{
  handler: async (ctx) => {{
    await new Promise((r) => setTimeout(r, 3000));
    const nested = await ctx.runMutation("bump", {{}});
    return {{ pid: process.pid, nested }};
  }},
}});
"#
        ),
    )
    .unwrap();
    std::fs::write(
        fns.join("bump.ts"),
        format!(
            r#"import {{ mutation }} from "{define}";
export default mutation({{
  handler: async () => ({{ pid: process.pid }}),
}});
"#
        ),
    )
    .unwrap();
    std::fs::write(
        fns.join("ping.ts"),
        format!(
            r#"import {{ action }} from "{define}";
export default action({{
  handler: async () => ({{ pid: process.pid }}),
}});
"#
        ),
    )
    .unwrap();
    // SAFETY: set before the server thread starts; this binary has one test.
    unsafe {
        std::env::set_var("PYLON_DEV_MODE", "1");
        std::env::set_var("PYLON_ADMIN_TOKEN", ADMIN);
        std::env::set_var("PYLON_FUNCTIONS_DIR", &fns);
        std::env::set_var(
            "PYLON_FUNCTIONS_RUNTIME",
            repo_root().join("packages/functions/src/runtime.ts"),
        );
        std::env::set_var("PYLON_FN_POOL_SIZE", "1");
        std::env::set_var("PYLON_FN_RATE_LIMIT_MAX", "1000000");
    }
    let manifest = AppManifest {
        manifest_version: MANIFEST_VERSION,
        name: "dev-reload-mutation".into(),
        version: "0.1.0".into(),
        ..Default::default()
    };
    let rt = Arc::new(Runtime::in_memory(manifest).unwrap());
    let port = free_port();
    std::thread::spawn(move || {
        let _ = pylon_runtime::server::start(rt, port);
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    while get_status(port, "/health") != 200 {
        assert!(Instant::now() < deadline, "server never came up");
        std::thread::sleep(Duration::from_millis(100));
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    while post(port, "/api/fn/ping", "{}").0 != 200 {
        assert!(
            Instant::now() < deadline,
            "the function runtime never came up"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    let started = Instant::now();
    let outer = std::thread::spawn(move || post(port, "/api/fn/outer", "{}"));
    std::thread::sleep(Duration::from_millis(100));
    let reload = std::thread::spawn(|| {
        pylon_runtime::frontend::trigger_dev_reload_with(pylon_runtime::frontend::DevReload {
            respawn_runtime: true,
            rebuild_client: false,
        })
    });
    // The gate is closed once a ping stops answering at once.
    while answers_within(port, "/api/fn/ping", Duration::from_millis(300)) {
        assert!(
            started.elapsed() < Duration::from_millis(2000),
            "the swap gate did not close before the action calls its mutation"
        );
    }
    let mutation = std::thread::spawn(move || post(port, "/api/fn/bump", "{}"));

    let (status, body) = outer.join().unwrap();
    assert_eq!(status, 200, "the draining action failed: {body}");
    let (status, body) = mutation.join().unwrap();
    assert_eq!(status, 200, "the waiting mutation failed: {body}");
    reload.join().unwrap().expect("reload");
    let current: serde_json::Value =
        serde_json::from_str(&post(port, "/api/fn/ping", "{}").1).unwrap();
    let mutation: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        mutation["pid"], current["pid"],
        "the waiting mutation ran on the new child"
    );
}
