//! `pylon orgs` — list and create organizations on Stack0 Cloud.
//!
//! `pylon orgs list` — the orgs the signed-in user belongs to, with the
//!   user's role in each.
//! `pylon orgs create <name> [--slug <slug>]` — create an org with the
//!   user as its owner. Without `--slug` the server derives the slug from
//!   the name.
//!
//! A project belongs to an org, so `pylon deploy`, `pylon projects create`
//! and `pylon billing` need one. An account that signed up without going
//! through the dashboard's org step has none; those commands call
//! [`ensure_org`] to offer to create one, or print the command that does.

use std::io::{BufRead, IsTerminal, Write};

use pylon_kernel::ExitCode;
use serde::Deserialize;

use crate::cloud_client::{
    post_json, post_json_detailed, require_credentials, CloudError, Credentials,
};
use crate::output;

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct OrgRow {
    pub id: String,
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub role: String,
}

#[derive(Deserialize)]
pub(crate) struct CreatedOrg {
    #[serde(rename = "orgId")]
    pub org_id: String,
    pub slug: String,
}

const USAGE: &str = "Usage: pylon orgs [list | create <name> [--slug <slug>]]";

pub fn run(args: &[String], json_mode: bool) -> ExitCode {
    let positional: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-') && *a != "orgs")
        .map(|s| s.as_str())
        .collect();
    match positional.first().copied() {
        Some("list") | None => run_list(json_mode),
        Some("create") => run_create(args, json_mode),
        Some(sub) => {
            output::print_error(&format!("unknown subcommand: \"{sub}\""));
            eprintln!("{USAGE}");
            ExitCode::Usage
        }
    }
}

fn credentials() -> Result<Credentials, ExitCode> {
    require_credentials().map_err(|e| {
        output::print_error(&e);
        eprintln!("  Run: pylon login");
        ExitCode::Usage
    })
}

/// The orgs the signed-in user belongs to, sorted by slug.
pub(crate) fn list_orgs(creds: &Credentials) -> Result<Vec<OrgRow>, String> {
    post_json(creds, "/api/fn/listMyOrgsForCli", &())
        .map_err(|e| format!("Couldn't list your orgs: {e}"))
}

fn run_list(json_mode: bool) -> ExitCode {
    let creds = match credentials() {
        Ok(c) => c,
        Err(code) => return code,
    };
    let orgs = match list_orgs(&creds) {
        Ok(o) => o,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };
    if json_mode {
        let out = serde_json::json!({
            "orgs": orgs.iter().map(|o| serde_json::json!({
                "id": o.id,
                "slug": o.slug,
                "name": o.name,
                "role": o.role,
            })).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string(&out).unwrap_or_default());
        return ExitCode::Ok;
    }
    if orgs.is_empty() {
        println!(
            "{}",
            no_org_text(&suggested_org_name(creds.user_email.as_deref()))
        );
        return ExitCode::Ok;
    }
    let slug_w = orgs.iter().map(|o| o.slug.len()).max().unwrap_or(4).max(4);
    let role_w = orgs.iter().map(|o| o.role.len()).max().unwrap_or(4).max(4);
    println!(
        "{:<s$}  {:<r$}  NAME",
        "SLUG",
        "ROLE",
        s = slug_w,
        r = role_w
    );
    for o in &orgs {
        println!(
            "{:<s$}  {:<r$}  {}",
            o.slug,
            o.role,
            o.name,
            s = slug_w,
            r = role_w
        );
    }
    ExitCode::Ok
}

#[derive(Debug, PartialEq)]
struct CreateOpts {
    name: String,
    slug: Option<String>,
}

/// Parses `orgs create <name> [--slug <slug>]`. The name can be several
/// words without quotes: `pylon orgs create Acme Inc`.
fn parse_create_opts(args: &[String]) -> Result<CreateOpts, String> {
    let mut words: Vec<&str> = Vec::new();
    let mut slug: Option<String> = None;
    let mut skipped_orgs = false;
    let mut skipped_create = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if !skipped_orgs && a == "orgs" {
            skipped_orgs = true;
        } else if !skipped_create && a == "create" {
            skipped_create = true;
        } else if a == "--slug" || a.starts_with("--slug=") {
            let value = match a.strip_prefix("--slug=") {
                Some(v) => v.to_string(),
                None => {
                    i += 1;
                    args.get(i).cloned().ok_or("--slug requires a value")?
                }
            };
            if slug.replace(org_slug_arg(&value)?).is_some() {
                return Err("--slug passed twice".into());
            }
        } else if a == "--json" {
            // Global flag, handled by main.
        } else if a.starts_with('-') {
            return Err(format!("unknown flag: {a}"));
        } else {
            words.push(a);
        }
        i += 1;
    }
    let name = words.join(" ").trim().to_string();
    if name.is_empty() {
        return Err("an org name is required".into());
    }
    if name.chars().count() > 120 {
        return Err("the org name is longer than 120 characters".into());
    }
    Ok(CreateOpts { name, slug })
}

