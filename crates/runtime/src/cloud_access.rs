//! Org-only access for a Stack0 Cloud app (`PYLON_CLOUD_ACCESS=org`).
//!
//! With the setting on, the server answers a request only when the browser
//! holds an access cookie for a Stack0 Cloud account that is a member of the
//! organization that owns the project. This check comes before the app's own
//! auth and before every route, on every host the server answers for.
//!
//! Sign-in:
//!
//! 1. A page request without a valid cookie gets a 302 to
//!    `{PYLON_CLOUD_URL}/app-access?project=…&host=…&next=…&state=…`. The
//!    server also sets a 10-minute state cookie that holds the nonce and the
//!    path to come back to. Other requests get 401 `CLOUD_ACCESS_REQUIRED`.
//! 2. The control plane signs the user in, checks the membership and the
//!    host, and redirects to `/_pylon/cloud-access/callback?code=…&state=…`
//!    with a one-time code.
//! 3. The server checks the state against its cookie and redeems the code
//!    with the control plane (`redeemAppAccessCode`, Bearer
//!    `PYLON_DOMAINS_TOKEN`). A code is single-use, bound to the project and
//!    to the host, and expires in 60 seconds; the control plane enforces this.
//! 4. The server sets the access cookie: HMAC-SHA256 with
//!    `PYLON_CLOUD_ACCESS_SECRET` over the Cloud user id, the project id and
//!    the issue and expiry times (12 hours). Every replica holds the same secret, so the
//!    cookie works on each of them and after a restart.
//!
//! Membership: a background thread pulls the member list
//! (`listProjectAccessMembers`, `{ userIds, revokedAfter }`) every 30
//! seconds. A cookie is valid only while its user is in `userIds` and was
//! issued after the user's `revokedAfter` time (unix seconds). Before the first list loads, every gated request gets
//! 503. A failed pull keeps the last list for at most 10 minutes; after that
//! every gated request is denied until a pull succeeds.
//!
//! Open connections: each allowed request carries a
//! [`ConnectionLease`](crate::http_transport::ConnectionLease). After each
//! pull, the leases of users who lost access are revoked, which ends their
//! WebSockets and streaming responses.
//!
//! The setting comes only from the control plane, as a protected machine
//! env key that an app's own secrets cannot set or clear. Unset means the
//! feature is off (`pylon dev`, self-hosting). With the setting on and any
//! required value missing, the server refuses to start.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::http_transport::{ConnectionLease, Method, Request, WeakConnectionLease};

type HmacSha256 = Hmac<Sha256>;

/// The access cookie. `__Host-` makes the browser require `Secure`,
/// `Path=/` and no `Domain`, so another subdomain cannot set it.
pub const ACCESS_COOKIE: &str = "__Host-pylon_cloud_access";
/// The name prefix of the sign-in state cookies. Each sign-in in progress
/// has its own cookie, `<prefix>_<first 16 hex of its nonce>`, so sign-ins
/// that start at the same time in two tabs do not overwrite each other.
/// The value is `<nonce>.<issued unix secs>.<base64url(next path)>`. See
/// [`state_cookie_name`].
pub const STATE_COOKIE: &str = "__Host-pylon_access_state";
/// Where the control plane sends the browser back with a one-time code.
pub const CALLBACK_PATH: &str = "/_pylon/cloud-access/callback";

/// The interval between two member-list pulls.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(30);
/// The wait after a failed pull.
pub const RETRY_INTERVAL: Duration = Duration::from_secs(2);
/// How long the last member list stays valid while pulls fail.
pub const MAX_STALENESS: Duration = Duration::from_secs(10 * 60);
/// The lifetime of an access cookie.
pub const COOKIE_TTL: Duration = Duration::from_secs(12 * 60 * 60);
/// The lifetime of the sign-in state cookie.
pub const STATE_TTL_SECS: u64 = 10 * 60;
/// The longest sync-relay token the server mints while the gate is on. A
/// relay socket outlives a revocation by at most this long.
pub const RELAY_TOKEN_MAX_TTL_SECS: u64 = 120;

const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const COOKIE_MAC_CONTEXT: &[u8] = b"pylon-cloud-access-cookie-v1\0";
const MIN_SECRET_LEN: usize = 32;
/// Clock skew allowed on a cookie's issue time.
const IAT_SKEW_SECS: i64 = 60;
const MAX_NEXT_LEN: usize = 2048;
/// The most state cookies a new sign-in keeps (one per tab). A sign-in
/// clears the oldest ones above this count.
const MAX_STATE_COOKIES: usize = 5;
/// The nonce characters in a state cookie name.
const STATE_NAME_NONCE_LEN: usize = 16;

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// The gate's configuration, read from the machine env set by the control
/// plane.
#[derive(Clone, Debug)]
pub struct CloudAccessConfig {
    /// The control plane origin (`PYLON_CLOUD_URL`), without a trailing slash.
    pub cloud_url: String,
    /// `PYLON_PROJECT_ID`.
    pub project_id: String,
    /// The project credential for the control plane (`PYLON_DOMAINS_TOKEN`).
    pub project_token: String,
    /// The cookie key (`PYLON_CLOUD_ACCESS_SECRET`). New cookies use it.
    pub secret: String,
    /// The key before a rotation (`PYLON_CLOUD_ACCESS_SECRET_PREVIOUS`).
    /// Cookies signed with it stay valid; new cookies never use it.
    pub previous_secret: Option<String>,
    /// `PYLON_PUBLIC_URL`. A page request on a `*.fly.dev` host is sent here.
    pub public_url: Option<String>,
    pub refresh_interval: Duration,
    pub retry_interval: Duration,
    pub max_staleness: Duration,
    pub cookie_ttl: Duration,
}

impl CloudAccessConfig {
    /// Read the configuration from the process env. `Ok(None)` when
    /// `PYLON_CLOUD_ACCESS` is unset: the gate is off.
    pub fn from_env() -> Result<Option<Self>, String> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// [`Self::from_env`] over any lookup function.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, String> {
        let value = |k: &str| {
            get(k)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let Some(mode) = value("PYLON_CLOUD_ACCESS") else {
            return Ok(None);
        };
        if !mode.eq_ignore_ascii_case("org") {
            return Err(format!(
                "PYLON_CLOUD_ACCESS is {mode:?}. The only accepted value is \"org\"."
            ));
        }
        let mut missing = Vec::new();
        let mut required = |k: &'static str| {
            let v = value(k);
            if v.is_none() {
                missing.push(k);
            }
            v.unwrap_or_default()
        };
        let cloud_url = required("PYLON_CLOUD_URL");
        let project_id = required("PYLON_PROJECT_ID");
        let project_token = required("PYLON_DOMAINS_TOKEN");
        let secret = required("PYLON_CLOUD_ACCESS_SECRET");
        if !missing.is_empty() {
            return Err(format!(
                "PYLON_CLOUD_ACCESS=org needs these values: {}. The server does not start without them.",
                missing.join(", ")
            ));
        }
        let cloud_url = cloud_url.trim_end_matches('/').to_string();
        if !is_allowed_cloud_url(&cloud_url) {
            return Err(format!(
                "PYLON_CLOUD_URL {cloud_url:?} must be an https URL (http only on a loopback host)."
            ));
        }
        let previous_secret = value("PYLON_CLOUD_ACCESS_SECRET_PREVIOUS");
        for (name, s) in [
            ("PYLON_CLOUD_ACCESS_SECRET", Some(&secret)),
            (
                "PYLON_CLOUD_ACCESS_SECRET_PREVIOUS",
                previous_secret.as_ref(),
            ),
        ] {
            if s.is_some_and(|s| s.len() < MIN_SECRET_LEN) {
                return Err(format!(
                    "{name} is shorter than {MIN_SECRET_LEN} characters."
                ));
            }
        }
        Ok(Some(Self {
            cloud_url,
            project_id,
            project_token,
            secret,
            previous_secret,
            public_url: value("PYLON_PUBLIC_URL").map(|u| u.trim_end_matches('/').to_string()),
            refresh_interval: REFRESH_INTERVAL,
            retry_interval: RETRY_INTERVAL,
            max_staleness: MAX_STALENESS,
            cookie_ttl: COOKIE_TTL,
        }))
    }
}

