use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use pylon_kernel::{Diagnostic, ExitCode, Severity};
use serde::Serialize;

use crate::bun::run_bun_codegen;
use crate::client_codegen::generate_client_ts;
use crate::commands::args::{collect_positional, parse_port};
use crate::manifest::{parse_manifest, validate_all};
use crate::output::{print_diagnostics, print_json};
use crate::studio_config;

const DEFAULT_PORT: u16 = 4321;

// ---------------------------------------------------------------------------
// Output types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct DevOutput {
    code: &'static str,
    name: String,
    version: String,
    entry: String,
    entities: Vec<String>,
    queries: Vec<String>,
    actions: Vec<String>,
    policies: Vec<String>,
    routes: Vec<String>,
    warnings: Vec<DevWarning>,
}

#[derive(Serialize)]
struct DevWarning {
    code: String,
    message: String,
}

#[derive(Serialize)]
struct WatchEvent {
    code: &'static str,
    rebuild: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    diagnostics: Vec<Diagnostic>,
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub fn run(args: &[String], json_mode: bool) -> ExitCode {
    let once_mode = args.iter().any(|a| a == "--once");

    // Load .env / .env.local before anything else so the runtime sees
    // the resulting env vars when it boots. Process env always wins; among
    // files, .env.local overrides .env. We walk up from cwd to find them
    // — monorepos like pylon-cloud put env files at the workspace root
    // while `pylon dev` runs from apps/<name>/.
    let loaded_env = load_env_files();
    if !json_mode && !loaded_env.is_empty() {
        for p in &loaded_env {
            println!("  env: {}", p.display());
        }
    }

    // React's client bundle and the SSR runner must agree on build mode or
    // hydration fails with React #418 (dev/prod builds emit different hydration
    // markers). `pylon dev` is a development server, so default
    // NODE_ENV=development: the client bundler then compiles React's dev build
    // (ssr-client-bundler reads process.env.NODE_ENV), matching the SSR runner
    // (dev by default), which clears the #418 AND surfaces React's dev-only
    // warnings. Set only when unset so a user's process env / .env choice wins.
    // Safety: single-threaded here — server/runner threads spawn later.
    if std::env::var_os("NODE_ENV").is_none() {
        std::env::set_var("NODE_ENV", "development");
    }

    let port = parse_port(args, DEFAULT_PORT);

    // Interfaces to listen on. `pylon dev` serves this machine only unless
    // `--host` (or PYLON_HOST) says otherwise; the runtime reads PYLON_HOST
    // for every port it opens, and a re-exec on reload inherits it.
    let scope = match resolve_dev_host(
        super::args::parse_host_arg(args),
        std::env::var("PYLON_HOST").ok(),
    ) {
        Ok(s) => s,
        Err(e) => {
            print_diagnostics(
                &[Diagnostic {
                    severity: Severity::Error,
                    code: "DEV_BAD_HOST".into(),
                    message: e,
                    span: None,
                    hint: Some("pylon dev --host 0.0.0.0 listens on every interface".into()),
                }],
                json_mode,
            );
            return ExitCode::Usage;
        }
    };
    // Safety: single-threaded here — server/runner threads spawn later.
    std::env::set_var("PYLON_HOST", &scope.1);
    if !json_mode && !scope.0.is_loopback_only() {
        eprintln!(
            "[pylon] listening on {host} — other devices on this network can reach the dev server.\n\
             [pylon] Dev shortcuts (dev_code in auth responses, POST /api/auth/session, open /admin,\n\
             [pylon] the file-write API) stay limited to this machine. PYLON_DEV_TRUST_REMOTE=1 gives\n\
             [pylon] them to every device that can connect — only do that on a network you control.",
            host = scope.0.display_host()
        );
    }

    let positional: Vec<&str> = collect_positional(args, "dev");

    let entry_file = match positional.first() {
        Some(f) => f.to_string(),
        None => {
            // Auto-discover the entry file. Both `app.ts` and `schema.ts`
            // are conventional names; the create-pylon templates use
            // `app.ts`, but several of Eric's downstream apps (yapless,
            // pulse-therapy) named theirs `schema.ts` before the
            // convention settled. Supporting both removes the need for
            // every package.json to spell out `pylon dev schema.ts`
            // explicitly.
            const CANDIDATES: &[&str] = &["app.ts", "schema.ts"];
            match CANDIDATES.iter().find(|c| Path::new(c).exists()) {
                Some(f) => (*f).to_string(),
                None => {
                    print_diagnostics(
                        &[Diagnostic {
                            severity: Severity::Error,
                            code: "DEV_NO_ENTRY".into(),
                            message:
                                "No entry file provided and neither app.ts nor schema.ts found in current directory"
                                    .into(),
                            span: None,
                            hint: Some(
                                "Usage: pylon dev [app.ts | schema.ts] [--once]".into(),
                            ),
                        }],
                        json_mode,
                    );
                    return ExitCode::Usage;
                }
            }
        }
    };

    if !Path::new(&entry_file).exists() {
        print_diagnostics(
            &[Diagnostic {
                severity: Severity::Error,
                code: "DEV_ENTRY_NOT_FOUND".into(),
                message: format!("Entry file not found: {entry_file}"),
                span: None,
                hint: Some(
                    "Provide a path to a .ts file that exports a manifest via buildManifest".into(),
                ),
            }],
            json_mode,
        );
        return ExitCode::Error;
    }

    if once_mode {
        run_once(&entry_file, json_mode)
    } else {
        run_watch(&entry_file, json_mode, port)
    }
}

/// Listen scope for `pylon dev`. `--host` beats `PYLON_HOST`; with neither,
/// the server listens on this machine only (127.0.0.1 and ::1). Returns the
/// parsed scope and the value to export as `PYLON_HOST`.
fn resolve_dev_host(
    flag: Option<String>,
    env: Option<String>,
) -> Result<(pylon_runtime::listen::ListenScope, String), String> {
    let value = flag.or(env).unwrap_or_else(|| "localhost".to_string());
    let scope = pylon_runtime::listen::ListenScope::parse(&value)?;
    Ok((scope, value))
}

// ---------------------------------------------------------------------------
// One-shot mode (existing behavior)
// ---------------------------------------------------------------------------

fn run_once(entry_file: &str, json_mode: bool) -> ExitCode {
    let manifest_json = match run_bun_codegen(entry_file, false) {
        Ok(json) => json,
        Err(diag) => {
            print_diagnostics(&[diag], json_mode);
            return ExitCode::Error;
        }
    };

    let manifest = match parse_manifest(&manifest_json, entry_file) {
        Ok(m) => m,
        Err(diags) => {
            print_diagnostics(&diags, json_mode);
            return ExitCode::Error;
        }
    };

    let diagnostics = validate_all(&manifest);
    let has_errors = diagnostics.iter().any(|d| d.severity == Severity::Error);

    if has_errors {
        print_diagnostics(&diagnostics, json_mode);
        return ExitCode::Error;
    }

    // Write generated files alongside the entry file.
    write_generated_files(entry_file, &manifest_json, &manifest);

    if json_mode {
        let output = DevOutput {
            code: "DEV_OK",
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            entry: entry_file.to_string(),
            entities: manifest.entities.iter().map(|e| e.name.clone()).collect(),
            queries: manifest.queries.iter().map(|q| q.name.clone()).collect(),
            actions: manifest.actions.iter().map(|a| a.name.clone()).collect(),
            policies: manifest.policies.iter().map(|p| p.name.clone()).collect(),
            routes: manifest.routes.iter().map(|r| r.path.clone()).collect(),
            warnings: diagnostics
                .iter()
                .filter(|d| d.severity == Severity::Warning)
                .map(|d| DevWarning {
                    code: d.code.clone(),
                    message: d.message.clone(),
                })
                .collect(),
        };
        print_json(&output);
    } else {
        println!("pylon dev");
        println!();
        println!("  App:       {} v{}", manifest.name, manifest.version);
        println!("  Entry:     {entry_file}");
        println!("  Entities:  {}", manifest.entities.len());
        println!("  Queries:   {}", manifest.queries.len());
        println!("  Actions:   {}", manifest.actions.len());
        println!("  Policies:  {}", manifest.policies.len());
        println!("  Routes:    {}", manifest.routes.len());
        println!();

        if !diagnostics.is_empty() {
            for d in &diagnostics {
                println!("  {d}");
            }
            println!();
        }

        // Policy lint (esp. PYL002: an entity with no policy default-denies at
        // runtime). Surface it in --once too so scripts / CI catch it.
        let lint_findings = crate::commands::lint::lint_manifest(&manifest);
        if !lint_findings.is_empty() {
            for f in &lint_findings {
                let loc = match (&f.entity, &f.policy) {
                    (Some(e), Some(p)) => format!(" [{e} · {p}]"),
                    (Some(e), None) => format!(" [{e}]"),
                    _ => String::new(),
                };
                println!("  \u{26a0} policy {}{}: {}", f.rule, loc, f.message);
                println!("       fix: {}", f.fix);
            }
            println!();
        }

        println!("Schema valid. Use 'pylon dev' (without --once) to start the dev server.");
    }

    ExitCode::Ok
}

// ---------------------------------------------------------------------------
// Watch mode
// ---------------------------------------------------------------------------

/// Directory to watch for file changes — the parent of the entry file, or `.`.
///
/// The subtlety that broke hot reload for almost every app: `pylon dev`
/// auto-discovers `app.ts` in the CWD and passes the BARE relative name. But
/// `Path::new("app.ts").parent()` is `Some("")` (an empty path), NOT `None`, so
/// a naive `.parent().unwrap_or(Path::new("."))` returns the EMPTY path — the
/// `unwrap_or` only fires on `None`. `read_dir("")` then fails, the mtime map
/// is always empty, no change is ever detected, and nothing reloads. Treat an
/// empty (or absent) parent as the current directory.
fn resolve_watch_dir(entry_file: &str) -> PathBuf {
    match Path::new(entry_file).parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// Emit a per-phase dev boot/reload timing line when PYLON_DEV_TIMING is set.
/// Gated so default `pylon dev` output is unchanged; the measurement harness
/// sets the env to collect the cold-boot / per-edit reload breakdown.
fn dev_timing(kind: &str, phase: &str, dur: std::time::Duration) {
    if std::env::var("PYLON_DEV_TIMING").is_ok() {
        eprintln!(
            "[dev-timing] {kind} {phase} {:.1}ms",
            dur.as_secs_f64() * 1000.0
        );
    }
}

fn run_watch(entry_file: &str, json_mode: bool, port: u16) -> ExitCode {
    let watch_dir_buf = resolve_watch_dir(entry_file);
    let watch_dir = watch_dir_buf.as_path();
    let boot_t0 = std::time::Instant::now();
    let boot_kind = if std::env::var("PYLON_DEV_RELOAD").is_ok() {
        "reload"
    } else {
        "cold"
    };

    if !json_mode {
        println!("pylon dev");
        println!("  Server:   http://localhost:{port}");
        println!("  Studio:   http://localhost:{port}/studio");
        if let Ok(scope) = pylon_runtime::listen::ListenScope::from_env() {
            if !scope.is_loopback_only() {
                println!("  Listening on {}:{port}", scope.display_host());
            }
        }
        println!();
    }

    // Initial build — also start the dev server on success.
    let mut rebuild_count: u32 = 0;
    let t_codegen = std::time::Instant::now();
    let (manifest, mut last_manifest_json) =
        match run_rebuild_and_get_manifest(entry_file, json_mode, &mut rebuild_count, None) {
            Some((m, json)) => (Some(m), json),
            None => (None, String::new()),
        };
    dev_timing(boot_kind, "codegen+bun_install", t_codegen.elapsed());

    // Shard modules built from Rust crates: build them before the server
    // compiles them, and watch the crates and modules below.
    let shard_watch = match &manifest {
        Some(m) => {
            if m.shards.iter().any(|s| s.crate_dir.is_some()) {
                if let Err(e) = super::shards::build_all(m, watch_dir, json_mode) {
                    eprintln!("[dev] shard build failed: {e}");
                }
            }
            super::shards::ShardWatch::new(m, watch_dir)
        }
        None => super::shards::ShardWatch::default(),
    };

    // Start dev server in background if initial build succeeded.
    if let Some(m) = manifest {
        // Keep the project root clean: machine-local dev data lives in a
        // hidden `.pylon/` folder alongside source, the same way
        // `.next/` or `target/` do. The sessions + jobs siblings that
        // the server derives from `db_path` follow automatically.
        let data_dir = watch_dir.join(".pylon");
        if let Err(e) = std::fs::create_dir_all(&data_dir) {
            if !json_mode {
                eprintln!(
                    "[dev] Failed to create data dir {}: {e}",
                    data_dir.display()
                );
            }
            return ExitCode::Error;
        }
        // DATABASE_URL takes precedence — local dev against a real Postgres
        // (e.g. `pylon dev` against the SST docker-compose stack) just sets
        // DATABASE_URL=postgres://... and the runtime opens that instead of
        // the hidden SQLite file. PYLON_DB_PATH (documented in `pylon dev
        // --help`) comes next so two dev instances of the same app can run
        // against isolated databases; the hidden `.pylon/dev.db` is the
        // default.
        let (db_str, is_pg) = match std::env::var("DATABASE_URL") {
            Ok(url) if url.starts_with("postgres://") || url.starts_with("postgresql://") => {
                (url, true)
            }
            _ => match std::env::var("PYLON_DB_PATH") {
                Ok(path) if !path.is_empty() => (path, false),
                _ => {
                    let db_path = data_dir.join("dev.db");
                    (db_path.to_string_lossy().to_string(), false)
                }
            },
        };

        // Default uploads into the hidden data dir too so `examples/*/uploads/`
        // stops littering project roots. Operators can still override via
        // PYLON_FILES_DIR for production layouts.
        if std::env::var("PYLON_FILES_DIR").is_err() {
            let uploads = data_dir.join("uploads");
            // Safety: single-threaded here; server thread spawns below.
            unsafe {
                std::env::set_var("PYLON_FILES_DIR", uploads);
            }
        }

        // `pylon dev` is interactive local development — opt into dev
        // mode automatically. The runtime defaults this to false now
        // (production-safe), so without this flip every `pylon dev`
        // would refuse to start without PYLON_CORS_ORIGIN set, magic
        // codes wouldn't appear in JSON for testing, etc.
        unsafe {
            if std::env::var("PYLON_DEV_MODE").is_err() {
                std::env::set_var("PYLON_DEV_MODE", "1");
            }
        }

        // Tell the runtime where the live workspace lives so the dev-only
        // file-write API (`PUT /_pylon/dev/files/<path>`) lands edits inside the
        // watched tree — the fs-watcher then hot-reloads them like a local edit.
        // This is the write-path a remote agent / build.pylonsync.com uses to
        // author a running `pylon dev` in place.
        unsafe {
            if std::env::var("PYLON_DEV_WATCH_DIR").is_err() {
                let abs =
                    std::fs::canonicalize(watch_dir).unwrap_or_else(|_| watch_dir.to_path_buf());
                std::env::set_var("PYLON_DEV_WATCH_DIR", abs);
            }
        }

        // Dev-mode rate limits — production defaults (30 fn calls / min)
        // strangle realtime demos like world3d that write pose at 10 Hz.
        // Operators can still override any of these for stress testing.
        unsafe {
            if std::env::var("PYLON_RATE_LIMIT_MAX").is_err() {
                std::env::set_var("PYLON_RATE_LIMIT_MAX", "100000");
            }
            if std::env::var("PYLON_FN_RATE_LIMIT_MAX").is_err() {
                std::env::set_var("PYLON_FN_RATE_LIMIT_MAX", "100000");
            }
            // Every local client (browser tabs, `pylon bench shard` bots)
            // comes from one address; the production cap is 64.
            if std::env::var("PYLON_SHARD_WS_MAX_PER_IP").is_err() {
                std::env::set_var("PYLON_SHARD_WS_MAX_PER_IP", "0");
            }
        }

        // Auto-push schema to the dev database. Postgres path uses
        // `LivePostgresAdapter`; SQLite path keeps the existing
        // history-tracked apply.
        let t_db = std::time::Instant::now();
        if is_pg {
            match pylon_storage::postgres::live::LivePostgresAdapter::connect(&db_str) {
                Ok(mut adapter) => {
                    // Same fingerprint guard as `pylon start` — see
                    // pylon_storage::postgres::schema_fingerprint. It matters in
                    // dev too: a hot-reload loop against a shared Postgres
                    // branch reflects on every restart.
                    let fingerprint = pylon_storage::postgres::schema_fingerprint(&m);
                    let forced = std::env::var("PYLON_SCHEMA_FORCE_REFLECT")
                        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
                    let unchanged = !forced
                        && adapter
                            .read_schema_fingerprint()
                            .ok()
                            .flatten()
                            .is_some_and(|stored| stored == fingerprint);
                    if unchanged {
                        // Nothing to say — an unchanged schema is the normal case.
                    } else if let Ok(plan) = adapter.plan_from_live(&m) {
                        let applied = adapter.apply_plan(&plan);
                        if let Err(e) = &applied {
                            if !json_mode {
                                eprintln!("[dev] Postgres schema apply failed: {e}");
                            }
                        }
                        // Recorded only on success, so a failed apply reflects
                        // again next boot instead of marking itself done.
                        if applied.is_ok() {
                            let _ = adapter.write_schema_fingerprint(&fingerprint);
                        }
                        if applied.is_ok() && !json_mode && !plan.is_empty() {
                            // Redact the DSN password before printing.
                            println!(
                                "  Database: {} (postgres, schema synced)",
                                pylon_kernel::util::redact_dsn(&db_str)
                            );
                            println!();
                        }
                    }
                }
                Err(e) => {
                    if !json_mode {
                        eprintln!("[dev] Could not connect to Postgres: {e}");
                    }
                }
            }
        } else if let Ok(adapter) = pylon_storage::sqlite::SqliteAdapter::open(&db_str) {
            if let Ok(plan) = adapter.plan_from_live(&m) {
                let meta = pylon_storage::sqlite::PushMetadata {
                    manifest_version: m.manifest_version,
                    app_version: &m.version,
                    baseline: "dev",
                };
                let _ = adapter.apply_with_history(&plan, &meta);
                if !json_mode && !plan.is_empty() {
                    // Redacted defensively. This is the SQLite branch, so
                    // `db_str` is a file path today — but redact_dsn is a no-op
                    // on a string with no userinfo, and the alternative is
                    // relying on nobody ever routing a DSN through here.
                    println!(
                        "  Database: {} (schema synced)",
                        pylon_kernel::util::redact_dsn(&db_str)
                    );
                    println!();
                }
            }
        }

        dev_timing(boot_kind, "db_schema_push", t_db.elapsed());

        // Open runtime against the persistent DB.
        let t_rt = std::time::Instant::now();
        let runtime = match pylon_runtime::Runtime::open(&db_str, m) {
            Ok(rt) => Arc::new(rt),
            Err(e) => {
                if !json_mode {
                    eprintln!("[dev] Failed to start runtime: {e}");
                }
                return ExitCode::Error;
            }
        };
        dev_timing(boot_kind, "runtime_open", t_rt.elapsed());
        runtime.spawn_search_index_builds();

        // Point /studio at the studio artefacts inside .pylon/. The
        // runtime re-reads the config file on every render so dev
        // edits to studio.config.ts take effect on refresh — no
        // server restart needed. The extension bundle is served at
        // /studio/extensions.js from disk for the same reason.
        let studio_cfg_path = data_dir.join(studio_config::STUDIO_CONFIG_OUT);
        if studio_cfg_path.exists() {
            runtime.set_studio_config_path(Some(studio_cfg_path));
        }
        let studio_ext_path = data_dir.join(studio_config::STUDIO_ENTRY_OUT);
        if studio_ext_path.exists() {
            runtime.set_studio_entry_path(Some(studio_ext_path));
        }

        // Frontend dev server — single-command DX for full-stack apps.
        // If the project has a `web/` directory with a package.json that
        // defines a `dev` script, spawn `bun run dev` in it as a child
        // process AND tell pylon-runtime to reverse-proxy non-API GETs
        // to it. From the user's perspective, only :4321 exists — the
        // Vite child runs on :5173 but they never type that URL.
        //
        // Must run BEFORE pylon-runtime starts so PYLON_FRONTEND_DEV_PROXY
        // is set when the runtime reads the env at boot.
        spawn_frontend_dev_server(watch_dir, json_mode);

        let rt_clone = Arc::clone(&runtime);
        std::thread::spawn(move || {
            // Previously this dropped the error with `let _ = ...` which made
            // misconfigurations (e.g. PYLON_CORS_ORIGIN unset in prod) look
            // like a hang: machine boots, init logs scroll by, port 4321 never
            // accepts, no error anywhere. Print to stderr so the operator sees
            // the real reason in `fly logs` / container stdout.
            if let Err(e) = pylon_runtime::server::start(rt_clone, port) {
                let msg = e.to_string();
                // A busy port is the most common way this fails and the least
                // informative to read: "Address already in use (os error 48)"
                // names neither the port nor the way out, so people assume the
                // framework is broken rather than that their last dev server
                // is still running.
                if msg.contains("Address already in use") {
                    eprintln!(
                        "[pylon] port {port} is already in use — another dev server is probably still running.\n\
                         [pylon] Free that port, or start on a different one:\n\
                         [pylon]     pylon dev --port {next}\n\
                         [pylon]     npm run dev -- --port {next}\n\
                         [pylon]     PYLON_PORT={next} pylon dev",
                        port = port,
                        next = port.saturating_add(1)
                    );
                } else {
                    eprintln!("[pylon] server failed to start: {msg}");
                }
                std::process::exit(1);
            }
            // `start` returns Ok after a graceful shutdown (Ctrl-C or
            // SIGTERM, once the drain finishes). The main thread is in the
            // file watcher loop and never returns, so without this exit the
            // process kept running with no listener until a second signal.
            stop_frontend_dev_server();
            std::process::exit(0);
        });
        dev_timing(
            boot_kind,
            "boot_to_server_thread_spawned",
            boot_t0.elapsed(),
        );
    }

    // Filesystem watcher. `pylon dev` reacts to a source edit by re-exec'ing
    // itself — the manifest and the bun runner pool both live in this
    // process's memory, so picking up a change means a fresh process. We used
    // to mtime-poll every 500ms; measured, that poll was the single largest
    // slice of edit→reload latency (a fixed ~250ms average), so we now drive
    // off real OS filesystem events (FSEvents / inotify) and fall back to the
    // poll only if the platform watcher can't be created.
    //
    // Change classes (unchanged from the poll):
    //   - env file (.env / .env.local): restart — secrets are read at boot.
    //   - anything under `functions/`: restart — the bun runner reads the
    //     functions dir once at startup.
    //   - other .ts/.tsx/.css (app.ts / schema / lib / globals.css): rebuild
    //     the manifest first, restart only if codegen succeeds, so a mid-edit
    //     syntax error leaves the running server up.
    let functions_dir_rel = watch_dir.join("functions");
    let env_watch = env_watch_paths();
    let mut last_env_mtimes = collect_env_mtimes(&env_watch);

    use notify::Watcher as _;
    let (tx, rx) = std::sync::mpsc::channel::<notify::Result<notify::Event>>();
    let watcher = notify::recommended_watcher(move |res| {
        let _ = tx.send(res);
    })
    .and_then(|mut w| {
        w.watch(watch_dir, notify::RecursiveMode::Recursive)?;
        Ok(w)
    });
    // Held for the process lifetime; dropping the watcher stops the events.
    let _watcher = match watcher {
        Ok(w) => w,
        Err(e) => {
            if !json_mode {
                eprintln!("[dev] filesystem watcher unavailable ({e}); using 500ms poll");
            }
            return run_poll_watch(
                entry_file,
                watch_dir,
                &functions_dir_rel,
                json_mode,
                rebuild_count,
                last_manifest_json,
                &shard_watch,
            );
        }
    };

    // notify reports absolute (symlink-resolved) paths, so classify against
    // canonical prefixes rather than the relative join.
    let base = std::fs::canonicalize(watch_dir).unwrap_or_else(|_| watch_dir.to_path_buf());
    let functions_dir = base.join("functions");

    loop {
        // Block on the next event, but wake every 400ms to re-check env files
        // (they can live in a parent dir the recursive watch doesn't cover).
        let first = rx.recv_timeout(Duration::from_millis(400));

        let current_env_mtimes = collect_env_mtimes(&env_watch);
        if current_env_mtimes != last_env_mtimes {
            last_env_mtimes = current_env_mtimes;
            print_reload_reason("env changed", json_mode);
            exec_restart(json_mode); // replaces this process — does not return
        }

        let mut changed: HashSet<PathBuf> = HashSet::new();
        let mut shard_change = ShardChange::default();
        match first {
            Ok(Ok(ev)) => {
                shard_change.note(&ev.paths, &shard_watch);
                collect_watched_paths(&ev, &base, &mut changed)
            }
            Ok(Err(_)) => {} // backend error event — ignore
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return run_poll_watch(
                    entry_file,
                    watch_dir,
                    &functions_dir_rel,
                    json_mode,
                    rebuild_count,
                    last_manifest_json,
                    &shard_watch,
                );
            }
        }

        // Debounce: one editor save (and codegen's own writes) burst several
        // events. Drain whatever queues within a short quiet window so a save
        // triggers one restart, not several.
        let deadline = Instant::now() + Duration::from_millis(80);
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(remaining) {
                Ok(Ok(ev)) => {
                    shard_change.note(&ev.paths, &shard_watch);
                    collect_watched_paths(&ev, &base, &mut changed)
                }
                Ok(Err(_)) => {}
                Err(_) => break,
            }
        }

        shard_change.apply(entry_file, watch_dir, json_mode);

        if changed.is_empty() {
            continue; // only generated / vendored files touched
        }

        reload_for_changes(
            &changed,
            &functions_dir,
            entry_file,
            json_mode,
            &mut rebuild_count,
            &mut last_manifest_json,
        );
    }
}

