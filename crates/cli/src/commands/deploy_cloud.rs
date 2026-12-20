//! `pylon deploy --target cloud` — package the current project and
//! ship it to Pylon Cloud via the authenticated CLI upload endpoint.
//!
//! Differs from the other deploy targets (docker / fly / compose /
//! workers / systemd): those generate config FILES. This one actually
//! pushes code to a hosted control plane.
//!
//! Flow:
//! 1. Require credentials. Bail with a `pylon login` hint if missing.
//! 2. Resolve target project via the shared resolver
//!    (`project_context::resolve_project_slug`): `--project` flag →
//!    `PYLON_PROJECT` env → `.pylon/project` context file (written by
//!    `pylon projects use`). When nothing is linked, offer to create a
//!    project or link an existing one (TTY only).
//! 3. Build a gzipped tar of the project source. Skips `.git`,
//!    `node_modules`, `.pylon`, `target`, common artifact dirs, `.env*`,
//!    and anything `.gitignore` or `.pylonignore` ignores. Hard 50MB
//!    cap — projects bigger than that should use the GitHub-push path.
//! 4. POST the tarball to `/api/fn/deployProjectFromCliUpload` with
//!    `multipart/form-data; boundary=...` carrying `projectSlug` +
//!    the tarball bytes. (See pylon-cloud function for the exact
//!    accepted shape.)
//! 5. Print the deployment id + URL, then WAIT for the build to reach a
//!    terminal status, printing the build log if it fails. `--no-wait`
//!    returns at "queued" instead.

use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};

use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};

use pylon_kernel::ExitCode;

use crate::cloud_client::{post_json, require_credentials};
use crate::output;

/// Maximum size of the source tarball. Pylon Cloud's GitHub-push path
/// is the right answer for projects above this — they tend to have
/// build artifacts the operator hasn't realized are shipping. The
/// limit is generous enough that a real app (~1500 source files) fits
/// 10x over, and tight enough that an accidentally-included
/// node_modules bombs early instead of timing out the cloud.
const MAX_TARBALL_BYTES: u64 = 50 * 1024 * 1024;

/// Directories we never include in the upload tarball, wherever they
/// appear. These nest legitimately (a workspace member has its own
/// `node_modules`), so they are matched by name at any depth. Each is
/// either rebuilt by the cloud, git state we don't want to ship, or
/// framework local state.
const EXCLUDE_DIRS_ANYWHERE: &[&str] = &[".git", "node_modules", ".pylon"];

/// Build output, and the manifest whose presence proves the directory really
/// is output rather than source.
///
/// These used to be matched by name at any depth, which silently deleted
/// source: `app/build/page.tsx` is the route `/build`, and Stack0 Build
/// shipped for a day with its entire builder missing while each deploy
/// reported Live. A directory called `build` beside a `package.json` is
/// output; one under `app/` is a route.
///
/// `dist` is excluded because shipping the pre-built bundle hits Fly's
/// machine-config body cap (every byte gets base64'd into the updateMachine
/// payload; the chat example's loro_wasm alone is 3MB → 4MB encoded, blows
/// the cap before the rest of the bundle is even considered). The runtime
/// rebuilds in /app/web/ on boot, which is both cheaper to ship AND gets a
/// deterministic install against the locked deps.
///
/// The manifest is checked in the directory the candidate sits in, not at the
/// project root, so nested packages are covered too — `desktop/src-tauri/`
/// has its own `Cargo.toml` and its own multi-gigabyte `target/`.
const EXCLUDE_BUILD_DIRS: &[(&str, &str)] = &[
    ("target", "Cargo.toml"),
    (".next", "package.json"),
    ("dist", "package.json"),
    ("build", "package.json"),
    (".turbo", "package.json"),
    (".vercel", "package.json"),
    (".cache", "package.json"),
];

/// Is `name` inside `dir` build output? True when a manifest that produces it
/// sits beside it.
fn is_build_output(dir: &Path, name: &str) -> bool {
    EXCLUDE_BUILD_DIRS
        .iter()
        .any(|(d, manifest)| *d == name && dir.join(manifest).is_file())
}

/// Upload attempts before giving up. Stack0 Cloud's ephemeral Fly builder can
/// fail to start transiently, and the control plane itself redeploys — both
/// resolve on their own, so the backoff (3s/8s/15s ≈ 26s) is sized to outlast
/// a restart rather than to be merely polite.
const MAX_UPLOAD_ATTEMPTS: u32 = 4;

/// Files we never include — credential stores, OS clutter.
fn excluded_file(name: &str) -> bool {
    matches!(
        name,
        ".env" | ".DS_Store" | "Thumbs.db" | "oidc-signing-key.pem"
    ) || (name.starts_with(".env.") && !name.ends_with(".example"))
        || name.ends_with(".oidc-key.pem")
}

