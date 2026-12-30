//! A value the server cannot read fails its own call at once. The other calls
//! of the runtime go on.
//!
//! Drives the real Bun runtime (`packages/functions`). Skipped (with a
//! message) when `bun` is not on PATH.

mod common;

use std::time::{Duration, Instant};

use common::{bun_available, start_runner, user, NullStore};
use pylon_functions::protocol::FnType;
use pylon_functions::runner::{FnCallError, FnRunner};

const VALUES: (&str, &str) = (
    "values.ts",
    r#"function nested(depth) {
  let value: unknown = 1;
  for (let i = 0; i < depth; i++) value = [value];
  return value;
}
export default {
  type: "action",
  handler: async (ctx, args) => {
    if (args.kind === "half") return "a\ud800b \\ud800 \u{1f600}";
    if (args.kind === "half-key") return { "\ud800": 1 };
    if (args.kind === "equal-keys") return [{ "\ud800": 1, "\ufffd": 2 }];
    if (args.kind === "equal-keys-request") {
      try {
        await ctx.scheduler.runAfter(1, "other", { "\ud800": 1, "\udc00": 2 });
      } catch (e) {
        return e.code;
      }
    }
    if (args.kind === "deep") return nested(500);
    if (args.kind === "large") return "x".repeat(65 * 1024 * 1024);
    if (args.kind === "deep-request") {
      try {
        await ctx.scheduler.runAfter(1, "other", nested(500));
      } catch (e) {
        return e.code;
      }
    }
    return "ok";
  },
};
"#,
);

fn call(runner: &FnRunner, kind: &str) -> Result<serde_json::Value, FnCallError> {
    let started = Instant::now();
    let result = runner
        .call(
            &NullStore,
            "values",
            FnType::Action,
            serde_json::json!({ "kind": kind }),
            user(),
            None,
            None,
            None,
        )
        .map(|(value, _)| value);
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "{kind} must not wait for the call timeout"
    );
    result
}

#[test]
fn a_value_the_server_cannot_read_fails_its_call_at_once() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let runner = start_runner("unreadable", &[VALUES]);
    runner.set_call_timeout(Duration::from_secs(10));

    assert_eq!(
        call(&runner, "half").unwrap(),
        "a\u{fffd}b \\ud800 \u{1f600}",
        "half of a surrogate pair is replaced; the text of an escape is not"
    );

    assert_eq!(
        call(&runner, "half-key").unwrap(),
        serde_json::json!({ "\u{fffd}": 1 })
    );
    let equal = call(&runner, "equal-keys").unwrap_err();
    assert_eq!(equal.code, "VALUE_NOT_READABLE");
    assert!(equal.message.contains("Two keys"), "{}", equal.message);
    assert_eq!(
        call(&runner, "equal-keys-request").unwrap(),
        "VALUE_NOT_READABLE"
    );

    let deep = call(&runner, "deep").unwrap_err();
    assert_eq!(deep.code, "VALUE_NOT_READABLE");
    assert!(deep.message.contains("nested levels"), "{}", deep.message);

    let large = call(&runner, "large").unwrap_err();
    assert_eq!(large.code, "VALUE_NOT_READABLE");
    assert!(large.message.contains("64 MB"), "{}", large.message);

    // The handler gets the error of its request and can go on.
    assert_eq!(call(&runner, "deep-request").unwrap(), "VALUE_NOT_READABLE");

    assert!(runner.is_alive());
    assert_eq!(call(&runner, "ok").unwrap(), "ok");
}

/// A message that names no call cannot fail one, so the runtime stops and the
/// supervisor starts a new one.
#[cfg(unix)]
#[test]
fn a_message_that_names_no_call_stops_the_runtime() {
    let runner = FnRunner::new(1);
    let script = r#"read token
echo "$token {\"type\":\"ready\",\"functions\":[]}"
read call
echo "$token {\"type\":\"return\",\"val"
sleep 30"#;
    runner.start("sh", &["-c", script]).expect("starts");
    let error = call(&runner, "ok").unwrap_err();
    assert_eq!(error.code, "RUNNER_EXITED");
    assert!(!runner.is_alive());
}
