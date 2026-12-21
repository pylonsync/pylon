use std::fmt;

use serde::{Deserialize, Serialize};

pub mod clock;
pub mod errors;
pub mod net_guard;
pub mod query_order;
pub mod row_filter;
pub mod secret_file;
pub mod studio;
pub mod util;

pub use clock::{Clock, MockClock, SystemClock};
pub use studio::StudioConfig;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// ---------------------------------------------------------------------------
// Exit codes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitCode {
    Ok = 0,
    Error = 1,
    Usage = 64,
    Unavailable = 69,
}

impl ExitCode {
    pub const fn as_i32(self) -> i32 {
        self as i32
    }
}

// ---------------------------------------------------------------------------
// Severity & Span — shared diagnostic primitives
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Severity::Error => f.write_str("error"),
            Severity::Warning => f.write_str("warning"),
            Severity::Info => f.write_str("info"),
        }
    }
}

/// Optional source location for a diagnostic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
}

// ---------------------------------------------------------------------------
// Diagnostic — structured, machine-readable error/warning
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}: {}", self.severity, self.code, self.message)?;
        if let Some(hint) = &self.hint {
            write!(f, " (hint: {hint})")?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// AppManifest — canonical manifest shape
// ---------------------------------------------------------------------------

pub const MANIFEST_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AppManifest {
    pub manifest_version: u32,
    pub name: String,
    pub version: String,
    pub entities: Vec<ManifestEntity>,
    pub routes: Vec<ManifestRoute>,
    #[serde(default)]
    pub queries: Vec<ManifestQuery>,
    #[serde(default)]
    pub actions: Vec<ManifestAction>,
    #[serde(default)]
    pub policies: Vec<ManifestPolicy>,
    /// App-level auth configuration. Mirrors better-auth's
    /// `betterAuth({ user, session, trustedOrigins })` shape — controls
    /// the manifest entity name pylon treats as the User table, which
    /// fields get exposed via `/api/auth/session`, the cookie claims
    /// cache, and per-app trusted origins.
    ///
    /// Defaults are sensible (`User` entity, hide `passwordHash`,
    /// 30-day sessions, no cookie cache, trusted-origins from
    /// `PYLON_TRUSTED_ORIGINS` env) so apps that don't define an
    /// `auth({...})` block in app.ts still work.
    #[serde(default)]
    pub auth: ManifestAuthConfig,
    /// App-level LLM configuration. Selects the provider + default
    /// model used by `ctx.llm.complete` and `/api/llm/complete` when
    /// the env doesn't already pin them.
    ///
    /// Defaults to `LlmProviderName::None` — apps that don't declare
    /// an `llm({...})` block get the missing-config gap surface
    /// (`LLM_NOT_CONFIGURED`) instead of silently no-op'ing.
    #[serde(default, skip_serializing_if = "ManifestLlmConfig::is_default")]
    pub llm: ManifestLlmConfig,
    /// External OAuth integrations declared via `defineConnection({...})`.
    /// Each entry adds a `ctx.connections.<name>` surface for
    /// server-side actions to fetch OAuth-protected resources on
    /// behalf of the signed-in user. Token storage uses the auto-
    /// created `_Connection` entity (AEAD-encrypted at rest).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connections: Vec<ManifestConnection>,
    /// Recurring jobs declared via the SDK's `cron(schedule, functionName)`
    /// helper in app.ts. At boot the runtime registers each with the cron
    /// scheduler, firing the named function every time the schedule matches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crons: Vec<ManifestCron>,
    /// Self-hosted web fonts declared via the SDK's `font({...})` helper.
    /// At build the runtime fetches each family from Google Fonts, self-hosts
    /// the woff2 same-origin, generates `@font-face` + a size-adjusted fallback
    /// face (zero layout shift), and auto-injects the preload + faces into every
    /// SSR page's `<head>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fonts: Vec<ManifestFont>,
    /// Environment variables the app declares it cannot run correctly
    /// without, via the SDK's `requireEnv(name, description)` helper.
    /// `pylon deploy` compares these against the project's secrets and
    /// refuses to ship when one is missing.
    ///
    /// This exists for configuration whose absence is silent. A missing
    /// database URL crashes on the first query; a missing public origin is
    /// baked into a script tag, served to a customer's site, and errors
    /// nowhere.
    #[serde(default, rename = "requiredEnv", skip_serializing_if = "Vec::is_empty")]
    pub required_env: Vec<ManifestRequiredEnv>,
    /// Production build settings, from `buildManifest({ build: {...} })`.
    /// `pylon build` reads them when it writes the artifact: browser targets
    /// and polyfills for the client bundle, CSS targets, and which packages
    /// stay out of the server bundle.
    #[serde(default, skip_serializing_if = "ManifestBuildConfig::is_default")]
    pub build: ManifestBuildConfig,
    /// Realtime shard kinds whose simulation is a WebAssembly module, from
    /// the SDK's `shard({...})` helper. The runtime compiles each module at
    /// boot; `ctx.shards.create(kind, id)` starts a shard of that kind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shards: Vec<ManifestShard>,
    /// Processes that run beside the app on their own machine, from the
    /// SDK's `service({...})` helper: a worker in another language, a
    /// long-running agent. The host deploys each one with the app and gives
    /// the app its URL in an environment variable. The runtime only carries
    /// them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<ManifestService>,
    /// Installable app that opens without a network, from
    /// `buildManifest({ offline: {...} })`. When set, the runtime serves
    /// `/manifest.webmanifest` and `/pylon-sw.js`, and the client registers
    /// the service worker in production.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline: Option<ManifestOffline>,
}

/// Offline and install settings. Emitted by the SDK's
/// `buildManifest({ offline })`, which fills the defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestOffline {
    /// The app name on the install prompt and the splash screen.
    pub name: String,
    /// The name under the home-screen icon. Default: `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub icons: Vec<ManifestOfflineIcon>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_color: Option<String>,
    /// The page the installed app opens on.
    #[serde(default = "default_offline_start_url")]
    pub start_url: String,
    /// `standalone`, `fullscreen`, `minimal-ui`, or `browser`.
    #[serde(default = "default_offline_display")]
    pub display: String,
    /// Route patterns (`/leads`, `/leads/[id]`) that open without a network.
    /// The SDK always includes the start URL.
    #[serde(default)]
    pub routes: Vec<String>,
}

fn default_offline_start_url() -> String {
    "/".to_string()
}

fn default_offline_display() -> String {
    "standalone".to_string()
}

/// One icon in the web app manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestOfflineIcon {
    /// A same-origin path (`/icons/192.png`, usually a file in `public/`).
    pub src: String,
    /// `"192x192"`, or several sizes separated by spaces.
    pub sizes: String,
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// `"any"`, `"maskable"`, `"monochrome"`, or several separated by spaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
}

impl ManifestOffline {
    /// The web app manifest served at `/manifest.webmanifest`.
    pub fn web_manifest(&self) -> serde_json::Value {
        let mut m = serde_json::Map::new();
        m.insert("name".into(), self.name.clone().into());
        m.insert(
            "short_name".into(),
            self.short_name
                .clone()
                .unwrap_or_else(|| self.name.clone())
                .into(),
        );
        if let Some(d) = &self.description {
            m.insert("description".into(), d.clone().into());
        }
        m.insert("start_url".into(), self.start_url.clone().into());
        m.insert("scope".into(), "/".into());
        m.insert("display".into(), self.display.clone().into());
        if let Some(c) = &self.theme_color {
            m.insert("theme_color".into(), c.clone().into());
        }
        if let Some(c) = &self.background_color {
            m.insert("background_color".into(), c.clone().into());
        }
        let icons: Vec<serde_json::Value> = self
            .icons
            .iter()
            .map(|i| {
                let mut o = serde_json::Map::new();
                o.insert("src".into(), i.src.clone().into());
                o.insert("sizes".into(), i.sizes.clone().into());
                if let Some(t) = &i.mime_type {
                    o.insert("type".into(), t.clone().into());
                }
                if let Some(p) = &i.purpose {
                    o.insert("purpose".into(), p.clone().into());
                }
                serde_json::Value::Object(o)
            })
            .collect();
        m.insert("icons".into(), icons.into());
        serde_json::Value::Object(m)
    }
}

/// One shard kind. Emitted by the SDK's `shard({...})` helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestShard {
    /// The kind name `ctx.shards.create` takes.
    pub name: String,
    /// The module, relative to the app root.
    pub wasm: String,
    /// A Cargo crate, relative to the app root, that `pylon shards build`
    /// compiles to `wasm`.
    #[serde(default, rename = "crate", skip_serializing_if = "Option::is_none")]
    pub crate_dir: Option<String>,
    /// Snapshot and input codec.
    #[serde(default)]
    pub codec: ManifestShardCodec,
    /// Ticks per second. 0 ticks only when inputs arrive.
    #[serde(default = "default_shard_tick_rate")]
    pub tick_rate: u32,
    /// Pass `tick` a constant `1 / tickRate` instead of the measured time.
    #[serde(default = "default_true")]
    pub fixed_timestep: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_subscribers: Option<u32>,
    /// Shards of this kind that may run at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_instances: Option<u32>,
    /// Memory cap per shard, in MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<u32>,
    /// Time budget for one tick (inputs, `tick`, snapshots) or one
    /// authorize call, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tick_budget_ms: Option<u32>,
    /// Stop a shard after this many seconds with no subscribers and no
    /// inputs. 0 never stops it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_shutdown_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<ManifestShardInput>,
    /// A function to run when a shard of this kind ends (stopped, idle,
    /// finished, or failed), with `{ shardId, kind, reason }`. It runs as a
    /// background job with admin auth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_stop: Option<String>,
}

fn default_shard_tick_rate() -> u32 {
    20
}

/// `codec: "json" | "msgpack"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ManifestShardCodec {
    #[default]
    Json,
    Msgpack,
}

/// Per-subscriber input limits for a shard kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestShardInput {
    /// Sustained inputs per second per subscriber.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_per_sec: Option<u32>,
    /// Inputs a subscriber may send in a burst above the rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst: Option<u32>,
    /// Inputs one subscriber may have queued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_queued: Option<u32>,
    /// Inputs applied per subscriber per tick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_per_tick: Option<u32>,
}

