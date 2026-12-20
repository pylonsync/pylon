//! `pylon projects` — list / create / use / current.
//!
//! `pylon projects list` — every project the user can see, grouped by
//!   org. Output as a numbered table or JSON.
//! `pylon projects create [slug]` — create + provision a project on
//!   Pylon Cloud, wait for it to come up, and pin it as the local
//!   context. Without a slug it uses the folder name, with a short
//!   suffix when that name is taken. The whole agent path (`pylon login --code` → create →
//!   deploy) runs without touching the dashboard.
//! `pylon projects use <slug>` — pin a slug to `.pylon/project` so
//!   subsequent commands (secrets, logs, deploy, ...) auto-target it.
//! `pylon projects current` — print the currently-set slug + how it
//!   was resolved (file / env / flag).

use std::time::{Duration, Instant};

use pylon_kernel::ExitCode;
use serde::Deserialize;

use crate::cloud_client::{
    dashboard_url, post_json, post_json_detailed, require_credentials, CloudError, Credentials,
};
use crate::commands::cloud_orgs::{ensure_org, list_orgs, OrgChoice, OrgRow};
use crate::output;
use crate::project_context::{clear_context_file, write_context_file};

/// System hostname suffix for projects on Stack0 Cloud.
const HOSTED_APP_DOMAIN: &str = "stack0.app";

fn hosted_project_url(slug: &str) -> String {
    format!("https://{slug}.{HOSTED_APP_DOMAIN}")
}

#[derive(Deserialize)]
struct ProjectRow {
    slug: String,
    name: String,
    #[serde(rename = "orgSlug")]
    org_slug: Option<String>,
}

pub fn run(args: &[String], json_mode: bool) -> ExitCode {
    let positional: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-') && *a != "projects")
        .map(|s| s.as_str())
        .collect();

    match positional.first().copied() {
        Some("list") | None => run_list(json_mode),
        Some("create") => run_create(args, json_mode),
        Some("use") => run_use(positional.get(1).copied(), json_mode),
        Some("current") => run_current(json_mode),
        // Hidden alias so the projects subcommand tree still has a
        // link verb for users who muscle-memory it there. Delegates
        // to the top-level `pylon link` orchestrator (not advertised
        // in `pylon projects` help — the canonical surface is `pylon
        // link` and the docs point there).
        Some("link") => crate::commands::link::run(args, json_mode),
        Some(sub) => {
            output::print_error(&format!("unknown subcommand: \"{sub}\""));
            eprintln!("Usage: pylon projects [list|create <slug>|use <slug>|current]");
            ExitCode::Usage
        }
    }
}

