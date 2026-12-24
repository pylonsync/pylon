//! A nested call (`ctx.runQuery`, `ctx.agents.run`) that takes longer than
//! the caller's idle timeout does not time the caller out once it
//! returns. The nested call runs on the caller's thread, so the caller's
//! idle budget is renewed when it comes back.
//!
//! Drives the real Bun runtime (`packages/functions`). Skipped (with a
//! message) when `bun` is not on PATH.

mod common;

use std::time::Duration;

use common::{bun_available, start_runner, user, NullStore};
use pylon_functions::protocol::FnType;

#[test]
fn a_slow_nested_call_does_not_time_out_its_caller() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    // The nested query declares its own 10s timeout and takes 2.5s; the
    // caller has the global 1s idle timeout.
    let runner = start_runner(
        "nested-deadline",
        &[
            (
                "slow.ts",
                r#"export default {
  type: "query",
  timeout: 10,
  handler: async () => {
    await new Promise((r) => setTimeout(r, 2500));
    return "slow done";
  },
};
"#,
            ),
            (
                "caller.ts",
                r#"export default {
  type: "action",
  handler: async (ctx) => ({ nested: await ctx.runQuery("slow", {}) }),
};
"#,
            ),
        ],
    );
    runner.set_call_timeout(Duration::from_secs(1));

    let (value, _) = runner
        .call(
            &NullStore,
            "caller",
            FnType::Action,
            serde_json::json!({}),
            user(),
            None,
            None,
            None,
        )
        .expect("the caller outlives a slow nested call");
    assert_eq!(value["nested"], "slow done");
    runner.kill();
}