/// An org slug the user gives (`orgs create --slug`, `projects create
/// --org`): trimmed and lowercased, then checked against
/// createOrganization's rule. Every org slug the server stores follows
/// that rule, so the result compares equal to the stored slug.
pub(crate) fn org_slug_arg(raw: &str) -> Result<String, String> {
    let slug = raw.trim().to_lowercase();
    if valid_org_slug(&slug) {
        Ok(slug)
    } else {
        Err(format!(
            "invalid org slug \"{}\" — lowercase letters/numbers/dashes, 2–50 chars, must start with a letter or number",
            raw.trim()
        ))
    }
}

/// Mirror of createOrganization's rule for a slug the user gives
/// (`^[a-z0-9][a-z0-9-]{1,49}$`), so a typo fails without a request.
fn valid_org_slug(slug: &str) -> bool {
    let b = slug.as_bytes();
    (2..=50).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn run_create(args: &[String], json_mode: bool) -> ExitCode {
    let opts = match parse_create_opts(args) {
        Ok(o) => o,
        Err(e) => {
            output::print_error(&e);
            eprintln!("{USAGE}");
            return ExitCode::Usage;
        }
    };
    let creds = match credentials() {
        Ok(c) => c,
        Err(code) => return code,
    };
    match create_org(&creds, &opts.name, opts.slug.as_deref()) {
        Ok(org) => {
            if json_mode {
                let out = serde_json::json!({ "ok": true, "id": org.id, "slug": org.slug, "name": org.name });
                println!("{}", serde_json::to_string(&out).unwrap_or_default());
            } else {
                println!("✓ Created organization {} ({})", org.slug, org.name);
                println!("  Next: pylon projects create, or pylon deploy from a Pylon project");
            }
            ExitCode::Ok
        }
        Err(e) => {
            output::print_error(&create_failure_text(&e));
            ExitCode::Error
        }
    }
}

/// Creates an org through createOrganization. The caller becomes its owner.
pub(crate) fn create_org(
    creds: &Credentials,
    name: &str,
    slug: Option<&str>,
) -> Result<OrgRow, CloudError> {
    #[derive(serde::Serialize)]
    struct Args<'a> {
        name: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        slug: Option<&'a str>,
    }
    let created: CreatedOrg =
        post_json_detailed(creds, "/api/fn/createOrganization", &Args { name, slug })?;
    Ok(OrgRow {
        id: created.org_id,
        slug: created.slug,
        name: name.to_string(),
        role: "owner".into(),
    })
}

fn create_failure_text(err: &CloudError) -> String {
    let mut text = format!("Create failed: {}", err.message);
    if err.is("SLUG_TAKEN") || err.is("RESERVED_SLUG") || err.is("INVALID_SLUG") {
        text.push_str("\n  Pick another --slug, or leave it out to derive one from the name.");
    }
    text
}

/// A name for a new org: the part of the account email before the `@`,
/// without leading dashes, so the printed command does not read it as a flag.
pub(crate) fn suggested_org_name(email: Option<&str>) -> String {
    email
        .and_then(|e| e.split('@').next())
        .map(|local| local.trim().trim_start_matches('-').trim())
        .filter(|local| !local.is_empty())
        .unwrap_or("My org")
        .to_string()
}

/// True when the CLI may ask a question: not `--json`, stdin is a terminal,
/// and `CI` is unset (a CI runner can attach a pseudo-terminal).
pub(crate) fn can_prompt(json_mode: bool) -> bool {
    !json_mode && std::io::stdin().is_terminal() && !ci_env(std::env::var("CI").ok().as_deref())
}