/// React to a set of changed source files: reload in place when the
/// manifest is unchanged, restart the process when it is not.
///
/// In place means: respawn the function runners so server code is
/// re-imported (functions, SSR components, and anything they import —
/// the warm runner import-caches every module, so without a respawn it
/// keeps rendering the stale component), rebuild the client bundle, and
/// ping open tabs. A stylesheet edit skips the respawn; a `functions/`-only
/// edit skips the bundle rebuild.
///
/// A manifest change (new route, schema, policy, a new function) needs the
/// process to re-read it, so that path re-execs as before. On a codegen or
/// validation error the running server stays up.
fn reload_for_changes(
    changed: &HashSet<PathBuf>,
    functions_dir: &Path,
    entry_file: &str,
    json_mode: bool,
    rebuild_count: &mut u32,
    last_manifest_json: &mut String,
) {
    let Some((_manifest, manifest_json)) = run_rebuild_and_get_manifest(
        entry_file,
        json_mode,
        rebuild_count,
        Some(last_manifest_json.as_str()),
    ) else {
        return;
    };
    let functions_only = changed.iter().all(|p| p.starts_with(functions_dir));
    let functions_touched = changed.iter().any(|p| p.starts_with(functions_dir));
    let reason = if is_css_only(changed) {
        "styles changed"
    } else if functions_touched {
        "functions changed"
    } else {
        "code changed"
    };
    if manifest_json == *last_manifest_json {
        let what = pylon_runtime::frontend::DevReload {
            respawn_runtime: !is_css_only(changed),
            rebuild_client: !functions_only,
        };
        match pylon_runtime::frontend::trigger_dev_reload_with(what) {
            Ok(fn_count) => {
                if !json_mode {
                    if what.respawn_runtime {
                        println!("  ✓ {reason} — reloaded ({fn_count} functions)");
                    } else {
                        println!("  ✓ {reason} — reloaded");
                    }
                }
                return;
            }
            Err(why) => {
                if !json_mode {
                    println!();
                    println!("  ! in-place reload unavailable ({why})");
                }
            }
        }
    } else if !json_mode {
        println!();
        println!("  ! manifest changed");
    }
    *last_manifest_json = manifest_json;
    print_reload_reason(reason, json_mode);
    exec_restart(json_mode);
}

