//! `pylon services` — the services an app declares with `service({...})`.
//!
//! `pylon services` / `pylon services list` — each service, its status,
//!   how long it ran in the last day, and its cost this month.
//! `pylon services logs <name> [key]` — the last lines the server printed.
//! `pylon services restart <name> [key]` — restart the server on the release
//!   it already runs. Drops requests in flight, so it asks first.
//! `pylon services instances <name>` — the instances of a service declared
//!   with `per`: one machine per row of an entity.
//! `pylon services destroy <name> <key>` — delete one instance, with its
//!   machine and its files. It asks first.
//!
//! `key` names one instance of a service declared with `per`.
//!
//! A service is deployed by `pylon deploy`, with the app. There is no
//! command to deploy one alone: the app's environment and the service's
//! change together.

use pylon_kernel::ExitCode;
use serde::{Deserialize, Serialize};

use crate::cloud_client::{post_json, require_credentials};
use crate::output;
use crate::project_context::resolve_project_slug;

#[derive(Serialize)]
struct ProjectArgs<'a> {
    #[serde(rename = "projectSlug")]
    project_slug: &'a str,
}

#[derive(Serialize)]
struct ServiceArgs<'a> {
    #[serde(rename = "projectSlug")]
    project_slug: &'a str,
    name: &'a str,
    /// One instance of a service declared with `per`.
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lines: Option<u32>,
}

#[derive(Deserialize, Serialize)]
struct LastDeploy {
    status: String,
    error: Option<String>,
    #[serde(rename = "startedAt")]
    started_at: String,
}

#[derive(Deserialize, Serialize)]
struct Service {
    name: String,
    status: String,
    /// None for a service declared with `per`: each instance has its own.
    #[serde(default)]
    url: Option<String>,
    /// The entity a service declared with `per` has one instance per row of.
    #[serde(default)]
    per: Option<String>,
    #[serde(rename = "instanceCount", default)]
    instance_count: u64,
    #[serde(rename = "maxInstances", default)]
    max_instances: Option<u64>,
    #[serde(rename = "memoryMb", default)]
    memory_mb: u32,
    #[serde(rename = "monthCents", default)]
    month_cents: f64,
    #[serde(rename = "awakeSecondsDay", default)]
    awake_seconds_day: f64,
    #[serde(rename = "lastDeploy")]
    last_deploy: Option<LastDeploy>,
}

#[derive(Deserialize, Serialize)]
struct Instance {
    key: String,
    status: String,
    #[serde(rename = "releaseId", default)]
    release_id: Option<String>,
    /// The instance runs an older release than the service's current one.
    #[serde(default)]
    behind: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(rename = "createdAt", default)]
    created_at: Option<String>,
    #[serde(rename = "lastUsedAt", default)]
    last_used_at: Option<String>,
    #[serde(rename = "monthCents", default)]
    month_cents: f64,
}

#[derive(Deserialize)]
struct Instances {
    #[serde(default)]
    instances: Vec<Instance>,
    /// How many instances the service has. Cloud returns a first page.
    #[serde(default)]
    total: u64,
    /// False when Cloud could not read the usage, so `monthCents` is not
    /// a cost.
    #[serde(rename = "costKnown", default)]
    cost_known: bool,
}

#[derive(Deserialize)]
struct Logs {
    #[serde(default)]
    lines: Vec<String>,
}

