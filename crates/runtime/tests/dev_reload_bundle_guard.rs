//! A dev rebuild of the client bundle and the SSR renders stay apart:
//!
//! - The boot warm-up render holds the bundle like a request's render, so a
//!   rebuild does not build while it runs.
//! - A reload that swaps the runtime and rebuilds the client holds new
//!   renders from before the swap, so no render runs the new server code
//!   against the old client manifest.
//! - A render that the swap cut off runs again on the new child after the
//!   rebuild, with the new manifest.
//! - A read taken before the rebuild that is still held after the swap
//!   (a request that has not sent its render) holds the rebuild.
//!
//! The runtime is a scripted Bun child (`fake-runtime.js` below). Needs
//! `bun` on PATH (skipped with a message otherwise).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_kernel::*;
use pylon_runtime::Runtime;

const ADMIN: &str = "testadmin_dev_reload_bundle";

fn bun_available() -> bool {
    std::process::Command::new("bun")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "pylon-dev-reload-bundle-{tag}-{}-{}",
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

/// Speaks the runner protocol for the boot warm-up, client builds and
/// renders. Every file it uses is in `FAKE_DIR`.
///
/// - A child writes `ready-<pid>` when it sends its handshake.
/// - `bundle_client` writes `client-build/manifest.json` with the pid of
///   the child that built it, and counts the builds in `builds`. When a
///   `hold-build` file exists, it writes `building` and waits for
///   `release-build` first. It appends a line to `violations.log` when a
///   render is in flight in any child that is still running as it builds.
/// - A render marks itself in flight with a `render-<pid>-<call id>` file.
///   With `hold=<name>` in its query it waits until the `release-<name>`
///   file exists; the warm-up render (no query) waits for `release-warm`. It
///   appends a line to `violations.log` when a build ran while it was in
///   flight. It answers `child <pid> manifest <pid that built the
///   manifest>`.
const FAKE_RUNTIME: &str = r#"
const fs = require("fs");
const path = require("path");
const readline = require("readline");
const dir = process.env.FAKE_DIR;
const out = (m) => process.stdout.write(JSON.stringify(m) + "\n");
const ready = () => {
  fs.writeFileSync(path.join(dir, `ready-${process.pid}`), "");
  out({ type: "ready", functions: [] });
};
const running = (pid) => {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
};
ready();
const builds = () => {
  const file = path.join(dir, "builds");
  return fs.existsSync(file) ? Number(fs.readFileSync(file, "utf8")) : 0;
};
const waitFor = (file, then) => {
  const t = setInterval(() => {
    if (!fs.existsSync(file)) return;
    clearInterval(t);
    then();
  }, 10);
};
readline.createInterface({ input: process.stdin }).on("line", (line) => {
  const m = JSON.parse(line);
  if (m.type === "bundle_client") {
    const build = () => {
      const busy = fs
        .readdirSync(dir)
        .filter((f) => f.startsWith("render-") && running(Number(f.split("-")[1])));
      if (busy.length > 0) {
        fs.appendFileSync(path.join(dir, "violations.log"), `build ${process.pid} during ${busy.join(",")}\n`);
      }
      const outdir = path.join(dir, "client-build");
      fs.mkdirSync(outdir, { recursive: true });
      const manifest = path.join(outdir, "manifest.json");
      fs.writeFileSync(manifest, JSON.stringify({ builtBy: process.pid }));
      fs.writeFileSync(path.join(dir, "builds"), String(builds() + 1));
      out({ type: "bundle_client_result", call_id: m.call_id, path: manifest, outdir });
    };
    if (fs.existsSync(path.join(dir, "hold-build"))) {
      fs.writeFileSync(path.join(dir, "building"), "");
      waitFor(path.join(dir, "release-build"), build);
    } else build();
  } else if (m.type === "render_route") {
    const query = m.search_params || {};
    const marker = path.join(dir, `render-${process.pid}-${m.call_id}`);
    fs.writeFileSync(marker, "");
    const buildsAtStart = builds();
    const answer = () => {
      if (builds() !== buildsAtStart) {
        fs.appendFileSync(path.join(dir, "violations.log"), `render ${process.pid} saw a build\n`);
      }
      const manifest = path.join(dir, "client-build", "manifest.json");
      const builtBy = fs.existsSync(manifest) ? JSON.parse(fs.readFileSync(manifest, "utf8")).builtBy : 0;
      fs.unlinkSync(marker);
      out({ type: "response_start", call_id: m.call_id, status: 200, headers: { "content-type": "text/plain" } });
      out({ type: "render_chunk", call_id: m.call_id, data: Buffer.from(`child ${process.pid} manifest ${builtBy}`).toString("base64") });
      out({ type: "render_done", call_id: m.call_id });
    };
    const name = query.hold || (query.probe ? null : "warm");
    if (name) waitFor(path.join(dir, `release-${name}`), answer);
    else answer();
  }
});
"#;

fn get(port: u16, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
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

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The pids that have a file named `<prefix>-<pid>` or
/// `<prefix>-<pid>-<call id>` in `dir`.
fn pids_with(dir: &Path, prefix: &str) -> Vec<u64> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| {
            let name = e.unwrap().file_name().to_string_lossy().into_owned();
            let rest = name.strip_prefix(prefix)?.strip_prefix('-')?;
            rest.split('-').next()?.parse().ok()
        })
        .collect()
}