fn is_allowed_cloud_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    match parsed.scheme() {
        "https" => parsed.host_str().is_some(),
        "http" => {
            matches!(parsed.host(), Some(url::Host::Domain("localhost")))
                || matches!(parsed.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
                || matches!(parsed.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback())
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// One member from the control plane's list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Member {
    /// Cookies issued at or before this time (unix seconds) are not valid.
    pub revoked_after: Option<i64>,
}

#[derive(Default)]
struct Feed {
    members: HashMap<String, Member>,
    loaded_at: Option<Instant>,
}

/// A verified access cookie.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessIdentity {
    pub user_id: String,
    pub issued_at: i64,
    pub expires_at: i64,
}

/// Why an identity has no access now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denial {
    /// No member list, or the last one is older than the staleness bound.
    Unavailable,
    NotMember,
    /// The cookie was issued at or before the user's `revokedAfter`.
    Revoked,
    Expired,
}

/// Why a code could not be redeemed.
#[derive(Debug, PartialEq, Eq)]
pub enum RedeemError {
    /// The control plane refused the code.
    Rejected(String),
    /// The control plane could not be reached or sent a bad answer.
    Unavailable(String),
}

struct LeaseEntry {
    lease: WeakConnectionLease,
    user_id: String,
    issued_at: i64,
    expires_at: i64,
}

#[derive(Default)]
struct LeaseRegistry {
    entries: Vec<LeaseEntry>,
    /// Drop dead entries when the list reaches this length.
    prune_at: usize,
}

/// The gate's shared state: the member list, the cookie keys and the open
/// connections.
pub struct CloudAccess {
    cfg: CloudAccessConfig,
    agent: ureq::Agent,
    feed: RwLock<Feed>,
    leases: Mutex<LeaseRegistry>,
    stale_logged: AtomicBool,
    /// Held for each pull, scheduled or for a sign-in, so pulls do not
    /// overlap and an older list never replaces a newer one.
    pulls: Mutex<PullState>,
}

#[derive(Default)]
struct PullState {
    /// When the last pull started, whether it succeeded or not.
    last_started: Option<Instant>,
}

impl CloudAccess {
    /// Build the gate and start the thread that pulls the member list.
    /// Fails when the thread cannot start.
    pub fn start(cfg: CloudAccessConfig) -> Result<Arc<Self>, String> {
        Self::start_on(
            cfg,
            std::thread::Builder::new().name("pylon-cloud-access".into()),
        )
    }

    fn start_on(cfg: CloudAccessConfig, thread: std::thread::Builder) -> Result<Arc<Self>, String> {
        let access = Arc::new(Self::new(cfg));
        let worker = Arc::clone(&access);
        thread
            .spawn(move || loop {
                let ok = worker.tick();
                std::thread::sleep(if ok {
                    worker.cfg.refresh_interval
                } else {
                    worker.cfg.retry_interval
                });
            })
            .map_err(|e| format!("the member list thread did not start: {e}"))?;
        Ok(access)
    }

    /// The gate without the pull thread. Tests drive it with
    /// [`Self::set_members`] and [`Self::sweep`].
    pub fn new(cfg: CloudAccessConfig) -> Self {
        Self {
            cfg,
            agent: ureq::AgentBuilder::new().timeout(HTTP_TIMEOUT).build(),
            feed: RwLock::new(Feed::default()),
            leases: Mutex::new(LeaseRegistry {
                entries: Vec::new(),
                prune_at: 64,
            }),
            stale_logged: AtomicBool::new(false),
            pulls: Mutex::new(PullState::default()),
        }
    }

    pub fn config(&self) -> &CloudAccessConfig {
        &self.cfg
    }

    /// One pull, then a sweep of the open connections. False when the pull
    /// failed.
    pub fn tick(&self) -> bool {
        let mut pulls = self.pulls.lock().unwrap_or_else(|p| p.into_inner());
        self.pull(&mut pulls)
    }

    /// [`Self::tick`] with the pull lock held.
    fn pull(&self, pulls: &mut PullState) -> bool {
        pulls.last_started = Some(Instant::now());
        let ok = match self.fetch_members() {
            Ok(members) => {
                self.set_members(members);
                true
            }
            Err(e) => {
                tracing::warn!(
                    "[cloud-access] the member list refresh failed, the last list stays in use: {e}"
                );
                false
            }
        };
        if self.list_usable() {
            self.stale_logged.store(false, Ordering::SeqCst);
        } else if self.loaded() && !self.stale_logged.swap(true, Ordering::SeqCst) {
            tracing::error!(
                "[cloud-access] the member list is older than {} seconds. Every request that needs org access is denied until a refresh succeeds.",
                self.cfg.max_staleness.as_secs()
            );
        }
        self.sweep(unix_now());
        ok
    }

    fn fetch_members(&self) -> Result<HashMap<String, Member>, String> {
        let url = format!("{}/api/fn/listProjectAccessMembers", self.cfg.cloud_url);
        let resp = self
            .agent
            .post(&url)
            .set(
                "Authorization",
                &format!("Bearer {}", self.cfg.project_token),
            )
            .set("Content-Type", "application/json")
            .send_string("{}")
            .map_err(|e| e.to_string())?;
        let body = resp
            .into_string()
            .map_err(|e| format!("listProjectAccessMembers answer not read: {e}"))?;
        parse_member_list(&body)
    }

    /// Check `identity` again after a pull of the member list. The callback
    /// calls this, with `since` set after the code was redeemed, when a user
    /// who has just signed in to Cloud is not in the list: they may have
    /// joined the org after the last pull.
    ///
    /// No pull starts when the list, read under the pull lock, already gives
    /// access (a pull that finished while this call waited added the user),
    /// or when a pull started at or after `since` (it saw the user, or it
    /// failed and sign-ins waiting on it share the result).
    pub fn refresh_for_sign_in(
        &self,
        identity: &AccessIdentity,
        now: i64,
        since: Instant,
    ) -> Result<(), Denial> {
        let mut pulls = self.pulls.lock().unwrap_or_else(|p| p.into_inner());
        let checked = self.check(identity, now);
        if checked.is_ok() || pulls.last_started.is_some_and(|t| t >= since) {
            return checked;
        }
        self.pull(&mut pulls);
        self.check(identity, now)
    }

