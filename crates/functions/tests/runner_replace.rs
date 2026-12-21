//! A planned runner replacement (`pylon dev`'s reload) does not fail the
//! requests that are running when it happens:
//!
//! - A call in flight on the old child finishes there before it stops.
//! - A call that arrives during the swap waits, then runs on the new child.
//! - A nested call of a draining call still runs on the old child.
//! - A call still running when the drain bound ends fails with
//!   RUNNER_EXITED and runs once only. A function call is never retried.
//! - An SSR render cut off that way runs again once on the new child, also
//!   when the swap stopped the child while the host answered the render.
//! - A call's timeout starts after it passes the swap gate.
//! - A nested call runs on its parent's child, and fails when that child
//!   has stopped.
//! - A new child that exits during the drain is not published.
//! - A swap drain waits for admissions ([`FnRunner::admit`]). An admission
//!   does not count as a call for the health probe, and an admitted call
//!   whose child a swap stopped before it was sent runs on the new child.
//!
//! The crash path (`respawn`) still kills first, so its in-flight calls fail.
//!
//! The child is a scripted runtime (`fake-runtime.js` below) that speaks the
//! runner protocol, run with Bun. Skipped (with a message) when `bun` is not
//! on PATH.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_functions::protocol::{AuthInfo, FnType};
use pylon_functions::registry::{FnAuthMode, FnDef};
use pylon_functions::runner::FnRunner;
use pylon_http::{DataError, DataStore};

/// Answers `call` and `render_route` frames:
/// - `pid` returns the child's pid.
/// - `host` returns what the host told the child: `PYLON_HOST_OP_IDS` and
///   the call frame's `timeout_ms`.
/// - `slow` waits `args.ms`, appends a line to `args.log`, returns the pid.
/// - `ticking` sends a `stream` frame every 50 ms for `args.ms`, then
///   returns the pid. The frames keep its idle timeout from running out.
/// - `held` returns the pid once the file `args.release` exists.
/// - `outer` waits `args.ms`, then calls `pid` through `run_fn` and returns
///   `{ outer, nested }` pids.
/// - A render waits for the `delay` in its URL query, then answers
///   `pid <pid>`. With `nested=1` it first calls `pid` through `run_fn`.
///
/// A child started while the file `exit-after-ready` is next to the script
/// exits 80 ms after its handshake. Its handshake reports the functions in
/// `functions.json` next to the script, or `pid` as a signed-in action.
const FAKE_RUNTIME: &str = r#"
const fs = require("fs");
const path = require("path");
const readline = require("readline");
const out = (m) => process.stdout.write(JSON.stringify(m) + "\n");
const pending = new Map();
const defsFile = path.join(__dirname, "functions.json");
const functions = fs.existsSync(defsFile)
  ? JSON.parse(fs.readFileSync(defsFile, "utf8"))
  : [{ name: "pid", fn_type: "action", auth: "user" }];
