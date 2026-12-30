//! `ctx.auth.providerToken` can wait for a sign-in provider. Other calls that
//! use the same hook do not wait for it.
//!
//! Drives the real Bun runtime. Skipped (with a message) when `bun` is not on
//! PATH.

mod common;

use std::sync::{Arc, Barrier};

use common::{bun_available, start_runner, user, NullStore};
use pylon_functions::protocol::FnType;

#[test]
fn provider_requests_of_two_calls_run_at_the_same_time() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let runner = Arc::new(start_runner(
        "auth-op",
        &[(
            "token.ts",
            r#"export default {
  type: "action",
  handler: (ctx) => ctx.auth.providerToken("google"),
};
"#,
        )],
    ));
    // Each hook call waits until both have started.
    let both = Arc::new(Barrier::new(2));
    runner.set_auth_op_hook(Box::new(move |_, user_id| {
        both.wait();
        Ok(serde_json::json!({ "user": user_id }))
    }));
    let (done, results) = std::sync::mpsc::channel();
    for _ in 0..2 {
        let runner = Arc::clone(&runner);
        let done = done.clone();
        std::thread::spawn(move || {
            let result = runner.call(
                &NullStore,
                "token",
                FnType::Action,
                serde_json::json!({}),
                user(),
                None,
                None,
                None,
            );
            let _ = done.send(result.map(|(value, _)| value));
        });
    }
    for _ in 0..2 {
        let value = results
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("the calls do not wait for each other")
            .expect("the call succeeds");
        assert_eq!(value["user"], "u1");
    }
    runner.kill();
}