    /// Replace the member list and record the time.
    pub fn set_members(&self, members: HashMap<String, Member>) {
        let mut feed = self.feed.write().unwrap_or_else(|p| p.into_inner());
        feed.members = members;
        feed.loaded_at = Some(Instant::now());
    }

    /// True once a member list has loaded.
    pub fn loaded(&self) -> bool {
        self.feed
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .loaded_at
            .is_some()
    }

    /// True while the last member list is within the staleness bound.
    pub fn list_usable(&self) -> bool {
        self.feed
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .loaded_at
            .is_some_and(|t| t.elapsed() <= self.cfg.max_staleness)
    }

    /// Does `identity` have access at `now`?
    pub fn check(&self, identity: &AccessIdentity, now: i64) -> Result<(), Denial> {
        if identity.expires_at <= now {
            return Err(Denial::Expired);
        }
        let feed = self.feed.read().unwrap_or_else(|p| p.into_inner());
        if !feed
            .loaded_at
            .is_some_and(|t| t.elapsed() <= self.cfg.max_staleness)
        {
            return Err(Denial::Unavailable);
        }
        let Some(member) = feed.members.get(&identity.user_id) else {
            return Err(Denial::NotMember);
        };
        if member
            .revoked_after
            .is_some_and(|t| identity.issued_at <= t)
        {
            return Err(Denial::Revoked);
        }
        Ok(())
    }

    // --- Cookie -----------------------------------------------------------

    /// A new access cookie value for `user_id`.
    pub fn mint_cookie(&self, user_id: &str, now: i64) -> String {
        let payload = serde_json::json!({
            "v": 1,
            "cloudUserId": user_id,
            "projectId": self.cfg.project_id,
            "iat": now,
            "exp": now + self.cfg.cookie_ttl.as_secs() as i64,
        });
        let payload_b64 = URL_SAFE_NO_PAD.encode(payload.to_string());
        let mac = cookie_mac(self.cfg.secret.as_bytes(), &payload_b64);
        format!("{payload_b64}.{}", URL_SAFE_NO_PAD.encode(mac))
    }

    /// Verify an access cookie value: the MAC (current or previous key, in
    /// constant time), the project, the expiry and the issue time.
    pub fn verify_cookie(&self, value: &str, now: i64) -> Option<AccessIdentity> {
        let (payload_b64, mac_b64) = value.split_once('.')?;
        let mac = URL_SAFE_NO_PAD.decode(mac_b64).ok()?;
        let keys =
            std::iter::once(self.cfg.secret.as_str()).chain(self.cfg.previous_secret.as_deref());
        let mut valid = false;
        for key in keys {
            // Check every key, so the time taken does not show which matched.
            valid |= verify_cookie_mac(key.as_bytes(), payload_b64, &mac);
        }
        if !valid {
            return None;
        }
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Payload {
            v: u32,
            cloud_user_id: String,
            project_id: String,
            iat: i64,
            exp: i64,
        }
        let payload: Payload =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload_b64).ok()?).ok()?;
        if payload.v != 1
            || payload.cloud_user_id.is_empty()
            || payload.project_id != self.cfg.project_id
            || payload.exp <= now
            || payload.iat > now + IAT_SKEW_SECS
            || payload.exp <= payload.iat
        {
            return None;
        }
        Some(AccessIdentity {
            user_id: payload.cloud_user_id,
            issued_at: payload.iat,
            expires_at: payload.exp,
        })
    }

    // --- Leases -----------------------------------------------------------

    /// A lease for a request allowed as `identity` at `now`. It is revoked
    /// when the identity loses access, and at once when the identity lost
    /// access after the gate checked it: a refresh that ran between the
    /// check and this registration has already swept without this lease.
    pub fn register_lease(&self, identity: &AccessIdentity, now: i64) -> ConnectionLease {
        let lease = ConnectionLease::new();
        let mut reg = self.leases.lock().unwrap_or_else(|p| p.into_inner());
        if reg.entries.len() >= reg.prune_at {
            reg.entries.retain(|e| e.lease.upgrade().is_some());
            reg.prune_at = (reg.entries.len() * 2).max(64);
        }
        reg.entries.push(LeaseEntry {
            lease: lease.downgrade(),
            user_id: identity.user_id.clone(),
            issued_at: identity.issued_at,
            expires_at: identity.expires_at,
        });
        drop(reg);
        // The refresh replaces the list before it sweeps, so this check sees
        // any list a sweep that missed the entry above acted on.
        if self.check(identity, now).is_err() {
            lease.revoke();
        }
        lease
    }

    /// Revoke the leases of every identity without access at `now`, and drop
    /// the entries of finished requests. Returns how many were revoked.
    pub fn sweep(&self, now: i64) -> usize {
        let entries = {
            let mut reg = self.leases.lock().unwrap_or_else(|p| p.into_inner());
            std::mem::take(&mut reg.entries)
        };
        let mut keep = Vec::with_capacity(entries.len());
        let mut revoked = 0;
        for entry in entries {
            let Some(lease) = entry.lease.upgrade() else {
                continue;
            };
            let identity = AccessIdentity {
                user_id: entry.user_id.clone(),
                issued_at: entry.issued_at,
                expires_at: entry.expires_at,
            };
            if self.check(&identity, now).is_err() {
                lease.revoke();
                revoked += 1;
            } else {
                keep.push(entry);
            }
        }
        let mut reg = self.leases.lock().unwrap_or_else(|p| p.into_inner());
        // Entries registered during the sweep stay.
        keep.append(&mut reg.entries);
        reg.entries = keep;
        reg.prune_at = (reg.entries.len() * 2).max(64);
        revoked
    }

    // --- Sign-in ----------------------------------------------------------

    /// The control plane page that signs the browser in for `host`. `next`
    /// is informational: the callback returns to the path saved in the state
    /// cookie, not to a value the control plane sends back.
    pub fn sign_in_url(&self, host: &str, next: &str, state: &str) -> String {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("project", &self.cfg.project_id)
            .append_pair("host", host)
            .append_pair("next", safe_next(next))
            .append_pair("state", state)
            .finish();
        format!("{}/app-access?{query}", self.cfg.cloud_url)
    }

    /// Redeem a one-time code with the control plane. Returns the Cloud
    /// user id.
    pub fn redeem(&self, code: &str, host: &str) -> Result<String, RedeemError> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire {
            user_id: String,
            project_id: String,
        }
        let url = format!("{}/api/fn/redeemAppAccessCode", self.cfg.cloud_url);
        let body = serde_json::json!({ "code": code, "host": host }).to_string();
        let resp = match self
            .agent
            .post(&url)
            .set(
                "Authorization",
                &format!("Bearer {}", self.cfg.project_token),
            )
            .set("Content-Type", "application/json")
            .send_string(&body)
        {
            Ok(r) => r,
            Err(ureq::Error::Status(status, _)) if (400..500).contains(&status) => {
                return Err(RedeemError::Rejected(format!("status {status}")));
            }
            Err(e) => return Err(RedeemError::Unavailable(e.to_string())),
        };
        let wire: Wire = resp
            .into_json()
            .map_err(|e| RedeemError::Unavailable(format!("bad redeem answer: {e}")))?;
        if wire.project_id != self.cfg.project_id {
            return Err(RedeemError::Rejected(
                "the code belongs to another project".into(),
            ));
        }
        if wire.user_id.is_empty() {
            return Err(RedeemError::Unavailable("the answer has no user id".into()));
        }
        Ok(wire.user_id)
    }

    // --- Classification ---------------------------------------------------

    /// Decide what to do with a request. Pure apart from reading the member
    /// list.
    pub fn classify(&self, request: &Request, open: &OpenRoutes<'_>, now: i64) -> Gate {
        let method = request.method();
        let url = request.url();
        let path = url.split('?').next().unwrap_or(url);

        if path == CALLBACK_PATH && *method == Method::Get {
            return Gate::Callback;
        }
        // The health probes Fly and rolling deploys use. Exact URLs, as the
        // handlers match them, so a query cannot send the request elsewhere.
        if *method == Method::Get && (url == "/health" || url == "/health/ready") {
            if url == "/health/ready" && !self.list_usable() {
                return Gate::NotReady;
            }
            return Gate::Open;
        }
        if let Some(token) = bearer(request) {
            if open
                .admin_token
                .is_some_and(|t| pylon_auth::constant_time_eq(token.as_bytes(), t.as_bytes()))
            {
                return Gate::Open;
            }
            // The metrics token is read-only: only the GET routes whose
            // handlers accept it (and check it again), and the deep health
            // probe the control plane runs.
            if *method == Method::Get
                && (url == "/metrics"
                    || url == "/health/deep"
                    || is_plain_path_under(path, "/admin/"))
                && open
                    .metrics_token
                    .is_some_and(|t| pylon_auth::constant_time_eq(token.as_bytes(), t.as_bytes()))
            {
                return Gate::Open;
            }
        }
        // Machine-to-machine shard calls, signed with the cluster key.
        if *method == Method::Post && url == "/_pylon/shards/op" {
            return Gate::Open;
        }
        // Stripe, verified by the runtime with the webhook secret.
        if *method == Method::Post && url == "/api/billing/webhook" {
            return Gate::Open;
        }
        // An action the app marked `webhook: true`. The name is read the way
        // the router reads it.
        if let Some(rest) = url.strip_prefix("/api/webhooks/") {
            let name = rest.split('?').next().unwrap_or(rest);
            if !name.is_empty() && (open.is_webhook)(name) {
                return Gate::Open;
            }
        }
        // Sign in with Apple posts its callback cross-site (form_post), and a
        // SameSite=Lax cookie does not come with it. The response only sets
        // an app session and redirects; the next request is gated.
        if *method == Method::Post
            && path == "/api/auth/callback/apple"
            && header(request, "Content-Type").is_some_and(|ct| {
                ct.to_ascii_lowercase()
                    .starts_with("application/x-www-form-urlencoded")
            })
        {
            return Gate::Open;
        }
        if *method == Method::Options {
            return Gate::Preflight;
        }
        if !self.list_usable() {
            return Gate::Unavailable;
        }
        if let Some(identity) = cookie_values(request, ACCESS_COOKIE)
            .filter_map(|v| self.verify_cookie(v, now))
            .find(|id| self.check(id, now).is_ok())
        {
            return Gate::Member(identity);
        }
        if is_navigation(request) {
            let host = request_host(request);
            if let Some(public) = &self.cfg.public_url {
                let public_host = url::Url::parse(public)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
                let bare = host.split(':').next().unwrap_or("");
                if bare.ends_with(".fly.dev") && public_host.as_deref() != Some(bare) {
                    return Gate::ToPublicUrl(format!("{public}{}", safe_next(url)));
                }
            }
            return Gate::SignIn;
        }
        Gate::Required
    }
}