out({ type: "ready", functions });
if (fs.existsSync(path.join(__dirname, "exit-after-ready"))) {
  setTimeout(() => process.exit(0), 80);
}
const respond = (callId) => {
  out({ type: "response_start", call_id: callId, status: 200, headers: { "content-type": "text/html" } });
  out({ type: "render_chunk", call_id: callId, data: Buffer.from("pid " + process.pid).toString("base64") });
  out({ type: "render_done", call_id: callId });
};
readline.createInterface({ input: process.stdin }).on("line", (line) => {
  const m = JSON.parse(line);
  if (m.type === "result" && pending.has(m.call_id)) {
    const done = pending.get(m.call_id);
    pending.delete(m.call_id);
    done(m.data);
    return;
  }
  if (m.type === "call") {
    const args = m.args || {};
    if (m.fn_name === "pid") {
      out({ type: "return", call_id: m.call_id, value: process.pid });
    } else if (m.fn_name === "host") {
      out({
        type: "return",
        call_id: m.call_id,
        value: { op_ids: process.env.PYLON_HOST_OP_IDS ?? null, timeout_ms: m.timeout_ms ?? null },
      });
    } else if (m.fn_name === "slow") {
      setTimeout(() => {
        fs.appendFileSync(args.log, "ran\n");
        out({ type: "return", call_id: m.call_id, value: process.pid });
      }, args.ms);
    } else if (m.fn_name === "ticking") {
      const end = Date.now() + args.ms;
      const tick = setInterval(() => {
        if (Date.now() < end) {
          out({ type: "stream", call_id: m.call_id, data: "tick" });
          return;
        }
        clearInterval(tick);
        out({ type: "return", call_id: m.call_id, value: process.pid });
      }, 50);
    } else if (m.fn_name === "held") {
      const wait = setInterval(() => {
        if (!fs.existsSync(args.release)) return;
        clearInterval(wait);
        out({ type: "return", call_id: m.call_id, value: process.pid });
      }, 10);
    } else if (m.fn_name === "outer") {
      setTimeout(() => {
        pending.set(m.call_id, (nested) =>
          out({ type: "return", call_id: m.call_id, value: { outer: process.pid, nested } }),
        );
        out({ type: "run_fn", call_id: m.call_id, fn_name: "pid", fn_type: "query", args: {} });
      }, args.ms);
    }
  } else if (m.type === "render_route") {
    const query = new URL(m.url, "http://x").searchParams;
    const delay = Number(query.get("delay") || 0);
    setTimeout(() => {
      if (query.get("nested") === "1") {
        pending.set(m.call_id, () => respond(m.call_id));
        out({ type: "run_fn", call_id: m.call_id, fn_name: "pid", fn_type: "query", args: {} });
      } else {
        respond(m.call_id);
      }
    }, delay);
  }
});
"#;

fn bun_available() -> bool {
    std::process::Command::new("bun")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pylon-runner-replace-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("fake-runtime.js"), FAKE_RUNTIME).unwrap();
    dir
}

fn start(dir: &Path) -> Arc<FnRunner> {
    let runner = Arc::new(FnRunner::new(16));
    let script = dir.join("fake-runtime.js");
    runner
        .start("bun", &[script.to_str().unwrap()])
        .expect("the scripted runtime starts");
    runner.set_call_timeout(Duration::from_secs(10));
    runner
}

/// `pid` as the scripted runtime reports it by default.
fn pid_def() -> FnDef {
    FnDef {
        name: "pid".into(),
        fn_type: FnType::Action,
        args_schema: None,
        internal: false,
        auth: FnAuthMode::User,
        timeout_secs: None,
        webhook: false,
    }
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

fn call(
    runner: &FnRunner,
    name: &str,
    args: serde_json::Value,
) -> Result<serde_json::Value, pylon_functions::runner::FnCallError> {
    runner
        .call(
            &NullStore,
            name,
            FnType::Action,
            args,
            auth(),
            None,
            None,
            None,
        )
        .map(|(value, _)| value)
}

fn pid(runner: &FnRunner) -> u64 {
    call(runner, "pid", serde_json::json!({}))
        .unwrap()
        .as_u64()
        .unwrap()
}

fn render(runner: &FnRunner, url: &str) -> Result<String, pylon_functions::runner::FnCallError> {
    let body = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&body);
    runner.render_route(
        "app/page",
        vec![],
        "/",
        url,
        "localhost",
        serde_json::json!({}),
        serde_json::json!({}),
        Default::default(),
        Default::default(),
        auth(),
        false,
        None,
        false,
        &NullStore,
        None,
        Box::new(move |bytes| sink.lock().unwrap().extend_from_slice(bytes)),
    )?;
    let bytes = body.lock().unwrap().clone();
    Ok(String::from_utf8(bytes).unwrap())
}

/// A one-way signal. Once opened it stays open, so a hook that runs again
/// (a render retried on the new child) does not block.
#[derive(Clone, Default)]
struct Latch(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);

impl Latch {
    fn open(&self) {
        *self.0 .0.lock().unwrap() = true;
        self.0 .1.notify_all();
    }