fn run_list(json_mode: bool) -> ExitCode {
    let creds = match require_credentials() {
        Ok(c) => c,
        Err(e) => {
            output::print_error(&e);
            eprintln!("  Run: pylon login");
            return ExitCode::Usage;
        }
    };
    let projects: Vec<ProjectRow> = match post_json(&creds, "/api/fn/listMyProjectsForCli", &()) {
        Ok(p) => p,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };
    if json_mode {
        let out = serde_json::json!({
            "projects": projects.iter().map(|p| serde_json::json!({
                "slug": p.slug,
                "name": p.name,
                "orgSlug": p.org_slug,
            })).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string(&out).unwrap_or_default());
        return ExitCode::Ok;
    }
    if projects.is_empty() {
        println!("No projects yet.");
        println!("  Create one: pylon projects create <slug>");
        return ExitCode::Ok;
    }
    // Column widths sized to the longest entry. Single pass so we
    // don't reformat per-project on rapid CLI calls.
    let org_w = projects
        .iter()
        .map(|p| p.org_slug.as_deref().unwrap_or("?").len())
        .max()
        .unwrap_or(3)
        .max(3);
    let slug_w = projects
        .iter()
        .map(|p| p.slug.len())
        .max()
        .unwrap_or(4)
        .max(4);
    println!("{:<o$}  {:<s$}  NAME", "ORG", "SLUG", o = org_w, s = slug_w);
    for p in &projects {
        let org = p.org_slug.as_deref().unwrap_or("?");
        println!(
            "{:<o$}  {:<s$}  {}",
            org,
            p.slug,
            p.name,
            o = org_w,
            s = slug_w
        );
    }
    ExitCode::Ok
}

/// Arguments to `pylon projects create`, parsed by hand because the
/// shared `collect_positional` filter in `run()` doesn't know about
/// this subcommand's value flags (`--name "My App"` would leak
/// "My App" in as a positional).
#[derive(Debug, PartialEq)]
struct CreateOpts {
    /// `None`: use the folder name (see `run_create`).
    slug: Option<String>,
    name: Option<String>,
    org: Option<String>,
    region: Option<String>,
    database: Option<String>,
    wait: bool,
}

fn parse_create_opts(args: &[String]) -> Result<CreateOpts, String> {
    const VALUE_FLAGS: &[&str] = &["--name", "--org", "--region", "--db", "--database"];

    let mut slug: Option<String> = None;
    let mut name = None;
    let mut org = None;
    let mut region = None;
    let mut database = None;
    let mut wait = true;
    // Skip the `projects` + `create` tokens once each; a bare token
    // after that is the slug.
    let mut skipped_projects = false;
    let mut skipped_create = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if !skipped_projects && a == "projects" {
            skipped_projects = true;
            i += 1;
            continue;
        }
        if !skipped_create && a == "create" {
            skipped_create = true;
            i += 1;
            continue;
        }
        if let Some((flag, value)) = a.split_once('=') {
            if VALUE_FLAGS.contains(&flag) {
                assign_create_flag(
                    flag,
                    value.to_string(),
                    &mut name,
                    &mut org,
                    &mut region,
                    &mut database,
                )?;
                i += 1;
                continue;
            }
        }
        if VALUE_FLAGS.contains(&a) {
            let Some(value) = args.get(i + 1) else {
                return Err(format!("{a} requires a value"));
            };
            assign_create_flag(
                a,
                value.clone(),
                &mut name,
                &mut org,
                &mut region,
                &mut database,
            )?;
            i += 2;
            continue;
        }
        match a {
            "--no-wait" => wait = false,
            "--wait" => wait = true,
            // Global flags handled elsewhere in the CLI.
            "--json" | "-j" => {}
            _ if a.starts_with('-') => {
                return Err(format!("unknown flag: {a}"));
            }
            _ => {
                if slug.is_some() {
                    return Err(format!("unexpected argument: \"{a}\""));
                }
                slug = Some(a.to_string());
            }
        }
        i += 1;
    }

    let slug = slug.map(|s| s.trim().to_lowercase());
    if let Some(slug) = &slug {
        if !valid_slug(slug) {
            return Err(format!(
                "invalid slug \"{slug}\" — lowercase letters/numbers/dashes, 2–40 chars, must start with a letter or number"
            ));
        }
    }
    if let Some(db) = &database {
        if db != "sqlite" && db != "postgres" {
            return Err(format!(
                "--db must be \"sqlite\" or \"postgres\", got \"{db}\""
            ));
        }
    }

    let org = org
        .map(|o| crate::commands::cloud_orgs::org_slug_arg(&o))
        .transpose()?;

    Ok(CreateOpts {
        slug,
        name,
        org,
        region,
        database,
        wait,
    })
}

fn assign_create_flag(
    flag: &str,
    value: String,
    name: &mut Option<String>,
    org: &mut Option<String>,
    region: &mut Option<String>,
    database: &mut Option<String>,
) -> Result<(), String> {
    let slot = match flag {
        "--name" => name,
        "--org" => org,
        "--region" => region,
        "--db" | "--database" => database,
        _ => return Err(format!("unknown flag: {flag}")),
    };
    if slot.is_some() {
        return Err(format!("{flag} passed twice"));
    }
    *slot = Some(value);
    Ok(())
}