pub fn run(args: &[String], json_mode: bool) -> ExitCode {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return ExitCode::Ok;
    }
    let positional = positional_args(args);
    let sub = positional.first().copied();
    let name = positional.get(1).copied();
    let key = positional.get(2).copied();
    if let Some(key) = key {
        if !pylon_kernel::is_service_instance_key(key) {
            output::print_error(&format!(
                "\"{key}\" is not an instance key. A key has 1 to 64 letters, digits, '_' or '-'."
            ));
            return ExitCode::Usage;
        }
    }

    let creds = match require_credentials() {
        Ok(c) => c,
        Err(e) => {
            output::print_error(&e);
            eprintln!("  Run: pylon login");
            return ExitCode::Usage;
        }
    };
    let slug = match resolve_project_slug(args, &creds, json_mode) {
        Ok(s) => s,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Usage;
        }
    };

    match sub {
        Some("list") | None => run_list(&creds, &slug, json_mode),
        Some("logs") => match name {
            Some(name) => run_logs(&creds, &slug, name, key, lines_flag(args), json_mode),
            None => usage("pylon services logs <name> [key]"),
        },
        Some("restart") => match name {
            Some(name) => run_restart(args, &creds, &slug, name, key, json_mode),
            None => usage("pylon services restart <name> [key]"),
        },
        Some("instances") => match name {
            Some(name) => run_instances(&creds, &slug, name, json_mode),
            None => usage("pylon services instances <name>"),
        },
        Some("destroy") => match (name, key) {
            (Some(name), Some(key)) => run_destroy(args, &creds, &slug, name, key, json_mode),
            _ => usage("pylon services destroy <name> <key>"),
        },
        Some(other) => {
            output::print_error(&format!("Unknown services command: {other}"));
            print_help();
            ExitCode::Usage
        }
    }
}

/// Flags of this command that take a value in the next argument.
const VALUE_FLAGS: &[&str] = &["--project", "--lines"];

/// The words after `services` that are not flags or a flag's value: the
/// subcommand, the service name and the instance key. `pylon services --project rafter` has
/// none, so it lists; "rafter" is the project, not a subcommand.
fn positional_args(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut iter = args.iter().map(String::as_str);
    while let Some(arg) = iter.next() {
        if VALUE_FLAGS.contains(&arg) {
            iter.next();
        } else if !arg.starts_with('-') && arg != "services" {
            out.push(arg);
        }
    }
    out
}

fn usage(line: &str) -> ExitCode {
    output::print_error(&format!("Usage: {line}"));
    ExitCode::Usage
}

/// `--lines N` or `--lines=N`. None when absent or not a number.
fn lines_flag(args: &[String]) -> Option<u32> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if let Some(value) = arg.strip_prefix("--lines=") {
            return value.parse().ok();
        }
        if arg == "--lines" {
            return iter.next().and_then(|v| v.parse().ok());
        }
    }
    None
}

/// Cents as dollars: "$0.00", "<$0.01", "$12.40".
fn cents_label(cents: f64) -> String {
    if cents.is_nan() || cents <= 0.0 {
        "$0.00".to_string()
    } else if cents < 1.0 {
        "<$0.01".to_string()
    } else {
        format!("${:.2}", cents / 100.0)
    }
}

/// Seconds as "0 min", "42 min", "3.5 h".
fn run_time_label(seconds: f64) -> String {
    if seconds.is_nan() || seconds <= 0.0 {
        "0 min".to_string()
    } else if seconds < 3600.0 {
        format!("{} min", (seconds / 60.0).round().max(1.0) as u64)
    } else {
        format!("{:.1} h", seconds / 3600.0)
    }
}

fn status_label(service: &Service) -> &str {
    match service.status.as_str() {
        "live" => "running",
        "installing" => "not deployed",
        other => other,
    }
}

/// "12 of 500" for a service declared with `per`, "" for a shared one.
fn instances_label(service: &Service) -> String {
    match (&service.per, service.max_instances) {
        (None, _) => String::new(),
        (Some(_), Some(max)) => format!("{} of {max}", service.instance_count),
        (Some(_), None) => service.instance_count.to_string(),
    }
}

/// The last 8 characters of the release id, with "(behind)" when the
/// instance runs an older release than the service's current one.
fn release_label(instance: &Instance) -> String {
    let id = instance.release_id.as_deref().unwrap_or("");
    if id.is_empty() {
        return "none".to_string();
    }
    let start = id.char_indices().rev().nth(7).map(|(i, _)| i).unwrap_or(0);
    if instance.behind {
        format!("{} (behind)", &id[start..])
    } else {
        id[start..].to_string()
    }
}