    fn wait(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut open = self.0 .0.lock().unwrap();
        while !*open {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "the latch never opened");
            open = self.0 .1.wait_timeout(open, left).unwrap().0;
        }
    }
}

/// Wait until the runner has a call in flight.
fn wait_until_busy(runner: &FnRunner) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while runner.in_flight() == 0 {
        assert!(Instant::now() < deadline, "the call never started");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Wait until a `replace` on `runner` has closed its swap gate.
fn wait_until_swapping(runner: &FnRunner) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !runner.is_swapping() {
        assert!(
            Instant::now() < deadline,
            "the replace never started draining"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_call_in_flight_finishes_on_the_old_child_during_a_replace() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("drain");
    let runner = start(&dir);
    let old_pid = pid(&runner);
    let release = dir.join("release");

    // Returns only when the test creates `release`, so the swap drains
    // for as long as the test needs.
    let in_flight = {
        let runner = Arc::clone(&runner);
        let release = release.clone();
        std::thread::spawn(move || call(&runner, "held", serde_json::json!({ "release": release })))
    };
    wait_until_busy(&runner);
    let replacing = {
        let runner = Arc::clone(&runner);
        std::thread::spawn(move || runner.replace(Duration::from_secs(10)))
    };
    wait_until_swapping(&runner);

    // A call that arrives while the swap drains waits, then runs on the
    // new child.
    let arriving = {
        let runner = Arc::clone(&runner);
        std::thread::spawn(move || pid(&runner))
    };
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !arriving.is_finished(),
        "the arriving call did not wait at the swap gate"
    );
    std::fs::write(&release, "").unwrap();

    let finished = in_flight.join().unwrap();
    assert_eq!(
        finished.expect("the in-flight call finishes").as_u64(),
        Some(old_pid),
        "the in-flight call ran on the old child"
    );
    replacing.join().unwrap().expect("the replace succeeds");
    let new_pid = pid(&runner);
    assert_ne!(new_pid, old_pid, "the replace started a new child");
    assert_eq!(arriving.join().unwrap(), new_pid);
    runner.kill();
}

/// A call's budget starts once it is registered. Time spent waiting at the
/// swap gate does not count, so a call that waited longer than its timeout
/// still runs on the new child.
#[test]
fn the_call_timeout_starts_after_the_swap_gate() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("gate-timeout");
    let runner = start(&dir);
    runner.set_call_timeout(Duration::from_millis(250));
    let old_pid = pid(&runner);

    let in_flight = {
        let runner = Arc::clone(&runner);
        std::thread::spawn(move || call(&runner, "ticking", serde_json::json!({ "ms": 1200 })))
    };
    wait_until_busy(&runner);
    let replacing = {
        let runner = Arc::clone(&runner);
        std::thread::spawn(move || runner.replace(Duration::from_secs(10)))
    };
    wait_until_swapping(&runner);
    let arrived = Instant::now();
    let arriving = call(&runner, "pid", serde_json::json!({}));
    assert!(
        arrived.elapsed() > Duration::from_millis(250),
        "the call did not wait at the swap gate for longer than its timeout"
    );
    let new_pid = arriving
        .expect("a call that waited at the swap gate runs with its full budget")
        .as_u64()
        .unwrap();
    assert_ne!(new_pid, old_pid);
    in_flight
        .join()
        .unwrap()
        .expect("the in-flight call finishes");
    replacing.join().unwrap().expect("the replace succeeds");
    assert_eq!(pid(&runner), new_pid, "the new child is still serving");
    runner.kill();
}