/// Like run_rebuild but returns the manifest on success (for server init).
///
/// `previous_manifest_json` is the manifest the server runs, or `None` on the
/// first build. The `OK` summary line prints only when the manifest differs
/// from it: an edit that leaves the manifest as it was reloads in place, and
/// the reload line says so. Errors and warnings print on every build.
fn run_rebuild_and_get_manifest(
    entry_file: &str,
    json_mode: bool,
    count: &mut u32,
    previous_manifest_json: Option<&str>,
) -> Option<(pylon_kernel::AppManifest, String)> {
    *count += 1;
    let n = *count;

    let manifest_json = match run_bun_codegen(entry_file, false) {
        Ok(json) => json,
        Err(diag) => {
            if json_mode {
                print_json(&WatchEvent {
                    code: "DEV_ERROR",
                    rebuild: n,
                    name: None,
                    version: None,
                    error: Some(diag.message.clone()),
                    diagnostics: vec![diag],
                });
            } else {
                // Print message, then hint on its own line. Prior version
                // dropped the hint silently — schema TypeErrors landed in
                // hint via run_bun_codegen and the user saw a useless
                // "exited with status 1" line. Now inline diagnostic
                // formatting matches the rest of the CLI.
                eprintln!("[{n}] {} {}", diag.severity, diag.message);
                if let Some(hint) = &diag.hint {
                    eprintln!("    hint: {hint}");
                }
            }
            return None;
        }
    };

    let manifest = match parse_manifest(&manifest_json, entry_file) {
        Ok(m) => m,
        Err(diags) => {
            if json_mode {
                print_json(&WatchEvent {
                    code: "DEV_ERROR",
                    rebuild: n,
                    name: None,
                    version: None,
                    error: Some(diags.first().map(|d| d.message.clone()).unwrap_or_default()),
                    diagnostics: diags,
                });
            } else {
                for d in &diags {
                    eprintln!("[{n}] {d}");
                }
            }
            return None;
        }
    };

    let diagnostics = validate_all(&manifest);
    let has_errors = diagnostics.iter().any(|d| d.severity == Severity::Error);

    if !has_errors {
        write_generated_files(entry_file, &manifest_json, &manifest);
        build_studio_artefacts(entry_file, json_mode);
    }

    if json_mode {
        print_json(&WatchEvent {
            code: if has_errors { "DEV_ERROR" } else { "DEV_OK" },
            rebuild: n,
            name: Some(manifest.name.clone()),
            version: Some(manifest.version.clone()),
            error: None,
            diagnostics: diagnostics.clone(),
        });
    } else if has_errors {
        for d in &diagnostics {
            eprintln!("[{n}] {d}");
        }
    } else {
        if prints_ok_line(previous_manifest_json, &manifest_json) {
            println!("{}", ok_line(n, &manifest));
        }
        // Surface policy-lint findings here at dev startup AND on every
        // rebuild. The big one is PYL002: an entity with NO policy
        // default-DENIES at runtime, so reads/writes return 403 with no other
        // signal — a newcomer who forgot a policy would otherwise just see
        // silent 403s in the browser. Make it a loud, actionable warning with
        // the one-line fix. Non-fatal: the dev server still starts (you may be
        // mid-edit). Run `pylon lint` for the full report.
        let lint_findings = crate::commands::lint::lint_manifest(&manifest);
        for f in &lint_findings {
            let loc = match (&f.entity, &f.policy) {
                (Some(e), Some(p)) => format!(" [{e} · {p}]"),
                (Some(e), None) => format!(" [{e}]"),
                _ => String::new(),
            };
            eprintln!("[{n}] \u{26a0} policy {}{}: {}", f.rule, loc, f.message);
            eprintln!("       fix: {}", f.fix);
        }
        for f in crate::commands::lint::lint_offline_routes(
            &manifest,
            &crate::commands::lint::read_project_module,
        ) {
            eprintln!("[{n}] \u{26a0} offline {}: {}", f.rule, f.message);
            eprintln!("       fix: {}", f.fix);
        }
        for f in crate::commands::lint::lint_client_navigation(
            &manifest,
            &crate::commands::lint::read_project_module,
        ) {
            eprintln!("[{n}] \u{26a0} navigation {}: {}", f.rule, f.message);
            eprintln!("       fix: {}", f.fix);
        }
    }

    if has_errors {
        None
    } else {
        Some((manifest, manifest_json))
    }
}