pub fn run(args: &[String], json_mode: bool) -> ExitCode {
    // 1. Require credentials.
    let creds = match require_credentials() {
        Ok(c) => c,
        Err(e) => {
            output::print_error(&e);
            eprintln!("  Run: pylon login");
            return ExitCode::Usage;
        }
    };

    // 2. Resolve the project slug (flag → env → context file). When
    //    nothing is linked, `pylon deploy` PROVISIONS one on the spot instead
    //    of dead-ending — so a first-time deploy is a single command.
    use crate::project_context::ProjectSource;
    let (project_slug, project_source) =
        match crate::project_context::resolve_project_with_source(args) {
            Some(resolved) => resolved,
            None => match ensure_deploy_project(&creds, json_mode) {
                // ensure_deploy_project writes the context file itself.
                Ok(slug) => (slug, ProjectSource::ContextFile),
                Err(e) => {
                    output::print_error(&e);
                    return ExitCode::Usage;
                }
            },
        };

    // 2b. Refuse to ship when the app declares an env var the project has
    //     no secret for. This runs before packing so a refused deploy costs
    //     nothing, and it exists for the failures nobody notices: a missing
    //     database URL crashes on the first query, but a missing public
    //     origin is baked into a script tag, served to a customer's site,
    //     and errors nowhere.
    if let Err(e) = check_required_env(&creds, &project_slug, json_mode) {
        output::print_error(&e);
        return ExitCode::Usage;
    }

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    // 2c. The same for services: refuse when one names a directory that is
    //     not there or a secret the project does not have. Cloud would fail
    //     the deploy for either, minutes later, after the build.
    if let Err(e) = check_services(&creds, &project_slug, &cwd, json_mode) {
        output::print_error(&e);
        return ExitCode::Usage;
    }

    // 3. Build the tarball from the current directory.
    if !json_mode {
        println!("→ Packaging project source...");
    }
    warn_on_runtime_version_skew(&cwd, json_mode);
    let workspace = detect_workspace(&cwd);

    // Fail fast when there's nothing deployable here: a single-app pack
    // with no app.ts at its root is exactly the tarball the server
    // rejects with MISSING_APP_TS — catch it before the upload with an
    // error that says where to cd.
    if workspace.is_none() && !cwd.join("app.ts").is_file() {
        output::print_error(
            "No app.ts in this directory — nothing to deploy from here. \
             Run `pylon deploy` from your app's root (the directory with \
             app.ts, e.g. apps/api in a monorepo).",
        );
        return ExitCode::Usage;
    }

    // Link the --project target to this (now-known-deployable) directory
    // so the next deploy here targets it without the flag. Env-resolved
    // runs are typically CI, and a context file already links. Ordered
    // after the app.ts check so a stray `pylon deploy --project x` from a
    // non-app directory (worst case: $HOME, whose link would shadow every
    // child dir) never writes one.
    if project_source == ProjectSource::Flag {
        if let Ok(path) = crate::project_context::write_context_file(&project_slug) {
            if !json_mode {
                println!(
                    "  Linked this directory to '{project_slug}' ({}) — future deploys here target it.",
                    path.display()
                );
            }
        }
    }
    if let Some(ws) = &workspace {
        if !json_mode {
            println!(
                "  monorepo workspace — packing {} (app: {}) + {} workspace dep(s)",
                ws.root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("workspace"),
                ws.app_subdir,
                ws.member_dirs.len().saturating_sub(1),
            );
        }
    }
    // Shard modules ship even when gitignored or under a crate's target/.
    // Built first from their crates, so the upload matches the Rust source.
    let shard_modules = match prepare_shard_modules(&cwd, json_mode) {
        Ok(m) => m,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };
    let tarball = match workspace
        .as_ref()
        .map(|ws| build_workspace_tarball(ws, &shard_modules))
        .unwrap_or_else(|| build_tarball(&cwd, &shard_modules))
    {
        Ok(t) => t,
        Err(e) => {
            output::print_error(&format!("Failed to package source: {e}"));
            return ExitCode::Error;
        }
    };
    if tarball.len() as u64 > MAX_TARBALL_BYTES {
        output::print_error(&format!(
            "Source tarball is {:.1} MB — over the {} MB CLI-upload limit. \
             Push via GitHub instead, or trim build artifacts (node_modules, \
             .next, dist, target are already excluded — check for others).",
            tarball.len() as f64 / 1_048_576.0,
            MAX_TARBALL_BYTES / 1_048_576,
        ));
        return ExitCode::Error;
    }
    if !json_mode {
        println!(
            "  {} files, {:.1} KB compressed.",
            count_tar_entries(&tarball).unwrap_or(0),
            tarball.len() as f64 / 1024.0,
        );
    }

    // 4. POST to the cloud. Tarball is base64-encoded inside JSON for
    //    transport — the deployProjectFromCliUpload function decodes,
    //    persists, and kicks off the deploy pipeline.
    if !json_mode {
        println!("→ Uploading to {}...", creds.cloud_url);
    }
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    let body = UploadRequest {
        project_slug: project_slug.clone(),
        tarball_base64: STANDARD.encode(&tarball),
        app_subdir: workspace.as_ref().map(|w| w.app_subdir.clone()),
    };
    // The cloud's ephemeral Fly builder occasionally fails to start with a
    // transient BUILD_START_FAILED ("an unexpected error"); a fresh attempt
    // almost always succeeds. Auto-retry transient failures so a flaky builder
    // doesn't surface as a deploy failure. Permanent errors (4xx like
    // PAYLOAD_TOO_LARGE, a missing project) are not retried.
    let resp: UploadResponse = {
        let mut attempt: u32 = 0;
        loop {
            attempt += 1;
            match post_json(&creds, "/api/fn/deployProjectFromCliUpload", &body) {
                Ok(r) => break r,
                Err(e) => {
                    // Classification lives next to the formatter that produces
                    // these strings, so the two stay in step. The old inline
                    // version substring-matched "502"/"503"/"504" and missed
                    // Cloudflare's 520-527 family entirely — which is exactly
                    // what a control plane mid-redeploy returns.
                    let transient = crate::cloud_client::is_transient_cloud_error(&e);
                    if transient && attempt < MAX_UPLOAD_ATTEMPTS {
                        // Backoff has to outlast a control-plane redeploy. The
                        // old 1.5s/3s pair gave up ~4.5s in, long before the
                        // origin came back, so deploying while the cloud itself
                        // was deploying always failed.
                        let wait = std::time::Duration::from_secs(match attempt {
                            1 => 3,
                            2 => 8,
                            3 => 15,
                            _ => 30,
                        });
                        if !json_mode {
                            println!(
                                "  Stack0 Cloud didn't accept the upload (attempt {attempt}/{MAX_UPLOAD_ATTEMPTS}) — retrying in {}s…",
                                wait.as_secs()
                            );
                        }
                        std::thread::sleep(wait);
                        continue;
                    }
                    output::print_error(&format!("Deploy failed: {e}"));
                    if e.contains("PAYLOAD_TOO_LARGE") || e.contains("413") {
                        eprintln!(
                            "  The upload ({:.1} MB source, ~{:.1} MB on the wire as base64 JSON) \
                             exceeds the server's request cap.",
                            tarball.len() as f64 / 1_048_576.0,
                            (tarball.len() as f64 * 4.0 / 3.0) / 1_048_576.0,
                        );
                        eprintln!(
                            "  On Stack0 Cloud: deploy via the connected git repo instead \
                             (Settings → Git), or trim large static assets out of the upload."
                        );
                        eprintln!(
                            "  Self-hosting the control plane: raise PYLON_HTTP_BODY_MAX_BYTES."
                        );
                    }
                    return ExitCode::Error;
                }
            }
        }
    };

    if json_mode {
        let out = serde_json::json!({
            "ok": true,
            "deployment_id": resp.deployment_id,
            "project_slug": project_slug,
            "url": resp.url,
        });
        println!("{}", serde_json::to_string(&out).unwrap_or_default());
    } else {
        println!();
        println!("✓ Deploy queued");
        println!("  Deployment: {}", resp.deployment_id);
        if let Some(url) = &resp.url {
            println!("  URL:        {url}");
        }
        println!(
            "  Dashboard:  {}/dashboard → project → Deployments",
            crate::cloud_client::dashboard_url(),
        );
    }

    let wants_verify = args.iter().any(|a| a == "--verify");
    // Waiting is the DEFAULT. Returning at "queued" meant the command exited
    // successfully while the build could still fail a minute later, so the
    // only way to learn the outcome was to remember to run another command —
    // and an agent scripting this would report success for a broken deploy.
    // `--no-wait` restores fire-and-forget for CI that tracks it elsewhere;
    // --json keeps its single-shot contract so existing parsers don't hang.
    let wait = !json_mode && !args.iter().any(|a| a == "--no-wait");

    if wait || wants_verify {
        if !json_mode {
            println!();
            println!("→ Waiting for the build (Ctrl-C is safe — it keeps going)...");
        }
        let (project_id, outcome) =
            match wait_for_flip(&creds, &project_slug, &resp.deployment_id, json_mode) {
                Ok(v) => v,
                Err(e) => {
                    output::print_error(&e);
                    return ExitCode::Error;
                }
            };
        match outcome {
            FlipOutcome::Live => {
                if !json_mode {
                    println!("✓ Live");
                }
            }
            FlipOutcome::Ended { status } => {
                output::print_error(&format!("Deployment {status}."));
                // Print the log right here. Failing and then telling someone
                // to go run `pylon deployments logs` is the one moment a
                // detour is least welcome.
                print_build_log(&creds, &project_id, &resp.deployment_id);
                return ExitCode::Error;
            }
            FlipOutcome::TimedOut { status } => {
                output::print_error(&format!(
                    "Still {status} after 15m — the build is still running. \
                     Follow it with: pylon deployments logs"
                ));
                return ExitCode::Error;
            }
            FlipOutcome::Vanished => {
                output::print_error(
                    "Lost track of this deployment — it no longer appears in the \
                     project's recent deployments. The project may have been deleted, \
                     or the deployment was superseded. Check with: pylon deployments list",
                );
                return ExitCode::Error;
            }
        }
    }

    // `--verify`: having waited for THIS deployment to flip live (the old
    // build keeps serving during the bake, so verifying immediately would pass
    // against stale code), walk the live URL with the same checks as
    // `pylon verify --url`.
    if wants_verify {
        let Some(url) = resp.url.as_deref() else {
            output::print_error("--verify: the cloud response carried no URL to verify");
            return ExitCode::Error;
        };
        let route_paths: Vec<String> = match crate::manifest::load_manifest("pylon.manifest.json") {
            Ok(m) => m.routes.iter().map(|r| r.path.clone()).collect(),
            // No local manifest (rare — deploy just validated one, but
            // tolerate): verify the root route only.
            Err(_) => vec!["/".to_string()],
        };
        let report = crate::commands::verify::verify_target(url, &route_paths);
        crate::commands::verify::print_report(&report, json_mode);
        if report.failed() {
            return ExitCode::Error;
        }
    }
    ExitCode::Ok
}

/// Fetch and print a finished deployment's build log.
///
/// There is no incremental log endpoint — `getDeploymentBuildLog` attaches the
/// whole thing at the terminal transition — so this is a one-shot print after
/// the wait, not a live tail. Called automatically when a deploy fails, since
/// "it failed, go run another command" is the moment you least want a detour.
fn print_build_log(
    creds: &crate::cloud_client::Credentials,
    project_id: &str,
    deployment_id: &str,
) {
    #[derive(Serialize)]
    struct Args<'a> {
        #[serde(rename = "projectId")]
        project_id: &'a str,
        #[serde(rename = "deploymentId")]
        deployment_id: &'a str,
    }
    #[derive(Deserialize)]
    struct LogOut {
        error: Option<String>,
        #[serde(rename = "buildLog")]
        build_log: Option<String>,
    }
    let out: LogOut = match post_json(
        creds,
        "/api/fn/getDeploymentBuildLog",
        &Args {
            project_id,
            deployment_id,
        },
    ) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("  (could not fetch build log: {e})");
            return;
        }
    };
    if let Some(err) = out.error.as_deref().filter(|e| !e.is_empty()) {
        println!("  Error: {err}");
    }
    match out.build_log.as_deref().filter(|l| !l.is_empty()) {
        Some(log) => {
            println!("{}", "─".repeat(60));
            println!("{log}");
            println!("{}", "─".repeat(60));
        }
        None => println!("  (no build log captured)"),
    }
}