/// The same for an SSR render.
#[test]
fn the_render_timeout_starts_after_the_swap_gate() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("gate-render-timeout");
    let runner = start(&dir);
    runner.set_call_timeout(Duration::from_millis(250));
    let old_pid = pid(&runner);

    let in_flight = {
        let runner = Arc::clone(&runner);
        std::thread::spawn(move || call(&runner, "ticking", serde_json::json!({ "ms": 1200 })))
    };
    wait_until_busy(&runner);
    let replacing = {
        let runner = Arc::clone(&runner);
        std::thread::spawn(move || runner.replace(Duration::from_secs(10)))
    };
    wait_until_swapping(&runner);
    let arrived = Instant::now();
    let body = render(&runner, "/");
    assert!(arrived.elapsed() > Duration::from_millis(250));
    let body = body.expect("a render that waited at the swap gate runs with its full budget");
    assert_ne!(body, format!("pid {old_pid}"));
    in_flight
        .join()
        .unwrap()
        .expect("the in-flight call finishes");
    replacing.join().unwrap().expect("the replace succeeds");
    runner.kill();
}

/// A new child that exits after its handshake, while the old child drains,
/// is not published. The old child keeps serving.
#[test]
fn a_replacement_child_that_exits_during_the_drain_is_not_published() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("dead-replacement");
    let runner = start(&dir);
    let old_pid = pid(&runner);
    std::fs::write(dir.join("exit-after-ready"), "").unwrap();

    let rendering = {
        let runner = Arc::clone(&runner);
        std::thread::spawn(move || render(&runner, "/?delay=750"))
    };
    wait_until_busy(&runner);
    let err = runner
        .replace(Duration::from_secs(5))
        .expect_err("the replace reports the dead child");
    assert!(err.contains("exited"), "{err}");
    assert_eq!(
        rendering
            .join()
            .unwrap()
            .expect("the render on the old child finishes"),
        format!("pid {old_pid}")
    );
    assert_eq!(pid(&runner), old_pid, "the old child keeps serving");
    assert!(runner.is_alive());
    runner.kill();
}

/// A nested call binds to its parent's child. When a replace stopped that
/// child while the nested call waited (for a database connection, say), the
/// nested call fails. It does not run on the new child for a parent that
/// the replace stopped.
#[test]
fn a_nested_call_does_not_run_on_a_child_published_after_its_parent_started() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("nested-bound");
    let runner = start(&dir);
    let nested_result: Arc<std::sync::Mutex<Option<Result<u64, String>>>> = Default::default();
    let entered = Latch::default();
    let replaced = Latch::default();
    {
        let weak = Arc::downgrade(&runner);
        let nested_result = Arc::clone(&nested_result);
        let (entered, replaced) = (entered.clone(), replaced.clone());
        runner.set_nested_call_hook(Box::new(move |name, fn_type, args, auth, _| {
            // Wait until the replace has stopped the parent's child, as a
            // nested mutation waiting for the write connection would.
            entered.open();
            replaced.wait();
            let runner = weak.upgrade().expect("the runner is alive");
            let result = runner.call_inner(&NullStore, name, fn_type, args, auth, None, None);
            *nested_result.lock().unwrap() = Some(
                result
                    .as_ref()
                    .map(|(v, _)| v.as_u64().unwrap())
                    .map_err(|e| e.code.clone()),
            );
            result.map(|(v, _)| v).map_err(|e| (e.code, e.message))
        }));
    }

    let outer = {
        let runner = Arc::clone(&runner);
        std::thread::spawn(move || call(&runner, "outer", serde_json::json!({ "ms": 0 })))
    };
    entered.wait();
    runner
        .replace(Duration::from_millis(100))
        .expect("the replace succeeds");
    replaced.open();
    let outer = outer.join().unwrap();
    assert!(outer.is_err(), "the outer call was cut off: {outer:?}");
    assert_eq!(
        nested_result.lock().unwrap().clone(),
        Some(Err("RUNNER_EXITED".to_string())),
        "the nested call ran after its parent's child was stopped"
    );
    runner.kill();
}