/// Whether a valid build prints its `OK` summary line: on the first build, and
/// when the manifest differs from the one the server runs.
fn prints_ok_line(previous_manifest_json: Option<&str>, manifest_json: &str) -> bool {
    previous_manifest_json != Some(manifest_json)
}

/// The summary line for a build whose manifest is valid.
fn ok_line(n: u32, manifest: &pylon_kernel::AppManifest) -> String {
    format!(
        "[{n}] OK: {} v{} — {} entities, {} queries, {} actions, {} policies, {} routes",
        manifest.name,
        manifest.version,
        manifest.entities.len(),
        manifest.queries.len(),
        manifest.actions.len(),
        manifest.policies.len(),
        manifest.routes.len(),
    )
}

/// Write generated manifest and client bindings alongside the entry file.
fn write_generated_files(
    entry_file: &str,
    manifest_json: &str,
    manifest: &pylon_kernel::AppManifest,
) {
    let entry_path = Path::new(entry_file);
    let dir = entry_path.parent().unwrap_or(Path::new("."));

    // Write manifest.
    let manifest_path = dir.join("pylon.manifest.json");
    let _ = std::fs::write(&manifest_path, format!("{manifest_json}\n"));

    // Write client bindings.
    let client_path = dir.join("pylon.client.ts");
    let client_ts = generate_client_ts(manifest);
    let _ = std::fs::write(&client_path, client_ts);
}