/// Production build settings. Emitted by the SDK's `buildManifest({ build })`.
/// The `@pylonsync/functions` build step applies them; the runtime only
/// carries them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ManifestBuildConfig {
    /// Browser target for client JavaScript: an ECMAScript edition
    /// (`"es2019"`) or browserslist queries (`["safari >= 14"]`). Unset: no
    /// syntax lowering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<BuildTarget>,
    /// core-js polyfills for the target: off, `usage` (features the bundle
    /// uses), or `entry` (every feature the target lacks).
    #[serde(default, skip_serializing_if = "BuildPolyfill::is_off")]
    pub polyfill: BuildPolyfill,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub css: Option<ManifestBuildCss>,
    /// Emit source maps for the client and server bundles.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sourcemap: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<ManifestBuildServer>,
    /// Extra project files or directories to copy into the artifact, for
    /// files the app reads from disk at run time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
}

impl ManifestBuildConfig {
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

/// A build target: one value or a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BuildTarget {
    One(String),
    Many(Vec<String>),
}

/// `polyfill: false | "usage" | "entry"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BuildPolyfill {
    #[default]
    Off,
    Usage,
    Entry,
}

impl BuildPolyfill {
    pub fn is_off(&self) -> bool {
        *self == BuildPolyfill::Off
    }
}

impl Serialize for BuildPolyfill {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            BuildPolyfill::Off => s.serialize_bool(false),
            BuildPolyfill::Usage => s.serialize_str("usage"),
            BuildPolyfill::Entry => s.serialize_str("entry"),
        }
    }
}

impl<'de> Deserialize<'de> for BuildPolyfill {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match serde_json::Value::deserialize(d)? {
            serde_json::Value::Bool(false) | serde_json::Value::Null => Ok(BuildPolyfill::Off),
            serde_json::Value::String(s) if s == "usage" => Ok(BuildPolyfill::Usage),
            serde_json::Value::String(s) if s == "entry" => Ok(BuildPolyfill::Entry),
            other => Err(serde::de::Error::custom(format!(
                "build.polyfill must be false, \"usage\", or \"entry\" (got {other})"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ManifestBuildCss {
    /// CSS target, same forms as `build.target`. Unset: `build.target`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<BuildTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestBuildServer {
    /// Bundle npm packages into the server output. `false` ships every
    /// dependency in `server/node_modules` instead.
    #[serde(default = "default_true")]
    pub bundle: bool,
    /// Packages to leave out of the bundle and ship in `server/node_modules`
    /// (native modules, packages that read their own files at run time).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external: Vec<String>,
}

/// One service: an HTTP server the host runs beside the app. Emitted by the
/// SDK's `service({...})` helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestService {
    /// Lowercase name, unique in the app.
    pub name: String,
    /// The service's source directory, relative to the app root.
    pub dir: String,
    /// Shell command that installs the service. Runs in the source
    /// directory on every deploy that changes the service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<String>,
    /// Shell command that starts the HTTP server. It must listen on `port`.
    pub start: String,
    /// The port the server listens on.
    #[serde(default = "default_service_port")]
    pub port: u16,
    /// Path that returns 2xx when the server is ready. Called without
    /// credentials.
    #[serde(default = "default_service_health_path")]
    pub health_path: String,
    /// App environment variable that receives the service's URL. Unset
    /// for a service with `per`: the app reaches an instance through
    /// `ctx.services.instance(name, key)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_env: Option<String>,
    /// Environment variable, set on the app and on the service, that holds
    /// a token the host generates. The service checks it on each request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
    /// Project secrets the service may read, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    /// Plain environment values for the service.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub vars: std::collections::BTreeMap<String, String>,
    /// Hosts the service may connect to (`api.example.com`,
    /// `*.example.com`). The app's own host is always allowed. Unset: any
    /// host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_hosts: Option<Vec<String>>,
    /// Memory limit in MiB. Unset: the host's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<u32>,
    /// Keep the machine running with no requests. Off: it sleeps when idle
    /// and the next request wakes it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_awake: bool,
    /// An entity name. Set: the host runs one instance of the service per
    /// row, made the first time the app asks for the row's instance, and
    /// deleted when the row is deleted. Unset: one shared machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per: Option<String>,
    /// The most instances that may exist at once. Required with `per`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_instances: Option<u32>,
    /// Delete an instance that was not used for this many days.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_after_idle_days: Option<u32>,
}

/// The most instances `max_instances` may allow.
pub const MAX_SERVICE_INSTANCES: u32 = 10_000;

/// Whether `key` may name an instance of a service: 1 to 64 of
/// `[A-Za-z0-9_-]`. The key becomes part of a machine's name and of a
/// directory in `pylon dev`, so nothing else is accepted.
pub fn is_service_instance_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// How long after a write to a row of a `per` entity the host checks
/// whether the row is gone, in seconds.
pub const SERVICE_ROW_CHECK_SECS: u64 = 5;

impl AppManifest {
    /// The services with one instance per row of `entity`.
    pub fn services_per(&self, entity: &str) -> impl Iterator<Item = &ManifestService> {
        let entity = entity.to_string();
        self.services
            .iter()
            .filter(move |s| s.per.as_deref() == Some(entity.as_str()))
    }

    /// When the outbox row of a write to `entity` at `now_secs` is due, or
    /// `None` when writes to the entity note nothing: the end of the
    /// `afterEdit` window, or a short wait for an entity that a service
    /// with `per` names (the host deletes the instance of a deleted row).
    pub fn outbox_due_at(&self, entity: &str, now_secs: u64) -> Option<u64> {
        let hook = self
            .entities
            .iter()
            .find(|e| e.name == entity)
            .and_then(|e| e.after_edit.as_ref());
        if let Some(hook) = hook {
            return Some(hook.due_at(now_secs));
        }
        self.services_per(entity)
            .next()
            .map(|_| (now_secs / SERVICE_ROW_CHECK_SECS + 1) * SERVICE_ROW_CHECK_SECS)
    }

    /// Why the services with `per` cannot run, or `Ok`. The SDK checks the
    /// same rules when it builds the manifest; this covers a manifest that
    /// was written by hand.
    pub fn validate_per_services(&self) -> Result<(), String> {
        for s in &self.services {
            let Some(entity) = s.per.as_deref() else {
                if s.max_instances.is_some() || s.delete_after_idle_days.is_some() {
                    return Err(format!(
                        "service \"{}\": maxInstances and deleteAfterIdleDays need per",
                        s.name
                    ));
                }
                if s.url_env.is_none() {
                    return Err(format!("service \"{}\": urlEnv is required", s.name));
                }
                continue;
            };
            if !self.entities.iter().any(|e| e.name == entity) {
                return Err(format!(
                    "service \"{}\": per names \"{entity}\", which is not an entity of this app",
                    s.name
                ));
            }
            if s.url_env.is_some() || s.token_env.is_some() || s.keep_awake {
                return Err(format!(
                    "service \"{}\": a service with per cannot have urlEnv, tokenEnv or keepAwake",
                    s.name
                ));
            }
            match s.max_instances {
                Some(n) if (1..=MAX_SERVICE_INSTANCES).contains(&n) => {}
                _ => {
                    return Err(format!(
                        "service \"{}\": a service with per needs maxInstances, from 1 to {MAX_SERVICE_INSTANCES}",
                        s.name
                    ))
                }
            }
            if s.delete_after_idle_days == Some(0) {
                return Err(format!(
                    "service \"{}\": deleteAfterIdleDays must be 1 or more",
                    s.name
                ));
            }
        }
        Ok(())
    }
}

fn default_service_port() -> u16 {
    8080
}

fn default_service_health_path() -> String {
    "/".to_string()
}

/// One environment variable the app cannot run correctly without.
/// Emitted by the SDK's `requireEnv(...)` helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestRequiredEnv {
    pub name: String,
    /// What breaks without it. Printed when the deploy is refused, so it
    /// should name the consequence rather than the category.
    #[serde(default)]
    pub description: String,
}

/// One recurring job: run `function` on the `schedule` (a 5-field cron
/// expression). Emitted by the SDK's `cron(...)` helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestCron {
    /// 5-field cron expression, e.g. `"0 * * * *"`.
    pub schedule: String,
    /// Name of the function (query/mutation/action) to run.
    pub function: String,
    /// Optional human description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// One self-hosted web font. Emitted by the SDK's `font({...})` helper.
/// The build fetches the family, self-hosts the woff2 same-origin, and
/// generates the `@font-face` + size-adjusted fallback faces from the file's
/// real sfnt metrics so the swap-in produces no layout shift.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFont {
    /// Google Fonts family name, e.g. "Geist" or "Inter".
    pub family: String,
    /// CSS custom property the app applies the font through, e.g.
    /// "--font-sans". Resolves to the family + the adjusted fallback +
    /// the `fallback` stack.
    pub variable: String,
    /// Weights to load — specific (`["400","700"]`) or a CSS2 range
    /// (`["300..700"]`).
    #[serde(default)]
    pub weights: Vec<String>,
    /// Styles to load (`"normal"` / `"italic"`).
    #[serde(default)]
    pub styles: Vec<String>,
    /// Unicode subsets, e.g. `["latin"]`.
    #[serde(default)]
    pub subsets: Vec<String>,
    /// CSS `font-display`. Defaults to `"swap"`.
    #[serde(default)]
    pub display: Option<String>,
    /// Emit `<link rel="preload">` for the font files. Defaults to `true`.
    #[serde(default = "default_true")]
    pub preload: bool,
    /// Fallback stack appended after the family + adjusted fallback face.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback: Vec<String>,
    /// Generate a size-adjusted fallback `@font-face` for zero layout shift.
    /// Defaults to `true`.
    #[serde(default = "default_true")]
    pub adjust_font_fallback: bool,
}

fn default_true() -> bool {
    true
}

/// One external integration (OAuth or API key). Emitted by the SDK's
/// `defineConnection({...})` factory in app.ts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ManifestConnection {
    /// App-facing key — `ctx.connections.get("google")` matches on
    /// this. Different connections can target the same provider
    /// with different scopes (e.g. "google-calendar" vs "google-drive").
    pub name: String,
    /// Provider identifier the runtime's OAuth client understands —
    /// matches `pylon-auth`'s built-in provider list (`google`,
    /// `github`, `slack`, `microsoft`, `notion`, etc.) or an
    /// `oidc:` prefix for generic OIDC discovery.
    pub provider: String,
    /// Whitespace-separated scopes. Empty = the provider's default.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scopes: String,
    /// `"user"` (default): each signed-in user links their own account.
    /// `"app"`: one account for the whole app, read by any server
    /// function, changed only by an admin.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    /// `"oauth"` (default) or `"api_key"`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    /// API-key connections: the credential field names. Empty = the
    /// provider's own list, else `["apiKey"]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
}

/// Pylon's auth configuration block — emitted by the SDK's
/// `auth({...})` factory in app.ts. All fields optional; missing
/// values fall back to framework defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ManifestAuthConfig {
    #[serde(default)]
    pub user: ManifestAuthUserConfig,
    #[serde(default)]
    pub session: ManifestAuthSessionConfig,
    /// Org / membership / invite entity configuration. Apps that want
    /// org features declare the three entities in their schema and
    /// (optionally) override the entity names here. Default names are
    /// `Org`, `OrgMember`, `OrgInvite` — apps following the convention
    /// get zero-config.
    #[serde(default)]
    pub org: ManifestAuthOrgConfig,
    /// Additional application-defined organization role slugs. Built-in
    /// roles (`owner`, `admin`, `member`) are always available and custom
    /// roles grant no framework permissions implicitly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub org_roles: Vec<String>,
    /// Per-app trusted origins for OAuth `?callback=` validation.
    /// Merged with anything in `PYLON_TRUSTED_ORIGINS` env.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_origins: Vec<String>,
    /// Name of an app function the runtime calls before it deletes a
    /// user through `DELETE /api/auth/account`. Pylon deletes the User
    /// row plus its own auth-side rows (sessions, API keys, linked
    /// accounts, trusted devices); it does not know which app tables
    /// belong to the user. The function runs as the user with
    /// `{ userId }` and must remove that data. A failure aborts the
    /// deletion, so the account is never gone while its data stays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_delete_account: Option<String>,
    /// Who may create an account. Omitted: anyone. See
    /// [`ManifestSignupConfig`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signup: Option<ManifestSignupConfig>,
}