/// A replace can stop the child while the host answers a render's nested
/// query. The render then fails with a write error, not RUNNER_EXITED, and
/// still runs again on the new child.
#[test]
fn a_render_cut_off_during_a_host_reply_renders_again_on_the_new_child() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("render-host-reply");
    let runner = start(&dir);
    let old_pid = pid(&runner);
    let entered = Latch::default();
    let replaced = Latch::default();
    {
        let weak = Arc::downgrade(&runner);
        let (entered, replaced) = (entered.clone(), replaced.clone());
        runner.set_nested_call_hook(Box::new(move |name, fn_type, args, auth, _| {
            // The first answer waits until the replace has stopped the
            // render's child. The retried render's answer does not wait.
            entered.open();
            replaced.wait();
            let runner = weak.upgrade().expect("the runner is alive");
            runner
                .call_inner(&NullStore, name, fn_type, args, auth, None, None)
                .map(|(v, _)| v)
                .map_err(|e| (e.code, e.message))
        }));
    }

    let rendering = {
        let runner = Arc::clone(&runner);
        std::thread::spawn(move || render(&runner, "/?nested=1"))
    };
    entered.wait();
    runner
        .replace(Duration::from_millis(100))
        .expect("the replace succeeds");
    replaced.open();
    let new_pid = pid(&runner);
    assert_ne!(new_pid, old_pid);
    let body = rendering
        .join()
        .unwrap()
        .expect("the render runs again on the new child");
    assert_eq!(body, format!("pid {new_pid}"));
    runner.kill();
}

#[test]
fn a_nested_call_of_a_draining_call_runs_on_the_old_child() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("nested");
    let runner = start(&dir);
    let old_pid = pid(&runner);

    let outer = {
        let runner = Arc::clone(&runner);
        std::thread::spawn(move || call(&runner, "outer", serde_json::json!({ "ms": 400 })))
    };
    wait_until_busy(&runner);
    let started = Instant::now();
    runner
        .replace(Duration::from_secs(5))
        .expect("the replace succeeds");
    let value = outer
        .join()
        .unwrap()
        .expect("the outer call and its nested call finish");
    assert_eq!(value["outer"].as_u64(), Some(old_pid));
    assert_eq!(value["nested"].as_u64(), Some(old_pid));
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "the nested call did not wait at the swap gate"
    );
    assert_ne!(pid(&runner), old_pid);
    runner.kill();
}

#[test]
fn a_call_cut_off_by_the_drain_bound_fails_and_runs_once() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("cutoff");
    let runner = start(&dir);
    let log = dir.join("slow.log");

    let in_flight = {
        let runner = Arc::clone(&runner);
        let log = log.clone();
        std::thread::spawn(move || {
            call(
                &runner,
                "slow",
                serde_json::json!({ "ms": 1500, "log": log }),
            )
        })
    };
    wait_until_busy(&runner);
    runner
        .replace(Duration::from_millis(100))
        .expect("the replace succeeds");
    let err = in_flight
        .join()
        .unwrap()
        .expect_err("a call still running after the drain bound fails");
    assert_eq!(err.code, "RUNNER_EXITED");
    // Long enough for a second run to have written its line.
    std::thread::sleep(Duration::from_millis(2000));
    assert!(
        !log.exists(),
        "the cut-off call must not run again: {:?}",
        std::fs::read_to_string(&log).ok()
    );
    runner.kill();
}

#[test]
fn an_ssr_render_cut_off_by_a_replace_renders_again_on_the_new_child() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("render");
    let runner = start(&dir);
    let old_pid = pid(&runner);

    let rendering = {
        let runner = Arc::clone(&runner);
        std::thread::spawn(move || render(&runner, "/?delay=1000"))
    };
    wait_until_busy(&runner);
    runner
        .replace(Duration::from_millis(100))
        .expect("the replace succeeds");
    let new_pid = pid(&runner);
    assert_ne!(new_pid, old_pid);
    let body = rendering
        .join()
        .unwrap()
        .expect("the render runs again on the new child");
    assert_eq!(body, format!("pid {new_pid}"));
    runner.kill();
}