/// Build studio artefacts (`.pylon/studio.config.json` + optional
/// `.pylon/studio.entry.js`). Studio config failures are non-fatal —
/// they're surfaced as warnings so the manifest build still goes
/// through. The runtime falls back to defaults when the config is
/// missing or invalid.
fn build_studio_artefacts(entry_file: &str, json_mode: bool) {
    let entry_path = Path::new(entry_file);
    let data_dir = entry_path.parent().unwrap_or(Path::new(".")).join(".pylon");

    // Skip when neither file exists. The runtime treats a missing
    // config the same as an empty one, so writing a default JSON
    // would just churn .pylon/ on every rebuild.
    if studio_config::locate_config(entry_file).is_none()
        && studio_config::locate_entry(entry_file).is_none()
    {
        return;
    }

    match studio_config::build_artefacts(entry_file, &data_dir) {
        Ok(_) => {}
        Err(diags) => {
            // Demote to warnings so the manifest pass dominates.
            let warnings: Vec<Diagnostic> = diags
                .into_iter()
                .map(|mut d| {
                    d.severity = Severity::Warning;
                    d
                })
                .collect();
            print_diagnostics(&warnings, json_mode);
        }
    }
}

/// Walk up from cwd looking for `.env.local` and `.env`, then load them
/// into the process environment. Stops at the first directory that
/// contains either file (so monorepo roots win over per-app dirs that
/// happen to have nothing). Process env always wins; among files,
/// `.env.local` overrides `.env`.
pub(crate) fn load_env_files() -> Vec<PathBuf> {
    let mut loaded = Vec::new();
    let Ok(cwd) = std::env::current_dir() else {
        return loaded;
    };
    let mut dir: Option<&Path> = Some(cwd.as_path());
    while let Some(d) = dir {
        let local = d.join(".env.local");
        let base = d.join(".env");
        if local.exists() || base.exists() {
            // Load .env.local first — dotenvy::from_path doesn't override
            // already-set vars, so subsequent .env loads only fill gaps.
            if local.exists() && dotenvy::from_path(&local).is_ok() {
                loaded.push(local);
            }
            if base.exists() && dotenvy::from_path(&base).is_ok() {
                loaded.push(base);
            }
            break;
        }
        dir = d.parent();
    }
    loaded
}

/// Paths to watch for env-file changes. Mirrors `load_env_files`'s walk:
/// stop at the first ancestor with either file. If none exist, fall back
/// to cwd candidates so creating `.env.local` mid-session still fires.
fn env_watch_paths() -> Vec<PathBuf> {
    let Ok(cwd) = std::env::current_dir() else {
        return Vec::new();
    };
    let mut dir: Option<&Path> = Some(cwd.as_path());
    while let Some(d) = dir {
        let local = d.join(".env.local");
        let base = d.join(".env");
        if local.exists() || base.exists() {
            return vec![local, base];
        }
        dir = d.parent();
    }
    vec![cwd.join(".env.local"), cwd.join(".env")]
}

/// mtime per env-watch path. Missing files map to `None`, so a transition
/// from missing → present (or vice versa) registers as a change.
fn collect_env_mtimes(paths: &[PathBuf]) -> HashMap<PathBuf, Option<SystemTime>> {
    paths
        .iter()
        .map(|p| {
            let mtime = std::fs::metadata(p).and_then(|m| m.modified()).ok();
            (p.clone(), mtime)
        })
        .collect()
}

/// Mark every descriptor above stdio close-on-exec, immediately before the
/// restart replaces the process image.
///
/// The new image keeps every descriptor that lacks FD_CLOEXEC. A socket the
/// outgoing image had already accepted would survive as a live descriptor
/// nothing services: the kernel keeps the connection ESTABLISHED, so a request
/// caught in the restart window gets no response and no reset. With
/// FD_CLOEXEC set, the kernel closes all of them as the image is replaced, so
/// the peer sees EOF and retries against the new image, the listeners are
/// free for the successor to rebind, and orphaned runners from the outgoing
/// image see their pipes close and exit.
///
/// The descriptors are marked, not closed. Other threads (the HTTP, WebSocket,
/// and SSE accept loops, runner readers, job workers) still own them until the
/// image is replaced. Closing a descriptor another thread owns breaks IO
/// safety: a debug build aborts ("owned file descriptor already closed") as
/// soon as that thread drops its handle, so `pylon dev` died right after
/// printing "restarting" and no listener came back. A release build does not
/// check, but its threads then keep using descriptor numbers that were closed
/// and can be handed out again to new files and sockets.
///
/// stdin/stdout/stderr (0/1/2) are deliberately kept: the successor inherits
/// the terminal.
#[cfg(unix)]
fn mark_fds_close_on_exec() {
    for fd in fds_above_stdio() {
        // SAFETY: F_GETFD/F_SETFD only change the descriptor's flags; the
        // descriptor stays open and valid for whoever owns it. On a
        // descriptor that closed meanwhile both return EBADF, which is
        // ignored.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 && flags & libc::FD_CLOEXEC == 0 {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
    }
}

/// Every descriptor currently open above stdio: the ones
/// `mark_fds_close_on_exec` marks.
#[cfg(unix)]
fn fds_above_stdio() -> Vec<i32> {
    // Both platforms expose the open descriptors as a directory. Linux also
    // has /proc/self/fd; macOS only has /dev/fd.
    let dir = if Path::new("/proc/self/fd").is_dir() {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut fds: Vec<i32> = entries
        .flatten()
        .filter_map(|e| e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()))
        .filter(|fd| *fd > 2)
        .collect();
    fds.sort_unstable();
    fds
}

/// Replace the current process with a fresh `pylon dev` invocation.
/// On-disk state (sessions, DB, uploads) survives in `.pylon/`. WS
/// connections drop and reconnect in ~100ms.
fn exec_restart(_json_mode: bool) {
    let args: Vec<String> = std::env::args().collect();
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[dev] could not locate self for restart: {e}");
            return;
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Mark the successor process as a reload so `pylon dev` labels its
        // boot-phase timing correctly; the replacement process inherits env.
        unsafe {
            std::env::set_var("PYLON_DEV_RELOAD", "1");
        }
        // Only marked, so if the restart below fails the running server is
        // intact and keeps serving.
        mark_fds_close_on_exec();
        let err = std::process::Command::new(&exe).args(&args[1..]).exec();
        eprintln!("[dev] exec failed: {err}");
    }
    #[cfg(not(unix))]
    {
        let _ = std::process::Command::new(&exe)
            .args(&args[1..])
            .env("PYLON_DEV_RELOAD", "1")
            .spawn();
        std::process::exit(0);
    }
}