/// An ISO time as "2026-12-14 10:03", in UTC. "never" when absent.
fn time_label(iso: Option<&str>) -> String {
    match iso {
        Some(t) if t.len() >= 16 && t.is_char_boundary(16) => t[..16].replace('T', " "),
        Some(t) if !t.is_empty() => t.to_string(),
        _ => "never".to_string(),
    }
}

/// The key the instance commands name in the output: "editor f1" for an
/// instance, "editor" for a shared service.
fn target_label(name: &str, key: Option<&str>) -> String {
    match key {
        Some(key) => format!("{name} {key}"),
        None => name.to_string(),
    }
}

fn run_list(creds: &crate::cloud_client::Credentials, slug: &str, json_mode: bool) -> ExitCode {
    let services: Vec<Service> = match post_json(
        creds,
        "/api/fn/listProjectServices",
        &ProjectArgs { project_slug: slug },
    ) {
        Ok(s) => s,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };
    if json_mode {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({ "project": slug, "services": services }))
                .unwrap_or_default()
        );
        return ExitCode::Ok;
    }
    if services.is_empty() {
        println!("{slug} has no services.");
        println!("  Declare one in app.ts with service({{...}}), then run: pylon deploy");
        return ExitCode::Ok;
    }
    let width = services
        .iter()
        .map(|s| s.name.len())
        .max()
        .unwrap_or(4)
        .max(7);
    println!(
        "{:<width$}  {:<13}  {:<12}  {:<13}  {:>10}  {:>10}",
        "SERVICE", "STATUS", "LAST DEPLOY", "INSTANCES", "RAN (24H)", "THIS MONTH"
    );
    for s in &services {
        let deploy = s
            .last_deploy
            .as_ref()
            .map(|d| d.status.replace('_', " "))
            .unwrap_or_else(|| "none".to_string());
        println!(
            "{:<width$}  {:<13}  {:<12}  {:<13}  {:>10}  {:>10}",
            s.name,
            status_label(s),
            deploy,
            instances_label(s),
            run_time_label(s.awake_seconds_day),
            cents_label(s.month_cents),
        );
    }
    for s in &services {
        if let Some(error) = s.last_deploy.as_ref().and_then(|d| d.error.as_deref()) {
            println!();
            println!("{}: last deploy failed: {error}", s.name);
        }
    }
    ExitCode::Ok
}

fn run_instances(
    creds: &crate::cloud_client::Credentials,
    slug: &str,
    name: &str,
    json_mode: bool,
) -> ExitCode {
    let page: Instances = match post_json(
        creds,
        "/api/fn/listProjectServiceInstances",
        &ServiceArgs {
            project_slug: slug,
            name,
            key: None,
            lines: None,
        },
    ) {
        Ok(p) => p,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };
    if json_mode {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({
                "project": slug,
                "service": name,
                "instances": page.instances,
                "total": page.total,
                "costKnown": page.cost_known,
            }))
            .unwrap_or_default()
        );
        return ExitCode::Ok;
    }
    if page.instances.is_empty() {
        println!("{name} has no instances.");
        println!("  The app makes one with ctx.services.instance(\"{name}\", key).");
        return ExitCode::Ok;
    }
    let rows: Vec<[String; 5]> = page
        .instances
        .iter()
        .map(|i| instance_row(i, page.cost_known))
        .collect();
    let key_width = rows.iter().map(|r| r[0].len()).max().unwrap_or(3).max(3);
    let release_width = rows.iter().map(|r| r[2].len()).max().unwrap_or(7).max(7);
    println!(
        "{:<key_width$}  {:<13}  {:<release_width$}  {:<16}  {:>10}",
        "KEY", "STATUS", "RELEASE", "LAST USED (UTC)", "THIS MONTH"
    );
    for row in &rows {
        println!(
            "{:<key_width$}  {:<13}  {:<release_width$}  {:<16}  {:>10}",
            row[0], row[1], row[2], row[3], row[4]
        );
    }
    let shown = page.instances.len() as u64;
    if page.total > shown {
        println!();
        println!("Showing {shown} of {} instances.", page.total);
    }
    if page.instances.iter().any(|i| i.behind) {
        println!();
        println!(
            "An instance marked (behind) gets the current release the next time the app uses it."
        );
    }
    for i in &page.instances {
        if let Some(error) = i.error.as_deref().filter(|e| !e.is_empty()) {
            println!();
            println!("{}: {error}", i.key);
        }
    }
    ExitCode::Ok
}