/// Two replacements at once run one after the other. Otherwise the first to
/// finish opens the swap gate while the second still drains, and the second
/// stops a child that took calls after its drain check.
/// A render's start hook runs before the render is sent, with the epoch of
/// the child the render runs on. A child that a replace publishes has a
/// larger epoch than every child before it.
#[test]
fn a_render_start_hook_gets_the_epoch_of_the_child_the_render_runs_on() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("render-start-hook");
    let runner = start(&dir);
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let release = Latch::default();
    {
        let (seen, release) = (Arc::clone(&seen), release.clone());
        runner.set_render_start_hook(Box::new(move |epoch| {
            seen.lock().unwrap().push(epoch);
            release.wait();
        }));
    }
    let before = pylon_functions::runner::child_epoch();
    let first = {
        let runner = Arc::clone(&runner);
        std::thread::spawn(move || render(&runner, "/"))
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while seen.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "the start hook never ran");
        std::thread::sleep(Duration::from_millis(2));
    }
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !first.is_finished(),
        "the render was sent before its start hook returned"
    );
    release.open();
    let old_body = first.join().unwrap().expect("the first render succeeds");
    runner
        .replace(Duration::from_secs(5))
        .expect("the replace succeeds");
    let new_body = render(&runner, "/").expect("the render on the new child succeeds");
    assert_ne!(new_body, old_body, "the second render ran on the old child");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen[0] <= before, "{seen:?} before {before}");
    assert!(seen[1] > before, "{seen:?} before {before}");
    runner.kill();
}

#[test]
fn overlapping_replaces_fail_no_calls() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("overlap");
    let runner = start(&dir);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let callers: Vec<_> = (0..4)
        .map(|_| {
            let runner = Arc::clone(&runner);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut failures = Vec::new();
                let mut calls = 0;
                while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                    calls += 1;
                    if let Err(e) = call(&runner, "pid", serde_json::json!({})) {
                        failures.push(e.code);
                    }
                }
                (calls, failures)
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(100));
    for _ in 0..3 {
        let replaces: Vec<_> = (0..3)
            .map(|_| {
                let runner = Arc::clone(&runner);
                std::thread::spawn(move || runner.replace(Duration::from_secs(5)))
            })
            .collect();
        for r in replaces {
            r.join().unwrap().expect("the replace succeeds");
        }
    }
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    for caller in callers {
        let (calls, failures) = caller.join().unwrap();
        assert!(calls > 0);
        assert!(failures.is_empty(), "calls failed: {failures:?}");
    }
    assert_eq!(runner.swap_generation(), 9);
    runner.kill();
}

/// While one runner drains for a replace, the pool sends new calls to the
/// other runners, so they do not wait for the drain.
#[test]
fn the_pool_skips_a_runner_that_is_swapping() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("pool");
    let a = start(&dir);
    let b = start(&dir);
    let pool = pylon_functions::pool::FnRunnerPool::new(vec![Arc::clone(&a), Arc::clone(&b)]);
    let log = dir.join("slow.log");
    let in_flight = {
        let a = Arc::clone(&a);
        std::thread::spawn(move || call(&a, "slow", serde_json::json!({ "ms": 1500, "log": log })))
    };
    wait_until_busy(&a);
    let replacing = {
        let a = Arc::clone(&a);
        std::thread::spawn(move || a.replace(Duration::from_secs(5)))
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while !a.is_swapping() {
        assert!(
            Instant::now() < deadline,
            "the replace never started draining"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    for _ in 0..6 {
        assert!(
            Arc::ptr_eq(&pool.pick(), &b),
            "pick() chose the runner that is swapping"
        );
    }
    in_flight
        .join()
        .unwrap()
        .expect("the in-flight call finishes");
    replacing.join().unwrap().expect("the replace succeeds");
    assert!(!a.is_swapping());
    let picks: Vec<_> = (0..2).map(|_| pool.pick()).collect();
    assert!(
        picks.iter().any(|r| Arc::ptr_eq(r, &a)),
        "pick() uses the runner again after its swap"
    );
    a.kill();
    b.kill();
}

/// The host tells the runtime that it echoes files op ids, and sends each
/// call's timeout in the call frame.
#[test]
fn a_call_frame_carries_the_call_timeout_and_the_child_knows_about_op_ids() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("host-info");
    let runner = start(&dir);
    assert_eq!(
        call(&runner, "host", serde_json::json!({})).unwrap(),
        serde_json::json!({ "op_ids": "1", "timeout_ms": 10_000 })
    );
    runner.kill();
}

#[test]
fn a_crash_respawn_still_fails_the_calls_in_flight() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("respawn");
    let runner = start(&dir);
    let rendering = {
        let runner = Arc::clone(&runner);
        std::thread::spawn(move || render(&runner, "/?delay=1000"))
    };
    wait_until_busy(&runner);
    runner.respawn().expect("the respawn succeeds");
    let err = rendering
        .join()
        .unwrap()
        .expect_err("a respawn is not a planned swap, so the render is not retried");
    assert_eq!(err.code, "RUNNER_EXITED");
    runner.kill();
}