/// Mirror of the server-side slug rule in createProject
/// (`^[a-z0-9][a-z0-9-]{1,39}$`) so typos fail fast with a local
/// message instead of a request round-trip.
fn valid_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    if bytes.len() < 2 || bytes.len() > 40 {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// A project slug from a folder name: lowercase letters, digits and dashes,
/// 2–40 chars, starting with a letter or digit.
pub(crate) fn slug_from_dir_name(name: &str) -> String {
    let lowered: String = name
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let mut collapsed = lowered;
    while collapsed.contains("--") {
        collapsed = collapsed.replace("--", "-");
    }
    let trimmed = collapsed.trim_matches('-');
    let capped: String = trimmed.chars().take(40).collect();
    let capped = capped.trim_matches('-').to_string();
    if capped.len() < 2 {
        "app".to_string()
    } else {
        capped
    }
}

/// The slug for the current directory's name.
pub(crate) fn current_dir_slug() -> String {
    let dir = std::env::current_dir().ok();
    let name = dir
        .as_deref()
        .and_then(|d| d.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("app");
    slug_from_dir_name(name)
}

/// `base` plus a dash and four random letters or digits, kept within 40 chars.
fn slug_with_suffix(base: &str, rng: &mut impl rand::Rng) -> String {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let stem: String = base.chars().take(35).collect();
    let stem = stem.trim_end_matches('-');
    let suffix: String = (0..4)
        .map(|_| CHARS[rng.gen_range(0..CHARS.len())] as char)
        .collect();
    format!("{stem}-{suffix}")
}

/// Slugs are global across Cloud, so a folder name like `my-app` is often
/// taken. Tries this many suffixed slugs before giving up.
const SUFFIX_ATTEMPTS: usize = 5;

pub(crate) struct NewProject<'a> {
    pub org_id: &'a str,
    pub name: &'a str,
    pub slug: &'a str,
    /// The slug came from the folder name, not from the user: when it is
    /// taken or reserved, add a suffix instead of failing.
    pub slug_from_folder: bool,
    pub region: Option<&'a str>,
    pub database: Option<&'a str>,
}

/// Create the project through createProject. See `NewProject::slug_from_folder`.
pub(crate) fn create_project(
    creds: &Credentials,
    project: &NewProject,
) -> Result<CreatedProject, CloudError> {
    #[derive(serde::Serialize)]
    struct CreateArgs<'a> {
        #[serde(rename = "orgId")]
        org_id: &'a str,
        name: &'a str,
        slug: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        region: Option<&'a str>,
        #[serde(rename = "databaseKind", skip_serializing_if = "Option::is_none")]
        database_kind: Option<&'a str>,
    }
    let mut rng = rand::thread_rng();
    let mut slug = project.slug.to_string();
    let mut attempt = 0;
    loop {
        let result = post_json_detailed(
            creds,
            "/api/fn/createProject",
            &CreateArgs {
                org_id: project.org_id,
                name: project.name,
                slug: &slug,
                region: project.region,
                database_kind: project.database,
            },
        );
        match result {
            Err(e)
                if project.slug_from_folder
                    && attempt < SUFFIX_ATTEMPTS
                    && (e.is("SLUG_TAKEN") || e.is("RESERVED_SLUG")) =>
            {
                attempt += 1;
                slug = slug_with_suffix(project.slug, &mut rng);
            }
            other => return other,
        }
    }
}

/// A failed create, with the next step for the two errors a new account
/// meets: no plan yet, and a slug someone else has.
pub(crate) fn create_failure_text(
    err: &CloudError,
    org_slug: &str,
    slug_from_folder: bool,
) -> String {
    let mut text = format!("Create failed: {}", err.message);
    if err.is("QUOTA_EXCEEDED") {
        text.push_str(&format!(
            "\n  Subscribe to deploy: pylon billing upgrade\n  Or open: {}/dashboard/orgs/{org_slug}/billing",
            dashboard_url()
        ));
    } else if err.is("SLUG_TAKEN") && !slug_from_folder {
        text.push_str("\n  Pick another name, or leave it out to use this folder's name.");
    }
    text
}