/// How a watched deployment ended. Distinct from `Err`, which means we could
/// not talk to the control plane at all.
enum FlipOutcome {
    Live,
    /// Reached a terminal non-live status (failed / error / canceled).
    Ended {
        status: String,
    },
    /// Still building when the ceiling elapsed — not a failure, just unwatched
    /// from here on.
    TimedOut {
        status: String,
    },
    /// The deployment stopped appearing in the project's recent list. The
    /// build is not "still running" — we lost track of it, which is a
    /// different thing and deserves a different message.
    Vanished,
}

/// Poll the deployments list until `deployment_id` reaches a terminal
/// status. "live" returns Ok; failed/error/canceled return Err. The
/// build path (workspace tarballs especially) legitimately takes many
/// minutes, so the ceiling is generous; progress prints every poll so
/// an agent tailing this knows it isn't hung.
///
/// Returns the resolved project id alongside the outcome so the caller can
/// fetch the build log without resolving the slug a second time. `Err` is
/// reserved for transport failures — a deployment that legitimately ends
/// "failed" is an `Ok(Ended)`, because the caller still wants to print its
/// build log rather than treat it as an unreachable server.
fn wait_for_flip(
    creds: &crate::cloud_client::Credentials,
    project_slug: &str,
    deployment_id: &str,
    json_mode: bool,
) -> Result<(String, FlipOutcome), String> {
    #[derive(Serialize)]
    struct SlugArgs<'a> {
        slug: &'a str,
    }
    #[derive(Deserialize)]
    struct ProjectIdResponse {
        id: String,
    }
    #[derive(Serialize)]
    struct ListArgs<'a> {
        #[serde(rename = "projectId")]
        project_id: &'a str,
        limit: u32,
    }
    #[derive(Deserialize)]
    struct DeploymentRow {
        id: String,
        status: String,
    }

    let project: ProjectIdResponse = post_json(
        creds,
        "/api/fn/getProjectForCli",
        &SlugArgs { slug: project_slug },
    )
    .map_err(|e| format!("could not resolve project id: {e}"))?;

    // Six consecutive misses at a 10s poll = one minute of the deployment not
    // appearing in the project's recent list. Enough to ride out a row that is
    // slow to show up, short enough that a deleted project fails fast.
    const MISSING_POLLS_BEFORE_GIVING_UP: u32 = 6;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15 * 60);
    let mut last_status = String::new();
    let mut missing_polls: u32 = 0;
    loop {
        let rows: Vec<DeploymentRow> = post_json(
            creds,
            "/api/fn/listDeployments",
            &ListArgs {
                project_id: &project.id,
                limit: 20,
            },
        )
        .map_err(|e| format!("could not poll deployments: {e}"))?;
        // A missing row is NOT a status. It means the deployment is not in the
        // project's recent list at all — deleted project, or it aged out —
        // and reporting it as "unknown" made the timeout claim the build was
        // "still running" when there was nothing left to run. Track it as its
        // own condition and give up early rather than waiting out the full
        // ceiling for a row that will never appear.
        let found = rows.iter().find(|d| d.id == deployment_id);
        let status = match found {
            Some(row) => {
                missing_polls = 0;
                row.status.clone()
            }
            None => {
                missing_polls += 1;
                if missing_polls >= MISSING_POLLS_BEFORE_GIVING_UP {
                    return Ok((project.id, FlipOutcome::Vanished));
                }
                last_status.clone()
            }
        };
        if status != last_status {
            if !json_mode {
                println!("  build status: {status}");
            }
            last_status = status.clone();
        }
        match status.as_str() {
            "live" => return Ok((project.id, FlipOutcome::Live)),
            "failed" | "error" | "canceled" => {
                return Ok((project.id, FlipOutcome::Ended { status }));
            }
            _ => {}
        }
        if std::time::Instant::now() > deadline {
            return Ok((project.id, FlipOutcome::TimedOut { status }));
        }
        std::thread::sleep(std::time::Duration::from_secs(10));
    }
}

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct UploadRequest {
    #[serde(rename = "projectSlug")]
    project_slug: String,
    /// Base64-encoded gzipped tar of the project source.
    #[serde(rename = "tarballBase64")]
    tarball_base64: String,
    /// For a monorepo deploy: the app's path relative to the packed workspace
    /// root (e.g. "examples/market"). Absent for a single-app deploy. The
    /// builder installs at the workspace root and the runtime chdirs here.
    #[serde(rename = "appSubdir", skip_serializing_if = "Option::is_none")]
    app_subdir: Option<String>,
}

#[derive(Deserialize)]
struct UploadResponse {
    #[serde(rename = "deploymentId")]
    deployment_id: String,
    url: Option<String>,
}

// ---------------------------------------------------------------------------
// Tarball builder
// ---------------------------------------------------------------------------

fn build_tarball(root: &Path, forced: &[PathBuf]) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    {
        let gz = GzEncoder::new(&mut buf, Compression::default());
        let mut tar = tar::Builder::new(gz);
        walk_into_tar(&mut tar, root, &[root.to_path_buf()], forced)?;
        append_forced(&mut tar, root, forced)?;
        tar.into_inner()?.finish()?;
    }
    Ok(buf)
}

/// Append files that ship whatever the ignore rules say (shard modules).
/// `walk_into_tar` skips them, so each appears once.
fn append_forced<W: Write>(
    tar: &mut tar::Builder<W>,
    root: &Path,
    forced: &[PathBuf],
) -> io::Result<()> {
    let root = root.canonicalize()?;
    for path in forced {
        let rel = path.strip_prefix(&root).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is outside {}", path.display(), root.display()),
            )
        })?;
        if path
            .file_name()
            .is_some_and(|name| excluded_file(&name.to_string_lossy()))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "excluded file requested as a shard module",
            ));
        }
        if !std::fs::symlink_metadata(path)?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "shard module must be a regular file",
            ));
        }
        let mut file = std::fs::File::open(path)?;
        let mut magic = [0; 4];
        file.read_exact(&mut magic)?;
        if &magic != b"\0asm" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "shard module lacks the WebAssembly signature",
            ));
        }
        file.rewind()?;
        tar.append_file(rel, &mut file)?;
    }
    Ok(())
}