/// An admission is taken before a mutation waits for the write connection.
/// It holds no call on the child, so an idle child with an admission held
/// is healthy, however long ago the child last sent a frame.
#[test]
fn an_admission_does_not_make_an_idle_child_look_wedged() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("admit-probe");
    let runner = start(&dir);
    pid(&runner);
    std::thread::sleep(Duration::from_millis(300));
    let admission = runner.admit(&pid_def());
    assert_eq!(
        runner.health_probe(Duration::from_millis(100)),
        Ok(()),
        "the admission made the idle child look wedged"
    );
    drop(admission);
    runner.kill();
}

/// A swap drain waits for an admission, and the admitted call runs on the
/// child it was admitted on.
#[test]
fn a_swap_drain_waits_for_an_admission() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("admit-drain");
    let runner = start(&dir);
    let old_pid = pid(&runner);
    let admitted = Latch::default();
    let swapping = Latch::default();
    let admitted_call = {
        let runner = Arc::clone(&runner);
        let (admitted, swapping) = (admitted.clone(), swapping.clone());
        std::thread::spawn(move || {
            let _admission = runner.admit(&pid_def());
            admitted.open();
            swapping.wait();
            pid(&runner)
        })
    };
    admitted.wait();
    let replacing = {
        let runner = Arc::clone(&runner);
        std::thread::spawn(move || runner.replace(Duration::from_secs(5)))
    };
    wait_until_swapping(&runner);
    swapping.open();
    assert_eq!(admitted_call.join().unwrap(), old_pid);
    replacing.join().unwrap().expect("the replace succeeds");
    assert_ne!(pid(&runner), old_pid);
    runner.kill();
}

/// A swap whose drain bound ends stops the old child while an admitted
/// mutation still waits for the write connection. The mutation has sent
/// nothing, so it runs on the new child. It does not fail with
/// RUNNER_EXITED.
#[test]
fn an_admitted_call_whose_child_was_replaced_runs_on_the_new_child() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("admit-cut-off");
    let runner = start(&dir);
    let old_pid = pid(&runner);
    let admitted = Latch::default();
    let replaced = Latch::default();
    let admitted_call = {
        let runner = Arc::clone(&runner);
        let (admitted, replaced) = (admitted.clone(), replaced.clone());
        std::thread::spawn(move || {
            let _admission = runner.admit(&pid_def());
            admitted.open();
            replaced.wait();
            call(&runner, "pid", serde_json::json!({})).map(|v| v.as_u64().unwrap())
        })
    };
    admitted.wait();
    let log = LogBuffer::default();
    {
        let _logs = log.capture();
        runner
            .replace(Duration::from_millis(100))
            .expect("the replace succeeds");
    }
    replaced.open();
    let new_pid = admitted_call
        .join()
        .unwrap()
        .expect("the admitted call runs on the new child");
    assert_ne!(new_pid, old_pid);
    assert_eq!(pid(&runner), new_pid);
    // The replace reports the admission as moved, not as a failed call.
    let log = log.text();
    assert!(log.contains("1 admitted call(s) not sent"), "{log}");
    assert!(!log.contains("RUNNER_EXITED"), "{log}");
    runner.kill();
}