/// What the routes that stay open need to know.
pub struct OpenRoutes<'a> {
    /// `PYLON_ADMIN_TOKEN`.
    pub admin_token: Option<&'a str>,
    /// `PYLON_METRICS_TOKEN`.
    pub metrics_token: Option<&'a str>,
    /// True for an action marked `webhook: true`.
    pub is_webhook: &'a dyn Fn(&str) -> bool,
}

/// The gate's decision for one request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gate {
    /// A route that stays open: a health probe, an operator bearer, a signed
    /// machine call, a webhook, or the Apple form_post callback.
    Open,
    /// A member with a valid cookie.
    Member(AccessIdentity),
    /// A CORS preflight. Answered by the gate with headers only.
    Preflight,
    /// The sign-in callback.
    Callback,
    /// `/health/ready` before the first member list loads.
    NotReady,
    /// A page request without access: send it to the control plane.
    SignIn,
    /// A page request on a `*.fly.dev` host: send it to the public URL.
    ToPublicUrl(String),
    /// Any other request without access: 401.
    Required,
    /// No usable member list: 503.
    Unavailable,
}

// ---------------------------------------------------------------------------
// Request helpers
// ---------------------------------------------------------------------------

fn header<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|h| h.field.equiv(name))
        .map(|h| h.value.as_str())
}

fn bearer(request: &Request) -> Option<&str> {
    let value = header(request, "Authorization")?;
    let (scheme, token) = value.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("Bearer") && !token.is_empty()).then_some(token)
}

/// True when `path` starts with `prefix` and has no empty, `.` or `..`
/// segment, no backslash and no percent-encoded dot, slash or backslash. A
/// route opened by prefix then cannot name a path outside the prefix.
fn is_plain_path_under(path: &str, prefix: &str) -> bool {
    if !path.starts_with(prefix) || path.contains('\\') {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    if ["%2e", "%2f", "%5c"].iter().any(|e| lower.contains(e)) {
        return false;
    }
    let segments: Vec<&str> = path[1..].split('/').collect();
    let last = segments.len() - 1;
    segments
        .iter()
        .enumerate()
        .all(|(i, seg)| (i == last || !seg.is_empty()) && *seg != "." && *seg != "..")
}

/// Every value of the cookie `name`, in header order.
pub fn cookie_values<'a>(
    request: &'a Request,
    name: &'a str,
) -> impl Iterator<Item = &'a str> + 'a {
    cookie_pairs(request).filter_map(move |(k, v)| (k == name).then_some(v))
}

/// A page load: GET or HEAD that asks for HTML and is not a WebSocket
/// upgrade.
pub fn is_navigation(request: &Request) -> bool {
    matches!(request.method(), Method::Get | Method::Head)
        && header(request, "Upgrade").is_none()
        && header(request, "Accept")
            .is_some_and(|v| v.contains("text/html") || v.contains("application/xhtml"))
}

/// The host the browser sent the request to: the `Host` header, lowercase,
/// port kept. The access cookie is a `__Host-` cookie, so the browser binds
/// it to this host. `X-Forwarded-Host` is client input on Fly and is not
/// read.
pub fn request_host(request: &Request) -> String {
    header(request, "Host")
        .map(|h| h.trim().to_ascii_lowercase())
        .unwrap_or_default()
}