fn print_orgs(orgs: &[OrgRow]) {
    if orgs.is_empty() {
        return;
    }
    eprintln!("  Your orgs:");
    for o in orgs {
        eprintln!("    {}  ({})", o.slug, o.name);
    }
}

#[derive(Deserialize)]
#[allow(dead_code)]
pub(crate) struct CreatedProject {
    pub id: String,
    pub slug: String,
}

#[derive(Deserialize)]
struct ProjectStatusRow {
    status: String,
    #[serde(rename = "errorMessage")]
    error_message: Option<String>,
}

fn run_create(args: &[String], json_mode: bool) -> ExitCode {
    let opts = match parse_create_opts(args) {
        Ok(o) => o,
        Err(e) => {
            output::print_error(&e);
            eprintln!(
                "Usage: pylon projects create [slug] [--name <name>] [--org <org-slug>] [--region <region>] [--db sqlite|postgres] [--no-wait]"
            );
            return ExitCode::Usage;
        }
    };
    let creds = match require_credentials() {
        Ok(c) => c,
        Err(e) => {
            output::print_error(&e);
            eprintln!("  Run: pylon login");
            return ExitCode::Usage;
        }
    };

    // Resolve the target org. The server enforces membership again on
    // create; this lookup exists so slugs stay the user-facing
    // currency and single-org users never have to think about orgs.
    // An account with no org is offered one (see cloud_orgs::ensure_org).
    let org: OrgRow = match &opts.org {
        Some(wanted) => {
            let orgs = match list_orgs(&creds) {
                Ok(o) => o,
                Err(e) => {
                    output::print_error(&e);
                    return ExitCode::Error;
                }
            };
            if orgs.is_empty() {
                output::print_error(&crate::commands::cloud_orgs::no_org_text_for_slug(wanted));
                return ExitCode::Error;
            }
            match orgs.iter().find(|o| &o.slug == wanted) {
                Some(o) => o.clone(),
                None => {
                    output::print_error(&format!(
                        "You're not a member of an org with slug \"{wanted}\"."
                    ));
                    print_orgs(&orgs);
                    return ExitCode::Usage;
                }
            }
        }
        None => match ensure_org(&creds, json_mode) {
            Ok(OrgChoice::One(o)) => o,
            Ok(OrgChoice::Several(orgs)) => {
                output::print_error("You belong to multiple orgs — pass --org <slug>.");
                print_orgs(&orgs);
                return ExitCode::Usage;
            }
            Err(e) => {
                output::print_error(&e);
                return ExitCode::Error;
            }
        },
    };

    let slug_from_folder = opts.slug.is_none();
    let slug = opts.slug.clone().unwrap_or_else(current_dir_slug);
    let name = opts.name.clone().unwrap_or_else(|| slug.clone());
    let created = match create_project(
        &creds,
        &NewProject {
            org_id: &org.id,
            name: &name,
            slug: &slug,
            slug_from_folder,
            region: opts.region.as_deref(),
            database: opts.database.as_deref(),
        },
    ) {
        Ok(c) => c,
        Err(e) => {
            output::print_error(&create_failure_text(&e, &org.slug, slug_from_folder));
            return ExitCode::Error;
        }
    };

    // Link the new project to this directory right away (same as
    // `pylon projects use`) so a follow-up `pylon deploy` targets it
    // even if the caller skips or aborts the provisioning wait.
    let context_path = write_context_file(&created.slug).ok();

    if !json_mode {
        println!(
            "✓ Project {} created in org {} — provisioning...",
            created.slug, org.slug
        );
        if let Some(p) = &context_path {
            println!(
                "  Context set: {} (pylon commands now target it)",
                p.display()
            );
        }
    }

    let url = hosted_project_url(&created.slug);
    if !opts.wait {
        if json_mode {
            let out = serde_json::json!({
                "ok": true,
                "slug": created.slug,
                "org": org.slug,
                "status": "provisioning",
                "url": url,
            });
            println!("{}", serde_json::to_string(&out).unwrap_or_default());
        } else {
            println!("  Not waiting (--no-wait). Check progress: pylon status");
            println!("  URL once live: {url}");
        }
        return ExitCode::Ok;
    }

    // Poll until the machine reports running. SQLite projects come up
    // in well under a minute; Postgres adds a PlanetScale provision
    // ahead of the machine boot, so give it a longer leash.
    let deadline = if opts.database.as_deref() == Some("postgres") {
        Duration::from_secs(600)
    } else {
        Duration::from_secs(300)
    };
    let started = Instant::now();
    let mut last_status = String::from("provisioning");
    loop {
        if started.elapsed() > deadline {
            let msg = format!(
                "Timed out after {}s — the project is still \"{last_status}\". It may finish on its own; check `pylon projects list` or the dashboard.",
                deadline.as_secs()
            );
            if json_mode {
                let out = serde_json::json!({
                    "ok": false,
                    "slug": created.slug,
                    "org": org.slug,
                    "status": last_status,
                    "error": msg,
                });
                println!("{}", serde_json::to_string(&out).unwrap_or_default());
            } else {
                output::print_error(&msg);
            }
            return ExitCode::Error;
        }
        std::thread::sleep(Duration::from_secs(3));

        #[derive(serde::Serialize)]
        struct StatusArgs<'a> {
            slug: &'a str,
        }
        let row: ProjectStatusRow = match post_json(
            &creds,
            "/api/fn/getProjectForCli",
            &StatusArgs {
                slug: &created.slug,
            },
        ) {
            Ok(r) => r,
            // Transient poll failures (network blip, control-plane
            // deploy) shouldn't kill a create that already succeeded —
            // keep polling until the deadline decides.
            Err(_) => continue,
        };
        if row.status != last_status {
            if !json_mode {
                println!("  status: {}", row.status);
            }
            last_status = row.status.clone();
        }
        match row.status.as_str() {
            "running" => {
                if json_mode {
                    let out = serde_json::json!({
                        "ok": true,
                        "slug": created.slug,
                        "org": org.slug,
                        "status": "running",
                        "url": url,
                    });
                    println!("{}", serde_json::to_string(&out).unwrap_or_default());
                } else {
                    // "is live" used to go here, which was not true yet: the
                    // machine runs, but it holds no app. It boots, hits
                    // START_ENTRY_NOT_FOUND on the missing app.ts, and Fly
                    // gives up after ten restarts — so the URL printed below
                    // hangs rather than answering, until the first deploy
                    // lands. Say what actually happened and mark the URL.
                    println!(
                        "✓ Project {} provisioned ({}s)",
                        created.slug,
                        started.elapsed().as_secs()
                    );
                    println!("  URL:  {url}  (serves once you deploy)");
                    println!("  Next: pylon deploy");
                }
                return ExitCode::Ok;
            }
            "error" => {
                let reason = row
                    .error_message
                    .unwrap_or_else(|| "provisioning failed (no detail recorded)".to_string());
                if json_mode {
                    let out = serde_json::json!({
                        "ok": false,
                        "slug": created.slug,
                        "org": org.slug,
                        "status": "error",
                        "error": reason,
                    });
                    println!("{}", serde_json::to_string(&out).unwrap_or_default());
                } else {
                    output::print_error(&format!("Provisioning failed: {reason}"));
                }
                return ExitCode::Error;
            }
            _ => {}
        }
    }
}

