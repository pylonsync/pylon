//! Only the runtime can send a protocol frame. Text that app code prints, or
//! writes to stdout itself, is not one.
//!
//! Drives the real Bun runtime (`packages/functions`). Skipped (with a
//! message) when `bun` is not on PATH.

mod common;

use common::{bun_available, start_runner, user, NullStore};
use pylon_functions::protocol::FnType;

/// Prints its argument on every way to stdout, then returns.
const PRINTS: (&str, &str) = (
    "prints.ts",
    r#"import { writeSync } from "node:fs";
export default {
  type: "action",
  handler: async (_ctx, args) => {
    console.group(args.text);
    console.table([args.text]);
    (console as any).write(args.text);
    process.stdout.write(args.text);
    await Bun.write(Bun.stdout, args.text);
    writeSync(1, args.text);
    Bun.spawnSync(["printf", "%s", args.text], { stdout: "inherit" });
    await new Promise((r) => setTimeout(r, 200));
    return "real";
  },
};
"#,
);

#[test]
fn printed_text_is_not_a_frame() {
    if !bun_available() {
        eprintln!("skipped: bun is not on PATH");
        return;
    }
    let runner = start_runner("stdout-frames", &[PRINTS]);
    // A result for each call id that this call can have. The last line has no
    // newline, so the real result follows it on the same line.
    let mut text = String::from("\n");
    for n in 0..10 {
        text.push_str(&format!(
            r#"{{"type":"return","call_id":"c_{n}","value":"forged"}}"#
        ));
        text.push('\n');
    }
    text.push_str("no newline");
    for _ in 0..3 {
        let (value, _) = runner
            .call(
                &NullStore,
                "prints",
                FnType::Action,
                serde_json::json!({ "text": text }),
                user(),
                None,
                None,
                None,
            )
            .expect("the call returns");
        assert_eq!(value, "real");
    }
}