/// `url` when it is a path on this host, else `/`. Refuses `//host`,
/// `/\host`, absolute URLs and control characters, so a redirect to it
/// cannot leave the host.
pub fn safe_next(url: &str) -> &str {
    let ok = url.starts_with('/')
        && !url.starts_with("//")
        && !url.starts_with("/\\")
        && url.len() <= MAX_NEXT_LEN
        && !url.bytes().any(|b| b < 0x20 || b == 0x7f || b == b'\\');
    if ok {
        url
    } else {
        "/"
    }
}

/// A new CSPRNG nonce, 64 hex characters.
pub fn new_nonce() -> String {
    use rand::RngCore as _;
    let mut raw = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut raw);
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

/// The state cookie name for the sign-in with `nonce`. `None` when
/// `nonce` is not 64 hex characters.
pub fn state_cookie_name(nonce: &str) -> Option<String> {
    (nonce.len() == 64 && nonce.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| format!("{STATE_COOKIE}_{}", &nonce[..STATE_NAME_NONCE_LEN]))
}

/// The state cookie value for a sign-in that started at `now` from `next`.
pub fn state_cookie_value(nonce: &str, next: &str, now: i64) -> String {
    format!("{nonce}.{now}.{}", URL_SAFE_NO_PAD.encode(safe_next(next)))
}

/// The path to go back to when `value` is the state cookie of the sign-in
/// with nonce `state` and has not expired.
pub fn read_state_cookie(value: &str, state: &str, now: i64) -> Option<String> {
    let (nonce, next) = parse_state_entry(value, now)?;
    pylon_auth::constant_time_eq(nonce.as_bytes(), state.as_bytes()).then_some(next)
}

/// The state cookies to clear when a new sign-in starts: the ones that are
/// expired or not valid, and the oldest valid ones above
/// [`MAX_STATE_COOKIES`] - 1, so the new one keeps the count at the cap.
/// `cookies` are the request's `(name, value)` pairs.
pub fn state_cookies_to_clear<'a>(
    cookies: impl Iterator<Item = (&'a str, &'a str)>,
    now: i64,
) -> Vec<String> {
    let prefix = format!("{STATE_COOKIE}_");
    let mut clear = Vec::new();
    let mut valid = Vec::new();
    for (name, value) in cookies.filter(|(name, _)| name.starts_with(&prefix)) {
        let issued = parse_state_entry(value, now)
            .filter(|(nonce, _)| state_cookie_name(nonce).as_deref() == Some(name))
            .and_then(|_| value.split('.').nth(1)?.parse::<i64>().ok());
        match issued {
            Some(issued) => valid.push((issued, name)),
            None => clear.push(name.to_string()),
        }
    }
    valid.sort_by_key(|v| std::cmp::Reverse(v.0));
    clear.extend(
        valid
            .into_iter()
            .skip(MAX_STATE_COOKIES - 1)
            .map(|(_, name)| name.to_string()),
    );
    clear.sort();
    clear.dedup();
    clear
}