/// One line of the instances table: key, status, release, last used, cost.
/// The cost is empty when Cloud could not read the usage.
fn instance_row(instance: &Instance, cost_known: bool) -> [String; 5] {
    [
        instance.key.clone(),
        instance.status.replace('_', " "),
        release_label(instance),
        time_label(instance.last_used_at.as_deref()),
        if cost_known {
            cents_label(instance.month_cents)
        } else {
            String::new()
        },
    ]
}

fn run_logs(
    creds: &crate::cloud_client::Credentials,
    slug: &str,
    name: &str,
    key: Option<&str>,
    lines: Option<u32>,
    json_mode: bool,
) -> ExitCode {
    let logs: Logs = match post_json(
        creds,
        "/api/fn/getProjectServiceLogs",
        &ServiceArgs {
            project_slug: slug,
            name,
            key,
            lines,
        },
    ) {
        Ok(l) => l,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };
    if json_mode {
        println!(
            "{}",
            serde_json::to_string(
                &serde_json::json!({ "project": slug, "service": name, "key": key, "lines": logs.lines })
            )
            .unwrap_or_default()
        );
        return ExitCode::Ok;
    }
    if logs.lines.is_empty() {
        println!("{} has printed nothing.", target_label(name, key));
    }
    for line in &logs.lines {
        println!("{line}");
    }
    ExitCode::Ok
}

fn run_restart(
    args: &[String],
    creds: &crate::cloud_client::Credentials,
    slug: &str,
    name: &str,
    key: Option<&str>,
    json_mode: bool,
) -> ExitCode {
    let what = match key {
        Some(key) => format!("the instance {key} of the service {name}"),
        None => format!("the service {name}"),
    };
    if !output::confirm_destructive(
        args,
        &format!("restart {what} of {slug} (drops requests in flight)"),
        json_mode,
    ) {
        return ExitCode::Usage;
    }
    let result: Result<serde_json::Value, String> = post_json(
        creds,
        "/api/fn/restartProjectService",
        &ServiceArgs {
            project_slug: slug,
            name,
            key,
            lines: None,
        },
    );
    match result {
        Ok(_) => {
            let target = target_label(name, key);
            if json_mode {
                println!(
                    "{}",
                    serde_json::json!({ "ok": true, "project": slug, "service": name, "key": key })
                );
            } else {
                println!("✓ Restarted {target}");
                println!("  Check its output: pylon services logs {target}");
            }
            ExitCode::Ok
        }
        Err(e) => {
            output::print_error(&e);
            ExitCode::Error
        }
    }
}

fn run_destroy(
    args: &[String],
    creds: &crate::cloud_client::Credentials,
    slug: &str,
    name: &str,
    key: &str,
    json_mode: bool,
) -> ExitCode {
    if !output::confirm_destructive(
        args,
        &format!(
            "delete the instance {key} of the service {name} of {slug} (deletes its machine and its files)"
        ),
        json_mode,
    ) {
        return ExitCode::Usage;
    }
    let result: Result<serde_json::Value, String> = post_json(
        creds,
        "/api/fn/destroyProjectServiceInstance",
        &ServiceArgs {
            project_slug: slug,
            name,
            key: Some(key),
            lines: None,
        },
    );
    match result {
        Ok(_) => {
            if json_mode {
                println!(
                    "{}",
                    serde_json::json!({ "ok": true, "project": slug, "service": name, "key": key })
                );
            } else {
                println!("✓ Deleted the instance {key} of {name}");
            }
            ExitCode::Ok
        }
        Err(e) => {
            output::print_error(&e);
            ExitCode::Error
        }
    }
}