/// A limit on who may create an account, for apps that only a team uses.
///
/// When set, a new account is created only for an email that:
///
/// - matches an entry in `allow` (`ada@example.com`, or `@example.com`
///   for every address at that domain),
/// - has a row in `invite_entity` with that `email`, or
/// - has a pending org invite (when the app declares orgs).
///
/// The sign-up method must also prove that the person owns the email: an
/// email code or link, an OAuth or SSO provider that marks the email
/// verified, or an email code sent with a password sign-up. Phone and
/// wallet sign-ups carry no email, so they cannot create accounts. Guest
/// sessions are refused, because a guest has an `auth.userId` that a
/// policy such as `auth.userId != null` accepts.
///
/// Accounts that already exist sign in as before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ManifestSignupConfig {
    /// Emails and `@domain` entries that may create an account.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// Entity whose rows invite an email to create an account. It must
    /// declare a `string` field named `email`; a row with the person's
    /// email in lowercase lets them sign up. The app's own policies
    /// decide who may write it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_entity: Option<String>,
}

impl ManifestSignupConfig {
    /// True when `email` matches an `allow` entry. Letter case is ignored.
    pub fn allows_email(&self, email: &str) -> bool {
        let email = email.trim().to_ascii_lowercase();
        let Some(at) = email.rfind('@') else {
            return false;
        };
        let domain = &email[at..];
        self.allow.iter().any(|entry| {
            let entry = entry.trim().to_ascii_lowercase();
            if entry.starts_with('@') {
                entry == domain
            } else {
                entry == email
            }
        })
    }
}

/// Check `auth.signup`: each `allow` entry is an email or an `@domain`,
/// and `invite_entity` names a declared entity with a `string` field
/// `email`. `Ok(())` when sign-up is open.
pub fn validate_signup(manifest: &AppManifest) -> Result<(), String> {
    let Some(signup) = manifest.auth.signup.as_ref() else {
        return Ok(());
    };
    for entry in &signup.allow {
        let valid = match entry.strip_prefix('@') {
            Some(domain) => is_email_domain(domain),
            None => match entry.split_once('@') {
                Some((local, domain)) => !local.is_empty() && is_email_domain(domain),
                None => false,
            },
        };
        if !valid || entry.chars().any(char::is_whitespace) {
            return Err(format!(
                "auth.signup.allow entry \"{entry}\" is not an email or an @domain, for example \"ada@example.com\" or \"@example.com\""
            ));
        }
    }
    if let Some(name) = signup.invite_entity.as_deref() {
        // Creating an account deletes its rows in this entity, so it must
        // not be an entity that auth itself keeps.
        let auth = &manifest.auth;
        let taken = [
            (auth.user.entity.as_str(), "auth.user.entity"),
            (auth.org.entity.as_str(), "auth.org.entity"),
            (auth.org.member_entity.as_str(), "auth.org.member_entity"),
            (auth.org.invite_entity.as_str(), "auth.org.invite_entity"),
        ];
        // SQLite table names ignore case: `user` is the `User` table.
        if let Some((_, setting)) = taken
            .iter()
            .find(|(entity, _)| entity.eq_ignore_ascii_case(name))
        {
            return Err(format!(
                "auth.signup.invites names entity \"{name}\", which is also {setting}; sign-up deletes its invite rows, so use a separate entity such as \"Invite\""
            ));
        }
        let hint = format!("declare `email: field.string()` on the `{name}` entity");
        let Some(entity) = manifest.entities.iter().find(|e| e.name == name) else {
            return Err(format!(
                "auth.signup.invites names entity \"{name}\", which is not declared; {hint}"
            ));
        };
        match entity.fields.iter().find(|f| f.name == "email") {
            // Sign-up finds an invite with an equality filter on `email`,
            // which cannot match a value stored encrypted.
            Some(field) if field.encrypted => {
                return Err(format!(
                    "auth.signup.invites entity \"{name}\" stores `email` encrypted, so sign-up cannot find an invite by email; remove `.encrypted()` from that field"
                ));
            }
            Some(field) if field.field_type == "string" => {}
            Some(field) => {
                return Err(format!(
                "auth.signup.invites entity \"{name}\" has an `email` field of type `{}`; {hint}",
                field.field_type
            ))
            }
            None => {
                return Err(format!(
                    "auth.signup.invites entity \"{name}\" has no `email` field; {hint}"
                ))
            }
        }
    }
    Ok(())
}

/// A domain with at least one dot and no `@`, such as `example.com`.
fn is_email_domain(domain: &str) -> bool {
    !domain.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

/// Validate application-defined organization role slugs. Kept in the kernel
/// so every manifest producer/runtime applies the same security boundary.
pub fn validate_org_roles(roles: &[String]) -> Result<(), String> {
    let builtins = ["owner", "admin", "member"];
    let mut seen = std::collections::HashSet::new();
    for role in roles {
        let mut chars = role.chars();
        let valid = matches!(chars.next(), Some('a'..='z'))
            && role.len() <= 64
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        if !valid {
            return Err(format!(
                "invalid organization role \"{role}\": expected [a-z][a-z0-9_-]{{0,63}}"
            ));
        }
        if builtins.contains(&role.as_str()) {
            return Err(format!(
                "organization role \"{role}\" is built in and must not be redeclared"
            ));
        }
        if !seen.insert(role) {
            return Err(format!("duplicate organization role \"{role}\""));
        }
    }
    Ok(())
}

/// Org / OrgMember / OrgInvite entity configuration.
///
/// Pylon's `/api/auth/orgs/*` surface reads + writes through the
/// manifest's entity layer — apps declare these three entities in their
/// schema and add whatever extra fields they need (logo, industry,
/// billing email, etc.) without touching the framework.
///
/// Required fields per entity (the framework reads/writes these by name):
///
/// **Org** — `id`, `name`, `createdBy`, `createdAt`
/// **OrgMember** — `id`, `orgId`, `userId`, `role`, `joinedAt`
/// **OrgInvite** — `id`, `orgId`, `email`, `role`, `invitedBy`,
///                `tokenHash`, `tokenPrefix`, `createdAt`, `expiresAt`,
///                `acceptedAt` (optional)
///
/// Apps free to add any other field. Reads return the full row;
/// writes only set framework-managed fields and leave the rest alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestAuthOrgConfig {
    /// Manifest entity name for the Org table. Default `"Org"`.
    #[serde(default = "default_org_entity")]
    pub entity: String,
    /// Manifest entity name for the OrgMember (membership) table.
    /// Default `"OrgMember"`.
    #[serde(default = "default_member_entity")]
    pub member_entity: String,
    /// Manifest entity name for the OrgInvite table. Default
    /// `"OrgInvite"`.
    #[serde(default = "default_invite_entity")]
    pub invite_entity: String,
    /// When `true`, /api/auth/orgs/* endpoints return 501
    /// ORG_NOT_CONFIGURED. Apps that don't want the framework's org
    /// surface (e.g. they implement their own in TS) opt out here.
    #[serde(default)]
    pub disabled: bool,
    /// Mirror org memberships from an upstream Pylon IdP. When set,
    /// every login through `federation.provider` reads the `orgs`
    /// claim and reconciles local Org rows + memberships against it.
    /// Signed-in users are reconciled again at most every 5 minutes
    /// (from `GET /api/auth/me`) and on `POST /api/auth/orgs/refresh`.
    /// See [`ManifestAuthOrgFederation`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub federation: Option<ManifestAuthOrgFederation>,
}

impl Default for ManifestAuthOrgConfig {
    fn default() -> Self {
        Self {
            entity: default_org_entity(),
            member_entity: default_member_entity(),
            invite_entity: default_invite_entity(),
            disabled: false,
            federation: None,
        }
    }
}

