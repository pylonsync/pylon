//! `pylon dev` reloads the function runtime in place when a file changes.
//! A request that is running during the reload, or that arrives while the
//! new Bun child starts, must still get its answer. Two reloads back to back
//! used to fail such requests with RUNNER_EXITED (the old child was killed
//! first) or RUNNER_NOT_STARTED (no child while the new one started).
//!
//! Needs `bun` on PATH (skipped with a message otherwise).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_kernel::*;
use pylon_runtime::Runtime;

const ADMIN: &str = "testadmin_dev_reload_in_flight";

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
        "pylon-dev-reload-{tag}-{}-{}",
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

#[test]
fn requests_during_two_back_to_back_reloads_all_succeed() {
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
    std::fs::write(
        fns.join("slow.ts"),
        format!(
            r#"import {{ action }} from "{define}";
export default action({{
  handler: async () => {{
    await new Promise((r) => setTimeout(r, 1500));
    return {{ pid: process.pid }};
  }},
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
        // The test sends a few thousand calls in a few seconds.
        std::env::set_var("PYLON_FN_RATE_LIMIT_MAX", "1000000");
    }
    let manifest = AppManifest {
        manifest_version: MANIFEST_VERSION,
        name: "dev-reload-in-flight".into(),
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

    // A long call in flight when the first reload starts.
    let slow = std::thread::spawn(move || post(port, "/api/fn/slow", "{}"));
    std::thread::sleep(Duration::from_millis(300));

    // Requests arriving the whole time.
    let stop = Arc::new(AtomicBool::new(false));
    let pingers: Vec<_> = (0..3)
        .map(|_| {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut answers = Vec::new();
                while !stop.load(Ordering::SeqCst) {
                    answers.push(post(port, "/api/fn/ping", "{}"));
                }
                answers
            })
        })
        .collect();

    for _ in 0..2 {
        pylon_runtime::frontend::trigger_dev_reload_with(pylon_runtime::frontend::DevReload {
            respawn_runtime: true,
            rebuild_client: false,
        })
        .expect("reload");
    }
    std::thread::sleep(Duration::from_millis(200));
    stop.store(true, Ordering::SeqCst);

    let (status, body) = slow.join().unwrap();
    assert_eq!(status, 200, "the call in flight failed: {body}");
    let mut pids = std::collections::BTreeSet::new();
    let mut total = 0;
    for pinger in pingers {
        for (status, body) in pinger.join().unwrap() {
            total += 1;
            assert_eq!(status, 200, "a request during the reload failed: {body}");
            let v: serde_json::Value = serde_json::from_str(&body).unwrap();
            pids.insert(v["pid"].as_u64().unwrap());
        }
    }
    assert!(total > 0);
    assert!(
        pids.len() >= 2,
        "the requests never reached a reloaded child: {pids:?}"
    );
}