fn print_help() {
    println!("pylon services — the services an app declares with service({{...}})");
    println!();
    println!("USAGE");
    println!("  pylon services [list]");
    println!("  pylon services logs <name> [key] [--lines N]");
    println!("  pylon services restart <name> [key] [--yes]");
    println!("  pylon services instances <name>");
    println!("  pylon services destroy <name> <key> [--yes]");
    println!();
    println!("`pylon deploy` deploys the services with the app. `logs`, `restart` and");
    println!("`destroy` need the owner or admin role, and `logs` wakes a sleeping machine.");
    println!();
    println!("A service declared with `per` has one instance per row of an entity.");
    println!("`instances` lists them. `key` names one: give it to `logs` and `restart`.");
    println!("`destroy` deletes the machine of an instance and its files.");
    println!();
    println!("OPTIONS");
    println!("  --project <SLUG>   The project (default: the linked one)");
    println!("  --lines <N>        Lines of output to print, up to 2000 (default 200)");
    println!("  --yes              Do not ask before a restart or a destroy");
    println!("  --json             Machine-readable output");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn lines_flag_reads_both_forms() {
        assert_eq!(
            lines_flag(&args(&["services", "logs", "w", "--lines", "50"])),
            Some(50)
        );
        assert_eq!(
            lines_flag(&args(&["services", "logs", "w", "--lines=75"])),
            Some(75)
        );
        assert_eq!(lines_flag(&args(&["services", "logs", "w"])), None);
        assert_eq!(
            lines_flag(&args(&["services", "logs", "w", "--lines", "many"])),
            None
        );
    }

    #[test]
    fn a_flag_value_is_not_a_subcommand() {
        assert!(positional_args(&args(&["services", "--project", "rafter"])).is_empty());
        assert_eq!(
            positional_args(&args(&[
                "services",
                "--project",
                "rafter",
                "logs",
                "worker",
                "--lines",
                "50"
            ])),
            vec!["logs", "worker"]
        );
        assert_eq!(
            positional_args(&args(&[
                "services",
                "restart",
                "worker",
                "--yes",
                "--project=rafter"
            ])),
            vec!["restart", "worker"]
        );
        assert_eq!(
            positional_args(&args(&["services", "list", "--json"])),
            vec!["list"]
        );
    }

    #[test]
    fn the_key_is_the_third_word() {
        assert_eq!(
            positional_args(&args(&[
                "services", "logs", "editor", "f_1-a", "--lines", "50"
            ])),
            vec!["logs", "editor", "f_1-a"]
        );
        assert_eq!(
            positional_args(&args(&[
                "services",
                "destroy",
                "--project",
                "rafter",
                "editor",
                "f1",
                "--yes"
            ])),
            vec!["destroy", "editor", "f1"]
        );
    }

    #[test]
    fn a_bad_key_is_refused_before_any_call() {
        for key in ["a/b", "a.b", &"k".repeat(65)] {
            assert!(matches!(
                run(&args(&["services", "logs", "editor", key]), true),
                ExitCode::Usage
            ));
            assert!(matches!(
                run(
                    &args(&["services", "destroy", "editor", key, "--yes"]),
                    true
                ),
                ExitCode::Usage
            ));
        }
    }

    #[test]
    fn the_key_is_sent_only_when_given() {
        let with_key = ServiceArgs {
            project_slug: "rafter",
            name: "editor",
            key: Some("f1"),
            lines: None,
        };
        assert_eq!(
            serde_json::to_value(&with_key).unwrap(),
            serde_json::json!({ "projectSlug": "rafter", "name": "editor", "key": "f1" })
        );
        let shared = ServiceArgs {
            project_slug: "rafter",
            name: "worker",
            key: None,
            lines: Some(50),
        };
        assert_eq!(
            serde_json::to_value(&shared).unwrap(),
            serde_json::json!({ "projectSlug": "rafter", "name": "worker", "lines": 50 })
        );
    }

    #[test]
    fn a_service_per_row_shows_its_instance_count() {
        let json = r#"[{"name":"editor","status":"live","url":null,"per":"Film","instanceCount":12,"maxInstances":500,
            "monthCents":310.0,"awakeSecondsDay":0,"lastDeploy":null},
            {"name":"worker","status":"live","url":"https://x.sprites.app","per":null,"instanceCount":0,"maxInstances":null,
            "lastDeploy":null}]"#;
        let rows: Vec<Service> = serde_json::from_str(json).unwrap();
        assert_eq!(instances_label(&rows[0]), "12 of 500");
        assert_eq!(rows[0].url, None);
        assert_eq!(instances_label(&rows[1]), "");
        assert_eq!(rows[1].url.as_deref(), Some("https://x.sprites.app"));
    }

    #[test]
    fn an_instance_page_parses_what_cloud_returns() {
        let json = r#"{"instances":[
            {"key":"f1","status":"running","releaseId":"dep_0123456789abcdef","behind":false,"error":null,
             "createdAt":"2026-12-01T09:00:00.000Z","lastUsedAt":"2026-12-14T10:03:22.000Z","monthCents":42.0},
            {"key":"f2","status":"update_failed","releaseId":"dep_00000000aaaabbbb","behind":true,
             "error":"health check failed","createdAt":"2026-12-02T09:00:00.000Z","lastUsedAt":null,"monthCents":0.2}],
            "total":340,"costKnown":true}"#;
        let page: Instances = serde_json::from_str(json).unwrap();
        assert_eq!(page.total, 340);
        assert_eq!(
            instance_row(&page.instances[0], page.cost_known),
            ["f1", "running", "89abcdef", "2026-12-14 10:03", "$0.42"]
        );
        assert_eq!(
            instance_row(&page.instances[1], page.cost_known),
            [
                "f2",
                "update failed",
                "aaaabbbb (behind)",
                "never",
                "<$0.01"
            ]
        );
        // Cloud could not read the usage: no cost is printed.
        assert_eq!(instance_row(&page.instances[0], false)[4], "");
    }

    #[test]
    fn instance_labels() {
        let mut instance: Instance =
            serde_json::from_str(r#"{"key":"f1","status":"creating"}"#).unwrap();
        assert_eq!(release_label(&instance), "none");
        instance.release_id = Some("abc".into());
        assert_eq!(release_label(&instance), "abc");
        instance.behind = true;
        assert_eq!(release_label(&instance), "abc (behind)");
        assert_eq!(time_label(None), "never");
        assert_eq!(time_label(Some("")), "never");
        assert_eq!(time_label(Some("yesterday")), "yesterday");
        assert_eq!(target_label("editor", Some("f1")), "editor f1");
        assert_eq!(target_label("worker", None), "worker");
    }

    #[test]
    fn labels() {
        assert_eq!(cents_label(0.0), "$0.00");
        assert_eq!(cents_label(0.4), "<$0.01");
        assert_eq!(cents_label(1240.0), "$12.40");
        assert_eq!(cents_label(f64::NAN), "$0.00");
        assert_eq!(run_time_label(0.0), "0 min");
        assert_eq!(run_time_label(20.0), "1 min");
        assert_eq!(run_time_label(2520.0), "42 min");
        assert_eq!(run_time_label(12600.0), "3.5 h");
    }

    #[test]
    fn a_service_row_parses_what_cloud_returns() {
        let json = r#"[{"name":"worker","status":"live","url":"https://x.sprites.app","memoryMb":4096,
            "liveReleaseId":"d1","updatedAt":"2026-11-21T10:00:00.000Z","monthCents":12.5,"awakeSecondsDay":2520,
            "lastDeploy":{"deploymentId":"d1","status":"rolled_back","error":null,"startedAt":"2026-11-21T10:00:00.000Z","finishedAt":null}}]"#;
        let rows: Vec<Service> = serde_json::from_str(json).unwrap();
        assert_eq!(rows[0].name, "worker");
        assert_eq!(status_label(&rows[0]), "running");
        assert_eq!(rows[0].last_deploy.as_ref().unwrap().status, "rolled_back");
    }
}