/// The caller checked an admitted call against the function's definition
/// at admission. When the new child defines the function with other access
/// settings, the call does not run there.
#[test]
fn an_admitted_call_does_not_run_on_a_child_that_changed_its_access() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("admit-changed");
    let runner = start(&dir);
    let admitted = Latch::default();
    let replaced = Latch::default();
    let admitted_call = {
        let runner = Arc::clone(&runner);
        let (admitted, replaced) = (admitted.clone(), replaced.clone());
        std::thread::spawn(move || {
            let _admission = runner.admit(&pid_def());
            admitted.open();
            replaced.wait();
            call(&runner, "pid", serde_json::json!({}))
        })
    };
    admitted.wait();
    // The edit made `pid` public.
    std::fs::write(
        dir.join("functions.json"),
        r#"[{ "name": "pid", "fn_type": "action", "auth": "public" }]"#,
    )
    .unwrap();
    runner
        .replace(Duration::from_millis(100))
        .expect("the replace succeeds");
    replaced.open();
    let err = admitted_call
        .join()
        .unwrap()
        .expect_err("the call was checked against the old definition");
    assert_eq!(err.code, "FN_CHANGED");
    runner.kill();
}

/// A swap can publish a new child after the caller read the function's
/// definition and before it took the admission, so the admission holds the
/// new child already. The call is still checked against that child's
/// definition.
#[test]
fn an_admission_taken_after_a_swap_is_checked_against_the_new_definition() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let dir = scratch_dir("admit-after-swap");
    let runner = start(&dir);
    // The definition the caller read before the swap.
    let read_before = pid_def();
    std::fs::write(
        dir.join("functions.json"),
        r#"[{ "name": "pid", "fn_type": "action", "auth": "public" }]"#,
    )
    .unwrap();
    let defs = runner
        .replace(Duration::from_millis(100))
        .expect("the replace succeeds");
    let err = {
        let _admission = runner.admit(&read_before);
        call(&runner, "pid", serde_json::json!({}))
    }
    .expect_err("the call was checked against the old definition");
    assert_eq!(err.code, "FN_CHANGED");
    // An admission with the current definition runs.
    let now = defs.into_iter().find(|d| d.name == "pid").unwrap();
    let _admission = runner.admit(&now);
    call(&runner, "pid", serde_json::json!({})).expect("the call runs");
    runner.kill();
}

/// Captures the log lines that this thread writes. One global subscriber
/// writes each line to the capture of the thread that logged it, so tests on
/// other threads neither add lines nor change which call sites log.
#[derive(Clone, Default)]
struct LogBuffer(Arc<std::sync::Mutex<Vec<u8>>>);

thread_local! {
    static CAPTURE: std::cell::RefCell<Option<LogBuffer>> = const { std::cell::RefCell::new(None) };
}

/// Stops the capture of this thread's lines when dropped.
struct Capturing;

impl Drop for Capturing {
    fn drop(&mut self) {
        CAPTURE.with(|c| *c.borrow_mut() = None);
    }
}

struct ThreadWriter;

impl std::io::Write for ThreadWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        CAPTURE.with(|c| {
            if let Some(log) = &*c.borrow() {
                log.0.lock().unwrap().extend_from_slice(buf);
            }
        });
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl LogBuffer {
    fn capture(&self) -> Capturing {
        static INSTALLED: std::sync::Once = std::sync::Once::new();
        INSTALLED.call_once(|| {
            tracing::subscriber::set_global_default(
                tracing_subscriber::fmt()
                    .with_max_level(tracing::Level::TRACE)
                    .with_ansi(false)
                    .with_writer(|| ThreadWriter)
                    .finish(),
            )
            .expect("no other test sets a global subscriber");
        });
        CAPTURE.with(|c| *c.borrow_mut() = Some(self.clone()));
        Capturing
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// The scripted runtime never touches `ctx.db`.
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