/// Federated org mirroring — the relying-app half of Pylon-to-Pylon
/// tenant federation.
///
/// The IdP (a Pylon app in OIDC provider mode) puts the user's org
/// memberships in the `orgs` claim as `[{ id, name, slug?, role }]`.
/// The relying app keeps one local Org row per upstream org, keyed by
/// `external_id_field`, and reconciles the user's memberships on every
/// login: orgs in the claim are created/joined, orgs that dropped out
/// of the claim lose the membership (never the Org row).
///
/// The org entity MUST declare `external_id_field` as an optional
/// unique string; the runtime refuses to boot otherwise
/// (`ORG_FEDERATION_FIELD_MISSING`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestAuthOrgFederation {
    /// OAuth provider id whose `orgs` claim is trusted — the
    /// `PYLON_OAUTH_<NAME>_*` name, lowercased (e.g. `"stack0"`).
    /// Claims from any other provider are stored on the Account row
    /// but never mirrored.
    pub provider: String,
    /// Field on the org entity that holds the upstream org id.
    /// Default `"externalId"`.
    #[serde(default = "default_external_id_field")]
    pub external_id_field: String,
    /// Drop mirrored memberships that are absent from the claim.
    /// Default `true`. Org rows are never deleted.
    #[serde(default = "default_true")]
    pub remove_missing: bool,
    /// Claim role → local role. Roles not in the map pass through
    /// unchanged; a resulting role the app doesn't declare falls
    /// back to `member`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub role_map: std::collections::BTreeMap<String, String>,
    /// Make `POST /api/auth/orgs` answer 403 `ORG_FEDERATED` so orgs
    /// are only ever created upstream. Default `true`.
    #[serde(default = "default_true")]
    pub disable_local_create: bool,
    /// Field on the org entity that receives the upstream org's `slug`
    /// from the claim. Unset: slugs are not mirrored. When set, every
    /// login writes the claim's slug (and the claim's name) onto the
    /// mirror, so a rename upstream reaches the app on the next sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug_field: Option<String>,
}

fn default_external_id_field() -> String {
    "externalId".into()
}

/// Check that an org-federation config has the entity shape it needs:
/// the org entity declares `external_id_field` (and `slug_field`, when
/// set) as an optional unique string. Kept in the kernel so every manifest consumer reports the
/// same error. `Ok(())` when federation is not configured.
pub fn validate_org_federation(manifest: &AppManifest) -> Result<(), String> {
    let org = &manifest.auth.org;
    let Some(fed) = org.federation.as_ref() else {
        return Ok(());
    };
    if fed.provider.trim().is_empty() {
        return Err(
            "auth.org.federation.provider must name the OAuth provider whose orgs claim is trusted"
                .into(),
        );
    }
    check_optional_unique_string(
        manifest,
        &org.entity,
        &fed.external_id_field,
        "locally created orgs have no upstream id",
        "one local org per upstream org",
    )?;
    if let Some(slug_field) = fed.slug_field.as_deref() {
        check_optional_unique_string(
            manifest,
            &org.entity,
            slug_field,
            "locally created orgs have no upstream slug",
            "a slug names one org",
        )?;
    }
    Ok(())
}

/// `auth.org.federation` needs `field_name` on `entity_name` declared as an
/// optional unique string. `why_optional` / `why_unique` finish the error.
fn check_optional_unique_string(
    manifest: &AppManifest,
    entity_name: &str,
    field_name: &str,
    why_optional: &str,
    why_unique: &str,
) -> Result<(), String> {
    let hint = format!(
        "declare it as `{field_name}: field.string().optional().unique()` on the `{entity_name}` entity"
    );
    let Some(entity) = manifest.entities.iter().find(|e| e.name == entity_name) else {
        return Err(format!(
            "auth.org.federation needs entity \"{entity_name}\" with field \"{field_name}\": the entity is not declared; {hint}"
        ));
    };
    let Some(field) = entity.fields.iter().find(|f| f.name == field_name) else {
        return Err(format!(
            "auth.org.federation needs field \"{field_name}\" on entity \"{entity_name}\": the field is not declared; {hint}"
        ));
    };
    let mut problems = Vec::new();
    if field.field_type != "string" {
        problems.push(format!("type is `{}`, not `string`", field.field_type));
    }
    if !field.optional {
        problems.push(format!("it is required, not optional ({why_optional})"));
    }
    if !field.unique {
        problems.push(format!("it is not unique ({why_unique})"));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "auth.org.federation needs field \"{field_name}\" on entity \"{entity_name}\" to be an optional unique string: {}; {hint}",
            problems.join(", ")
        ))
    }
}

fn default_org_entity() -> String {
    "Org".into()
}
fn default_member_entity() -> String {
    "OrgMember".into()
}
fn default_invite_entity() -> String {
    "OrgInvite".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestAuthUserConfig {
    /// Manifest entity name pylon treats as the User table.
    /// Default `"User"` — the convention every existing pylon app
    /// already follows.
    #[serde(default = "default_user_entity")]
    pub entity: String,
    /// Optional allowlist of fields exposed via `/api/auth/session`.
    /// When set, ONLY these fields appear in the response (`id` is
    /// always included). Useful for apps that want strict schemas.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expose: Vec<String>,
    /// Additional fields to strip from the User row before responding.
    /// Combined with the framework defaults (`passwordHash` plus
    /// anything starting with `_`). Use this for app-specific
    /// secrets stored on the User row.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hide: Vec<String>,
    /// Field name on the User row that, when truthy, marks the
    /// session as `auth.is_admin = true`. Default unset (only the
    /// PYLON_ADMIN_TOKEN env-bearer path grants admin). When set,
    /// resolving a session cookie loads the user, reads this field,
    /// and lifts is_admin if it's `true`/`1`/non-empty.
    ///
    /// Apps that want per-user admin (Studio access for specific
    /// User rows instead of a shared bootstrap token) set this to
    /// `"isAdmin"` (or whichever bool field they store on User).
    /// Pylon-cloud uses this so platform admins sign in with their
    /// regular account and Studio respects the role.
    ///
    /// Bootstrap pattern: PYLON_ADMIN_TOKEN keeps working for CI /
    /// fresh deploys with no User rows yet. The two paths are
    /// additive — admin token OR matching admin field both grant
    /// `is_admin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_field: Option<String>,
}

impl Default for ManifestAuthUserConfig {
    fn default() -> Self {
        Self {
            entity: default_user_entity(),
            expose: Vec::new(),
            hide: Vec::new(),
            admin_field: None,
        }
    }
}

fn default_user_entity() -> String {
    "User".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestAuthSessionConfig {
    /// Lifetime of new sessions in seconds. Default 30 days.
    #[serde(default = "default_session_lifetime")]
    pub expires_in: u64,
    /// Cookie cache config — bakes the listed claims into the cookie
    /// itself so `/api/auth/me`-style probes can resolve identity
    /// without a session-store lookup. Mirrors better-auth's
    /// `session.cookieCache`.
    #[serde(default)]
    pub cookie_cache: ManifestAuthCookieCacheConfig,
}

impl Default for ManifestAuthSessionConfig {
    fn default() -> Self {
        Self {
            expires_in: default_session_lifetime(),
            cookie_cache: ManifestAuthCookieCacheConfig::default(),
        }
    }
}

fn default_session_lifetime() -> u64 {
    30 * 24 * 60 * 60
}

/// Cookie-cache settings. When `enabled`, the session cookie carries
/// a signed JWT-style envelope including the claims listed in
/// `claims` (defaults to `is_admin` + `tenant_id`). Cookie reads
/// resolve identity without touching the session store, at the cost
/// of staleness up to `max_age` seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestAuthCookieCacheConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Max age of the cached claims in seconds. After this, the
    /// cookie envelope is treated as expired and the session store
    /// is consulted again. Default 5 minutes — same as better-auth.
    #[serde(default = "default_cookie_cache_max_age")]
    pub max_age: u64,
    /// Auth-context fields baked into the cookie envelope. Always
    /// includes `user_id`; the operator opts in to anything else.
    #[serde(default = "default_cookie_cache_claims")]
    pub claims: Vec<String>,
}

impl Default for ManifestAuthCookieCacheConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_age: default_cookie_cache_max_age(),
            claims: default_cookie_cache_claims(),
        }
    }
}

fn default_cookie_cache_max_age() -> u64 {
    5 * 60
}

// ---------------------------------------------------------------------------
// LLM configuration
// ---------------------------------------------------------------------------

/// App-level LLM provider config. Emitted by the SDK's `llm({...})`
/// factory in app.ts. All fields optional; environment variables
/// (`PYLON_LLM_PROVIDER`, `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`,
/// `PYLON_LLM_MODEL`) take precedence so operators can override per
/// deploy without redeploying the app bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ManifestLlmConfig {
    /// Provider name. `None` = no manifest preference; the runtime
    /// falls back to env detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<LlmProviderName>,
    /// Default model name (e.g. `claude-sonnet-4-5`, `gpt-4o`). When
    /// set + the caller doesn't supply an explicit `model`, requests
    /// use this. Overridden by `PYLON_LLM_MODEL` env.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// Optional allowlist of models callers may request via the
    /// `model` field. Same gate as `PYLON_AI_MODELS_ALLOWED` env;
    /// the manifest list is merged with whatever env carries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_models: Vec<String>,
    /// Named providers declared with `llm({ providers })`. A request
    /// whose model one of them lists goes to that provider; any other
    /// model goes to the provider configured from env.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<ManifestLlmProvider>,
}

impl ManifestLlmConfig {
    pub fn is_default(&self) -> bool {
        self.provider.is_none()
            && self.default_model.is_none()
            && self.allowed_models.is_empty()
            && self.providers.is_empty()
    }
}

/// One named LLM provider. The manifest holds where requests go and
/// which env var holds the key; the key itself stays in env.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestLlmProvider {
    /// Name used in logs and errors, e.g. `gemini`.
    pub name: String,
    /// Wire protocol the endpoint speaks.
    pub protocol: LlmProviderName,
    /// URL prefix including the API version, e.g.
    /// `https://generativelanguage.googleapis.com/v1beta/openai`. The
    /// runtime appends `/chat/completions` (openai) or `/messages`
    /// (anthropic).
    pub base_url: String,
    /// Name of the env var that holds the API key.
    pub api_key_env: String,
    /// Models this provider serves. Exact names.
    pub models: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LlmProviderName {
    Anthropic,
    Openai,
}