/// Spawn the frontend dev server if the project has one.
///
/// Detection: look for `<watch_dir>/web/package.json` with a `dev`
/// script. The `web/` directory convention matches the init template
/// (`apps/web/` in newer projects, plain `web/` in the chat/todo
/// examples). When found, spawn `bun run dev` in that directory and
/// inherit stdout/stderr so dev-server logs interleave with Pylon's.
///
/// Lifecycle: the child inherits stdin from the parent. When the
/// user Ctrl-Cs `pylon dev`, both processes are in the foreground
/// process group on Unix, so SIGINT is delivered to the child too
/// and Next/Vite shut down cleanly. (On Windows we rely on the
/// child observing stdin closure.)
///
/// Unified full-stack dev: spawn Vite + tell pylon-runtime to proxy
/// non-API GETs to it. After this, the user only ever types :4321 —
/// the Vite child on :5173 is an implementation detail.
///
/// Port selection: Vite's default is 5173. We pass `--port 5173` so
/// it stays deterministic even if a user has a stray VITE_PORT env
/// somewhere, then export `PYLON_FRONTEND_DEV_PROXY=http://localhost:5173`
/// so pylon-runtime's frontend module knows where to send traffic.
/// Users with a custom port can set `PYLON_FRONTEND_DEV_PROXY`
/// themselves and we honor it (env-var overrides take precedence
/// over our default — see frontend::FrontendConfig::from_env).
/// The `bun run dev` frontend child, when `spawn_frontend_dev_server`
/// started one.
static FRONTEND_DEV_SERVER: std::sync::Mutex<Option<std::process::Child>> =
    std::sync::Mutex::new(None);

/// Stop the frontend child before `pylon dev` exits. Ctrl-C reaches it
/// through the terminal's process group, but a SIGTERM sent to pylon
/// alone does not, and it would keep holding its port.
fn stop_frontend_dev_server() {
    let child = FRONTEND_DEV_SERVER
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take();
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn spawn_frontend_dev_server(watch_dir: &Path, json_mode: bool) {
    let candidates = [watch_dir.join("web"), watch_dir.join("apps").join("web")];
    let Some(web_dir) = candidates.into_iter().find(|p| {
        p.join("package.json").is_file() && package_json_has_dev_script(&p.join("package.json"))
    }) else {
        return;
    };

    // The proxy URL pylon-runtime will use. If the user already set
    // PYLON_FRONTEND_DEV_PROXY explicitly (custom port or remote dev
    // server), respect that and don't pin --port.
    let user_override = std::env::var("PYLON_FRONTEND_DEV_PROXY").ok().is_some();
    let vite_port: u16 = 5173;

    // `bun run dev -- --port 5173`. The `--` separator forwards the
    // port flag to vite without bun trying to interpret it.
    let mut cmd = std::process::Command::new("bun");
    cmd.args(["run", "dev"]).current_dir(&web_dir);
    if !user_override {
        cmd.args(["--", "--port", "5173"]);
        // Set env BEFORE spawning the child so pylon-runtime (started
        // moments later in the same process) reads it.
        std::env::set_var(
            "PYLON_FRONTEND_DEV_PROXY",
            format!("http://localhost:{vite_port}"),
        );
    }
    cmd.stdin(std::process::Stdio::inherit());
    cmd.stdout(std::process::Stdio::inherit());
    cmd.stderr(std::process::Stdio::inherit());

    match cmd.spawn() {
        Ok(child) => {
            if !json_mode {
                let proxy = std::env::var("PYLON_FRONTEND_DEV_PROXY")
                    .unwrap_or_else(|_| "(none — set PYLON_FRONTEND_DEV_PROXY)".into());
                eprintln!(
                    "[dev] Frontend dev server started from {} (pid {}), proxied via Pylon at {}",
                    web_dir.display(),
                    child.id(),
                    proxy,
                );
            }
            // Kept (not dropped: that does not stop it either) so a
            // graceful shutdown can stop it; see `stop_frontend_dev_server`.
            *FRONTEND_DEV_SERVER
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some(child);
        }
        Err(e) => {
            if !json_mode {
                eprintln!(
                    "[dev] Could not spawn frontend dev server in {}: {e}",
                    web_dir.display()
                );
                eprintln!("[dev] Skipping — run `bun run dev` in that directory yourself.");
            }
            // Clear the env var so pylon-runtime doesn't try to proxy
            // to a non-existent server and 502 every request.
            if !user_override {
                std::env::remove_var("PYLON_FRONTEND_DEV_PROXY");
            }
        }
    }
}

fn package_json_has_dev_script(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    value
        .get("scripts")
        .and_then(|s| s.get("dev"))
        .and_then(|d| d.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false)
}

/// Collect mtime of `.ts` and `.tsx` files in a directory, excluding
/// generated files. `.tsx` is included so edits to `studio.entry.tsx`
/// trigger the same rebuild path as edits to `app.ts` /
/// `studio.config.ts`.
fn collect_ts_mtimes(dir: &Path) -> HashMap<String, SystemTime> {
    let mut mtimes = HashMap::new();
    collect_ts_mtimes_into(dir, &mut mtimes, 0);
    mtimes
}

/// Directory names that can never hold app source, at whatever depth they
/// appear: package, tooling, and VCS trees.
const VENDOR_DIRS: &[&str] = &[
    "node_modules",
    ".pylon",
    ".git",
    ".next",
    ".turbo",
    "target",
];

/// Build-output conventions, excluded ONLY at the root of the watched tree.
/// `build`, `dist`, and `coverage` are also perfectly ordinary route names —
/// `app/build/page.tsx` serves `/build` — so treating them as generated at any
/// depth silently disabled hot-reload for those routes: edits landed on disk
/// and the dev server never noticed. A real build output dir sits at the
/// project root, which is exactly where this still skips it.
const OUTPUT_DIRS: &[&str] = &["dist", "build", "coverage"];

/// Recursively walk `dir` collecting mtimes of every `*.ts` / `*.tsx` /
/// `*.css` source file. Recursion matters: app source lives in
/// subdirectories (`functions/`, `lib/`, `emails/`, …), and the watcher's
/// restart-on-change logic keys off these paths — a flat top-level scan
/// silently missed every edit under `functions/`, so handler changes never
/// hot-reloaded (you had to Ctrl-C and restart by hand). `.css` is watched
/// too so editing `app/globals.css` (Tailwind / shadcn tokens) re-runs the
/// SSR build and recompiles the stylesheet instead of serving stale CSS.
/// Heavy / generated trees are skipped so the 500ms poll doesn't crawl
/// node_modules.
fn collect_ts_mtimes_into(dir: &Path, mtimes: &mut HashMap<String, SystemTime>, depth: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                // Vendored / generated / VCS trees can't hold app source
                // and would make the poll loop walk thousands of files.
                // Build-output names are skipped only at the root — nested
                // ones are routes (see OUTPUT_DIRS).
                if VENDOR_DIRS.contains(&name) || (depth == 0 && OUTPUT_DIRS.contains(&name)) {
                    continue;
                }
            }
            collect_ts_mtimes_into(&path, mtimes, depth + 1);
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str());
        if ext == Some("ts") || ext == Some("tsx") || ext == Some("css") {
            // Skip generated files to avoid infinite rebuild loops.
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.starts_with("pylon.") {
                    continue;
                }
            }
            if let Ok(meta) = std::fs::metadata(&path) {
                if let Ok(mtime) = meta.modified() {
                    mtimes.insert(path.to_string_lossy().to_string(), mtime);
                }
            }
        }
    }
}