/// Build shard modules from their crates when cargo is installed, and
/// return every module path the app declares (canonical, deduplicated).
///
/// Deploy never installs packages and does not require bun. It reads the
/// shard list from app.ts when bun and node_modules are present (so a shard
/// added since the last `pylon dev` counts), and from pylon.manifest.json
/// otherwise.
fn prepare_shard_modules(app_dir: &Path, json_mode: bool) -> Result<Vec<PathBuf>, String> {
    let Some(manifest) = deploy_manifest(app_dir, json_mode) else {
        return Ok(Vec::new());
    };
    if manifest.shards.is_empty() {
        return Ok(Vec::new());
    }
    if manifest.shards.iter().any(|s| s.crate_dir.is_some()) {
        let has_cargo = std::process::Command::new("cargo")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if has_cargo {
            crate::commands::shards::build_all(&manifest, app_dir, json_mode)?;
        } else if !json_mode {
            println!("  cargo not found; shipping the shard modules already on disk");
        }
    }
    let mut modules = manifest
        .shards
        .iter()
        .map(|s| {
            app_dir.join(&s.wasm).canonicalize().map_err(|e| {
                format!(
                    "shard \"{}\": {} is missing ({e}); run `pylon shards build`",
                    s.name, s.wasm
                )
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    // Two kinds may share one module.
    modules.sort();
    modules.dedup();
    Ok(modules)
}

/// The app's manifest for deploy purposes. Evaluates app.ts without
/// installing packages (dependencies may live in a workspace root, not the
/// app directory), then falls back to pylon.manifest.json. When neither
/// works, says so: gitignored shard modules cannot be found then.
fn deploy_manifest(app_dir: &Path, json_mode: bool) -> Option<pylon_kernel::AppManifest> {
    let entry = app_dir.join("app.ts");
    let eval_error = match crate::bun::eval_manifest(&entry.to_string_lossy()) {
        Ok(json) => match serde_json::from_str(&json) {
            Ok(m) => return Some(m),
            Err(e) => format!("the manifest from app.ts does not parse: {e}"),
        },
        Err(d) => d.message.lines().next().unwrap_or("").to_string(),
    };
    let path = app_dir.join("pylon.manifest.json");
    match crate::manifest::load_manifest(&path.to_string_lossy()) {
        Ok(m) => {
            if !json_mode {
                println!("  could not evaluate app.ts ({eval_error}); using pylon.manifest.json for shard modules");
            }
            Some(m)
        }
        Err(_) => {
            output::print_warning(&format!(
                "could not evaluate app.ts ({eval_error}) and there is no pylon.manifest.json: shard modules that .gitignore excludes will not be uploaded"
            ));
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Monorepo deploy: pack the pruned workspace, not just the app dir.
//
// An app inside a bun/npm workspace can depend on sibling packages via
// `workspace:*`. Carved out alone, those don't resolve — an UNPUBLISHED one
// (e.g. examples/_shared) can't be recovered at all. The fix: ship the
// workspace so `bun install` resolves `workspace:*` locally (the builder runs
// the install at the workspace root and the runtime chdirs into the app
// subdir). We pack only the app + its TRANSITIVE workspace-dep closure so a
// giant monorepo's unrelated members don't bloat the upload.
// ---------------------------------------------------------------------------

/// The app at `app_subdir` inside the workspace rooted at `root`, plus
/// `member_dirs` (the app + the workspace packages it transitively depends on).
struct WorkspaceDeploy {
    root: PathBuf,
    app_subdir: String,
    member_dirs: Vec<PathBuf>,
}

/// Resolve the workspace context for `app_dir`, or `None` if it's a standalone
/// app (no ancestor declares `workspaces`, or it IS the workspace root).
fn detect_workspace(app_dir: &Path) -> Option<WorkspaceDeploy> {
    let app_dir = app_dir.canonicalize().ok()?;
    let (root, patterns) = find_workspace_root(&app_dir)?;
    let app_subdir = app_dir
        .strip_prefix(&root)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    if app_subdir.is_empty() {
        return None; // the app IS the workspace root — handled as standalone
    }
    let by_name = enumerate_members(&root, &patterns);
    // BFS the transitive workspace-dep closure from the app.
    let mut needed: std::collections::BTreeSet<PathBuf> = std::collections::BTreeSet::new();
    let mut queue = vec![app_dir.clone()];
    needed.insert(app_dir.clone());
    while let Some(dir) = queue.pop() {
        for dep in read_dep_names(&dir.join("package.json")) {
            if let Some(dep_dir) = by_name.get(&dep) {
                if needed.insert(dep_dir.clone()) {
                    queue.push(dep_dir.clone());
                }
            }
        }
    }
    Some(WorkspaceDeploy {
        root,
        app_subdir,
        member_dirs: needed.into_iter().collect(),
    })
}

/// Walk up from `start` for the nearest package.json with a non-empty
/// `workspaces`. Returns (canonical root dir, glob patterns).
fn find_workspace_root(start: &Path) -> Option<(PathBuf, Vec<String>)> {
    for dir in start.ancestors() {
        let Ok(text) = std::fs::read_to_string(dir.join("package.json")) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let patterns = workspaces_patterns(&v);
        if !patterns.is_empty() {
            return Some((dir.to_path_buf(), patterns));
        }
    }
    None
}

/// `workspaces` is either `["pkgs/*"]` or `{ "packages": ["pkgs/*"] }`.
fn workspaces_patterns(pkg: &serde_json::Value) -> Vec<String> {
    let ws = &pkg["workspaces"];
    let arr = if ws.is_array() {
        ws.as_array()
    } else {
        ws.get("packages").and_then(|p| p.as_array())
    };
    arr.map(|a| {
        a.iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect()
    })
    .unwrap_or_default()
}

/// Expand every workspace pattern under `root` → map of package name → dir.
fn enumerate_members(
    root: &Path,
    patterns: &[String],
) -> std::collections::HashMap<String, PathBuf> {
    let mut out = std::collections::HashMap::new();
    for pat in patterns {
        for dir in glob_dirs(root, pat) {
            let Ok(dir) = dir.canonicalize() else {
                continue;
            };
            if let Ok(text) = std::fs::read_to_string(dir.join("package.json")) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                    if let Some(name) = v.get("name").and_then(|n| n.as_str()) {
                        out.insert(name.to_string(), dir);
                    }
                }
            }
        }
    }
    out
}

/// Minimal workspace glob — expands `*` segments (the only wildcard bun
/// workspaces use: `packages/*`, `examples/*/web`).
fn glob_dirs(root: &Path, pattern: &str) -> Vec<PathBuf> {
    let mut frontier = vec![root.to_path_buf()];
    for seg in pattern.split('/').filter(|s| !s.is_empty()) {
        let mut next = Vec::new();
        for base in &frontier {
            if seg == "*" {
                if let Ok(rd) = std::fs::read_dir(base) {
                    for e in rd.flatten() {
                        if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                            next.push(e.path());
                        }
                    }
                }
            } else {
                let p = base.join(seg);
                if p.is_dir() {
                    next.push(p);
                }
            }
        }
        frontier = next;
    }
    frontier
}

/// dependency + devDependency + optionalDependency names from a package.json.
fn read_dep_names(pkg: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(pkg) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for field in ["dependencies", "devDependencies", "optionalDependencies"] {
        if let Some(obj) = v.get(field).and_then(|f| f.as_object()) {
            names.extend(obj.keys().cloned());
        }
    }
    names
}

/// Pack the pruned workspace: the root package.json (with `workspaces` narrowed
/// to the packed members, so `bun install` doesn't look for trimmed ones) + each
/// member dir at its workspace-relative path. No lockfile — the builder
/// fresh-resolves the pruned set (the monorepo lock references trimmed members).
fn build_workspace_tarball(ws: &WorkspaceDeploy, forced: &[PathBuf]) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    {
        let gz = GzEncoder::new(&mut buf, Compression::default());
        let mut tar = tar::Builder::new(gz);
        let root_pkg = rewrite_root_workspaces(&ws.root, &ws.member_dirs)?;
        let mut header = tar::Header::new_gnu();
        header.set_size(root_pkg.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "package.json", root_pkg.as_slice())?;

        walk_into_tar(&mut tar, &ws.root, &ws.member_dirs, forced)?;
        append_forced(&mut tar, &ws.root, forced)?;
        tar.into_inner()?.finish()?;
    }
    Ok(buf)
}

/// Root package.json with `workspaces` rewritten to the packed members' paths.
fn rewrite_root_workspaces(root: &Path, members: &[PathBuf]) -> io::Result<Vec<u8>> {
    let text = std::fs::read_to_string(root.join("package.json"))?;
    let mut v: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let rels: Vec<String> = members
        .iter()
        .filter_map(|d| d.strip_prefix(root).ok())
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .collect();
    v["workspaces"] = serde_json::json!(rels);
    let mut out =
        serde_json::to_vec_pretty(&v).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    out.push(b'\n');
    Ok(out)
}

/// Add the files under each of `dirs` (inside `root`) to `tar`, at their
/// paths relative to `root`.
///
/// Skipped: whatever `.gitignore` and `.pylonignore` files from `root` down
/// ignore (full gitignore syntax: nested files, negation, `**`), then, with
/// no ignore rule able to bring them back, `.git`, `node_modules`, `.pylon`,
/// build output beside its manifest, `.env` and `.env.*` (except
/// `*.example`), OIDC signing keys, and OS clutter. Rules above `root`
/// and the global git excludes do not apply. `pylon.manifest.json` in a walked directory ships
/// even when ignored. `forced` files are appended by `append_forced`.
fn walk_into_tar<W: Write>(
    tar: &mut tar::Builder<W>,
    root: &Path,
    dirs: &[PathBuf],
    forced: &[PathBuf],
) -> io::Result<()> {
    let mut walk = ignore::WalkBuilder::new(root);
    walk.hidden(false)
        .parents(false)
        .ignore(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(false)
        .require_git(false)
        .follow_links(false)
        .add_custom_ignore_filename(".pylonignore");
    let wanted: Vec<PathBuf> = dirs.to_vec();
    let root_owned = root.to_path_buf();
    walk.filter_entry(move |entry| {
        let path = entry.path();
        if path == root_owned {
            return true;
        }
        // Only the requested dirs, and the directories leading to them.
        if !wanted
            .iter()
            .any(|d| path.starts_with(d) || d.starts_with(path))
        {
            return false;
        }
        if entry.file_type().is_some_and(|t| t.is_dir()) {
            let name = entry.file_name().to_string_lossy();
            if EXCLUDE_DIRS_ANYWHERE.iter().any(|d| *d == name) {
                return false;
            }
            if let Some(parent) = path.parent() {
                if is_build_output(parent, &name) {
                    return false;
                }
            }
        }
        true
    });
    let mut added: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for entry in walk.build() {
        let entry = entry.map_err(|e| io::Error::other(e.to_string()))?;
        // Symlinks are skipped: brittle in the cloud's build step.
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        if !dirs.iter().any(|d| path.starts_with(d)) {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if excluded_file(&name) {
            continue;
        }
        // Appended by append_forced. Canonicalize only files whose name
        // matches one, not every file in the tree.
        if forced
            .iter()
            .any(|f| f.file_name() == Some(entry.file_name()))
            && path.canonicalize().is_ok_and(|p| forced.contains(&p))
        {
            continue;
        }
        let rel = path.strip_prefix(root).unwrap_or(path).to_path_buf();
        tar.append_path_with_name(path, &rel)?;
        added.insert(rel);
    }
    // pylon.manifest.json ships even when ignored (it near-universally is:
    // it is generated). The cloud build reads manifest-derived features
    // (fonts, SSR route metadata) from it; the local copy matches what the
    // developer just ran.
    for dir in dirs {
        let manifest = dir.join("pylon.manifest.json");
        let rel = manifest
            .strip_prefix(root)
            .unwrap_or(&manifest)
            .to_path_buf();
        // The path itself must be a regular file: a symlink could point at
        // `.env` or outside the project.
        let regular = std::fs::symlink_metadata(&manifest).is_ok_and(|m| m.file_type().is_file());
        if regular && !added.contains(&rel) {
            tar.append_path_with_name(&manifest, &rel)?;
        }
    }
    Ok(())
}

/// Count entries inside a gzipped tar, for the "N files" status line.
/// Best-effort — failure just hides the count, doesn't block deploy.
fn count_tar_entries(tarball: &[u8]) -> io::Result<usize> {
    use flate2::read::GzDecoder;
    let mut count = 0;
    let mut archive = tar::Archive::new(GzDecoder::new(tarball));
    for entry in archive.entries()? {
        let entry = entry?;
        if entry.header().entry_type().is_file() {
            count += 1;
        }
        // The tar iterator manages advancing past entry data automatically
        // when we drop the entry — no manual seek needed.
    }
    Ok(count)
}

/// No project is linked in this directory. On a TTY, offer to create + link
/// one so `pylon deploy` is a true one-command first deploy; off a TTY, point
/// the user at the explicit path. Reuses createProject + the same context
/// files `pylon projects use` writes, so subsequent deploys target it.
fn ensure_deploy_project(
    creds: &crate::cloud_client::Credentials,
    json_mode: bool,
) -> Result<String, String> {
    use std::io::{BufRead, IsTerminal, Write};

    let default_slug = crate::commands::cloud_projects::current_dir_slug();

    // Non-interactive (CI / --json / piped): don't guess a slug — tell them
    // how, starting with the org when the account has none.
    if json_mode || !std::io::stdin().is_terminal() {
        let no_project = "No project is linked here. Create one first:\n  pylon projects create\nthen re-run `pylon deploy` (or pass --project <slug>).";
        return Err(match crate::commands::cloud_orgs::list_orgs(creds) {
            Ok(orgs) if orgs.is_empty() => format!(
                "{}\n{no_project}",
                crate::commands::cloud_orgs::no_org_text(
                    &crate::commands::cloud_orgs::suggested_org_name(creds.user_email.as_deref())
                )
            ),
            _ => no_project.to_string(),
        });
    }

    #[derive(serde::Deserialize)]
    struct ProjRow {
        slug: String,
        name: String,
        #[serde(rename = "orgSlug")]
        org_slug: Option<String>,
    }
    let projects: Vec<ProjRow> =
        crate::cloud_client::post_json(creds, "/api/fn/listMyProjectsForCli", &())
            .map_err(|e| format!("Couldn't list your projects: {e}"))?;

    println!();
    if projects.is_empty() {
        print!("No project is linked here. Create \"{default_slug}\" and deploy? [Y/n] ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        let lc = line.trim().to_ascii_lowercase();
        if lc == "n" || lc == "no" {
            return Err("Aborted — nothing deployed.".into());
        }
    } else {
        println!("No project is linked in this directory.");
        println!("  [Enter]  create a new project \"{default_slug}\"");
        for (i, p) in projects.iter().enumerate() {
            let org = p.org_slug.as_deref().unwrap_or("?");
            println!(
                "  {:>2}.     use existing {}/{} ({})",
                i + 1,
                org,
                p.slug,
                p.name
            );
        }
        print!("Choice: ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        let choice = line.trim();
        if !choice.is_empty() {
            match choice.parse::<usize>() {
                Ok(n) if n >= 1 && n <= projects.len() => {
                    let slug = projects[n - 1].slug.clone();
                    let _ = crate::project_context::write_context_file(&slug);
                    return Ok(slug);
                }
                _ => return Err("Out of range.".into()),
            }
        }
        // empty (Enter) falls through to create.
    }

    create_project_for_deploy(creds, &default_slug)
}

/// Create a project named after the current directory (with a suffix when
/// that slug is taken), then link it (`.pylon/project`) so this and future
/// deploys target it.
fn create_project_for_deploy(
    creds: &crate::cloud_client::Credentials,
    slug: &str,
) -> Result<String, String> {
    use crate::commands::cloud_projects::{create_failure_text, create_project, NewProject};

    // An account with no org is asked for a name and gets one here, so the
    // first deploy does not stop at the org step.
    let org = match crate::commands::cloud_orgs::ensure_org(creds, false)? {
        crate::commands::cloud_orgs::OrgChoice::One(org) => org,
        crate::commands::cloud_orgs::OrgChoice::Several(_) => {
            return Err(
                "You belong to multiple orgs — run `pylon projects create --org <org>`, \
                 then `pylon deploy`."
                    .into(),
            )
        }
    };

    let created = create_project(
        creds,
        &NewProject {
            org_id: &org.id,
            name: slug,
            slug,
            slug_from_folder: true,
            region: None,
            database: None,
        },
    )
    .map_err(|e| create_failure_text(&e, &org.slug, true))?;
    let _ = crate::project_context::write_context_file(&created.slug);
    println!(
        "✓ Created project {} in org {} — deploying...",
        created.slug, org.slug
    );
    Ok(created.slug)
}

/// The deployed app boots on the runtime matching the `@pylonsync/*`
/// version in its package.json, not on this CLI's version. When the two
/// differ the deploy still works, but the app runs a binary the developer
/// has not been testing against locally (`pylon dev` uses this CLI). Say so
/// once, before the upload, so the skew is a choice rather than a surprise.
fn warn_on_runtime_version_skew(cwd: &Path, json_mode: bool) {
    let Some(declared) = std::fs::read_to_string(cwd.join("package.json"))
        .ok()
        .and_then(|text| crate::commands::cloud_runtime::declared_sdk_version_in(&text))
    else {
        return;
    };
    let cli = env!("CARGO_PKG_VERSION");
    if declared == cli {
        return;
    }
    if json_mode {
        output::print_json(&serde_json::json!({
            "code": "RUNTIME_VERSION_SKEW",
            "cli": cli,
            "declared": declared,
            "message": "the app will boot on the runtime matching package.json, not this CLI",
        }));
        return;
    }
    println!(
        "  ! package.json declares @pylonsync/* {declared}; this CLI is {cli}.\n    \
         The app boots on pylon {declared}. To run the same binary locally and in the cloud,\n    \
         either bump the dependency to {cli} or run `pylon upgrade {declared}`."
    );
}

#[cfg(test)]
mod workspace_deploy_tests {
    use super::*;
    use std::fs;

    fn write(p: &Path, body: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }

    // app → @scope/lib (workspace) → (nothing). @scope/unused is a member but
    // NOT a dep of app, so it must be pruned out.
    fn fake_workspace(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("pylon-ws-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        write(
            &root.join("package.json"),
            r#"{"name":"root","private":true,"workspaces":["packages/*"]}"#,
        );
        write(
            &root.join("packages/app/package.json"),
            r#"{"name":"@scope/app","dependencies":{"@scope/lib":"workspace:*","lodash":"^4"}}"#,
        );
        write(&root.join("packages/app/app.ts"), "// app");
        write(
            &root.join("packages/lib/package.json"),
            r#"{"name":"@scope/lib"}"#,
        );
        write(&root.join("packages/lib/index.ts"), "// lib");
        write(
            &root.join("packages/unused/package.json"),
            r#"{"name":"@scope/unused"}"#,
        );
        write(&root.join("packages/unused/index.ts"), "// unused");
        root.canonicalize().unwrap()
    }

    #[test]
    fn detect_computes_transitive_closure_and_prunes_unused() {
        let root = fake_workspace("detect");
        let ws = detect_workspace(&root.join("packages/app")).expect("workspace detected");
        assert_eq!(ws.app_subdir, "packages/app");
        let mut rels: Vec<String> = ws
            .member_dirs
            .iter()
            .map(|d| {
                d.strip_prefix(&ws.root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        rels.sort();
        assert_eq!(
            rels,
            vec!["packages/app", "packages/lib"],
            "must include app + its workspace dep, not unused"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tarball_packs_pruned_members_and_rewrites_workspaces() {
        use flate2::read::GzDecoder;
        let root = fake_workspace("tarball");
        let ws = detect_workspace(&root.join("packages/app")).unwrap();
        let tar_bytes = build_workspace_tarball(&ws, &[]).unwrap();
        let mut ar = tar::Archive::new(GzDecoder::new(&tar_bytes[..]));
        let mut paths = Vec::new();
        let mut root_pkg = String::new();
        for e in ar.entries().unwrap() {
            let mut e = e.unwrap();
            let p = e.path().unwrap().to_string_lossy().to_string();
            if p == "package.json" {
                use std::io::Read;
                e.read_to_string(&mut root_pkg).unwrap();
            }
            paths.push(p);
        }
        assert!(
            paths.iter().any(|p| p == "packages/app/app.ts"),
            "app source packed"
        );
        assert!(
            paths.iter().any(|p| p == "packages/lib/index.ts"),
            "workspace dep packed"
        );
        assert!(
            !paths.iter().any(|p| p.starts_with("packages/unused")),
            "unused member pruned: {paths:?}"
        );
        let v: serde_json::Value = serde_json::from_str(&root_pkg).unwrap();
        let ws_field: Vec<String> = v["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap().to_string())
            .collect();
        assert!(
            ws_field.contains(&"packages/app".to_string())
                && ws_field.contains(&"packages/lib".to_string())
        );
        assert!(
            !ws_field.contains(&"packages/unused".to_string()),
            "root workspaces narrowed to packed members"
        );
        let _ = fs::remove_dir_all(&root);
    }
}

// ---------------------------------------------------------------------------
// Required environment variables
// ---------------------------------------------------------------------------

/// The declared variables that the project has no secret for.
///
/// Pure so the comparison is testable without a cloud round-trip. Names are
/// compared exactly: env is case-sensitive on every platform this deploys to,
/// and quietly matching `site_url` against `SITE_URL` would let a deploy
/// through that then reads nothing at runtime.
fn missing_required_env<'a>(
    declared: &'a [pylon_kernel::ManifestRequiredEnv],
    present: &[&str],
) -> Vec<&'a pylon_kernel::ManifestRequiredEnv> {
    let have: std::collections::HashSet<&str> = present.iter().copied().collect();
    declared
        .iter()
        .filter(|v| !have.contains(v.name.as_str()))
        .collect()
}

/// The app env names the host sets from the app's services: each `urlEnv`
/// and `tokenEnv`.
fn service_provided_env(services: &[pylon_kernel::ManifestService]) -> Vec<&str> {
    services
        .iter()
        .flat_map(|s| {
            s.url_env
                .as_deref()
                .into_iter()
                .chain(s.token_env.as_deref())
        })
        .collect()
}

/// Compare `requiredEnv` in the manifest against the project's secrets.
///
/// Only a definite answer stops a deploy. No manifest, nothing declared, or
/// a cloud call that fails all fall through: this check exists to catch a
/// misconfiguration, and turning a flaky network into a blocked release
/// would be a worse failure than the one it prevents.
fn check_required_env(
    creds: &crate::cloud_client::Credentials,
    project_slug: &str,
    json_mode: bool,
) -> Result<(), String> {
    let manifest = match crate::manifest::load_manifest("pylon.manifest.json") {
        Ok(m) => m,
        // Deploy validates the manifest further down and reports it properly
        // there; saying it twice here helps nobody.
        Err(_) => return Ok(()),
    };
    if manifest.required_env.is_empty() {
        return Ok(());
    }

    #[derive(serde::Serialize)]
    struct SlugArgs<'a> {
        slug: &'a str,
    }
    #[derive(serde::Deserialize)]
    struct ProjectId {
        id: String,
    }
    #[derive(serde::Serialize)]
    struct ProjectArgs<'a> {
        #[serde(rename = "projectId")]
        project_id: &'a str,
    }
    #[derive(serde::Deserialize)]
    struct Secret {
        key: String,
    }

    let project: ProjectId = match post_json(
        creds,
        "/api/fn/getProjectForCli",
        &SlugArgs { slug: project_slug },
    ) {
        Ok(p) => p,
        Err(_) => return Ok(()),
    };
    let secrets: Vec<Secret> = match post_json(
        creds,
        "/api/fn/listSecrets",
        &ProjectArgs {
            project_id: &project.id,
        },
    ) {
        Ok(s) => s,
        Err(_) => return Ok(()),
    };

    let mut present: Vec<&str> = secrets.iter().map(|s| s.key.as_str()).collect();
    // A variable a service provides (its URL, its token) is set by the host
    // during the deploy. It has no secret before the first one.
    present.extend(service_provided_env(&manifest.services));
    // Variables the host sets on every machine (PYLON_PUBLIC_URL and the
    // like). The host refuses a secret of the same name, so asking for one
    // would stop the deploy for good. A host that does not answer this call
    // names none.
    #[derive(serde::Deserialize)]
    struct ManagedKeys {
        #[serde(default)]
        keys: Vec<String>,
    }
    let managed: Vec<String> =
        post_json::<_, ManagedKeys>(creds, "/api/fn/listManagedEnvKeys", &())
            .map(|m| m.keys)
            .unwrap_or_default();
    present.extend(managed.iter().map(String::as_str));
    let missing = missing_required_env(&manifest.required_env, &present);

    if missing.is_empty() {
        if !json_mode {
            println!("  Required env: {} present.", manifest.required_env.len());
        }
        return Ok(());
    }

    let names: Vec<&str> = missing.iter().map(|v| v.name.as_str()).collect();
    if json_mode {
        return Err(format!(
            "{{\"error\":\"MISSING_REQUIRED_ENV\",\"missing\":{}}}",
            serde_json::to_string(&names).unwrap_or_else(|_| "[]".into())
        ));
    }

    let mut out = String::from("This app declares env it does not have:\n");
    for v in &missing {
        out.push_str(&format!("\n  {}", v.name));
        if !v.description.is_empty() {
            out.push_str(&format!("\n    {}", v.description));
        }
    }
    out.push_str("\n\nSet each one, then deploy again:");
    for name in &names {
        out.push_str(&format!("\n  pylon secrets set {name} <value>"));
    }
    Err(out)
}

/// What stops a deploy of these services, as lines to print: a directory
/// that is missing or empty, and a secret a service reads that the project
/// does not have. `present` is None when the project's secrets could not be
/// listed; then only the directories are checked.
fn service_problems(
    services: &[pylon_kernel::ManifestService],
    app_dir: &Path,
    present: Option<&[&str]>,
) -> Vec<String> {
    let mut problems = Vec::new();
    for service in services {
        let dir = app_dir.join(&service.dir);
        let has_files = std::fs::read_dir(&dir)
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(false);
        if !dir.is_dir() {
            problems.push(format!(
                "service \"{}\": no directory at {}",
                service.name, service.dir
            ));
        } else if !has_files {
            problems.push(format!(
                "service \"{}\": {} is empty",
                service.name, service.dir
            ));
        }
        if let Some(present) = present {
            for name in &service.env {
                if !present.contains(&name.as_str()) {
                    problems.push(format!(
                        "service \"{}\": the project has no secret named {name} (pylon secrets set {name} <value>)",
                        service.name
                    ));
                }
            }
        }
    }
    problems
}

/// What stops a deploy of the manifest's services: a `per` rule the manifest
/// breaks, then what `service_problems` finds.
fn manifest_service_problems(
    manifest: &pylon_kernel::AppManifest,
    app_dir: &Path,
    present: Option<&[&str]>,
) -> Vec<String> {
    let mut problems: Vec<String> = manifest.validate_per_services().err().into_iter().collect();
    problems.extend(service_problems(&manifest.services, app_dir, present));
    problems
}

/// Check the services the app declares before anything is uploaded. No
/// manifest or no services passes. A cloud call that fails skips the secret
/// check and keeps the directory check, which needs no network.
fn check_services(
    creds: &crate::cloud_client::Credentials,
    project_slug: &str,
    app_dir: &Path,
    json_mode: bool,
) -> Result<(), String> {
    let manifest = match crate::manifest::load_manifest(
        &app_dir.join("pylon.manifest.json").to_string_lossy(),
    ) {
        Ok(m) => m,
        Err(_) => return Ok(()),
    };
    if manifest.services.is_empty() {
        return Ok(());
    }

    #[derive(serde::Serialize)]
    struct SlugArgs<'a> {
        slug: &'a str,
    }
    #[derive(serde::Deserialize)]
    struct ProjectId {
        id: String,
    }
    #[derive(serde::Serialize)]
    struct ProjectArgs<'a> {
        #[serde(rename = "projectId")]
        project_id: &'a str,
    }
    #[derive(serde::Deserialize)]
    struct Secret {
        key: String,
    }
    let secrets: Option<Vec<Secret>> = post_json::<_, ProjectId>(
        creds,
        "/api/fn/getProjectForCli",
        &SlugArgs { slug: project_slug },
    )
    .ok()
    .and_then(|project| {
        post_json(
            creds,
            "/api/fn/listSecrets",
            &ProjectArgs {
                project_id: &project.id,
            },
        )
        .ok()
    });
    let present: Option<Vec<&str>> = secrets
        .as_ref()
        .map(|rows| rows.iter().map(|s| s.key.as_str()).collect());

    let problems = manifest_service_problems(&manifest, app_dir, present.as_deref());
    if problems.is_empty() {
        if !json_mode {
            let names: Vec<&str> = manifest.services.iter().map(|s| s.name.as_str()).collect();
            println!("  Services: {}.", names.join(", "));
        }
        return Ok(());
    }
    if json_mode {
        return Err(format!(
            "{{\"error\":\"SERVICES_NOT_DEPLOYABLE\",\"problems\":{}}}",
            serde_json::to_string(&problems).unwrap_or_else(|_| "[]".into())
        ));
    }
    let mut out = String::from("This app's services cannot be deployed:\n");
    for problem in &problems {
        out.push_str(&format!("\n  {problem}"));
    }
    Err(out)
}

#[cfg(test)]
mod tests {
    // -----------------------------------------------------------------
    // Services
    // -----------------------------------------------------------------

    fn svc(name: &str, dir: &str, env: &[&str]) -> pylon_kernel::ManifestService {
        serde_json::from_value(serde_json::json!({
            "name": name, "dir": dir, "start": "run", "urlEnv": "S_URL", "env": env,
        }))
        .unwrap()
    }

    #[test]
    fn a_service_with_its_directory_and_secrets_passes() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("services/worker")).unwrap();
        std::fs::write(tmp.path().join("services/worker/app.py"), "x").unwrap();
        let services = [svc("worker", "services/worker", &["MAPS_KEY"])];
        assert!(
            super::service_problems(&services, tmp.path(), Some(&["MAPS_KEY", "OTHER"])).is_empty()
        );
        // Secrets could not be listed: only the directory is checked.
        assert!(super::service_problems(&services, tmp.path(), None).is_empty());
    }

    #[test]
    fn a_missing_or_empty_directory_and_a_missing_secret_are_named() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("services/empty")).unwrap();
        let services = [
            svc("gone", "services/gone", &[]),
            svc("empty", "services/empty", &["A", "B"]),
        ];
        let problems = super::service_problems(&services, tmp.path(), Some(&["A"]));
        assert_eq!(problems.len(), 3);
        assert!(problems[0].contains("\"gone\": no directory at services/gone"));
        assert!(problems[1].contains("services/empty is empty"));
        assert!(problems[2].contains("no secret named B"));
    }

    fn per_svc(name: &str, dir: &str, entity: &str) -> pylon_kernel::ManifestService {
        serde_json::from_value(serde_json::json!({
            "name": name, "dir": dir, "start": "run", "per": entity, "maxInstances": 500,
            "deleteAfterIdleDays": 30,
        }))
        .unwrap()
    }

    fn manifest_with(
        entities: &[&str],
        services: Vec<pylon_kernel::ManifestService>,
    ) -> pylon_kernel::AppManifest {
        pylon_kernel::AppManifest {
            entities: entities
                .iter()
                .map(|name| {
                    serde_json::from_value(
                        serde_json::json!({ "name": name, "fields": [], "indexes": [] }),
                    )
                    .unwrap()
                })
                .collect(),
            services,
            ..Default::default()
        }
    }

    #[test]
    fn a_service_per_row_of_an_entity_passes() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("services/editor")).unwrap();
        std::fs::write(tmp.path().join("services/editor/server.ts"), "x").unwrap();
        let editor = per_svc("editor", "services/editor", "Film");
        assert!(editor.url_env.is_none());
        assert_eq!(editor.max_instances, Some(500));
        assert_eq!(editor.delete_after_idle_days, Some(30));
        let manifest = manifest_with(&["Film"], vec![editor]);
        assert!(super::manifest_service_problems(&manifest, tmp.path(), None).is_empty());
        // It sets no variable on the app.
        assert!(super::service_provided_env(&manifest.services).is_empty());
    }

    #[test]
    fn a_broken_per_rule_is_reported_before_the_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let manifest = manifest_with(&["Doc"], vec![per_svc("editor", "services/editor", "Film")]);
        let problems = super::manifest_service_problems(&manifest, tmp.path(), None);
        assert_eq!(problems.len(), 2);
        assert!(problems[0].contains("per names \"Film\", which is not an entity of this app"));
        assert!(problems[1].contains("no directory at services/editor"));

        let mut with_url = per_svc("editor", "services/editor", "Film");
        with_url.url_env = Some("EDITOR_URL".into());
        let problems = super::manifest_service_problems(
            &manifest_with(&["Film"], vec![with_url]),
            tmp.path(),
            None,
        );
        assert!(problems[0].contains("cannot have urlEnv, tokenEnv or keepAwake"));

        let mut no_max = per_svc("editor", "services/editor", "Film");
        no_max.max_instances = None;
        let problems = super::manifest_service_problems(
            &manifest_with(&["Film"], vec![no_max]),
            tmp.path(),
            None,
        );
        assert!(problems[0].contains("needs maxInstances"));

        let mut shared = svc("worker", "services/worker", &[]);
        shared.max_instances = Some(5);
        let problems =
            super::manifest_service_problems(&manifest_with(&[], vec![shared]), tmp.path(), None);
        assert!(problems[0].contains("maxInstances and deleteAfterIdleDays need per"));

        let mut no_url = svc("worker", "services/worker", &[]);
        no_url.url_env = None;
        let problems =
            super::manifest_service_problems(&manifest_with(&[], vec![no_url]), tmp.path(), None);
        assert!(problems[0].contains("urlEnv is required"));
    }

    #[test]
    fn required_env_a_service_provides_is_not_missing() {
        let mut worker = svc("worker", "w", &[]);
        worker.url_env = Some("WORKER_URL".into());
        worker.token_env = Some("WORKER_TOKEN".into());
        let services = [worker, svc("plain", "p", &[])];
        let provided = super::service_provided_env(&services);
        assert_eq!(provided, vec!["WORKER_URL", "WORKER_TOKEN", "S_URL"]);
        let declared = [req("WORKER_URL"), req("WORKER_TOKEN"), req("MAPS_KEY")];
        let missing = super::missing_required_env(&declared, &provided);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].name, "MAPS_KEY");
    }

    #[test]
    fn required_env_the_host_sets_is_not_missing() {
        let declared = [req("PYLON_PUBLIC_URL"), req("SITE_URL")];
        let missing = super::missing_required_env(&declared, &["PYLON_PUBLIC_URL"]);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].name, "SITE_URL");
    }

    #[test]
    fn a_service_entry_takes_its_defaults() {
        let s = svc("worker", "w", &[]);
        assert_eq!(s.port, 8080);
        assert_eq!(s.health_path, "/");
        assert!(!s.keep_awake);
        assert!(s.token_env.is_none());
    }

    // -----------------------------------------------------------------
    // Required env
    // -----------------------------------------------------------------

    fn req(name: &str) -> pylon_kernel::ManifestRequiredEnv {
        pylon_kernel::ManifestRequiredEnv {
            name: name.into(),
            description: String::new(),
        }
    }

    #[test]
    fn nothing_declared_never_blocks() {
        assert!(missing_required_env(&[], &["SITE_URL"]).is_empty());
    }

    #[test]
    fn a_declared_var_the_project_has_is_not_missing() {
        let declared = vec![req("SITE_URL")];
        assert!(missing_required_env(&declared, &["SITE_URL", "PYLON_SECRET"]).is_empty());
    }

    #[test]
    fn a_declared_var_the_project_lacks_is_reported() {
        let declared = vec![req("SITE_URL"), req("STRIPE_KEY")];
        let missing = missing_required_env(&declared, &["SITE_URL"]);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].name, "STRIPE_KEY");
    }

    #[test]
    fn every_missing_var_is_reported_not_just_the_first() {
        // Reporting one at a time turns a single fix into three deploys.
        let declared = vec![req("A"), req("B"), req("C")];
        let missing = missing_required_env(&declared, &["B"]);
        assert_eq!(
            missing.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(),
            vec!["A", "C"]
        );
    }

    #[test]
    fn the_comparison_is_case_sensitive() {
        // env is case-sensitive, so a near-match is still missing. Matching
        // loosely would pass a deploy that reads nothing at runtime.
        let declared = vec![req("SITE_URL")];
        assert_eq!(missing_required_env(&declared, &["site_url"]).len(), 1);
    }

    use super::*;

    fn tar_entry_names(tarball: &[u8]) -> Vec<String> {
        let gz = flate2::read::GzDecoder::new(tarball);
        let mut archive = tar::Archive::new(gz);
        archive
            .entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn tarball_ships_manifest_even_when_gitignored() {
        let dir = std::env::temp_dir().join(format!("pylon-tar-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("app.ts"), "export {};").unwrap();
        std::fs::write(dir.join("pylon.manifest.json"), "{}").unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        // Both gitignored — but the manifest is required build input.
        std::fs::write(dir.join(".gitignore"), "pylon.manifest.json\nnotes.txt\n").unwrap();

        let tarball = build_tarball(&dir, &[]).unwrap();
        let names = tar_entry_names(&tarball);
        assert!(
            names.iter().any(|n| n == "pylon.manifest.json"),
            "gitignored manifest must still ship: {names:?}"
        );
        assert!(
            !names.iter().any(|n| n == "notes.txt"),
            "other gitignored files must stay excluded: {names:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tarball_follows_gitignore_and_pylonignore_but_never_ships_env() {
        let outer = std::env::temp_dir().join(format!("pylon-tar-ignore-{}", std::process::id()));
        let dir = outer.join("app");
        let w = |rel: &str, body: &str| {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        // A rule above the project root does not apply.
        std::fs::create_dir_all(&outer).unwrap();
        std::fs::write(outer.join(".gitignore"), "app.ts\n").unwrap();
        w("app.ts", "export {};");
        w("functions/lookup.ts", "export {};");
        w(".gitignore", "*.log\n.env*\n!.env.example\nlogs/**\n");
        w(
            ".pylonignore",
            ".claude/worktrees/\nvideo/\n!video/keep.txt\n",
        );
        w("functions/.gitignore", "scratch.ts\n");
        w("functions/scratch.ts", "x");
        w("debug.log", "x");
        w("logs/a/b.txt", "x");
        w(".claude/worktrees/agent/app.ts", "x");
        w(".claude/settings.json", "{}");
        w("video/clip.mp4", "x");
        w("video/keep.txt", "x");
        w(".env", "SECRET=1");
        w(".env.production", "SECRET=1");
        w(".env.example", "SECRET=");
        w(".pylon/dev.db", "x");
        w("oidc-signing-key.pem", "fixture");
        w("sub/sessions.db.oidc-key.pem", "fixture");
        w("sub/public-ca.pem", "fixture");
        // A negation cannot bring back a hard exclusion.
        w("sub/.gitignore", "!.env\n");
        w("sub/.env", "SECRET=1");

        let names = tar_entry_names(&build_tarball(&dir, &[]).unwrap());
        for present in [
            "app.ts",
            "functions/lookup.ts",
            "sub/public-ca.pem",
            ".gitignore",
            ".pylonignore",
            "functions/.gitignore",
            ".claude/settings.json",
            ".env.example",
        ] {
            assert!(
                names.iter().any(|n| n == present),
                "{present} missing: {names:?}"
            );
        }
        for absent in [
            "functions/scratch.ts",
            "debug.log",
            "logs/a/b.txt",
            ".claude/worktrees/agent/app.ts",
            "video/clip.mp4",
            ".env",
            ".env.production",
            ".pylon/dev.db",
            "sub/.env",
            "oidc-signing-key.pem",
            "sub/sessions.db.oidc-key.pem",
        ] {
            assert!(
                !names.iter().any(|n| n == absent),
                "{absent} shipped: {names:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&outer);
    }

    #[test]
    fn tarball_rejects_a_forced_private_file() {
        let dir = tempfile::tempdir().unwrap();
        let wasm = b"\0asm\x01\x00\x00\x00".as_slice();
        for (name, contents) in [
            (".env.production", wasm),
            ("oidc-signing-key.pem", wasm),
            ("sessions.db.oidc-key.pem", wasm),
            ("local-private-file", b"fixture".as_slice()),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, contents).unwrap();
            let result = build_tarball(dir.path(), &[path.canonicalize().unwrap()]);
            assert!(result.is_err(), "accepted {name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn tarball_does_not_follow_a_symlinked_manifest() {
        let dir = std::env::temp_dir().join(format!("pylon-tar-symlink-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("app.ts"), "export {};").unwrap();
        std::fs::write(dir.join(".env"), "SECRET=1").unwrap();
        std::os::unix::fs::symlink(dir.join(".env"), dir.join("pylon.manifest.json")).unwrap();
        let names = tar_entry_names(&build_tarball(&dir, &[]).unwrap());
        assert!(
            !names.iter().any(|n| n == "pylon.manifest.json"),
            "{names:?}"
        );
        assert!(!names.iter().any(|n| n == ".env"), "{names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tarball_ships_shard_modules_once_whatever_the_ignore_rules() {
        let dir = std::env::temp_dir().join(format!("pylon-tar-shards-{}", std::process::id()));
        let krate = dir.join("shards/arena");
        let built = krate.join("target/wasm32-unknown-unknown/release");
        std::fs::create_dir_all(&built).unwrap();
        std::fs::write(dir.join("app.ts"), "export {};").unwrap();
        std::fs::write(krate.join("Cargo.toml"), "[package]").unwrap();
        std::fs::write(built.join("arena.wasm"), b"\0asm").unwrap();
        std::fs::write(dir.join("shards/arena.wasm"), b"\0asm").unwrap();
        std::fs::write(dir.join(".gitignore"), "*.wasm\n").unwrap();

        let forced = vec![
            dir.join("shards/arena.wasm").canonicalize().unwrap(),
            built.join("arena.wasm").canonicalize().unwrap(),
        ];
        let names = tar_entry_names(&build_tarball(&dir, &forced).unwrap());
        let count = |n: &str| names.iter().filter(|x| *x == n).count();
        assert_eq!(count("shards/arena.wasm"), 1, "{names:?}");
        assert_eq!(
            count("shards/arena/target/wasm32-unknown-unknown/release/arena.wasm"),
            1,
            "{names:?}"
        );
        assert_eq!(count("app.ts"), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // `build`, `dist` and friends were matched by name at any depth, so a
    // route directory called `app/build/` was dropped from every upload and
    // the deploy still reported success. Stack0 Build shipped that way for a
    // day with its whole builder page 404ing.
    #[test]
    fn tarball_keeps_route_dirs_named_like_build_output() {
        let dir = std::env::temp_dir().join(format!(
            "pylon-tar-routes-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("app/build")).unwrap();
        std::fs::create_dir_all(dir.join("app/dist")).unwrap();
        std::fs::create_dir_all(dir.join("app/build/node_modules")).unwrap();
        std::fs::create_dir_all(dir.join("build")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        std::fs::create_dir_all(dir.join("desktop/src-tauri/target/debug")).unwrap();
        std::fs::write(dir.join("package.json"), "{}").unwrap();
        std::fs::write(dir.join("desktop/src-tauri/Cargo.toml"), "").unwrap();
        std::fs::write(dir.join("desktop/src-tauri/target/debug/junk.o"), "//").unwrap();
        std::fs::write(dir.join("app.ts"), "export {};").unwrap();
        std::fs::write(dir.join("app/build/page.tsx"), "export default () => null;").unwrap();
        std::fs::write(dir.join("app/dist/page.tsx"), "export default () => null;").unwrap();
        std::fs::write(dir.join("app/build/node_modules/junk.js"), "//").unwrap();
        std::fs::write(dir.join("build/bundle.js"), "//").unwrap();
        std::fs::write(dir.join("node_modules/pkg/index.js"), "//").unwrap();

        let names = tar_entry_names(&build_tarball(&dir, &[]).unwrap());
        assert!(
            names.iter().any(|n| n == "app/build/page.tsx"),
            "a route directory named `build` is source, not output: {names:?}"
        );
        assert!(
            names.iter().any(|n| n == "app/dist/page.tsx"),
            "same for `dist`: {names:?}"
        );
        assert!(
            !names.iter().any(|n| n.starts_with("build/")),
            "build output at the package root still goes: {names:?}"
        );
        assert!(
            !names.iter().any(|n| n.contains("node_modules")),
            "node_modules is excluded at every depth: {names:?}"
        );
        // A nested Cargo package's `target/` is output wherever it sits.
        assert!(
            !names.iter().any(|n| n.contains("src-tauri/target")),
            "a nested Cargo target/ still goes: {names:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Without a manifest beside it, a directory named like build output is
    // just a directory. Erring toward shipping is the safe direction: a few
    // extra files cost bytes, a dropped route costs a page.
    #[test]
    fn a_build_dir_with_no_manifest_beside_it_ships() {
        let dir = std::env::temp_dir().join(format!(
            "pylon-tar-nomanifest-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("build")).unwrap();
        std::fs::write(dir.join("app.ts"), "export {};").unwrap();
        std::fs::write(dir.join("build/page.tsx"), "export default () => null;").unwrap();

        let names = tar_entry_names(&build_tarball(&dir, &[]).unwrap());
        assert!(
            names.iter().any(|n| n == "build/page.tsx"),
            "no package.json means `build` is not output: {names:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