fn default_cookie_cache_claims() -> Vec<String> {
    vec!["is_admin".into(), "tenant_id".into()]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntity {
    pub name: String,
    pub fields: Vec<ManifestField>,
    pub indexes: Vec<ManifestIndex>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<ManifestRelation>,
    /// Opt-in faceted search config. `None` = entity isn't searchable;
    /// `Some(cfg)` makes the runtime create FTS5 + facet-bitmap shadow
    /// tables on schema push and maintain them on every write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<ManifestSearchConfig>,
    /// Local-first / CRDT mode. Default `true` — every entity is backed
    /// by a Loro doc, mutations merge as CRDTs, multi-device offline
    /// edits converge cleanly. Set `false` to opt out per entity (audit
    /// logs, append-only archives, anything that doesn't need offline
    /// merge and where you want to skip the per-write Loro overhead).
    /// The SQLite-projected row shape is identical either way; queries
    /// and indexes don't change between modes.
    #[serde(default = "default_crdt_enabled")]
    pub crdt: bool,
    /// Client replication. Default `true` — the entity is bulk-snapshotted +
    /// delta-streamed into every client's local replica. Set `false` for large,
    /// server-queried catalogs (a 10k-row product table) that the client reaches
    /// via search + by-id fetch instead of holding the whole table locally:
    /// `sync: false` excludes the entity from the snapshot, the change-log
    /// delta, and the live WS/SSE fan-out, so it never floods the replica.
    /// Direct reads (`/api/entities/X`, `/api/search/X`) and policies are
    /// unchanged. Writes go through mutations or `/api/entities/X`; a
    /// client replica write (`/api/sync/push`) is refused with
    /// `ENTITY_NOT_SYNCED`, since it would never be echoed back.
    #[serde(default = "default_sync_enabled")]
    pub sync: bool,
    /// Replication SCOPE — a policy-DSL predicate that bounds WHICH rows of a
    /// synced entity reach a given client's replica.
    ///
    /// `sync` is all-or-nothing: a client replicates every row it is allowed
    /// to read. That is fine for a working set and wrong for a table that
    /// grows without bound, where the only escape hatch was `sync: false` —
    /// giving up live queries entirely. A scope keeps the entity live while
    /// bounding the volume: `data.orgId == auth.tenantId`, or a retention
    /// window like `data.createdAt >= now - 2592000000`.
    ///
    /// Evaluated per row, per caller, in the SAME expression language as
    /// policies (including `exists(...)`), and applied ON TOP of the read
    /// policy — never instead of it. A scope is a bandwidth decision, not an
    /// access-control one; narrowing it can never widen what a caller sees.
    ///
    /// Applies to REPLICATION only — the snapshot, the cursor bootstrap, and
    /// the change-log delta. Direct reads (`/api/entities/X`, `/api/search/X`)
    /// are unchanged, matching `sync: false`'s contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_scope: Option<String>,
    /// Hard ceiling on rows replicated per entity, per client. Belt to
    /// `sync_scope`'s braces: a predicate that turns out not to bound growth
    /// (or one an app forgot to narrow) still can't flood a replica.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_limit: Option<usize>,
    /// Record every insert, update, and delete of this entity in the audit
    /// log (who, when, which row, which fields changed — not the values).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub audit: bool,
    /// Delete rows once they are older than a retention period (see
    /// [`ManifestRetention`]). A system job enforces it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<ManifestRetention>,
    /// An internal function to run after edits to a row land (see
    /// [`ManifestAfterEdit`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_edit: Option<ManifestAfterEdit>,
}

/// `afterEdit` on an entity: any committed write to a row schedules
/// `function` with `{ id }` at the end of the row's current `delay_secs`
/// window, once for every write in that window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestAfterEdit {
    pub function: String,
    #[serde(default = "default_after_edit_delay")]
    pub delay_secs: u64,
}

fn default_after_edit_delay() -> u64 {
    5
}

/// The outbox of `afterEdit` runs: one row per (entity, row, window end),
/// written in the transaction of every write to an entity with a hook. A
/// dispatcher turns due rows into jobs. Same name on SQLite and Postgres.
pub const AFTER_EDIT_TABLE: &str = "_pylon_after_edit";

impl ManifestAfterEdit {
    /// The end of the window a write at `now_secs` falls in, as epoch
    /// seconds: when its run is due. Writes in one window share it.
    pub fn due_at(&self, now_secs: u64) -> u64 {
        let window = self.delay_secs.max(1);
        (now_secs / window + 1) * window
    }
}

/// Retention rule for an entity.
///
/// - With `after` (a duration such as "365d"), a row is deleted once
///   `field` is older than that.
/// - Without `after`, `field` is itself the expiry time: the row is
///   deleted once `field` is in the past. Apps with a retention period per
///   tenant set it on each row at insert.
///
/// `field` is a `datetime` field, or an `int`/`float` field holding unix
/// milliseconds. Rows whose `hold` field (a `bool`) is true are kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestRetention {
    pub field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<String>,
}

fn default_crdt_enabled() -> bool {
    true
}

fn default_sync_enabled() -> bool {
    true
}

impl Default for ManifestEntity {
    fn default() -> Self {
        Self {
            name: String::new(),
            fields: Vec::new(),
            indexes: Vec::new(),
            relations: Vec::new(),
            search: None,
            crdt: true,
            sync: true,
            sync_scope: None,
            sync_limit: None,
            audit: false,
            retention: None,
            after_edit: None,
        }
    }
}

/// Per-entity search declaration. Lives on the manifest so both the
/// storage layer (schema push) and the runtime (write-time maintenance
/// + query endpoints) read the same shape.
///
/// Kept in `pylon-kernel` intentionally — other crates depend on kernel
/// but not on each other, so this is the only place every layer can
/// agree on the config surface.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestSearchConfig {
    #[serde(default)]
    pub text: Vec<String>,
    #[serde(default)]
    pub facets: Vec<String>,
    #[serde(default)]
    pub sortable: Vec<String>,
    /// Tokenizer language for the FTS index (Postgres `to_tsvector` /
    /// `plainto_tsquery` config). Only the names Postgres ships in
    /// `pg_ts_config` are valid: `english`, `spanish`, `german`,
    /// `french`, `simple`, etc. SQLite ignores the field — its FTS5
    /// virtual table uses `unicode61 remove_diacritics 2` regardless,
    /// which is language-agnostic. Defaults to `english` so existing
    /// manifests don't change behavior.
    #[serde(default)]
    pub language: Option<String>,
}

