//! The health probe asks the runtime itself. A handler that waits on the
//! network sends no frame for as long as it waits, and its process can still
//! serve; a handler in a synchronous loop blocks every other call.
//!
//! Drives the real Bun runtime (`packages/functions`). Skipped (with a
//! message) when `bun` is not on PATH.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{bun_available, start_runner, user, NullStore};
use pylon_functions::pool::FnRunnerPool;
use pylon_functions::protocol::FnType;
use pylon_functions::runner::{FnCallError, FnRunner};

const WAITS: (&str, &str) = (
    "waits.ts",
    r#"export default {
  type: "action",
  handler: async () => {
    await new Promise((r) => setTimeout(r, 4000));
    return "waited";
  },
};
"#,
);

const BLOCKS: (&str, &str) = (
    "blocks.ts",
    r#"export default {
  type: "action",
  handler: async () => {
    const end = Date.now() + 4000;
    while (Date.now() < end) {}
    return "blocked";
  },
};
"#,
);

const QUICK: (&str, &str) = (
    "quick.ts",
    r#"export default { type: "action", handler: async () => "quick" };
"#,
);

fn call(runner: &FnRunner, name: &str) -> Result<serde_json::Value, FnCallError> {
    runner
        .call(
            &NullStore,
            name,
            FnType::Action,
            serde_json::json!({}),
            user(),
            None,
            None,
            None,
        )
        .map(|(value, _)| value)
}

/// Start `name` on `runner` and give it a second to go silent.
fn call_in_background(
    runner: &Arc<FnRunner>,
    name: &'static str,
) -> std::thread::JoinHandle<Result<serde_json::Value, FnCallError>> {
    let runner = Arc::clone(runner);
    let handle = std::thread::spawn(move || call(&runner, name));
    std::thread::sleep(Duration::from_secs(1));
    handle
}

#[test]
fn a_runtime_whose_handlers_all_wait_is_healthy() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let runner = Arc::new(start_runner("probe-waits", &[WAITS]));
    let waiting = call_in_background(&runner, "waits");
    assert!(
        runner.check_silence(Duration::from_millis(500)).is_err(),
        "the handler sends nothing while it waits"
    );

    // A pool larger than one does not shorten the time to answer.
    let pool = FnRunnerPool::new(vec![
        Arc::clone(&runner),
        Arc::new(FnRunner::new(1)),
        Arc::new(FnRunner::new(1)),
        Arc::new(FnRunner::new(1)),
    ]);
    let started = Instant::now();
    pool.health_probe(Duration::from_secs(2))
        .expect("a waiting handler leaves the runtime free");
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(pool.wait_until_ready(Duration::ZERO));

    assert_eq!(waiting.join().unwrap().unwrap(), "waited");
}

#[test]
fn a_runtime_in_a_synchronous_loop_is_unhealthy_until_it_ends() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let blocked = Arc::new(start_runner("probe-blocks", &[BLOCKS]));
    let blocking = call_in_background(&blocked, "blocks");
    let reason = blocked
        .health_probe(Duration::from_millis(500))
        .expect_err("a blocked event loop cannot answer");
    assert!(reason.contains("1 call(s) in flight"), "{reason}");

    // Another runner that can serve keeps the pool healthy.
    let idle = Arc::new(start_runner("probe-idle", &[QUICK]));
    let alone = FnRunnerPool::new(vec![Arc::clone(&blocked)]);
    let pair = FnRunnerPool::new(vec![Arc::clone(&blocked), idle]);
    assert!(alone.health_probe(Duration::from_millis(500)).is_err());
    assert!(pair.health_probe(Duration::from_millis(500)).is_ok());

    assert_eq!(blocking.join().unwrap().unwrap(), "blocked");
    assert!(alone.health_probe(Duration::from_millis(500)).is_ok());
}

/// Steady traffic to a blocked runner must not make it look alive.
#[test]
fn new_calls_do_not_reset_the_silence_of_a_blocked_runtime() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let runner = Arc::new(start_runner("probe-traffic", &[BLOCKS, QUICK]));
    let blocking = call_in_background(&runner, "blocks");
    let quick = {
        let runner = Arc::clone(&runner);
        std::thread::spawn(move || call(&runner, "quick"))
    };
    std::thread::sleep(Duration::from_millis(50));
    assert!(runner.check_silence(Duration::from_millis(500)).is_err());

    assert_eq!(blocking.join().unwrap().unwrap(), "blocked");
    assert_eq!(quick.join().unwrap().unwrap(), "quick");
}

/// A call that times out while it waits is cancelled. The runtime answers
/// pings, so the timeout does not kill it and its other calls.
#[test]
fn a_timed_out_wait_does_not_kill_a_runtime_that_answers_pings() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let runner = Arc::new(start_runner("probe-timeout", &[WAITS, QUICK]));
    runner.set_call_timeout(Duration::from_secs(2));
    let waiting = call_in_background(&runner, "waits");
    runner.ping();

    assert_eq!(waiting.join().unwrap().unwrap_err().code, "FN_TIMEOUT");
    assert!(runner.is_alive());
    assert_eq!(call(&runner, "quick").unwrap(), "quick");
}

/// The same timeout on a runtime that answers nothing ends it, so the
/// supervisor can start a new one.
#[test]
fn a_timed_out_synchronous_loop_kills_the_runtime() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let runner = Arc::new(start_runner("probe-kill", &[BLOCKS]));
    runner.set_call_timeout(Duration::from_secs(2));
    let blocking = call_in_background(&runner, "blocks");
    runner.ping();

    assert!(blocking.join().unwrap().is_err());
    assert!(!runner.is_alive());
}