/// Whether a path is a source file `pylon dev` should hot-reload on: a
/// `.ts` / `.tsx` / `.css` file that is not a generated `pylon.*` artifact
/// and does not live under a vendored / generated / VCS tree. Mirrors the
/// filtering in `collect_ts_mtimes_into` so the event watcher and the poll
/// fallback react to exactly the same set of files.
///
/// `base` is the watch root. Exclusions are judged on the path RELATIVE to it,
/// so a build-output name only disqualifies a file when it sits at the project
/// root — not when it's a route directory (`app/build/page.tsx`) and not when
/// it merely appears somewhere in the absolute prefix (a checkout living under
/// `~/dist/` must not disable the whole watcher).
fn is_watched_source(path: &Path, base: &Path) -> bool {
    match path.extension().and_then(|e| e.to_str()) {
        Some("ts") | Some("tsx") | Some("css") => {}
        _ => return false,
    }
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        // Generated files (`pylon.manifest.json`, `pylon.client.ts`, …) — the
        // dev server writes these itself; reacting to them would loop forever.
        if name.starts_with("pylon.") {
            return false;
        }
    }
    // Outside the watch root we can only judge the vendor names — an absolute
    // prefix we don't own must not be read as project structure.
    let rel = path.strip_prefix(base).unwrap_or(path);
    let dirs: Vec<&str> = rel
        .parent()
        .into_iter()
        .flat_map(|p| p.components())
        .filter_map(|c| match c {
            std::path::Component::Normal(os) => os.to_str(),
            _ => None,
        })
        .collect();
    if dirs.iter().any(|d| VENDOR_DIRS.contains(d)) {
        return false;
    }
    !dirs.first().is_some_and(|d| OUTPUT_DIRS.contains(d))
}

/// True when a change set is safe for an in-process reload — i.e. every
/// changed file is a stylesheet. CSS is a client asset the bun runner never
/// imports, so rebuilding the client bundle reflects it fully. A `.ts`/`.tsx`
/// edit is NOT safe: the warm runner import-caches route/component modules for
/// SSR, so an in-place reload would render stale content until the pool is
/// respawned by a full restart. Empty set → false (nothing to reload).
fn is_css_only(changed: &HashSet<PathBuf>) -> bool {
    !changed.is_empty()
        && changed
            .iter()
            .all(|p| p.extension().and_then(|e| e.to_str()) == Some("css"))
}

/// Insert every watched source path carried by an fs event into `out`.
/// `base` is the canonical watch root — exclusions are judged relative to it.
/// Paths whose modification time changed, appeared, or disappeared
/// between two `ShardWatch::mtimes` listings.
fn changed_paths(
    last: &[(PathBuf, Option<SystemTime>)],
    current: &[(PathBuf, Option<SystemTime>)],
) -> Vec<PathBuf> {
    current
        .iter()
        .filter(|entry| !last.contains(entry))
        .chain(
            last.iter()
                .filter(|(p, _)| !current.iter().any(|(q, _)| q == p)),
        )
        .map(|(p, _)| p.clone())
        .collect()
}

/// Shard files a batch of events touched.
#[derive(Default)]
struct ShardChange {
    crate_source: bool,
    module: bool,
}

impl ShardChange {
    fn note(&mut self, paths: &[PathBuf], watch: &super::shards::ShardWatch) {
        for p in paths {
            self.crate_source |= watch.is_crate_source(p);
            self.module |= watch.is_module(p);
        }
    }

    /// Rebuild and restart for a crate change; restart for a module change.
    /// A failed rebuild leaves the running server up.
    fn apply(&self, entry_file: &str, watch_dir: &Path, json_mode: bool) {
        if self.crate_source {
            let built = crate::bun::run_bun_codegen(entry_file, false)
                .map_err(|d| d.message)
                .and_then(|json| {
                    serde_json::from_str::<pylon_kernel::AppManifest>(&json)
                        .map_err(|e| e.to_string())
                })
                .and_then(|m| super::shards::build_all(&m, watch_dir, json_mode));
            match built {
                Ok(_) => {
                    print_reload_reason("shard crate changed", json_mode);
                    exec_restart(json_mode);
                }
                Err(e) => eprintln!("[dev] shard build failed: {e}"),
            }
        } else if self.module {
            print_reload_reason("shard module changed", json_mode);
            exec_restart(json_mode);
        }
    }
}

fn collect_watched_paths(ev: &notify::Event, base: &Path, out: &mut HashSet<PathBuf>) {
    for p in &ev.paths {
        if is_watched_source(p, base) {
            out.insert(p.clone());
        }
    }
}

/// The "restarting" banner shared by every reload trigger.
fn print_reload_reason(reason: &str, json_mode: bool) {
    if !json_mode {
        println!();
        println!("  ✓ {reason} — restarting");
        println!();
    }
}

