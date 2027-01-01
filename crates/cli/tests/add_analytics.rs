//! `pylon add analytics` in a new app, and in an app that has a relay.

use std::path::{Path, PathBuf};
use std::process::Command;

const RELAY: &str = "functions/ingestEvent.ts";

/// A relay that sends the visitor only in headers that Cloudflare replaces.
const OLD_RELAY: &str = r#"import { action } from "@pylonsync/functions";
const UPSTREAM = "https://analytics.stack0.dev/api/fn/ingestEvent";
const FORWARD = ["user-agent", "x-forwarded-for", "cf-ipcountry"];
"#;

fn app(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("add-analytics-{name}-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("functions")).unwrap();
    std::fs::write(dir.join("app.ts"), "").unwrap();
    dir
}

fn add(dir: &Path, extra: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_pylon"))
        .args(["add", "analytics", "--site-key", "k1"])
        .args(extra)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn a_new_app_gets_the_current_relay() {
    let dir = app("new");
    let first = add(&dir, &[]);
    assert!(first.contains("wrote    functions"), "{first}");
    let relay = std::fs::read_to_string(dir.join(RELAY)).unwrap();
    assert!(relay.contains("x-stack0-visitor-ip"));

    // The command does not call its own output old.
    let second = add(&dir, &[]);
    assert!(second.contains("kept     functions"), "{second}");
    assert!(!second.contains("old relay"), "{second}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_old_relay_is_kept_and_the_update_steps_are_printed() {
    let dir = app("old");
    std::fs::write(dir.join(RELAY), OLD_RELAY).unwrap();

    let text = add(&dir, &[]);
    assert!(text.contains("is an old relay"), "{text}");
    assert!(text.contains("pylon add analytics --site-key k1"), "{text}");
    let json: serde_json::Value = serde_json::from_str(&add(&dir, &["--json"])).unwrap();
    assert_eq!(json["relayOutdated"], true, "{json}");
    assert_eq!(std::fs::read_to_string(dir.join(RELAY)).unwrap(), OLD_RELAY);

    // The printed steps give the current relay.
    std::fs::remove_file(dir.join(RELAY)).unwrap();
    let json: serde_json::Value = serde_json::from_str(&add(&dir, &["--json"])).unwrap();
    assert_eq!(json["relayOutdated"], false, "{json}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_relay_of_your_own_is_not_called_old() {
    let dir = app("own");
    for relay in [
        "const UPSTREAM = process.env.MY_COLLECTOR;\n".to_string(),
        // Header names have no case.
        format!("{OLD_RELAY}headers[\"X-Stack0-Visitor-IP\"] = ip;\n"),
    ] {
        std::fs::write(dir.join(RELAY), relay).unwrap();
        let json: serde_json::Value = serde_json::from_str(&add(&dir, &["--json"])).unwrap();
        assert_eq!(json["relayOutdated"], false, "{json}");
    }
    std::fs::remove_dir_all(&dir).ok();
}
