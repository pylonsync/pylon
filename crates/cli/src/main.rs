mod artifact;
mod bun;
mod client_codegen;
mod cloud_client;
mod commands;
mod manifest;
mod output;
mod project_context;
mod studio_config;
mod swift_codegen;

use pylon_kernel::ExitCode;

fn main() {
    init_tracing();
    std::process::exit(run().as_i32());
}

/// Initialize structured logging.
///
/// Reads the log level from `RUST_LOG` (e.g. `pylon=debug,info`).
/// Defaults to `info`. Output goes to stderr so logs and JSON output
/// don't intermix on stdout.
///
/// Format is controlled by `PYLON_LOG_FORMAT`:
/// - unset or `pretty` → human-readable compact output (dev default)
/// - `json` → one JSON object per line (Datadog/Axiom/Sentry ingestible)
fn init_tracing() {
    use tracing_subscriber::{fmt, EnvFilter};
    // Default to info, but quiet down chatty third-party crates that
    // emit per-event INFO (Loro's `export: Diagnosing EncodedBlock`
    // fires on every CRDT broadcast and drowns the access-log signal
    // in pylon-cloud's Fly stream). Operators can still re-enable
    // for debugging via RUST_LOG="loro_internal=info,pylon=debug,info".
    let command = std::env::args().skip(1).find(|a| !a.starts_with('-'));
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(default_log_filter(command.as_deref())));
    let format = std::env::var("PYLON_LOG_FORMAT").unwrap_or_default();
    let builder = fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_target(false);
    if format.eq_ignore_ascii_case("json") {
        let _ = builder.json().try_init();
    } else {
        let _ = builder.compact().try_init();
    }
}

/// The log filter when `RUST_LOG` is unset.
///
/// `pylon dev` hides the lines a developer does not act on: startup detail,
/// the line for each arriving request (the line for its response has the
/// method, path, status and time), and the SSR cache verdict of a page that
/// did not opt into caching. See `pylon_runtime::log_targets`. Warnings and
/// errors from those targets still show.
fn default_log_filter(command: Option<&str>) -> String {
    use pylon_runtime::log_targets::{REQUEST_START, SSR_UNCACHED, STARTUP};
    let base = "info,loro_internal=warn";
    if command == Some("dev") {
        format!("{base},{STARTUP}=warn,{REQUEST_START}=warn,{SSR_UNCACHED}=warn")
    } else {
        base.to_string()
    }
}