/// Legacy 500ms mtime poll — the fallback used only when the platform
/// filesystem watcher can't be created. Behaviourally identical to the
/// pre-watcher hot-reload loop.
fn run_poll_watch(
    entry_file: &str,
    watch_dir: &Path,
    functions_dir: &Path,
    json_mode: bool,
    mut rebuild_count: u32,
    mut last_manifest_json: String,
    shard_watch: &super::shards::ShardWatch,
) -> ExitCode {
    let mut last_mtimes = collect_ts_mtimes(watch_dir);
    let mut last_shard_mtimes = shard_watch.mtimes();
    let env_watch = env_watch_paths();
    let mut last_env_mtimes = collect_env_mtimes(&env_watch);

    loop {
        std::thread::sleep(Duration::from_millis(500));

        let current_env_mtimes = collect_env_mtimes(&env_watch);
        let env_changed = current_env_mtimes != last_env_mtimes;
        last_env_mtimes = current_env_mtimes;

        let current_shard_mtimes = shard_watch.mtimes();
        if current_shard_mtimes != last_shard_mtimes {
            let mut shard_change = ShardChange::default();
            let moved = changed_paths(&last_shard_mtimes, &current_shard_mtimes);
            shard_change.note(&moved, shard_watch);
            last_shard_mtimes = current_shard_mtimes;
            shard_change.apply(entry_file, watch_dir, json_mode);
        }

        let current_mtimes = collect_ts_mtimes(watch_dir);
        if env_changed {
            print_reload_reason("env changed", json_mode);
            last_mtimes = current_mtimes;
            exec_restart(json_mode);
            continue;
        }

        if current_mtimes != last_mtimes {
            // Every path whose mtime moved, appeared, or disappeared.
            let mut changed: HashSet<PathBuf> = HashSet::new();
            for (path, mtime) in &current_mtimes {
                if last_mtimes.get(path) != Some(mtime) {
                    changed.insert(PathBuf::from(path));
                }
            }
            for path in last_mtimes.keys() {
                if !current_mtimes.contains_key(path) {
                    changed.insert(PathBuf::from(path));
                }
            }
            last_mtimes = current_mtimes;

            // `collect_ts_mtimes` records paths relative to the watch dir,
            // matching the relative `functions_dir` this loop receives.
            reload_for_changes(
                &changed,
                functions_dir,
                entry_file,
                json_mode,
                &mut rebuild_count,
                &mut last_manifest_json,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{prints_ok_line, resolve_dev_host, resolve_watch_dir};
    use std::path::PathBuf;

    #[test]
    fn ok_line_prints_on_the_first_build_and_when_the_manifest_changes() {
        assert!(prints_ok_line(None, r#"{"a":1}"#));
        assert!(prints_ok_line(Some(r#"{"a":1}"#), r#"{"a":2}"#));
        // An edit that leaves the manifest as it was reloads in place; the
        // reload line reports it.
        assert!(!prints_ok_line(Some(r#"{"a":1}"#), r#"{"a":1}"#));
    }

    #[test]
    fn changed_paths_include_deleted_files() {
        use std::time::{Duration, UNIX_EPOCH};
        let t = |s| Some(UNIX_EPOCH + Duration::from_secs(s));
        let last = vec![
            (PathBuf::from("a.rs"), t(1)),
            (PathBuf::from("gone.rs"), t(1)),
        ];
        let current = vec![
            (PathBuf::from("a.rs"), t(2)),
            (PathBuf::from("new.rs"), t(1)),
        ];
        let mut changed = super::changed_paths(&last, &current);
        changed.sort();
        assert_eq!(
            changed,
            vec![
                PathBuf::from("a.rs"),
                PathBuf::from("gone.rs"),
                PathBuf::from("new.rs")
            ]
        );
    }

    #[test]
    fn resolve_watch_dir_handles_bare_relative_entry() {
        // The bug: `pylon dev` auto-discovers "app.ts" (bare relative name) and
        // Path::new("app.ts").parent() is Some("") — NOT None — so the old
        // `.unwrap_or(".")` returned the EMPTY path, read_dir("") failed, and
        // nothing was ever watched (hot reload dead for almost every app).
        assert_eq!(resolve_watch_dir("app.ts"), PathBuf::from("."));
        assert_eq!(resolve_watch_dir("schema.ts"), PathBuf::from("."));
        // A nested relative path keeps its real parent.
        assert_eq!(
            resolve_watch_dir("examples/ssr-hello/app.ts"),
            PathBuf::from("examples/ssr-hello")
        );
        // Absolute path keeps its parent.
        assert_eq!(
            resolve_watch_dir("/srv/app/app.ts"),
            PathBuf::from("/srv/app")
        );
    }

    #[test]
    fn is_watched_source_matches_poll_filter() {
        use super::is_watched_source;
        use std::path::Path;
        let base = Path::new("/app");
        // Source files the user edits — reload.
        assert!(is_watched_source(Path::new("/app/app.ts"), base));
        assert!(is_watched_source(
            Path::new("/app/functions/createTodo.ts"),
            base
        ));
        assert!(is_watched_source(Path::new("/app/app/page.tsx"), base));
        assert!(is_watched_source(Path::new("/app/app/globals.css"), base));
        // Non-source extensions — ignore.
        assert!(!is_watched_source(
            Path::new("/app/pylon.manifest.json"),
            base
        ));
        assert!(!is_watched_source(Path::new("/app/README.md"), base));
        // Generated `pylon.*` artifacts — reacting to these would loop forever
        // (the dev server writes pylon.client.ts on every rebuild).
        assert!(!is_watched_source(Path::new("/app/pylon.client.ts"), base));
        // Vendored / generated / runtime trees — never source.
        assert!(!is_watched_source(
            Path::new("/app/node_modules/x/index.ts"),
            base
        ));
        assert!(!is_watched_source(Path::new("/app/.pylon/dev.db.ts"), base));
        assert!(!is_watched_source(
            Path::new("/app/target/debug/build.rs.tsx"),
            base
        ));
        // Build output AT THE ROOT is still skipped.
        assert!(!is_watched_source(Path::new("/app/dist/bundle.css"), base));
        assert!(!is_watched_source(Path::new("/app/build/out.ts"), base));
    }

    #[test]
    fn is_watched_source_reloads_routes_named_like_build_output() {
        use super::is_watched_source;
        use std::path::Path;
        let base = Path::new("/app");
        // The bug: `build` / `dist` / `coverage` were excluded at ANY depth, so
        // a route directory that happened to use one of those names — the
        // hosted builder's own `/build` page — never hot-reloaded. Edits landed
        // on disk and `pylon dev` stayed silent.
        assert!(is_watched_source(
            Path::new("/app/app/build/page.tsx"),
            base
        ));
        assert!(is_watched_source(Path::new("/app/app/dist/page.tsx"), base));
        assert!(is_watched_source(
            Path::new("/app/web/app/build/page.tsx"),
            base
        ));
        assert!(is_watched_source(
            Path::new("/app/app/coverage/page.tsx"),
            base
        ));
        // Nested vendor trees stay excluded at any depth.
        assert!(!is_watched_source(
            Path::new("/app/web/node_modules/x/index.ts"),
            base
        ));

        // The absolute prefix above the watch root is NOT project structure: a
        // checkout living under ~/dist must not disable the whole watcher.
        let nested = Path::new("/Users/me/dist/my-app");
        assert!(is_watched_source(
            Path::new("/Users/me/dist/my-app/app/page.tsx"),
            nested
        ));
    }

    #[cfg(unix)]
    #[test]
    fn marking_fds_covers_sockets_spares_stdio_and_keeps_them_open() {
        use super::{fds_above_stdio, mark_fds_close_on_exec};
        use std::io::{Read, Write};
        use std::os::fd::AsRawFd;

        // A connected pair: the accepted side is what a request caught in
        // the restart window looks like. Replacing the image must close it,
        // or the kernel keeps it ESTABLISHED and the client hangs.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let mut client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut accepted, _) = listener.accept().unwrap();
        let fd = accepted.as_raw_fd();
        assert!(fd > 2, "expected a real socket fd above stdio, got {fd}");
        // Clear the flag std sets, the way a descriptor from a library that
        // does not set it arrives.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
        }
        assert!(fds_above_stdio().contains(&fd));
        let stdio_flags = || -> Vec<i32> {
            [0, 1, 2]
                .iter()
                .map(|&s| unsafe { libc::fcntl(s, libc::F_GETFD) })
                .collect()
        };
        let before = stdio_flags();

        mark_fds_close_on_exec();

        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert!(flags >= 0, "the socket must stay open for its owner");
        assert_ne!(
            flags & libc::FD_CLOEXEC,
            0,
            "the restart must close the socket"
        );
        // stdin/stdout/stderr are untouched: the successor inherits the
        // terminal.
        assert_eq!(before, stdio_flags());

        // The owners keep working, and dropping them is fine: nothing was
        // closed under them. The old code closed every descriptor here, so
        // this drop aborted a debug build with "owned file descriptor
        // already closed" — the `pylon dev` crash after "restarting".
        client.write_all(b"ping").unwrap();
        let mut buf = [0u8; 4];
        accepted.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");
        drop(accepted);
        drop(client);
        drop(listener);
    }

    #[cfg(unix)]
    #[test]
    fn a_graceful_exit_stops_the_frontend_dev_server() {
        use super::{stop_frontend_dev_server, FRONTEND_DEV_SERVER};
        let child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let pid = child.id() as libc::pid_t;
        *FRONTEND_DEV_SERVER.lock().unwrap() = Some(child);

        stop_frontend_dev_server();

        // Reaped: the pid no longer names a process of ours.
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        assert!(!alive, "the frontend child is still running");
        assert!(FRONTEND_DEV_SERVER.lock().unwrap().is_none());
    }

    #[test]
    fn dev_listens_on_loopback_unless_told_otherwise() {
        use pylon_runtime::listen::ListenScope;
        let (scope, value) = resolve_dev_host(None, None).unwrap();
        assert_eq!(scope, ListenScope::Loopback);
        assert_eq!(value, "localhost");
        // PYLON_HOST, then --host, widen it.
        let (scope, _) = resolve_dev_host(None, Some("0.0.0.0".into())).unwrap();
        assert_eq!(scope, ListenScope::All);
        let (scope, _) = resolve_dev_host(Some("::".into()), Some("localhost".into())).unwrap();
        assert_eq!(scope, ListenScope::All);
        let (scope, _) =
            resolve_dev_host(Some("localhost".into()), Some("0.0.0.0".into())).unwrap();
        assert_eq!(scope, ListenScope::Loopback);
        assert!(resolve_dev_host(Some("not an address".into()), None).is_err());
    }

    #[test]
    fn is_css_only_gates_the_in_process_reload() {
        use super::is_css_only;
        use std::collections::HashSet;
        let set = |paths: &[&str]| paths.iter().map(PathBuf::from).collect::<HashSet<_>>();

        // Pure-CSS change sets reload in place.
        assert!(is_css_only(&set(&["/app/app/globals.css"])));
        assert!(is_css_only(&set(&[
            "/app/app/globals.css",
            "/app/app/theme.css"
        ])));

        // Any `.ts`/`.tsx` edit must restart — the runner import-caches route
        // modules for SSR, so an in-place reload would serve stale content.
        assert!(!is_css_only(&set(&["/app/app/page.tsx"])));
        assert!(!is_css_only(&set(&["/app/app/lib.ts"])));
        // A mixed batch (CSS + code) also restarts — the code edit is decisive.
        assert!(!is_css_only(&set(&[
            "/app/app/globals.css",
            "/app/app/page.tsx"
        ])));
        // Empty set is never a valid in-place reload.
        assert!(!is_css_only(&HashSet::new()));
    }
}