fn run_use(slug_arg: Option<&str>, json_mode: bool) -> ExitCode {
    let slug = match slug_arg {
        Some(s) => s.trim(),
        None => {
            output::print_error("Usage: pylon projects use <slug>");
            eprintln!("  Or pass an empty slug to clear: pylon projects use \"\"");
            return ExitCode::Usage;
        }
    };
    if slug.is_empty() {
        // Clear the context.
        match clear_context_file() {
            Ok(true) => {
                if json_mode {
                    println!("{{\"ok\":true,\"cleared\":true}}");
                } else {
                    println!("✓ Cleared project context.");
                }
                ExitCode::Ok
            }
            Ok(false) => {
                if json_mode {
                    println!("{{\"ok\":true,\"cleared\":false}}");
                } else {
                    println!("No project context was set.");
                }
                ExitCode::Ok
            }
            Err(e) => {
                output::print_error(&format!("Failed to clear context: {e}"));
                ExitCode::Error
            }
        }
    } else {
        // Validate the slug against the cloud BEFORE persisting it.
        // Without this a typo silently writes a bad context that fails
        // every subsequent command with "Could not resolve project" —
        // the user thinks they're targeting `my-app` but every secret
        // they set goes nowhere.
        let creds = match require_credentials() {
            Ok(c) => c,
            Err(e) => {
                output::print_error(&e);
                eprintln!("  Run: pylon login");
                return ExitCode::Usage;
            }
        };
        #[derive(serde::Serialize)]
        struct Args<'a> {
            slug: &'a str,
        }
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct ValidateOut {
            id: String,
        }
        if let Err(e) = crate::cloud_client::post_json::<_, ValidateOut>(
            &creds,
            "/api/fn/getProjectForCli",
            &Args { slug },
        ) {
            output::print_error(&format!("Could not verify project \"{slug}\": {e}"));
            eprintln!("  List available projects: pylon projects list");
            return ExitCode::Usage;
        }
        match write_context_file(slug) {
            Ok(path) => {
                if json_mode {
                    let out = serde_json::json!({
                        "ok": true,
                        "slug": slug,
                        "path": path.to_string_lossy(),
                    });
                    println!("{}", serde_json::to_string(&out).unwrap_or_default());
                } else {
                    println!("✓ Linked this directory to {slug}");
                    println!("  Context file: {}", path.display());
                    println!(
                        "  `pylon` commands in this directory and its subdirectories target it."
                    );
                }
                ExitCode::Ok
            }
            Err(e) => {
                output::print_error(&format!("Failed to write context: {e}"));
                ExitCode::Error
            }
        }
    }
}