fn renders_in_flight(dir: &Path) -> usize {
    pids_with(dir, "render").len()
}

/// "child <pid> manifest <pid>" from a render's body.
fn render_pids(body: &str) -> (u64, u64) {
    let words: Vec<&str> = body.split_whitespace().collect();
    let at = words
        .iter()
        .position(|w| *w == "child")
        .unwrap_or_else(|| panic!("not a render answer: {body}"));
    (
        words[at + 1].parse().unwrap(),
        words[at + 3].parse().unwrap(),
    )
}

fn process_running(pid: u64) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn dev_rebuilds_of_the_client_bundle_wait_for_renders_and_hold_new_ones() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = tmp_dir("app");
    std::fs::create_dir_all(dir.join("functions")).unwrap();
    std::fs::write(dir.join("fake-runtime.js"), FAKE_RUNTIME).unwrap();
    // SAFETY: set before the server thread starts; this binary has one test.
    unsafe {
        std::env::set_var("FAKE_DIR", &dir);
        std::env::set_var("PYLON_DEV_MODE", "1");
        std::env::set_var("PYLON_ADMIN_TOKEN", ADMIN);
        std::env::set_var("PYLON_FUNCTIONS_DIR", dir.join("functions"));
        std::env::set_var("PYLON_FUNCTIONS_RUNTIME", dir.join("fake-runtime.js"));
        std::env::set_var("PYLON_FN_POOL_SIZE", "1");
    }
    let manifest = AppManifest {
        manifest_version: MANIFEST_VERSION,
        name: "dev-reload-bundle".into(),
        version: "0.1.0".into(),
        routes: vec![ManifestRoute {
            path: "/".into(),
            mode: "ssr".into(),
            component: Some("app/page".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    let rt = Arc::new(Runtime::in_memory(manifest).unwrap());
    let port = free_port();
    std::thread::spawn(move || {
        let _ = pylon_runtime::server::start(rt, port);
    });
    wait_for("the server is up", || get_status(port, "/health") == 200);

    // 1. The boot warm-up render is in flight. A rebuild waits for it.
    wait_for("the warm-up render starts", || renders_in_flight(&dir) == 1);
    let rebuild = std::thread::spawn(|| {
        pylon_runtime::frontend::trigger_dev_reload_with(pylon_runtime::frontend::DevReload {
            respawn_runtime: false,
            rebuild_client: true,
        })
    });
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(dir.join("release-warm"), "").unwrap();
    rebuild.join().unwrap().expect("the rebuild succeeds");
    assert!(
        !dir.join("violations.log").exists(),
        "the client bundle was built during the warm-up render: {}",
        std::fs::read_to_string(dir.join("violations.log")).unwrap_or_default()
    );

    // 2. A reload that swaps the runtime and rebuilds the client. A render
    // is in flight on the old child, so the swap drains, and a request
    // arrives while the new child starts.
    let held = std::thread::spawn(move || get(port, "/?hold=first"));
    wait_for("the held render starts", || renders_in_flight(&dir) == 1);
    let old_child = pids_with(&dir, "render")[0];
    let reload = std::thread::spawn(|| {
        pylon_runtime::frontend::trigger_dev_reload_with(pylon_runtime::frontend::DevReload {
            respawn_runtime: true,
            rebuild_client: true,
        })
    });
    wait_for("the rebuild holds new renders", || {
        pylon_runtime::frontend::bundle_rebuild_in_progress()
    });
    let arriving = std::thread::spawn(move || get(port, "/?probe=1"));
    wait_for("the arriving render waits for the rebuild", || {
        pylon_runtime::frontend::renders_waiting_for_bundle_rebuild() == 1
    });
    std::fs::write(dir.join("release-first"), "").unwrap();

    let (status, body) = held.join().unwrap();
    assert_eq!(status, 200, "the held render failed: {body}");
    assert_eq!(render_pids(&body).0, old_child);
    let (status, body) = arriving.join().unwrap();
    assert_eq!(status, 200, "the arriving render failed: {body}");
    reload.join().unwrap().expect("the reload succeeds");
    let (child, built_by) = render_pids(&body);
    assert_ne!(
        child, old_child,
        "the arriving render ran on the old child: {body}"
    );
    assert_eq!(
        child, built_by,
        "the render ran the new server code against the old client manifest: {body}"
    );
    assert!(
        !dir.join("violations.log").exists(),
        "the client bundle was built during a render: {}",
        std::fs::read_to_string(dir.join("violations.log")).unwrap_or_default()
    );

    // 3. A render that sends nothing until the drain ends. The swap stops
    // its child. The render waits for the rebuild, which the test holds
    // open, then runs again on the new child and reads the manifest the new
    // child built.
    let old_child = child;
    let held = std::thread::spawn(move || get(port, "/?hold=late"));
    wait_for("the late render starts", || renders_in_flight(&dir) == 1);
    let known = pids_with(&dir, "ready");
    std::fs::write(dir.join("hold-build"), "").unwrap();
    let reload = std::thread::spawn(|| {
        pylon_runtime::frontend::trigger_dev_reload_with(pylon_runtime::frontend::DevReload {
            respawn_runtime: true,
            rebuild_client: true,
        })
    });
    wait_for("the cut-off render waits for the rebuild", || {
        pylon_runtime::frontend::renders_waiting_for_bundle_rebuild() == 1
    });
    wait_for("the rebuild starts", || dir.join("building").exists());
    std::fs::remove_file(dir.join("hold-build")).unwrap();
    std::fs::write(dir.join("release-build"), "").unwrap();
    // The rebuild did not wait for the cut-off render, which is held.
    reload.join().unwrap().expect("the reload succeeds");
    let retried_on = || {
        pids_with(&dir, "render")
            .into_iter()
            .find(|pid| *pid != old_child && !known.contains(pid))
    };
    wait_for("the cut-off render runs again on the new child", || {
        retried_on().is_some()
    });
    let new_child = retried_on().unwrap();
    std::fs::write(dir.join("release-late"), "").unwrap();
    let (status, body) = held.join().unwrap();
    assert_eq!(status, 200, "the retried render failed: {body}");
    assert_eq!(
        render_pids(&body),
        (new_child, new_child),
        "the retried render did not read the new client manifest: {body}"
    );
    assert!(
        !dir.join("violations.log").exists(),
        "the client bundle was built during a retried render: {}",
        std::fs::read_to_string(dir.join("violations.log")).unwrap_or_default()
    );

    // 4. A read taken before the reload and held past the first drain, as
    // by a request that waits for a runner before it sends its render. The
    // rebuild waits for it after the swap too.
    let builds = || {
        std::fs::read_to_string(dir.join("builds"))
            .map(|b| b.trim().parse::<u64>().unwrap())
            .unwrap_or(0)
    };
    let read = pylon_runtime::frontend::bundle_read_for_test();
    let built_before = builds();
    let reload = std::thread::spawn(|| {
        pylon_runtime::frontend::trigger_dev_reload_with(pylon_runtime::frontend::DevReload {
            respawn_runtime: true,
            rebuild_client: true,
        })
    });
    // The first drain ends at its bound, and the swap stops the child that
    // served step 3.
    let swap_deadline = Instant::now() + Duration::from_secs(30);
    while process_running(new_child) {
        assert!(
            Instant::now() < swap_deadline,
            "timed out: the runtime swap ends"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        builds(),
        built_before,
        "the client bundle was rebuilt while a read was held after the swap"
    );
    drop(read);
    reload.join().unwrap().expect("the reload succeeds");
    assert_eq!(builds(), built_before + 1);
}