/// True when the `CI` variable marks a CI run: set, and not empty, `0` or `false`.
fn ci_env(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        let v = v.trim();
        !(v.is_empty() || v == "0" || v.eq_ignore_ascii_case("false"))
    })
}

/// What to print when the account has no org and `--org <slug>` names one:
/// the command that creates that org with that slug.
pub(crate) fn no_org_text_for_slug(slug: &str) -> String {
    format!(
        "Your account has no organization. Projects belong to an organization.\n  Create one: pylon orgs create {} --slug {}",
        shell_quote(slug),
        shell_quote(slug)
    )
}

/// What to print when the account has no org and the CLI cannot ask.
pub(crate) fn no_org_text(suggested_name: &str) -> String {
    format!(
        "Your account has no organization. Projects belong to an organization.\n  Create one: pylon orgs create {}",
        shell_quote(suggested_name)
    )
}

/// Quotes `s` for a POSIX shell when it holds anything but letters, digits,
/// `-`, `_` and `.`.
fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// The result of [`ensure_org`].
pub(crate) enum OrgChoice {
    /// The account's only org, or the one just created.
    One(OrgRow),
    /// The account has several orgs; the caller decides how to pick.
    Several(Vec<OrgRow>),
}

/// The org to use when the account has exactly one, or a new one when it
/// has none. On a terminal (and not in `--json` mode) an account without an
/// org is asked for a name and gets one; otherwise the error holds the
/// `pylon orgs create` command.
pub(crate) fn ensure_org(creds: &Credentials, json_mode: bool) -> Result<OrgChoice, String> {
    let mut orgs = list_orgs(creds)?;
    match orgs.len() {
        0 => {}
        1 => return Ok(OrgChoice::One(orgs.remove(0))),
        _ => return Ok(OrgChoice::Several(orgs)),
    }
    let suggested = suggested_org_name(creds.user_email.as_deref());
    if !can_prompt(json_mode) {
        return Err(no_org_text(&suggested));
    }
    println!();
    println!("Your account has no organization. Projects belong to an organization.");
    print!("Organization name [{suggested}]: ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let read = std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    // End of input (Ctrl-D) cancels: no org is made.
    let Some(name) = org_name_from_answer((read > 0).then_some(line.as_str()), &suggested) else {
        println!();
        return Err(no_org_text(&suggested));
    };
    let org = create_org(creds, &name, None).map_err(|e| create_failure_text(&e))?;
    println!("✓ Created organization {} ({})", org.slug, org.name);
    Ok(OrgChoice::One(org))
}

/// The name from the prompt's answer: the suggestion when the line is blank,
/// and `None` at end of input (`answer` is `None`).
fn org_name_from_answer(answer: Option<&str>, suggested: &str) -> Option<String> {
    let answer = answer?.trim();
    Some(if answer.is_empty() { suggested } else { answer }.to_string())
}

/// The line `pylon login` prints after "Signed in", from the number of
/// orgs the account has (`None` when the lookup failed).
pub(crate) fn login_next_step(org_count: Option<usize>, suggested_name: &str) -> String {
    match org_count {
        Some(0) => format!(
            "  Your account has no organization yet. Create one: pylon orgs create {}\n  Then run `pylon deploy` from a Pylon project.",
            shell_quote(suggested_name)
        ),
        _ => "  Run `pylon deploy` from any Pylon project to ship it.".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn create_takes_a_name_of_several_words_and_a_slug() {
        assert_eq!(
            parse_create_opts(&args(&["orgs", "create", "Acme", "Inc", "--slug", "acme"])).unwrap(),
            CreateOpts {
                name: "Acme Inc".into(),
                slug: Some("acme".into())
            }
        );
        assert_eq!(
            parse_create_opts(&args(&[
                "orgs",
                "create",
                "Acme",
                "--slug=Acme-2",
                "--json"
            ]))
            .unwrap(),
            CreateOpts {
                name: "Acme".into(),
                slug: Some("acme-2".into())
            }
        );
        assert_eq!(
            parse_create_opts(&args(&["orgs", "create", "orgs"])).unwrap(),
            CreateOpts {
                name: "orgs".into(),
                slug: None
            }
        );
    }

    #[test]
    fn create_rejects_a_missing_name_and_bad_flags() {
        assert!(parse_create_opts(&args(&["orgs", "create"]))
            .unwrap_err()
            .contains("name is required"));
        assert!(parse_create_opts(&args(&["orgs", "create", "A", "--slug"]))
            .unwrap_err()
            .contains("requires a value"));
        assert!(
            parse_create_opts(&args(&["orgs", "create", "A", "--slug", "a"]))
                .unwrap_err()
                .contains("invalid org slug")
        );
        assert!(
            parse_create_opts(&args(&["orgs", "create", "A", "--slug", "-ab"]))
                .unwrap_err()
                .contains("invalid org slug")
        );
        assert!(parse_create_opts(&args(&[
            "orgs", "create", "A", "--slug", "ab", "--slug", "cd"
        ]))
        .unwrap_err()
        .contains("twice"));
        assert!(
            parse_create_opts(&args(&["orgs", "create", "A", "--region", "x"]))
                .unwrap_err()
                .contains("unknown flag")
        );
        // `-j` is not a JSON flag: main reads only `--json`.
        assert!(parse_create_opts(&args(&["orgs", "create", "Acme", "-j"]))
            .unwrap_err()
            .contains("unknown flag: -j"));
        let long = "x".repeat(121);
        assert!(parse_create_opts(&args(&["orgs", "create", &long]))
            .unwrap_err()
            .contains("120"));
    }

    #[test]
    fn the_suggested_name_is_the_email_local_part() {
        assert_eq!(suggested_org_name(Some("dana@northwind.test")), "dana");
        // A leading dash would make `pylon orgs create -dana` read a flag.
        assert_eq!(suggested_org_name(Some("-dana@northwind.test")), "dana");
        assert_eq!(suggested_org_name(Some("--@northwind.test")), "My org");
        assert_eq!(suggested_org_name(Some("@x.test")), "My org");
        assert_eq!(suggested_org_name(None), "My org");
    }

    #[test]
    fn the_no_org_text_holds_a_command_that_runs_as_printed() {
        assert!(no_org_text("dana").ends_with("Create one: pylon orgs create dana"));
        assert!(no_org_text("My org").ends_with("Create one: pylon orgs create 'My org'"));
        assert!(no_org_text("O'Neil").ends_with(r"pylon orgs create 'O'\''Neil'"));
    }

    #[test]
    fn a_ci_run_does_not_prompt() {
        assert!(ci_env(Some("true")));
        assert!(ci_env(Some("1")));
        assert!(!ci_env(None));
        assert!(!ci_env(Some("")));
        assert!(!ci_env(Some("0")));
        assert!(!ci_env(Some("false")));
    }

    #[test]
    fn the_no_org_text_for_a_requested_slug_creates_that_slug() {
        assert!(no_org_text_for_slug("acme")
            .ends_with("Create one: pylon orgs create acme --slug acme"));
    }

    #[test]
    fn a_blank_answer_takes_the_suggested_name() {
        assert_eq!(
            org_name_from_answer(Some("\n"), "dana").as_deref(),
            Some("dana")
        );
        assert_eq!(
            org_name_from_answer(Some("  Acme Inc \n"), "dana").as_deref(),
            Some("Acme Inc")
        );
    }

    #[test]
    fn end_of_input_at_the_name_prompt_makes_no_org() {
        assert_eq!(org_name_from_answer(None, "dana"), None);
    }

    #[test]
    fn login_names_the_org_step_when_the_account_has_no_org() {
        let none = login_next_step(Some(0), "dana");
        assert!(none.contains("pylon orgs create dana"));
        assert!(none.contains("Then run `pylon deploy`"));
        assert!(!login_next_step(Some(1), "dana").contains("orgs create"));
        // A failed lookup must not claim the account has no org.
        assert!(!login_next_step(None, "dana").contains("orgs create"));
    }

    #[test]
    fn a_taken_slug_says_how_to_pick_another() {
        let err = CloudError {
            code: Some("SLUG_TAKEN".into()),
            message: "slug taken".into(),
        };
        assert!(create_failure_text(&err).contains("Pick another --slug"));
        let err = CloudError {
            code: Some("QUOTA_EXCEEDED".into()),
            message: "too many orgs".into(),
        };
        assert_eq!(create_failure_text(&err), "Create failed: too many orgs");
    }
}