fn run_current(json_mode: bool) -> ExitCode {
    let creds = require_credentials().ok();
    let args: Vec<String> = Vec::new();
    let resolved = if let Some(c) = &creds {
        // Resolver mirrors what other commands see. We pass json_mode=true
        // so the resolver skips the interactive picker — `projects
        // current` is supposed to be a quiet status check.
        crate::project_context::resolve_project_slug(&args, c, true).ok()
    } else {
        None
    };
    if json_mode {
        let out = serde_json::json!({
            "slug": resolved,
            "cloud_url": creds.as_ref().map(|c| c.cloud_url.clone()),
            "user_email": creds.as_ref().and_then(|c| c.user_email.clone()),
        });
        println!("{}", serde_json::to_string(&out).unwrap_or_default());
        return ExitCode::Ok;
    }
    match resolved {
        Some(slug) => println!("{slug}"),
        None => {
            println!("(no project context)");
            println!("  Set one with: pylon projects use <slug>");
        }
    }
    ExitCode::Ok
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn create_parses_slug_and_flags() {
        let opts = parse_create_opts(&argv(&[
            "projects", "create", "my-app", "--name", "My App", "--org", "acme", "--region", "iad",
            "--db", "postgres",
        ]))
        .unwrap();
        assert_eq!(
            opts,
            CreateOpts {
                slug: Some("my-app".into()),
                name: Some("My App".into()),
                org: Some("acme".into()),
                region: Some("iad".into()),
                database: Some("postgres".into()),
                wait: true,
            }
        );
    }

    #[test]
    fn create_parses_equals_form_and_no_wait() {
        let opts = parse_create_opts(&argv(&[
            "projects",
            "create",
            "--org=acme",
            "app2",
            "--no-wait",
        ]))
        .unwrap();
        assert_eq!(opts.slug.as_deref(), Some("app2"));
        assert_eq!(opts.org.as_deref(), Some("acme"));
        assert!(!opts.wait);
    }

    #[test]
    fn create_takes_the_org_slug_by_the_orgs_create_rules() {
        // The slug `orgs create --slug Acme` makes is `acme`; `--org Acme`
        // must find that org and suggest that slug.
        let opts =
            parse_create_opts(&argv(&["projects", "create", "app", "--org", " Acme "])).unwrap();
        assert_eq!(opts.org.as_deref(), Some("acme"));
        // A slug `orgs create` refuses is refused here, before any request,
        // so no suggested command holds it.
        for bad in ["bad_slug", "a", "-acme"] {
            assert!(
                parse_create_opts(&argv(&["projects", "create", "app", "--org", bad]))
                    .unwrap_err()
                    .contains("invalid org slug")
            );
        }
    }

    #[test]
    fn create_flag_value_never_becomes_slug() {
        // The bug the hand parser exists to prevent: `--name "My App"`
        // leaking "My App" in as the positional slug.
        let opts = parse_create_opts(&argv(&["projects", "create", "--name", "My App"])).unwrap();
        assert_eq!(opts.slug, None);
        assert_eq!(opts.name.as_deref(), Some("My App"));
    }

    #[test]
    fn create_rejects_bad_input() {
        assert_eq!(
            parse_create_opts(&argv(&["projects", "create"]))
                .unwrap()
                .slug,
            None
        );
        assert!(parse_create_opts(&argv(&["projects", "create", "a"])).is_err()); // too short
        assert!(parse_create_opts(&argv(&["projects", "create", "-bad-slug"])).is_err());
        assert!(parse_create_opts(&argv(&["projects", "create", "app", "--db", "mysql"])).is_err());
        assert!(parse_create_opts(&argv(&["projects", "create", "app", "extra"])).is_err());
        assert!(parse_create_opts(&argv(&["projects", "create", "app", "--bogus"])).is_err());
        assert!(parse_create_opts(&argv(&[
            "projects", "create", "app", "--org", "aa", "--org", "bb"
        ]))
        .unwrap_err()
        .contains("passed twice"));
        assert!(parse_create_opts(&argv(&["projects", "create", "app", "--name"])).is_err());
    }

    #[test]
    fn create_slug_named_like_subcommand_still_works() {
        // Only the FIRST `create` token is the subcommand; a project
        // literally named "create" is odd but legal per the slug rule.
        let opts = parse_create_opts(&argv(&["projects", "create", "create"])).unwrap();
        assert_eq!(opts.slug.as_deref(), Some("create"));
    }

    #[test]
    fn slug_rule_mirrors_server() {
        assert!(valid_slug("my-app"));
        assert!(valid_slug("a2"));
        assert!(valid_slug("0app"));
        assert!(!valid_slug("a"));
        assert!(!valid_slug("-app"));
        assert!(!valid_slug("My-App"));
        assert!(!valid_slug("app_1"));
        assert!(!valid_slug(&"a".repeat(41)));
    }

    #[test]
    fn folder_names_become_valid_slugs() {
        assert_eq!(slug_from_dir_name("my-app"), "my-app");
        assert_eq!(slug_from_dir_name("My App_2"), "my-app-2");
        assert_eq!(slug_from_dir_name("--x"), "app");
        assert_eq!(slug_from_dir_name("_build"), "build");
        assert!(valid_slug(&slug_from_dir_name(&"long-name".repeat(10))));
    }

    #[test]
    fn suffixed_slugs_are_valid_and_differ() {
        let mut rng = <rand::rngs::StdRng as rand::SeedableRng>::seed_from_u64(7);
        let long = "a".repeat(40);
        for base in ["my-app", long.as_str(), "ab"] {
            let slug = slug_with_suffix(base, &mut rng);
            assert!(valid_slug(&slug), "{slug}");
            assert!(slug.len() <= 40);
            assert_ne!(slug, base);
        }
    }

    #[test]
    fn hosted_project_url_uses_the_stack0_app_domain() {
        assert_eq!(hosted_project_url("my-app"), "https://my-app.stack0.app");
    }
}