/// Every `(name, value)` cookie pair of the request, in header order.
pub fn cookie_pairs(request: &Request) -> impl Iterator<Item = (&str, &str)> {
    request
        .headers()
        .iter()
        .filter(|h| h.field.equiv("Cookie"))
        .flat_map(|h| h.value.as_str().split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
}

/// `(nonce, next)` of a state entry issued within [`STATE_TTL_SECS`].
fn parse_state_entry(entry: &str, now: i64) -> Option<(&str, String)> {
    let mut parts = entry.splitn(3, '.');
    let (nonce, issued, next_b64) = (parts.next()?, parts.next()?, parts.next()?);
    let issued: i64 = issued.parse().ok()?;
    if nonce.len() != 64
        || !nonce.bytes().all(|b| b.is_ascii_hexdigit())
        || issued > now + IAT_SKEW_SECS
        || now - issued > STATE_TTL_SECS as i64
    {
        return None;
    }
    let next = String::from_utf8(URL_SAFE_NO_PAD.decode(next_b64).ok()?).ok()?;
    Some((nonce, safe_next(&next).to_string()))
}

fn cookie_mac(key: &[u8], payload_b64: &str) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(COOKIE_MAC_CONTEXT);
    mac.update(payload_b64.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn verify_cookie_mac(key: &[u8], payload_b64: &str, tag: &[u8]) -> bool {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(COOKIE_MAC_CONTEXT);
    mac.update(payload_b64.as_bytes());
    // `verify_slice` compares in constant time.
    mac.verify_slice(tag).is_ok()
}

/// Parse a `listProjectAccessMembers` answer:
/// `{ "userIds": [..], "revokedAfter": { "<userId>": <unix seconds> } }`.
/// `revokedAfter` is optional and may name users that are not in `userIds`.
pub fn parse_member_list(body: &str) -> Result<HashMap<String, Member>, String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Wire {
        user_ids: Vec<String>,
        #[serde(default)]
        revoked_after: HashMap<String, i64>,
    }
    let wire: Wire = serde_json::from_str(body)
        .map_err(|e| format!("bad listProjectAccessMembers answer: {e}"))?;
    Ok(wire
        .user_ids
        .into_iter()
        .filter(|id| !id.is_empty())
        .map(|id| {
            let member = Member {
                revoked_after: wire.revoked_after.get(&id).copied(),
            };
            (id, member)
        })
        .collect())
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_transport::{Header, TestRequest};

    const SECRET: &str = "0123456789abcdef0123456789abcdef-current";
    const OLD_SECRET: &str = "0123456789abcdef0123456789abcdef-previous";

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    fn full_env() -> Vec<(&'static str, &'static str)> {
        vec![
            ("PYLON_CLOUD_ACCESS", "org"),
            ("PYLON_CLOUD_URL", "https://cloud.example.com/"),
            ("PYLON_PROJECT_ID", "proj_1"),
            ("PYLON_DOMAINS_TOKEN", "tok"),
            ("PYLON_CLOUD_ACCESS_SECRET", SECRET),
            ("PYLON_PUBLIC_URL", "https://acme.stack0.app"),
        ]
    }

    fn access() -> CloudAccess {
        let cfg = CloudAccessConfig::from_lookup(env(&full_env()))
            .unwrap()
            .unwrap();
        CloudAccess::new(cfg)
    }

    fn members(ids: &[&str]) -> HashMap<String, Member> {
        ids.iter()
            .map(|id| {
                (
                    id.to_string(),
                    Member {
                        revoked_after: None,
                    },
                )
            })
            .collect()
    }

    fn req(method: Method, url: &str, headers: &[(&str, &str)]) -> Request {
        let mut r = TestRequest::new().with_method(method).with_path(url);
        for (k, v) in headers {
            r = r.with_header(Header::from_bytes(*k, *v).unwrap());
        }
        r.into()
    }

    fn no_open() -> OpenRoutes<'static> {
        OpenRoutes {
            admin_token: Some("admin-secret"),
            metrics_token: Some("metrics-secret"),
            is_webhook: &|name| name == "stripeEvents",
        }
    }

    #[test]
    fn unset_means_off() {
        assert!(CloudAccessConfig::from_lookup(env(&[])).unwrap().is_none());
        assert!(
            CloudAccessConfig::from_lookup(env(&[("PYLON_CLOUD_ACCESS", " ")]))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn boot_refuses_incomplete_or_unknown_settings() {
        for drop in [
            "PYLON_CLOUD_URL",
            "PYLON_PROJECT_ID",
            "PYLON_DOMAINS_TOKEN",
            "PYLON_CLOUD_ACCESS_SECRET",
        ] {
            let pairs: Vec<_> = full_env().into_iter().filter(|(k, _)| *k != drop).collect();
            let err = CloudAccessConfig::from_lookup(env(&pairs)).unwrap_err();
            assert!(err.contains(drop), "{drop}: {err}");
        }
        let mut pairs = full_env();
        pairs[0] = ("PYLON_CLOUD_ACCESS", "off");
        assert!(CloudAccessConfig::from_lookup(env(&pairs)).is_err());
        let mut pairs = full_env();
        pairs[1] = ("PYLON_CLOUD_URL", "http://cloud.example.com");
        assert!(CloudAccessConfig::from_lookup(env(&pairs)).is_err());
        let mut pairs = full_env();
        pairs[4] = ("PYLON_CLOUD_ACCESS_SECRET", "short");
        assert!(CloudAccessConfig::from_lookup(env(&pairs)).is_err());
        let mut pairs = full_env();
        pairs[1] = ("PYLON_CLOUD_URL", "http://127.0.0.1:9999");
        assert!(CloudAccessConfig::from_lookup(env(&pairs))
            .unwrap()
            .is_some());
    }

    #[test]
    fn cookie_round_trips_and_rejects_tampering() {
        let a = access();
        let now = 1_800_000_000;
        let v = a.mint_cookie("user_1", now);
        let id = a.verify_cookie(&v, now).unwrap();
        assert_eq!(id.user_id, "user_1");
        assert_eq!(id.issued_at, now);

        // A flipped MAC byte.
        let (payload, mac) = v.split_once('.').unwrap();
        let mut mac = URL_SAFE_NO_PAD.decode(mac).unwrap();
        mac[0] ^= 1;
        let forged = format!("{payload}.{}", URL_SAFE_NO_PAD.encode(&mac));
        assert!(a.verify_cookie(&forged, now).is_none());

        // A payload for another user with the old MAC.
        let other = URL_SAFE_NO_PAD.encode(
            serde_json::json!({"v":1,"cloudUserId":"user_2","projectId":"proj_1","iat":now,"exp":now+100})
                .to_string(),
        );
        let (_, mac) = v.split_once('.').unwrap();
        assert!(a.verify_cookie(&format!("{other}.{mac}"), now).is_none());

        // Expired, and issued in the future.
        assert!(a
            .verify_cookie(&v, now + COOKIE_TTL.as_secs() as i64)
            .is_none());
        let future = a.mint_cookie("user_1", now + 3600);
        assert!(a.verify_cookie(&future, now).is_none());

        // Garbage.
        for bad in ["", ".", "abc", "a.b", &format!("{payload}.")] {
            assert!(a.verify_cookie(bad, now).is_none(), "{bad}");
        }
    }

    #[test]
    fn cookie_for_another_project_is_rejected() {
        let a = access();
        let mut pairs = full_env();
        pairs[2] = ("PYLON_PROJECT_ID", "proj_2");
        let b = CloudAccess::new(
            CloudAccessConfig::from_lookup(env(&pairs))
                .unwrap()
                .unwrap(),
        );
        let now = 1_800_000_000;
        assert!(a
            .verify_cookie(&b.mint_cookie("user_1", now), now)
            .is_none());
    }

    #[test]
    fn previous_key_verifies_but_never_signs() {
        let now = 1_800_000_000;
        let mut old_pairs = full_env();
        old_pairs[4] = ("PYLON_CLOUD_ACCESS_SECRET", OLD_SECRET);
        let old = CloudAccess::new(
            CloudAccessConfig::from_lookup(env(&old_pairs))
                .unwrap()
                .unwrap(),
        );
        let old_cookie = old.mint_cookie("user_1", now);

        let mut pairs = full_env();
        pairs.push(("PYLON_CLOUD_ACCESS_SECRET_PREVIOUS", OLD_SECRET));
        let rotated = CloudAccess::new(
            CloudAccessConfig::from_lookup(env(&pairs))
                .unwrap()
                .unwrap(),
        );
        assert!(rotated.verify_cookie(&old_cookie, now).is_some());
        let new_cookie = rotated.mint_cookie("user_1", now);
        assert!(old.verify_cookie(&new_cookie, now).is_none());
        // Without the previous key, the old cookie fails.
        assert!(access().verify_cookie(&old_cookie, now).is_none());
    }

    #[test]
    fn check_follows_the_member_list() {
        let a = access();
        let now = unix_now();
        let id = a.verify_cookie(&a.mint_cookie("user_1", now), now).unwrap();
        assert_eq!(a.check(&id, now), Err(Denial::Unavailable));
        a.set_members(members(&["user_1"]));
        assert_eq!(a.check(&id, now), Ok(()));
        a.set_members(members(&["user_2"]));
        assert_eq!(a.check(&id, now), Err(Denial::NotMember));
        let mut m = members(&["user_1"]);
        m.get_mut("user_1").unwrap().revoked_after = Some(now);
        a.set_members(m);
        assert_eq!(a.check(&id, now), Err(Denial::Revoked));
        let mut m = members(&["user_1"]);
        m.get_mut("user_1").unwrap().revoked_after = Some(now - 1);
        a.set_members(m);
        assert_eq!(a.check(&id, now), Ok(()));
        assert_eq!(a.check(&id, id.expires_at), Err(Denial::Expired));
    }

    #[test]
    fn stale_list_denies() {
        let mut cfg = CloudAccessConfig::from_lookup(env(&full_env()))
            .unwrap()
            .unwrap();
        cfg.max_staleness = Duration::from_millis(50);
        let a = CloudAccess::new(cfg);
        a.set_members(members(&["user_1"]));
        let now = unix_now();
        let id = a.verify_cookie(&a.mint_cookie("user_1", now), now).unwrap();
        assert_eq!(a.check(&id, now), Ok(()));
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(a.check(&id, now), Err(Denial::Unavailable));
        assert!(!a.list_usable());
        assert!(a.loaded());
        // A stale list is not ready, so the proxy stops routing here.
        let open = no_open();
        assert_eq!(
            a.classify(&req(Method::Get, "/health/ready", &[]), &open, now),
            Gate::NotReady
        );
    }

    #[test]
    fn sweep_revokes_leases_of_removed_members_only() {
        let a = access();
        a.set_members(members(&["user_1", "user_2"]));
        let now = unix_now();
        let id1 = a.verify_cookie(&a.mint_cookie("user_1", now), now).unwrap();
        let id2 = a.verify_cookie(&a.mint_cookie("user_2", now), now).unwrap();
        let l1 = a.register_lease(&id1, now);
        let l2 = a.register_lease(&id2, now);
        assert_eq!(a.sweep(now), 0);
        a.set_members(members(&["user_2"]));
        assert_eq!(a.sweep(now), 1);
        assert!(l1.is_revoked());
        assert!(!l2.is_revoked());
        // Expiry revokes too.
        assert_eq!(a.sweep(id2.expires_at), 1);
        assert!(l2.is_revoked());
        // Dropped leases leave the registry.
        drop((l1, l2));
        assert_eq!(a.sweep(now), 0);
        assert!(a.leases.lock().unwrap().entries.is_empty());
    }

    #[test]
    fn member_list_wire_format() {
        let m = parse_member_list(
            r#"{"userIds":["u1","u2",""],"revokedAfter":{"u2":1800000000,"gone":5}}"#,
        )
        .unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m["u1"].revoked_after, None);
        assert_eq!(m["u2"].revoked_after, Some(1_800_000_000));
        assert!(!m.contains_key("gone"));
        let m = parse_member_list(r#"{"userIds":[]}"#).unwrap();
        assert!(m.is_empty());
        // A missing or malformed list is an error: the last list stays and
        // ages toward the staleness bound.
        for bad in [
            "",
            "{}",
            r#"{"members":[{"userId":"u1"}]}"#,
            r#"{"userIds":"u1"}"#,
            r#"{"userIds":["u1"],"revokedAfter":{"u1":"soon"}}"#,
        ] {
            assert!(parse_member_list(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn sign_in_url_carries_project_host_next_and_state() {
        let a = access();
        let url = a.sign_in_url("acme.stack0.app", "/inbox?tab=2", "nonce1");
        let parsed = url::Url::parse(&url).unwrap();
        assert_eq!(
            parsed.origin().ascii_serialization(),
            "https://cloud.example.com"
        );
        assert_eq!(parsed.path(), "/app-access");
        let q: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
        assert_eq!(q["project"], "proj_1");
        assert_eq!(q["host"], "acme.stack0.app");
        assert_eq!(q["next"], "/inbox?tab=2");
        assert_eq!(q["state"], "nonce1");
        let url = a.sign_in_url("acme.stack0.app", "//evil.com", "n");
        let q: HashMap<String, String> = url::Url::parse(&url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        assert_eq!(q["next"], "/");
    }

    #[test]
    fn request_host_reads_host_only() {
        let r = req(
            Method::Get,
            "/",
            &[
                ("Host", "Acme.Stack0.app"),
                ("X-Forwarded-Host", "evil.example"),
            ],
        );
        assert_eq!(request_host(&r), "acme.stack0.app");
        let r = req(Method::Get, "/", &[("X-Forwarded-Host", "evil.example")]);
        assert_eq!(request_host(&r), "");
    }

    #[test]
    fn next_and_state_stay_on_the_host() {
        for (input, want) in [
            ("/", "/"),
            ("/a/b?c=d", "/a/b?c=d"),
            ("//evil.com", "/"),
            ("/\\evil.com", "/"),
            ("https://evil.com/", "/"),
            ("http://acme.stack0.app/x", "/"),
            ("", "/"),
            ("/a\r\nSet-Cookie: x", "/"),
            ("/a\\b", "/"),
        ] {
            assert_eq!(safe_next(input), want, "{input:?}");
        }
        let nonce = new_nonce();
        assert_eq!(nonce.len(), 64);
        let now = 1_800_000_000;
        let cookie = state_cookie_value(&nonce, "/inbox?x=1", now);
        assert_eq!(
            read_state_cookie(&cookie, &nonce, now).as_deref(),
            Some("/inbox?x=1")
        );
        assert!(read_state_cookie(&cookie, &new_nonce(), now).is_none());
        assert!(read_state_cookie(&cookie, "", now).is_none());
        // Expired.
        assert!(read_state_cookie(&cookie, &nonce, now + STATE_TTL_SECS as i64 + 1).is_none());
        // A state cookie that carries an off-host path is reduced to `/`.
        let crafted = format!("{nonce}.{now}.{}", URL_SAFE_NO_PAD.encode("//evil.com"));
        assert_eq!(
            read_state_cookie(&crafted, &nonce, now).as_deref(),
            Some("/")
        );
        // Names come only from a 64-hex nonce.
        assert_eq!(
            state_cookie_name(&nonce).unwrap(),
            format!("{STATE_COOKIE}_{}", &nonce[..16])
        );
        assert!(state_cookie_name("abc").is_none());
        assert!(state_cookie_name(&"g".repeat(64)).is_none());
    }

    #[test]
    fn sign_ins_in_two_tabs_stay_independent() {
        let now = 1_800_000_000;
        let (n1, n2) = (new_nonce(), new_nonce());
        // Two tabs start a sign-in with the same cookies: each gets its own
        // cookie, and neither clears the other's.
        let (name1, name2) = (
            state_cookie_name(&n1).unwrap(),
            state_cookie_name(&n2).unwrap(),
        );
        assert_ne!(name1, name2);
        let v1 = state_cookie_value(&n1, "/a", now);
        let v2 = state_cookie_value(&n2, "/b", now);
        let jar = [(name1.as_str(), v1.as_str()), (name2.as_str(), v2.as_str())];
        assert!(state_cookies_to_clear(jar.iter().copied(), now + 1).is_empty());
        assert_eq!(read_state_cookie(&v1, &n1, now + 2).as_deref(), Some("/a"));
        assert_eq!(read_state_cookie(&v2, &n2, now + 2).as_deref(), Some("/b"));
        assert!(read_state_cookie(&v1, &n2, now + 2).is_none());

        // A new sign-in keeps at most MAX_STATE_COOKIES; the oldest go, and
        // expired, malformed or misnamed ones go too.
        let cookies: Vec<(String, String)> = (0..7)
            .map(|i| {
                let n = new_nonce();
                (
                    state_cookie_name(&n).unwrap(),
                    state_cookie_value(&n, "/", now + i),
                )
            })
            .collect();
        let mut jar: Vec<(&str, &str)> = cookies
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_str()))
            .collect();
        let old = new_nonce();
        let old_name = state_cookie_name(&old).unwrap();
        let old_value = state_cookie_value(&old, "/", now - STATE_TTL_SECS as i64 - 1);
        let other_name = state_cookie_name(&new_nonce()).unwrap();
        jar.push((&old_name, &old_value));
        jar.push((&other_name, &cookies[6].1));
        jar.push((STATE_COOKIE, "x"));
        jar.push(("unrelated", "y"));
        let mut want: Vec<String> = cookies[..3].iter().map(|(n, _)| n.clone()).collect();
        want.push(old_name.clone());
        want.push(other_name.clone());
        want.sort();
        assert_eq!(state_cookies_to_clear(jar.into_iter(), now + 7), want);
    }

    #[test]
    fn a_member_list_thread_that_cannot_start_fails_the_start() {
        let cfg = CloudAccessConfig::from_lookup(env(&full_env()))
            .unwrap()
            .unwrap();
        // A stack the OS cannot map: the thread does not start.
        let thread = std::thread::Builder::new().stack_size(1 << 62);
        let err = CloudAccess::start_on(cfg, thread)
            .err()
            .expect("start fails");
        assert!(err.contains("member list thread"), "{err}");
    }

    #[test]
    fn a_lease_registered_after_a_removal_is_revoked_at_once() {
        let a = access();
        let now = unix_now();
        a.set_members(members(&["user_1"]));
        let id = a.verify_cookie(&a.mint_cookie("user_1", now), now).unwrap();
        // The gate checked `id`; then a refresh removed the user and swept
        // before the lease was registered.
        a.set_members(members(&[]));
        assert_eq!(a.sweep(now), 0);
        let lease = a.register_lease(&id, now);
        assert!(lease.is_revoked());
        a.set_members(members(&["user_1"]));
        assert!(!a.register_lease(&id, now).is_revoked());
    }

    #[test]
    fn classify_routes() {
        let a = access();
        let open = no_open();
        let now = unix_now();
        let html = ("Accept", "text/html");

        // Before the first list: health stays open, readiness waits.
        assert_eq!(
            a.classify(&req(Method::Get, "/health", &[]), &open, now),
            Gate::Open
        );
        assert_eq!(
            a.classify(&req(Method::Get, "/health/ready", &[]), &open, now),
            Gate::NotReady
        );
        assert_eq!(
            a.classify(&req(Method::Get, "/", &[html]), &open, now),
            Gate::Unavailable
        );
        a.set_members(members(&["user_1"]));

        assert_eq!(
            a.classify(&req(Method::Get, "/health/ready", &[]), &open, now),
            Gate::Open
        );
        // Gated: the deep probe, a query on a probe, other methods.
        for (m, u) in [
            (Method::Get, "/health/deep"),
            (Method::Get, "/health?x=1"),
            (Method::Post, "/health"),
            (Method::Get, "/metrics"),
            (Method::Get, "/_pylon/shards/op"),
            (Method::Get, "/api/billing/webhook"),
            (Method::Post, "/api/webhooks/notAWebhook"),
            (Method::Post, "/api/webhooks/"),
            (Method::Get, "/api/auth/callback/apple"),
            (Method::Post, "/api/auth/callback/google"),
        ] {
            assert_eq!(
                a.classify(&req(m.clone(), u, &[]), &open, now),
                Gate::Required,
                "{u}"
            );
        }
        // JSON POST to the Apple callback is the SDK flow: gated.
        assert_eq!(
            a.classify(
                &req(
                    Method::Post,
                    "/api/auth/callback/apple",
                    &[("Content-Type", "application/json")]
                ),
                &open,
                now
            ),
            Gate::Required
        );
        // Open.
        for (m, u, h) in [
            (Method::Post, "/_pylon/shards/op", vec![]),
            (Method::Post, "/api/billing/webhook", vec![]),
            (Method::Post, "/api/webhooks/stripeEvents", vec![]),
            (
                Method::Get,
                "/api/webhooks/stripeEvents?challenge=1",
                vec![],
            ),
            (
                Method::Post,
                "/api/auth/callback/apple",
                vec![("Content-Type", "application/x-www-form-urlencoded")],
            ),
            (
                Method::Get,
                "/",
                vec![("Authorization", "Bearer admin-secret")],
            ),
            (
                Method::Post,
                "/api/fn/x",
                vec![("Authorization", "Bearer admin-secret")],
            ),
            (
                Method::Get,
                "/metrics",
                vec![("Authorization", "Bearer metrics-secret")],
            ),
            (
                Method::Get,
                "/admin/entities",
                vec![("Authorization", "Bearer metrics-secret")],
            ),
        ] {
            assert_eq!(
                a.classify(&req(m.clone(), u, &h), &open, now),
                Gate::Open,
                "{u}"
            );
        }
        assert_eq!(
            a.classify(
                &req(
                    Method::Get,
                    "/health/deep",
                    &[("Authorization", "Bearer metrics-secret")]
                ),
                &open,
                now
            ),
            Gate::Open
        );
        // The metrics token opens nothing else, and a prefix route cannot
        // name a path outside its prefix.
        for (m, u) in [
            (Method::Get, "/"),
            (Method::Post, "/admin/operators"),
            (Method::Get, "/api/fn/x"),
            (Method::Get, "/admin/../inbox"),
            (Method::Get, "/admin/./../inbox"),
            (Method::Get, "/admin//inbox"),
            (Method::Get, "/admin/%2e%2e/inbox"),
            (Method::Get, "/admin/%2E%2E%2Finbox"),
            (Method::Get, "/admin/..\\inbox"),
            (Method::Get, "/adminx"),
        ] {
            let r = req(m, u, &[("Authorization", "Bearer metrics-secret")]);
            assert_eq!(a.classify(&r, &open, now), Gate::Required, "{u}");
        }
        // Only the admin and metrics tokens are operator credentials. Any
        // other bearer, on any route, is a request without access.
        for (m, u) in [
            (Method::Get, "/_pylon/connections"),
            (Method::Put, "/_pylon/connections/github"),
            (Method::Get, "/_pylon/dev/diagnostics"),
            (Method::Put, "/_pylon/dev/files/functions/a.ts"),
        ] {
            let r = req(m, u, &[("Authorization", "Bearer some-other-token")]);
            assert_eq!(a.classify(&r, &open, now), Gate::Required, "{u}");
        }
        // A wrong bearer, and an operator token sent as a cookie.
        assert_eq!(
            a.classify(
                &req(Method::Get, "/api/x", &[("Authorization", "Bearer nope")]),
                &open,
                now
            ),
            Gate::Required
        );
        assert_eq!(
            a.classify(
                &req(
                    Method::Get,
                    "/api/x",
                    &[("Cookie", "__Host-pylon_cloud_access=admin-secret")]
                ),
                &open,
                now
            ),
            Gate::Required
        );

        assert_eq!(
            a.classify(&req(Method::Options, "/api/x", &[]), &open, now),
            Gate::Preflight
        );
        assert_eq!(
            a.classify(
                &req(Method::Get, "/_pylon/cloud-access/callback?code=1", &[]),
                &open,
                now
            ),
            Gate::Callback
        );
        assert_eq!(
            a.classify(&req(Method::Get, "/inbox", &[html]), &open, now),
            Gate::SignIn
        );
        assert_eq!(
            a.classify(
                &req(
                    Method::Get,
                    "/inbox?a=1",
                    &[html, ("Host", "pylon-acme.fly.dev")]
                ),
                &open,
                now
            ),
            Gate::ToPublicUrl("https://acme.stack0.app/inbox?a=1".into())
        );
        // A WebSocket upgrade is never a page load.
        assert_eq!(
            a.classify(
                &req(
                    Method::Get,
                    "/api/sync/ws",
                    &[html, ("Upgrade", "websocket")]
                ),
                &open,
                now
            ),
            Gate::Required
        );

        // A member.
        let cookie = format!(
            "theme=dark; {ACCESS_COOKIE}={}",
            a.mint_cookie("user_1", now)
        );
        match a.classify(
            &req(Method::Get, "/api/x", &[("Cookie", &cookie)]),
            &open,
            now,
        ) {
            Gate::Member(id) => assert_eq!(id.user_id, "user_1"),
            other => panic!("{other:?}"),
        }
        // A non-member with a valid cookie.
        let cookie = format!("{ACCESS_COOKIE}={}", a.mint_cookie("user_9", now));
        assert_eq!(
            a.classify(
                &req(Method::Get, "/api/x", &[("Cookie", &cookie)]),
                &open,
                now
            ),
            Gate::Required
        );
    }
}