fn run() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let json_mode = args.iter().any(|a| a == "--json");

    // Collect positional args (non-flag) for command dispatch.
    let positional: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(|s| s.as_str())
        .collect();

    // Universal `--help` / `-h` short-circuit. Without this, subcommands
    // like `pylon db backup --help` would dispatch through to the
    // command handler, which then sees `--help` as a no-op flag and
    // happily executes the command — `db backup` actually fired the
    // cloud API and got `INVALID_ARGS` back. Help must NEVER cause a
    // side effect.
    //
    // Per-command help printers (logs, etc.) handle their own --help
    // before reaching this point — those are still reachable when the
    // command intercepts the flag itself with richer copy. This is
    // the safety net for everything else.
    if args.iter().any(|a| a == "--help" || a == "-h") {
        // Commands that own a richer help printer get to handle it
        // themselves. Everyone else falls back to the top-level usage.
        match positional.first().copied() {
            Some("logs") => return commands::cloud_logs::run(&args, json_mode),
            Some("restart") => return commands::cloud_restart::run(&args, json_mode),
            Some("services") => return commands::cloud_services::run(&args, json_mode),
            Some("studio") => return commands::studio::run(&args, json_mode),
            Some("upgrade") => return commands::self_update::run(&args, json_mode),
            Some("whoami") => return commands::whoami::run(&args, json_mode),
            // Commands with focused, flag-level help print it here. Help
            // must never cause a side effect, so this only ever prints.
            Some(cmd) if print_command_help(cmd) => return ExitCode::Ok,
            _ => {
                print_usage();
                return ExitCode::Ok;
            }
        }
    }

    match positional.first().copied() {
        Some("add") => commands::add::run(&args, json_mode),
        Some("admin") => commands::admin::run(&args, json_mode),
        Some("audit") => commands::audit::run(&args, json_mode),
        Some("bench") => commands::bench::run(&args, json_mode),
        Some("build") => commands::build::run(&args, json_mode),
        Some("cache") => commands::cache::run(&args, json_mode),
        Some("deploy") => commands::deploy::run(&args, json_mode),
        Some("codegen") => match positional.get(1).copied() {
            Some("client") => commands::codegen_client::run(&args, json_mode),
            Some("openapi") => commands::codegen_openapi::run(&args, json_mode),
            _ => commands::codegen::run(&args, json_mode),
        },
        Some("dev") => commands::dev::run(&args, json_mode),
        Some("diagnostics") => commands::diagnostics::run(&args, json_mode),
        Some("doctor") => commands::doctor::run(&args, json_mode),
        Some("env") => commands::env::run(&args, json_mode),
        Some("explain") => commands::explain::run(&args, json_mode),
        Some("fn") => commands::cloud_fn::run(&args, json_mode),
        Some("jobs") => commands::cloud_jobs::run(&args, json_mode),
        Some("link") => commands::link::run(&args, json_mode),
        Some("lint") => commands::lint::run(&args, json_mode),
        Some("mcp") => commands::mcp::run(&args, json_mode),
        Some("policy") => commands::policy_test::run(&args, json_mode),
        Some("update") => commands::update::run(&args, json_mode),
        Some("verify") => commands::verify::run(&args, json_mode),
        Some("billing") => commands::cloud_billing::run(&args, json_mode),
        Some("upgrade") => commands::self_update::run(&args, json_mode),
        Some("data") => commands::cloud_data::run(&args, json_mode),
        Some("db") => commands::cloud_db::run(&args, json_mode),
        Some("deployments") => commands::cloud_deployments::run(&args, json_mode),
        Some("domains") => commands::cloud_domains::run(&args, json_mode),
        Some("login") => commands::login::run(&args, json_mode),
        Some("logout") => commands::login::run_logout(&args, json_mode),
        Some("logs") => commands::cloud_logs::run(&args, json_mode),
        Some("members") => commands::cloud_members::run(&args, json_mode),
        Some("orgs") => commands::cloud_orgs::run(&args, json_mode),
        Some("migrate") => commands::migrate::run(&args, json_mode),
        Some("projects") => commands::cloud_projects::run(&args, json_mode),
        Some("restart") => commands::cloud_restart::run(&args, json_mode),
        Some("runtime") => commands::cloud_runtime::run(&args, json_mode),
        Some("secrets") => commands::cloud_secrets::run(&args, json_mode),
        Some("services") => commands::cloud_services::run(&args, json_mode),
        Some("shards") => commands::shards::run(&args, json_mode),
        Some("status") => commands::cloud_status::run(&args, json_mode),
        Some("studio") => commands::studio::run(&args, json_mode),
        Some("plugins") => commands::plugins::run(&args, json_mode),
        Some("schema") => match positional.get(1).copied() {
            Some("check") => commands::schema::run_check(&args, json_mode),
            Some("diff") => commands::schema::run_diff(&args, json_mode),
            Some("push") => commands::schema::run_push(&args, json_mode),
            Some("inspect") => commands::schema::run_inspect(&args, json_mode),
            Some("history") => commands::schema::run_history(&args, json_mode),
            Some(sub) => {
                output::print_error(&format!("unknown schema subcommand: \"{sub}\""));
                if let Some(suggestion) = suggest_command(sub, &SCHEMA_SUBCOMMANDS) {
                    eprintln!("  Did you mean: {suggestion}?");
                }
                eprintln!();
                print_usage();
                ExitCode::Usage
            }
            None => {
                output::print_error("schema requires a subcommand");
                eprintln!();
                print_usage();
                ExitCode::Usage
            }
        },
        Some("seed") => commands::seed::run(&args, json_mode),
        Some("start") => commands::start::run(&args, json_mode),
        Some("test") => commands::test::run(&args, json_mode),
        Some("test:security") => commands::test_security::run(&args, json_mode),
        Some("backup") => commands::backup::run_backup(&args, json_mode),
        Some("restore") => commands::backup::run_restore(&args, json_mode),
        Some("version") => commands::version::run(json_mode),
        Some("whoami") => commands::whoami::run(&args, json_mode),
        Some("init") => {
            output::print_error(
                "pylon has no init command. To make a new project, run: npm create @pylonsync/pylon@latest <name>",
            );
            ExitCode::Usage
        }
        Some(cmd) => {
            output::print_error(&format!("unknown command: \"{cmd}\""));
            if let Some(suggestion) = suggest_command(cmd, &TOP_LEVEL_COMMANDS) {
                eprintln!("  Did you mean: {suggestion}?");
            }
            eprintln!();
            print_usage();
            ExitCode::Usage
        }
        None => {
            if args.iter().any(|a| a == "--version") {
                commands::version::run(json_mode)
            } else if args.iter().any(|a| a == "--help") {
                print_usage();
                ExitCode::Ok
            } else {
                print_usage();
                ExitCode::Ok
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Known commands for did-you-mean suggestions
// ---------------------------------------------------------------------------

const TOP_LEVEL_COMMANDS: [&str; 48] = [
    "audit",
    "backup",
    "billing",
    "build",
    "cache",
    "codegen",
    "data",
    "db",
    "deploy",
    "deployments",
    "dev",
    "diagnostics",
    "doctor",
    "domains",
    "env",
    "explain",
    "fn",
    "jobs",
    "link",
    "lint",
    "mcp",
    "policy",
    "update",
    "upgrade",
    "verify",
    "login",
    "logout",
    "logs",
    "members",
    "migrate",
    "orgs",
    "plugins",
    "projects",
    "restart",
    "restore",
    "runtime",
    "schema",
    "secrets",
    "seed",
    "services",
    "start",
    "status",
    "studio",
    "test",
    "test:security",
    "version",
    "whoami",
    "help",
];

const SCHEMA_SUBCOMMANDS: [&str; 5] = ["check", "diff", "push", "inspect", "history"];

// ---------------------------------------------------------------------------
// Usage
// ---------------------------------------------------------------------------

/// Focused, flag-level `--help` for the commands that take flags worth
/// documenting. Returns true if it printed help for `cmd`, false to let
/// the caller fall back to the top-level usage. Prints only — no side
/// effects — so `pylon <cmd> --help` never runs the command.
fn print_command_help(cmd: &str) -> bool {
    match cmd {
        "dev" => {
            println!("pylon dev — start the dev server with hot reload");
            println!();
            println!("Usage:");
            println!("  pylon dev [app.ts] [--port <n>] [--host <addr>] [--json]");
            println!();
            println!("Serves your SSR frontend and API from one port. Regenerates the manifest");
            println!("and typed client on every save and reloads on change. Loads .env and");
            println!(".env.local automatically (walking up to the workspace root).");
            println!();
            println!("Arguments:");
            println!("  app.ts            Manifest entry file (default: ./app.ts)");
            println!();
            println!("Options:");
            println!("  -p, --port <n>    Port to listen on (default: 4321)");
            println!(
                "  --host <addr>     Interfaces to listen on (default: localhost, this machine"
            );
            println!("                    only). 0.0.0.0 listens on every interface so phones and");
            println!(
                "                    other devices on your network can connect; an IP address"
            );
            println!("                    listens on that address only.");
            println!("  --once            Build once and exit, no watcher (handy in CI)");
            println!("  --json            Emit machine-readable JSON build/watch events");
            println!("  -h, --help        Show this help");
            println!();
            println!("Environment:");
            println!("  PYLON_DB_PATH              SQLite dev database (default: .pylon/dev.db)");
            println!("  PYLON_FILES_DIR            Local file-storage directory");
            println!("  PYLON_HOST                 Same as --host (the flag wins)");
            println!(
                "  PYLON_DEV_TRUST_REMOTE     1 = give dev shortcuts to callers on other machines"
            );
            println!("  PYLON_CORS_ORIGIN          Allowed CORS origins for the API (localhost is always allowed)");
            println!("  PYLON_FRONTEND_DEV_PROXY   Proxy non-API GETs to an external frontend dev server");
            println!("  PYLON_RATE_LIMIT_MAX       Per-IP request budget");
            println!("  PYLON_FN_RATE_LIMIT_MAX    Per-IP function-call budget");
            println!();
            println!("Examples:");
            println!("  pylon dev");
            println!("  pylon dev --port 3000");
            println!("  pylon dev --host 0.0.0.0     # reach it from a phone on the same Wi-Fi");
            println!("  pylon dev app.ts --json");
            println!();
            println!("Dev shortcuts: dev_code in auth responses, POST /api/auth/session, open");
            println!("/admin and /metrics, and the /_pylon/dev/files write API. They answer only");
            println!("requests from this machine (loopback address and a localhost Host header),");
            println!("even with --host 0.0.0.0. Other devices sign in the normal way; email codes");
            println!("print to this terminal when no email provider is set.");
            true
        }
        "jobs" => {
            println!("pylon jobs — read the project's job queue");
            println!();
            println!("Usage:");
            println!("  pylon jobs [list] [--status <s>] [--queue <q>] [--limit <n>] [--json]");
            println!("  pylon jobs failed [--limit <n>]");
            println!("  pylon jobs dead");
            println!("  pylon jobs stats");
            println!("  pylon jobs get <id>");
            println!();
            println!("Reads /admin/jobs on the project's machine through Stack0 Cloud. Each row");
            println!("shows the job name, status, tries, start time, and the first line of the");
            println!("error. `get <id>` prints the full error text.");
            println!();
            println!("Options:");
            println!(
                "  --status <s>      pending | running | completed | failed | retrying | dead | cancelled"
            );
            println!("  --queue <q>       Only jobs on this queue");
            println!("  --limit <n>       Rows to return (default: 50, max: 500)");
            println!("  --project <slug>  Override the active project");
            println!("  --json            Print the raw rows");
            println!("  -h, --help        Show this help");
            println!();
            println!("Examples:");
            println!("  pylon jobs failed");
            println!("  pylon jobs get job_7f3a --project acme");
            true
        }
        "start" => {
            println!("pylon start — run the production server (no watcher)");
            println!();
            println!("Usage:");
            println!("  pylon start [app.ts] [--port <n>]");
            println!("  pylon start <dir> [--port <n>]");
            println!();
            println!("The same server as `dev`, without the file watcher. With app.ts it runs the");
            println!("source. With <dir> it runs a `pylon build` artifact, and data paths");
            println!("(PYLON_DB_PATH, default pylon.db) resolve outside that directory.");
            println!();
            println!("Options:");
            println!("  -p, --port <n>    Port to listen on (default: 4321)");
            println!("  -h, --help        Show this help");
            println!();
            println!("Environment:");
            println!("  PYLON_DB_PATH     SQLite database file");
            println!("  PYLON_FILES_DIR   Local file-storage directory");
            println!("  PYLON_CORS_ORIGIN Allowed CORS origin for the API");
            true
        }
        "audit" => {
            println!("pylon audit — check a running app for search and page-quality problems");
            println!();
            println!("{}", commands::audit::USAGE);
            true
        }
        "bench" => {
            println!("pylon bench — load-test a realtime shard with headless bots");
            println!();
            println!("{}", commands::bench::USAGE);
            println!();
            println!("Example, against examples/shard-arena under `pylon dev`:");
            println!("  pylon bench shard --join joinArena --bots 300 \\");
            println!("    --input '\"join\"' --input '{{\"move_to\":{{\"x\":\"$rand:0:800\",\"y\":\"$rand:0:500\"}}}}'");
            println!();
            println!("`pylon dev` lifts the per-IP shard connection cap. Against `pylon start`,");
            println!("set PYLON_SHARD_WS_MAX_PER_IP=0 on the server for bots from one machine.");
            true
        }
        "shards" => {
            println!("pylon shards — build WebAssembly shard modules");
            println!();
            println!("Usage:");
            println!("  pylon shards build [app.ts] [--json]");
            println!();
            println!("Runs `cargo build --release --target wasm32-unknown-unknown` for each");
            println!("shard in app.ts that sets `crate`, and copies the module to its `wasm`");
            println!("path. `pylon dev` runs this at start and when a crate's source changes.");
            println!("Commit the .wasm files: `pylon build` and `pylon deploy` ship them as-is.");
            println!();
            println!("Needs Rust and the wasm32-unknown-unknown target:");
            println!("  rustup target add wasm32-unknown-unknown");
            true
        }
        "build" => {
            println!("pylon build — build for production");
            println!();
            println!("Usage:");
            println!("  pylon build [app.ts] [--out <dir>] [--compile] [--json]");
            println!();
            println!("Writes pylon.manifest.json and the typed client, then the production");
            println!("artifact: the server bundle, the client bundle, public/, and the manifest.");
            println!("`pylon start <dir>` runs the artifact without the source tree or");
            println!("node_modules. Settings: the `build` block of buildManifest in app.ts.");
            println!();
            println!("Options:");
            println!("  --out <dir>          Artifact directory (default: dist)");
            println!("  --compile            Also copy the pylon and bun binaries into <dir>/bin");
            println!("  --no-bundle          Write the manifest and client only (no artifact)");
            println!("  --manifest-out <f>   Manifest JSON output path");
            println!("  --client-out <f>     Generated client output path");
            println!("  --no-client          Skip typed-client codegen");
            println!("  --no-static          Skip static route rendering");
            println!("  --json               Machine-readable output");
            println!("  -h, --help           Show this help");
            true
        }
        "add" => {
            println!("pylon add — wire a Stack0 suite app into this project");
            println!();
            println!("Usage:");
            println!("  pylon add analytics --site-key <KEY>");
            println!("  pylon add feedback [--project <SLUG>]");
            println!();
            println!("analytics writes the beacon relay (functions/ingestEvent.ts) and the");
            println!("first-party tracker route (app/rt/track.js/route.ts), then adds the tag");
            println!("to app/layout.tsx. Existing files are kept, never overwritten.");
            println!();
            println!("feedback prints the one script tag it needs — there is nothing to generate.");
            println!();
            println!("Options:");
            println!("  --site-key <KEY>   Analytics site key (public; from the dashboard)");
            println!("  --project <SLUG>   Feedback portal slug");
            println!("  -h, --help         Show this help");
            true
        }
        "orgs" => {
            println!("pylon orgs — list and create Stack0 Cloud organizations");
            println!();
            println!("Usage:");
            println!("  pylon orgs list");
            println!("  pylon orgs create <name> [--slug <slug>]");
            println!();
            println!("Projects belong to an organization. `create` makes you its owner.");
            println!("Without --slug, the slug comes from the name.");
            println!();
            println!("Options:");
            println!(
                "  --slug <slug>      Org slug: lowercase letters, digits and dashes, 2-50 chars"
            );
            println!("  --json             Emit machine-readable output");
            println!("  -h, --help         Show this help");
            true
        }
        "secrets" => {
            println!("pylon secrets — manage project secrets");
            println!();
            println!("Usage:");
            println!("  pylon secrets list");
            println!("  pylon secrets set KEY VALUE");
            println!("  pylon secrets set KEY");
            println!("  pylon secrets rm KEY [--yes]");
            println!("  pylon secrets import [.env] [--replace]");
            println!();
            println!("`set KEY` prompts for the value. `set KEY=VALUE` remains supported");
            println!("for compatibility. Quote values containing spaces or shell punctuation.");
            println!();
            println!("Examples:");
            println!("  pylon secrets set API_KEY \"value with spaces\"");
            println!("  pylon secrets set API_KEY=\"value with spaces\"");
            println!();
            println!("Options:");
            println!("  --project <slug>   Target project");
            println!("  --json             Emit machine-readable output");
            println!("  -h, --help         Show this help");
            true
        }
        "deploy" => {
            println!("pylon deploy — deploy your app");
            println!();
            println!("Usage:");
            println!("  pylon deploy [--target <target>] [--project <slug>]");
            println!();
            println!("Targets:");
            println!("  cloud (default)      Stack0 Cloud");
            println!("  docker | fly | compose | workers | systemd | manifest");
            println!();
            println!("Options:");
            println!("  --target <t>         Deploy target (default: cloud)");
            println!("  --project <slug>     Cloud project to deploy to");
            println!("  --out <dir>          Output directory (file-emitting targets)");
            println!("  --no-wait            Return once queued instead of waiting for the build");
            println!("  --verify             After it goes live, walk the URL like `pylon verify`");
            println!("  -h, --help           Show this help");
            println!();
            println!("Cloud deploys wait for the build by default and print the build");
            println!("log if it fails. Ctrl-C is safe — the build keeps running.");
            true
        }
        _ => false,
    }
}

fn print_usage() {
    println!("pylon -- AI-native framework for web/mobile apps");
    println!();
    println!("Commands:");
    println!("  dev [app.ts]              Start dev server with hot reload");
    println!("  start [app.ts]            Start production server (no watcher)");
    println!("  add <analytics|feedback>  Wire a Stack0 suite app into this project");
    println!("  build                     Build for production");
    println!("  shards build              Build WebAssembly shard modules from their Rust crates");
    println!("  bench shard               Load-test a realtime shard with headless bots");
    println!(
        "  deploy                    Deploy to Stack0 Cloud (or --target docker|fly|compose|workers|systemd|manifest)"
    );
    println!("  cache                     Run standalone cache server");
    println!("  admin <create|list|passwd|rm>  Manage Studio operator accounts");
    println!("  test [filter]             Run *.test.ts files against an in-memory Pylon");
    println!("  test:security             Adversarial security probe against a running app");
    println!();
    println!("  login                     Authenticate against Stack0 Cloud");
    println!("  logout                    Remove stored Stack0 Cloud credentials");
    println!("  whoami                    Show the signed-in account, cloud, and active project");
    println!("  link                      Connect this project to a GitHub repo for auto-deploy");
    println!("  orgs     [list|create]    List your organizations / create one");
    println!("  projects [list|create|use|current] List / create / set / show cloud projects");
    println!("  secrets  [list|set|rm|import] Manage project secrets");
    println!("  logs tail                 Tail the project's request log");
    println!("  domains  [list|add|verify|rm] Manage custom domains");
    println!("  db       [list|backup|restore|copy] Database snapshots; copy SQLite to Postgres");
    println!("  data     [entities|list|get] Browse entity rows from the shell");
    println!("  deployments [list|logs|rollback] List, tail build logs, roll back");
    println!("  members  [list|invite]    Org members");
    println!("  fn <name> [k=v ...]       Call any Stack0 Cloud function by name");
    println!(
        "  jobs [list|failed|dead|stats|get <id>] Read the project's job queue and job errors"
    );
    println!("  status                    One-glance project health");
    println!("  restart                   Restart the project's machines without rebuilding");
    println!(
        "  services [list|logs|restart|instances|destroy] The services the app declares with service({{...}})"
    );
    println!("  billing                   Plan, this month's usage + projected charge, invoices");
    println!("  billing upgrade           Move the org to Pro (opens Stripe checkout)");
    println!();
    println!("  schema check              Validate schema");
    println!("  schema diff               Show schema changes");
    println!("  schema push               Push schema to database");
    println!("  schema inspect            Inspect live database schema");
    println!("  schema history            Show migration history");
    println!();
    println!("  migrate create <name>     Create a new migration file");
    println!("  migrate list              List all migrations");
    println!("  migrate status            Show migration state");
    println!(
        "  migrate change-log        Move a Postgres database to this version's change numbering"
    );
    println!();
    println!("  codegen                   Generate manifest from TypeScript");
    println!("  codegen client            Generate typed client SDK");
    println!("  codegen openapi           Write the OpenAPI 3.1 spec (pylon.openapi.json)");
    println!("  seed                      Seed database from JSON file");
    println!();
    println!("  plugins                   List available plugins");
    println!("  plugins search <query>    Search plugins by name/tag");
    println!("  plugins info <name>       Show detailed plugin info");
    println!();
    println!("  diagnostics               Read the dev server's SSR cache/render diagnostics");
    println!("  doctor                    Check development environment");
    println!("  env                       Show environment variable reference");
    println!(
        "  explain <code>            Explain an error code
  mcp [--url <base>]        Serve this app to agents over MCP (stdio)
  policy test <expr>        Dry-run a policy expression (--auth k=v --row json)
  update [--dry-run]        Bump every @pylonsync/* dependency to the latest release
  upgrade [--check]         Update the pylon binary itself to the latest release
  verify [--url <base>] [--timeout <secs>]
                            Boot (or target) the app and verify routes + assets serve
  audit [url]               Check pages for SEO, accessibility, and speed problems"
    );
    println!("  version                   Show version");
    println!();
    println!("Options:");
    println!("  --json                    Output as JSON");
    println!("  --yes, -y                 Confirm destructive commands without prompting");
    println!("  --help                    Show this message");
}

// ---------------------------------------------------------------------------
// Levenshtein distance and command suggestion
// ---------------------------------------------------------------------------

/// Compute the Levenshtein edit distance between two strings.
fn levenshtein(a: &str, b: &str) -> usize {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        curr[0] = i;
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// Return the closest matching command if the edit distance is <= 3.
fn suggest_command<'a>(input: &str, commands: &[&'a str]) -> Option<&'a str> {
    let mut best: Option<(&str, usize)> = None;
    for &cmd in commands {
        let dist = levenshtein(input, cmd);
        if dist <= 3 {
            if best.map_or(true, |(_, d)| dist < d) {
                best = Some((cmd, dist));
            }
        }
    }
    best.map(|(cmd, _)| cmd)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- Default log filter --

    /// The lines a subscriber with `filter` prints for one event on each
    /// target the dev filter names, plus the request log and a warning.
    fn printed_with(filter: &str) -> String {
        use pylon_runtime::log_targets::{REQUEST_START, SSR_UNCACHED, STARTUP};
        use std::sync::{Arc, Mutex};
        #[derive(Clone, Default)]
        struct Buf(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Buf {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let buf = Buf::default();
        let writer = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(target: STARTUP, "startup-info");
            tracing::warn!(target: STARTUP, "startup-warning");
            tracing::info!(target: REQUEST_START, "request-arrived");
            tracing::info!(target: SSR_UNCACHED, "ssr-uncached");
            tracing::info!(target: "pylon_runtime::metrics", "request-done");
            tracing::info!(target: "pylon_runtime::frontend", "ssr-opted-in");
        });
        let out = buf.0.lock().unwrap().clone();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn dev_hides_startup_detail_and_keeps_requests_and_warnings() {
        let out = printed_with(&default_log_filter(Some("dev")));
        assert!(!out.contains("startup-info"));
        assert!(!out.contains("request-arrived"));
        assert!(!out.contains("ssr-uncached"));
        assert!(out.contains("startup-warning"));
        assert!(out.contains("request-done"));
        assert!(out.contains("ssr-opted-in"));
    }

    #[test]
    fn a_filter_on_the_runtime_crate_applies_to_the_dev_targets() {
        let shown = printed_with("warn,pylon_runtime=info");
        for line in ["startup-info", "request-arrived", "ssr-uncached"] {
            assert!(shown.contains(line), "pylon_runtime=info hid {line}");
        }
        let hidden = printed_with("info,pylon_runtime=warn");
        for line in ["startup-info", "request-arrived", "ssr-uncached"] {
            assert!(!hidden.contains(line), "pylon_runtime=warn showed {line}");
        }
    }

    #[test]
    fn other_commands_keep_every_info_line() {
        for command in [Some("start"), None] {
            let out = printed_with(&default_log_filter(command));
            for line in [
                "startup-info",
                "request-arrived",
                "request-done",
                "ssr-uncached",
            ] {
                assert!(out.contains(line), "{command:?} hid {line}");
            }
        }
    }

    // -- Levenshtein --

    #[test]
    fn levenshtein_identical() {
        assert_eq!(levenshtein("schema", "schema"), 0);
    }

    #[test]
    fn levenshtein_empty_strings() {
        assert_eq!(levenshtein("", ""), 0);
        assert_eq!(levenshtein("abc", ""), 3);
        assert_eq!(levenshtein("", "xyz"), 3);
    }

    #[test]
    fn levenshtein_single_edit() {
        assert_eq!(levenshtein("schema", "schem"), 1); // deletion
        assert_eq!(levenshtein("schema", "schemaa"), 1); // insertion
        assert_eq!(levenshtein("schema", "schexa"), 1); // substitution
    }

    #[test]
    fn levenshtein_multiple_edits() {
        assert_eq!(levenshtein("build", "bild"), 1);
        assert_eq!(levenshtein("deploy", "deplo"), 1);
        assert_eq!(levenshtein("kitten", "sitting"), 3);
    }

    #[test]
    fn levenshtein_completely_different() {
        assert_eq!(levenshtein("abc", "xyz"), 3);
    }

    // -- suggest_command --

    #[test]
    fn suggest_exact_match() {
        assert_eq!(
            suggest_command("schema", &TOP_LEVEL_COMMANDS),
            Some("schema"),
        );
    }

    #[test]
    fn suggest_close_typo() {
        assert_eq!(
            suggest_command("schem", &TOP_LEVEL_COMMANDS),
            Some("schema"),
        );
        assert_eq!(suggest_command("biuld", &TOP_LEVEL_COMMANDS), Some("build"),);
        assert_eq!(suggest_command("chekc", &SCHEMA_SUBCOMMANDS), Some("check"),);
    }

    #[test]
    fn suggest_nothing_when_too_far() {
        assert_eq!(suggest_command("zzzzzzz", &TOP_LEVEL_COMMANDS), None,);
    }

    #[test]
    fn suggest_picks_closest() {
        // "de" -> "dev" is closer than "deploy"
        assert_eq!(suggest_command("de", &["dev", "deploy"]), Some("dev"),);
    }

    #[test]
    fn suggest_schema_subcommand() {
        assert_eq!(suggest_command("pus", &SCHEMA_SUBCOMMANDS), Some("push"),);
        assert_eq!(
            suggest_command("insepct", &SCHEMA_SUBCOMMANDS),
            Some("inspect"),
        );
        assert_eq!(
            suggest_command("histry", &SCHEMA_SUBCOMMANDS),
            Some("history"),
        );
    }

    #[test]
    fn suggest_migrate_command() {
        assert_eq!(
            suggest_command("migrat", &TOP_LEVEL_COMMANDS),
            Some("migrate"),
        );
    }
}