impl ManifestSearchConfig {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.facets.is_empty() && self.sortable.is_empty()
    }

    /// Resolve the tsvector language config — caller's `language` if
    /// set, otherwise `english`. Only used by the Postgres backend;
    /// SQLite ignores it.
    pub fn language_or_default(&self) -> &str {
        self.language.as_deref().unwrap_or("english")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestRelation {
    pub name: String,
    pub target: String,
    pub field: String,
    #[serde(default)]
    pub many: bool,
}

/// Name of the implicit index on a relation's join column. Prefixed with
/// the table because SQLite index names are database-wide.
pub fn relation_index_name(table: &str, field: &str) -> String {
    format!("{table}_rel_{field}")
}

impl AppManifest {
    /// Add a single-column index on every relation join column.
    ///
    /// A one-relation reads `field` on the entity and looks the target up
    /// by id. A many-relation filters the TARGET by `field` (the join key
    /// the parent also carries). Both sides are how `include` fans out, so
    /// each batched child query scanned the table before this. Skips a
    /// column that is `unique` (already indexed) or already covered by a
    /// declared single-column index. Idempotent.
    pub fn ensure_relation_indexes(&mut self) {
        let mut wanted: Vec<(String, String)> = Vec::new();
        for entity in &self.entities {
            for rel in &entity.relations {
                let table = if rel.many {
                    rel.target.clone()
                } else {
                    entity.name.clone()
                };
                let pair = (table, rel.field.clone());
                if !wanted.contains(&pair) {
                    wanted.push(pair);
                }
            }
        }
        for (table, field) in wanted {
            let Some(entity) = self.entities.iter_mut().find(|e| e.name == table) else {
                continue;
            };
            let Some(column) = entity.fields.iter().find(|f| f.name == field) else {
                continue;
            };
            if column.unique {
                continue;
            }
            if entity
                .indexes
                .iter()
                .any(|i| i.fields.len() == 1 && i.fields[0] == field)
            {
                continue;
            }
            entity.indexes.push(ManifestIndex {
                name: relation_index_name(&table, &field),
                fields: vec![field],
                unique: false,
                where_clause: None,
            });
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestField {
    pub name: String,
    #[serde(rename = "type")]
    pub field_type: String,
    pub optional: bool,
    pub unique: bool,
    /// CRDT container override for this field. `None` = pick a sensible
    /// default for the field type (most things are LWW; `richtext`
    /// defaults to LoroText). Typed enum so typos in the manifest
    /// fail at deserialize time instead of at first write.
    ///
    /// Ignored when the entity has `crdt: false` (the LWW-only escape
    /// hatch on the entity itself).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crdt: Option<CrdtAnnotation>,
    /// `true` when the TS def used `field.X().serverOnly()`. The
    /// framework strips this field from every public HTTP response —
    /// entity list, entity get, session projection, sync push. Still
    /// readable from inside server functions via `ctx.db.*` so
    /// app code can use it (Stripe customer id, internal cache
    /// columns) without leaking.
    ///
    /// Defaults to `false` for backwards compatibility — apps that
    /// haven't annotated anything keep their pre-modifier shape.
    #[serde(default, rename = "serverOnly", skip_serializing_if = "is_false_ref")]
    pub server_only: bool,
    /// `true` when the TS def used `field.X().readonly()`. The
    /// framework rejects any HTTP update payload that mentions this
    /// field with a `READONLY_FIELD` error, before policy
    /// evaluation. Admin contexts bypass. Server-side writes via
    /// `ctx.db.update` are always allowed — readonly is an HTTP
    /// boundary check, not a hard write-lock.
    #[serde(default, rename = "readonly", skip_serializing_if = "is_false_ref")]
    pub readonly: bool,
    /// Default value to inject on insert when the row omits this field.
    /// - `"now"`     → runtime stamps the current UTC time
    /// - any literal → runtime stamps that exact value
    /// Maps to `field.X().defaultNow()` / `.default(value)` on the
    /// TS side. None = no default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<serde_json::Value>,
    /// Allowed values when this field was declared as
    /// `field.enum([...])`. Empty / None means "no enum constraint" —
    /// the field is a plain string. Recorded so codegen + runtime
    /// can narrow the value type and (eventually) reject out-of-set
    /// inserts at the insert path.
    #[serde(
        default,
        rename = "enumValues",
        skip_serializing_if = "Option::is_none"
    )]
    pub enum_values: Option<Vec<String>>,
    /// `true` when the TS def used `field.X().encrypted()`. The
    /// framework AEAD-encrypts the value before SQLite/Postgres
    /// persistence and decrypts on read. The plaintext only exists
    /// in memory inside the Pylon process; a hot-copy of the DB file
    /// or a compromised SQL dump exposes only ciphertext.
    ///
    /// Backed by `PYLON_ENCRYPTION_KEY` (32-byte URL-safe base64 key).
    /// AEAD = ChaCha20-Poly1305. Per-cell random nonce stored alongside
    /// the ciphertext. Wire format: `enc:v2:<key-id>:<base64(nonce)>:<base64(ct)>`.
    ///
    /// Only valid for `string`/`text`/`json` field types. Booleans, ints,
    /// timestamps stay queryable + indexable. Indexed encrypted fields
    /// only support exact match via deterministic encryption (future
    /// work); for now, encrypted fields with `unique: true` are
    /// rejected at manifest validation.
    #[serde(default, rename = "encrypted", skip_serializing_if = "is_false_ref")]
    pub encrypted: bool,
    /// `true` when the TS def used `field.X().syncOmit()`. The field is
    /// stripped from every REPLICATION surface — snapshot pull, delta
    /// pull, WS change fanout, `?sync=1` cursor fetches — but stays on
    /// direct reads (entity get/list, plain cursor, queries, SSR
    /// serverData) and inside server functions.
    ///
    /// This is the "heavy but not secret" modifier: a large JSON/blob
    /// column (render plans, slide decks, generated markdown) shouldn't
    /// ride into every browser's replica on every sync, but the detail
    /// view that needs it can still fetch it by id. Contrast
    /// `serverOnly`, which hides a field from ALL client surfaces.
    ///
    /// Client replicas simply never hold the column; reconcile compares
    /// replicated rows against replication fetches, so the omission is
    /// symmetric and never reads as drift.
    #[serde(default, rename = "syncOmit", skip_serializing_if = "is_false_ref")]
    pub sync_omit: bool,
    /// Longest value the field accepts, in characters (Unicode code
    /// points), from `field.string().max(n)` / `field.richtext().max(n)`.
    /// Every write path enforces it (entity API, sync push, `ctx.db` in
    /// functions, transactions, CRDT pushes) and rejects a longer value
    /// with `FIELD_TOO_LONG`. `None` = no limit beyond the request body
    /// cap. Only valid on `string` and `richtext` fields.
    #[serde(default, rename = "maxLength", skip_serializing_if = "Option::is_none")]
    pub max_length: Option<u32>,
    /// `true` when the TS def used `field.X().unsearchable()`. The field
    /// stays out of the automatic `<Entity>_fts` index that backs
    /// `$search` on SQLite, and an entity `search` config may not list it
    /// (boot fails). For text nobody searches: ciphertext, tokens, encoded
    /// blobs. The value is still stored, synced, and returned.
    #[serde(default, rename = "unsearchable", skip_serializing_if = "is_false_ref")]
    pub unsearchable: bool,
    /// `true` when a function argument accepts `null` as well as a value
    /// of `type`, from `v.union(T, v.null())`. `type` keeps T. Only
    /// function inputs (`queries[].input`, `actions[].input`) set it.
    #[serde(default, rename = "nullable", skip_serializing_if = "is_false_ref")]
    pub nullable: bool,
}

fn is_false_ref(b: &bool) -> bool {
    !*b
}

impl ManifestField {
    /// Whether the field merges as a collaborative container (text,
    /// ProseMirror, list, ...) rather than one LWW value: an annotation
    /// other than `lww`, or an unannotated `richtext` (LoroText by default;
    /// see `pylon-crdt`'s type mapping).
    pub fn is_collaborative(&self) -> bool {
        match self.crdt {
            Some(CrdtAnnotation::Lww) => false,
            Some(_) => true,
            None => self.field_type == "richtext",
        }
    }

    /// When `value` is a string longer than this field's `maxLength`,
    /// the message for the `FIELD_TOO_LONG` error. Length counts
    /// characters (Unicode code points). Non-strings, `null`, and fields
    /// without a limit pass. Every store runs this on its writes.
    pub fn max_length_violation(&self, entity: &str, value: &serde_json::Value) -> Option<String> {
        let (Some(max), serde_json::Value::String(s)) = (self.max_length, value) else {
            return None;
        };
        // A string is never longer in characters than in bytes, so most
        // values skip the count.
        if s.len() <= max as usize {
            return None;
        }
        let chars = s.chars().count();
        (chars > max as usize).then(|| {
            format!(
                "{entity}.{} is {chars} characters; the limit is {max}",
                self.name
            )
        })
    }
}

impl ManifestEntity {
    /// The fields a reader of the row may not see in full: `serverOnly`,
    /// `syncOmit`, and vectors. A CRDT entity's Loro doc holds every field's
    /// history, so Pylon does not replicate the doc of an entity with any of
    /// these (`pylon lint` PYL007 says so).
    pub fn private_fields(&self) -> impl Iterator<Item = &ManifestField> {
        self.fields
            .iter()
            .filter(|f| f.server_only || f.sync_omit || f.field_type.starts_with("vector("))
    }

    pub fn has_private_fields(&self) -> bool {
        self.private_fields().next().is_some()
    }

    /// [`ManifestField::max_length_violation`] for every field `data`
    /// (a row or a patch) sets. Fields the write omits pass.
    pub fn max_length_violation(&self, data: &serde_json::Value) -> Option<String> {
        let obj = data.as_object()?;
        self.fields.iter().find_map(|f| {
            obj.get(&f.name)
                .and_then(|v| f.max_length_violation(&self.name, v))
        })
    }
}

impl Default for ManifestField {
    /// Convenience for test fixtures — `ManifestField { name: ..., field_type: ...,
    /// ..Default::default() }`. The shipped manifest serialization
    /// never emits a default field; every `ManifestField` in the runtime
    /// path comes from `buildManifest` in @pylonsync/sdk.
    fn default() -> Self {
        Self {
            name: String::new(),
            field_type: "string".to_string(),
            optional: false,
            unique: false,
            crdt: None,
            server_only: false,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
            nullable: false,
        }
    }
}

/// Per-field CRDT container override. Wire format is the lowercase
/// kebab-case string each variant maps to (e.g. `"text"`, `"movable-list"`),
/// so JSON manifests look the same as before — but a typo like
/// `crdt: "txt"` now fails at manifest deserialization with a clear
/// "unknown variant" error instead of slipping through and erroring at
/// first write.
///
/// Variants intentionally mirror the categories
/// [`pylon_crdt::CrdtFieldKind`] knows how to instantiate. New CRDT
/// container types added to Loro show up as new variants here, plus a
/// match arm in `pylon_crdt::field_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CrdtAnnotation {
    /// Explicit LWW register (matches the default for most scalar types).
    Lww,
    /// Upgrade `string` → `LoroText` for collaborative character-level merge.
    Text,
    /// Upgrade `int`/`float` → `LoroCounter` so concurrent increments add
    /// instead of stomping. Reserved — apply_patch returns
    /// "not yet implemented" until the projection layer learns counters.
    Counter,
    /// `LoroList` for ordered collections. Reserved.
    List,
    /// `LoroMovableList` for reorderable lists (kanban, prioritized todo).
    /// Reserved.
    #[serde(rename = "movable-list")]
    MovableList,
    /// `LoroTree` for hierarchical data (folders, threaded comments).
    /// Reserved.
    Tree,
    /// A ProseMirror (Tiptap) document: a tree of `LoroMap` nodes in the
    /// layout the `loro-prosemirror` binding writes. Valid on `richtext`
    /// and `json` fields.
    #[serde(rename = "prosemirror")]
    ProseMirror,
}

impl CrdtAnnotation {
    /// Wire-format string. Stable across versions; changing this breaks
    /// every persisted manifest on disk.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lww => "lww",
            Self::Text => "text",
            Self::Counter => "counter",
            Self::List => "list",
            Self::MovableList => "movable-list",
            Self::Tree => "tree",
            Self::ProseMirror => "prosemirror",
        }
    }
}

impl std::fmt::Display for CrdtAnnotation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One attachment on an outgoing email. `content` is base64; the
/// provider layer forwards it verbatim. `content_type` passes through
/// UNTOUCHED — parameterized types like `text/calendar; method=REQUEST`
/// are load-bearing (they're what makes mail clients render an RSVP-able
/// calendar invite instead of a file download).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailAttachment {
    pub filename: String,
    pub content_type: String,
    /// Base64-encoded file bytes.
    pub content: String,
}

/// An outgoing email, shared by the app channel (`ctx.email.send`) and
/// the auth channel (verification / magic-code mail). One struct through
/// every layer — hook, router trait, transport — so adding a field is a
/// single-site change instead of a three-trait signature break.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailMessage {
    pub to: String,
    pub subject: String,
    /// Plain-text body. Always present — providers use it as the
    /// text/plain part (and clients with HTML disabled fall back to it).
    pub text: String,
    /// Optional HTML body; providers send multipart with `text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<EmailAttachment>,
    /// A display name for the sender, in place of the one in the
    /// configured `From`. The address stays the configured one. Auth mail
    /// sets it for an email brand (`pylon_auth::email_templates::brand`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,
}

impl EmailMessage {
    /// Plain-text message — what every auth call site sends.
    pub fn plain(to: &str, subject: &str, text: &str) -> Self {
        Self {
            to: to.to_string(),
            subject: subject.to_string(),
            text: text.to_string(),
            html: None,
            attachments: Vec::new(),
            from_name: None,
        }
    }

    /// The same message with another sender display name. `None` keeps the
    /// configured one.
    pub fn with_from_name(mut self, name: Option<String>) -> Self {
        self.from_name = name;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestIndex {
    pub name: String,
    pub fields: Vec<String>,
    pub unique: bool,
    /// Optional SQL predicate that turns this into a *partial* index.
    /// Both SQLite and Postgres support `CREATE [UNIQUE] INDEX … WHERE`,
    /// which lets the same index enforce different cardinality rules
    /// for different rows — e.g. a unique constraint on
    /// `(createdBy)` only when `plan = 'hobby'`, so a single user can
    /// own multiple paid orgs but only one hobby org.
    ///
    /// Skipped on serialize when None so existing manifests stay
    /// byte-for-byte identical.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "where")]
    pub where_clause: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestRoute {
    pub path: String,
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
    /// Project-relative module path for SSR-rendered routes (e.g.
    /// `app/hello/page`). Populated by the file-system discoverer
    /// when scanning `app/**/page.tsx`. The Bun-side `@pylonsync/ssr`
    /// adapter dynamically imports this module and renders its
    /// default export via `renderToReadableStream`. Skipped on
    /// serialize for non-SSR routes so older manifests stay
    /// byte-for-byte identical.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
    /// Layout chain: project-relative module paths walked from root
    /// down to leaf, each wrapping the next as children. Discovered
    /// from `app/.../layout.tsx` files on the route's path. Empty
    /// when no layouts apply. Skipped on serialize when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layouts: Vec<String>,
    /// Route kind. `None` (or `"page"`) is a normal navigable page.
    /// `"not-found"` / `"error"` are SSR boundary modules discovered
    /// from `app/**/not-found.tsx` and `app/**/error.tsx`. Boundary
    /// routes are NOT matched as navigable URLs — the SSR host consults
    /// them for unmatched-URL 404s (`not-found`) and render-failure 500s
    /// (`error`); the `path` records the segment prefix the boundary
    /// covers (`/` for root). Skipped on serialize when `None` so
    /// page-only manifests stay byte-for-byte identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ManifestQuery {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input: Vec<ManifestField>,
    /// Declarative auth gate as the router enforces it ("public", "user",
    /// …). Absent in manifests built before `discoverFunctions()` existed;
    /// the runtime's default is "user".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ManifestAction {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input: Vec<ManifestField>,
    /// See [`ManifestQuery::auth`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
    /// "mutation" or "action". The manifest's split is read vs write, so
    /// both land in `actions`; this preserves which one it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fn_type: Option<String>,
    /// `true` when the SDK that wrote the manifest marks each input that
    /// accepts null with [`ManifestField::nullable`]. An older SDK leaves
    /// it out: it wrote every validator that accepts null (v.any, v.json,
    /// v.null, a union) as a `json` input with no flag, so for such an
    /// action `/api/actions` accepts null for any `json` input.
    #[serde(
        default,
        rename = "nullableInputs",
        skip_serializing_if = "is_false_ref"
    )]
    pub nullable_inputs: bool,
}

/// Row-level access policy attached to an entity or action.
///
/// `allow` is the legacy single-gate expression used for every kind of
/// access. The optional `allow_*` fields let callers differentiate read
/// from write from delete. When a per-action field is present it wins;
/// otherwise the engine falls back to `allow`. That keeps old manifests
/// working unchanged while enabling finer-grained ownership rules —
/// "anyone can read, only the author can edit or delete."
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ManifestPolicy {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub allow: String,
    /// Overrides `allow` for reads (pull, list, get). Optional.
    #[serde(default, rename = "allowRead", skip_serializing_if = "Option::is_none")]
    pub allow_read: Option<String>,
    /// Overrides `allow` for inserts. Optional; falls back to `allow_write`
    /// then `allow`.
    #[serde(
        default,
        rename = "allowInsert",
        skip_serializing_if = "Option::is_none"
    )]
    pub allow_insert: Option<String>,
    /// Overrides `allow`/`allow_write` for updates. Optional.
    #[serde(
        default,
        rename = "allowUpdate",
        skip_serializing_if = "Option::is_none"
    )]
    pub allow_update: Option<String>,
    /// Overrides `allow`/`allow_write` for deletes. Optional.
    #[serde(
        default,
        rename = "allowDelete",
        skip_serializing_if = "Option::is_none"
    )]
    pub allow_delete: Option<String>,
    /// Shared fallback for any write (insert/update/delete) when the
    /// more-specific field isn't set. Optional.
    #[serde(
        default,
        rename = "allowWrite",
        skip_serializing_if = "Option::is_none"
    )]
    pub allow_write: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collaborative_fields_are_the_non_lww_containers() {
        let field = |field_type: &str, crdt: Option<CrdtAnnotation>| ManifestField {
            name: "f".into(),
            field_type: field_type.into(),
            crdt,
            ..Default::default()
        };
        assert!(field("richtext", None).is_collaborative());
        assert!(!field("richtext", Some(CrdtAnnotation::Lww)).is_collaborative());
        assert!(field("string", Some(CrdtAnnotation::Text)).is_collaborative());
        assert!(field("json", Some(CrdtAnnotation::ProseMirror)).is_collaborative());
        assert!(!field("string", None).is_collaborative());
        assert!(!field("json", None).is_collaborative());
    }

    #[test]
    fn private_fields_are_server_only_sync_omit_and_vectors() {
        let entity = ManifestEntity {
            name: "Doc".into(),
            fields: vec![
                ManifestField {
                    name: "title".into(),
                    ..Default::default()
                },
                ManifestField {
                    name: "secret".into(),
                    server_only: true,
                    ..Default::default()
                },
                ManifestField {
                    name: "plan".into(),
                    sync_omit: true,
                    ..Default::default()
                },
                ManifestField {
                    name: "embedding".into(),
                    field_type: "vector(3)".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let names: Vec<&str> = entity.private_fields().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["secret", "plan", "embedding"]);
        assert!(entity.has_private_fields());
        let public = ManifestEntity {
            name: "Doc".into(),
            fields: vec![ManifestField {
                name: "title".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(!public.has_private_fields());
    }

    #[test]
    fn build_config_round_trips_and_stays_out_of_default_manifests() {
        let json = serde_json::json!({
            "target": ["safari >= 14", "chrome >= 90"],
            "polyfill": "usage",
            "css": { "target": "es2019" },
            "sourcemap": true,
            "server": { "external": ["sharp"] },
            "include": ["content"]
        });
        let cfg: ManifestBuildConfig = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(
            cfg.target,
            Some(BuildTarget::Many(vec![
                "safari >= 14".into(),
                "chrome >= 90".into()
            ]))
        );
        assert_eq!(cfg.polyfill, BuildPolyfill::Usage);
        assert!(
            cfg.server.as_ref().unwrap().bundle,
            "bundle defaults to true"
        );
        let back = serde_json::to_value(&cfg).unwrap();
        assert_eq!(back["polyfill"], "usage");
        assert_eq!(back["css"]["target"], "es2019");
        assert_eq!(back["server"]["external"][0], "sharp");

        let off: ManifestBuildConfig =
            serde_json::from_value(serde_json::json!({ "polyfill": false })).unwrap();
        assert!(off.is_default());
        assert!(serde_json::from_value::<ManifestBuildConfig>(
            serde_json::json!({ "polyfill": "all" })
        )
        .is_err());

        let m = AppManifest::default();
        let v = serde_json::to_value(&m).unwrap();
        assert!(
            v.get("build").is_none(),
            "an app with no build block serializes none"
        );
    }

    fn field(name: &str, unique: bool) -> ManifestField {
        ManifestField {
            name: name.into(),
            field_type: "string".into(),
            optional: false,
            unique,
            crdt: None,
            server_only: false,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
            nullable: false,
        }
    }

    fn entity(
        name: &str,
        fields: Vec<ManifestField>,
        relations: Vec<ManifestRelation>,
    ) -> ManifestEntity {
        ManifestEntity {
            name: name.into(),
            fields,
            relations,
            ..Default::default()
        }
    }

    fn index_names(m: &AppManifest, entity: &str) -> Vec<String> {
        m.entities
            .iter()
            .find(|e| e.name == entity)
            .map(|e| e.indexes.iter().map(|i| i.name.clone()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn relation_indexes_cover_both_join_sides() {
        let mut m = AppManifest {
            entities: vec![
                entity(
                    "User",
                    vec![field("groupKey", false)],
                    vec![ManifestRelation {
                        name: "posts".into(),
                        target: "Post".into(),
                        field: "groupKey".into(),
                        many: true,
                    }],
                ),
                entity(
                    "Post",
                    vec![field("authorId", false), field("groupKey", false)],
                    vec![ManifestRelation {
                        name: "author".into(),
                        target: "User".into(),
                        field: "authorId".into(),
                        many: false,
                    }],
                ),
            ],
            ..Default::default()
        };
        m.ensure_relation_indexes();
        // one-relation: the entity's own FK column.
        // many-relation: the TARGET's join column.
        assert_eq!(
            index_names(&m, "Post"),
            vec![
                "Post_rel_groupKey".to_string(),
                "Post_rel_authorId".to_string()
            ]
        );
        assert!(
            index_names(&m, "User").is_empty(),
            "the parent side of a many-relation is looked up by id"
        );
        let fk = &m.entities[1].indexes[1];
        assert_eq!(fk.fields, vec!["authorId".to_string()]);
        assert!(!fk.unique);
        assert!(fk.where_clause.is_none());

        // Idempotent: a second pass adds nothing.
        let before = m.clone();
        m.ensure_relation_indexes();
        assert_eq!(m, before);
    }

    #[test]
    fn relation_indexes_skip_columns_that_are_already_indexed() {
        let mut m = AppManifest {
            entities: vec![
                entity("Org", vec![], vec![]),
                entity(
                    "Member",
                    vec![field("orgId", false), field("ownerId", true)],
                    vec![
                        ManifestRelation {
                            name: "org".into(),
                            target: "Org".into(),
                            field: "orgId".into(),
                            many: false,
                        },
                        ManifestRelation {
                            name: "owner".into(),
                            target: "User".into(),
                            field: "ownerId".into(),
                            many: false,
                        },
                        ManifestRelation {
                            name: "ghost".into(),
                            target: "Org".into(),
                            field: "missingColumn".into(),
                            many: false,
                        },
                    ],
                ),
            ],
            ..Default::default()
        };
        m.entities[1].indexes.push(ManifestIndex {
            name: "member_org".into(),
            fields: vec!["orgId".into()],
            unique: false,
            where_clause: None,
        });
        m.ensure_relation_indexes();
        // orgId: declared index wins. ownerId: UNIQUE already indexes it.
        // missingColumn: no such field, nothing to index.
        assert_eq!(index_names(&m, "Member"), vec!["member_org".to_string()]);
    }

    #[test]
    fn manifest_deserializes_crons_from_sdk_shape() {
        // The manifest is built in TS (SDK `cron(schedule, fn)` → buildManifest)
        // and deserialized here. This pins the field names so a rename on
        // either side can't silently drop every app cron. Shape mirrors the
        // SDK's `{ schedule, function, description? }`.
        let json = r#"{
            "manifest_version": 1, "name": "t", "version": "0",
            "entities": [], "routes": [], "queries": [], "actions": [], "policies": [],
            "crons": [
              { "schedule": "0 * * * *", "function": "hourlyRollup" },
              { "schedule": "*/5 * * * *", "function": "pollInbox", "description": "poll" }
            ]
        }"#;
        let m: AppManifest = serde_json::from_str(json).expect("deserialize manifest with crons");
        assert_eq!(m.crons.len(), 2);
        assert_eq!(m.crons[0].schedule, "0 * * * *");
        assert_eq!(m.crons[0].function, "hourlyRollup");
        assert_eq!(m.crons[0].description, None);
        assert_eq!(m.crons[1].function, "pollInbox");
        assert_eq!(m.crons[1].description.as_deref(), Some("poll"));

        // A manifest with no `crons` key (older apps) defaults to empty.
        let no_crons = r#"{ "manifest_version": 1, "name": "t", "version": "0",
            "entities": [], "routes": [] }"#;
        let m2: AppManifest = serde_json::from_str(no_crons).expect("deserialize without crons");
        assert!(m2.crons.is_empty());
    }

    #[test]
    fn manifest_deserializes_custom_org_roles_and_validates_slugs() {
        let json = r#"{
            "manifest_version": 1, "name": "t", "version": "0",
            "entities": [], "routes": [],
            "auth": { "org_roles": ["reviewer", "speaker_manager"] }
        }"#;
        let manifest: AppManifest = serde_json::from_str(json).unwrap();
        assert_eq!(manifest.auth.org_roles, ["reviewer", "speaker_manager"]);
        assert!(validate_org_roles(&manifest.auth.org_roles).is_ok());

        assert!(validate_org_roles(&["Reviewer".into()]).is_err());
        assert!(validate_org_roles(&["member".into()]).is_err());
        assert!(validate_org_roles(&["reviewer".into(), "reviewer".into()]).is_err());
    }

    #[test]
    fn exit_code_values() {
        assert_eq!(ExitCode::Ok.as_i32(), 0);
        assert_eq!(ExitCode::Error.as_i32(), 1);
        assert_eq!(ExitCode::Usage.as_i32(), 64);
        assert_eq!(ExitCode::Unavailable.as_i32(), 69);
    }

    #[test]
    fn severity_display() {
        assert_eq!(format!("{}", Severity::Error), "error");
        assert_eq!(format!("{}", Severity::Warning), "warning");
        assert_eq!(format!("{}", Severity::Info), "info");
    }

    #[test]
    fn diagnostic_display_without_hint() {
        let d = Diagnostic {
            severity: Severity::Error,
            code: "TEST".into(),
            message: "something failed".into(),
            span: None,
            hint: None,
        };
        assert_eq!(format!("{d}"), "[error] TEST: something failed");
    }

    #[test]
    fn diagnostic_display_with_hint() {
        let d = Diagnostic {
            severity: Severity::Warning,
            code: "WARN".into(),
            message: "check this".into(),
            span: None,
            hint: Some("try again".into()),
        };
        assert_eq!(
            format!("{d}"),
            "[warning] WARN: check this (hint: try again)"
        );
    }

    #[test]
    fn manifest_version_constant() {
        assert_eq!(MANIFEST_VERSION, 1);
    }

    fn federated_manifest(field: Option<ManifestField>) -> AppManifest {
        let mut manifest = AppManifest {
            manifest_version: MANIFEST_VERSION,
            name: "t".into(),
            version: "0".into(),
            ..Default::default()
        };
        manifest.entities.push(ManifestEntity {
            name: "Org".into(),
            fields: field.into_iter().collect(),
            ..Default::default()
        });
        manifest.auth.org.federation = Some(ManifestAuthOrgFederation {
            provider: "stack0".into(),
            external_id_field: "externalId".into(),
            remove_missing: true,
            role_map: Default::default(),
            disable_local_create: true,
            slug_field: None,
        });
        manifest
    }

    #[test]
    fn org_federation_requires_an_optional_unique_string_external_id() {
        let ok = ManifestField {
            name: "externalId".into(),
            optional: true,
            unique: true,
            ..Default::default()
        };
        assert!(validate_org_federation(&federated_manifest(Some(ok.clone()))).is_ok());

        // No federation block at all: nothing to check.
        let mut plain = federated_manifest(None);
        plain.auth.org.federation = None;
        assert!(validate_org_federation(&plain).is_ok());

        let missing = validate_org_federation(&federated_manifest(None)).unwrap_err();
        assert!(
            missing.contains("\"externalId\"") && missing.contains("\"Org\""),
            "{missing}"
        );

        let required = ManifestField {
            optional: false,
            ..ok.clone()
        };
        let err = validate_org_federation(&federated_manifest(Some(required))).unwrap_err();
        assert!(err.contains("not optional"), "{err}");

        let dup = ManifestField {
            unique: false,
            ..ok.clone()
        };
        let err = validate_org_federation(&federated_manifest(Some(dup))).unwrap_err();
        assert!(err.contains("not unique"), "{err}");

        let int = ManifestField {
            field_type: "int".into(),
            ..ok
        };
        let err = validate_org_federation(&federated_manifest(Some(int))).unwrap_err();
        assert!(err.contains("`int`"), "{err}");
    }

    #[test]
    fn org_federation_deserializes_with_defaults() {
        let json = r#"{
            "manifest_version": 1, "name": "t", "version": "0",
            "entities": [], "routes": [], "queries": [], "actions": [], "policies": [],
            "auth": { "org": { "federation": { "provider": "stack0" } } }
        }"#;
        let m: AppManifest = serde_json::from_str(json).expect("manifest");
        let fed = m.auth.org.federation.expect("federation");
        assert_eq!(fed.provider, "stack0");
        assert_eq!(fed.external_id_field, "externalId");
        assert!(fed.remove_missing);
        assert!(fed.disable_local_create);
        assert!(fed.role_map.is_empty());
        assert!(fed.slug_field.is_none());
    }

    #[test]
    fn org_federation_slug_field_must_be_an_optional_unique_string() {
        let external_id = ManifestField {
            name: "externalId".into(),
            optional: true,
            unique: true,
            ..Default::default()
        };
        let mut manifest = federated_manifest(Some(external_id));
        manifest.auth.org.federation.as_mut().unwrap().slug_field = Some("slug".into());

        let err = validate_org_federation(&manifest).unwrap_err();
        assert!(err.contains("field \"slug\""), "{err}");
        assert!(err.contains("not declared"), "{err}");

        manifest.entities[0].fields.push(ManifestField {
            name: "slug".into(),
            optional: true,
            unique: false,
            ..Default::default()
        });
        let err = validate_org_federation(&manifest).unwrap_err();
        assert!(err.contains("not unique"), "{err}");

        manifest.entities[0].fields[1].unique = true;
        assert!(validate_org_federation(&manifest).is_ok());
    }

    fn signup_manifest(allow: &[&str], invites: Option<&str>) -> AppManifest {
        AppManifest {
            entities: vec![ManifestEntity {
                name: "Invite".into(),
                fields: vec![ManifestField {
                    name: "email".into(),
                    field_type: "string".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            auth: ManifestAuthConfig {
                signup: Some(ManifestSignupConfig {
                    allow: allow.iter().map(|s| s.to_string()).collect(),
                    invite_entity: invites.map(str::to_string),
                }),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn signup_allow_matches_emails_and_domains_in_any_case() {
        let signup = ManifestSignupConfig {
            allow: vec!["Ada@Example.com".into(), "@acme.test".into()],
            invite_entity: None,
        };
        assert!(signup.allows_email("ada@example.com"));
        assert!(signup.allows_email("ADA@EXAMPLE.COM"));
        assert!(signup.allows_email("anyone@acme.test"));
        assert!(!signup.allows_email("bob@example.com"));
        // A subdomain or a look-alike suffix is a different domain.
        assert!(!signup.allows_email("eve@evil.acme.test"));
        assert!(!signup.allows_email("eve@notacme.test"));
        assert!(!signup.allows_email("not-an-email"));
    }

    #[test]
    fn validate_signup_checks_allow_entries_and_the_invite_entity() {
        assert!(validate_signup(&AppManifest::default()).is_ok());
        assert!(validate_signup(&signup_manifest(
            &["ada@example.com", "@acme.test"],
            Some("Invite")
        ))
        .is_ok());
        for bad in [
            "ada",
            "@",
            "@acme",
            "ada@",
            "a b@x.com",
            "@.com",
            "x@y@z.com",
        ] {
            assert!(
                validate_signup(&signup_manifest(&[bad], None)).is_err(),
                "{bad} should be refused"
            );
        }
        let missing = validate_signup(&signup_manifest(&[], Some("Missing"))).unwrap_err();
        assert!(missing.contains("not declared"), "{missing}");
        // Sign-up deletes invite rows: never the users or org tables.
        for taken in ["User", "user", "Org", "OrgMember", "orginvite"] {
            let err = validate_signup(&signup_manifest(&[], Some(taken))).unwrap_err();
            assert!(err.contains("separate entity"), "{taken}: {err}");
        }

        let mut wrong_type = signup_manifest(&[], Some("Invite"));
        wrong_type.entities[0].fields[0].field_type = "int".into();
        let err = validate_signup(&wrong_type).unwrap_err();
        assert!(err.contains("`email` field of type `int`"), "{err}");

        let mut encrypted = signup_manifest(&[], Some("Invite"));
        encrypted.entities[0].fields[0].encrypted = true;
        let err = validate_signup(&encrypted).unwrap_err();
        assert!(err.contains("encrypted"), "{err}");
    }
}
