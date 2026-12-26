//! In-process token-bucket rate limiter for auth endpoints.
//!
//! Sized for the auth surface specifically: small key space (per-IP
//! and per-account, not per-(IP, route)), short windows, fixed
//! defaults that match Better-Auth's posture. Apps that need
//! cluster-wide rate limits across multiple replicas should put a
//! reverse proxy in front (Cloudflare / Caddy / nginx limit_req).
//!
//! Two scopes:
//!   - **per-IP**: blanket cap on auth attempts from a single client.
//!     Stops trivial credential-stuffing from one box.
//!   - **per-account**: caps attempts against a single
//!     email/user_id/phone — slower than per-IP but harder to bypass
//!     (an attacker who rotates IPs still hits the per-account cap).
//!
//! Limits are tuned to be invisible to humans (1 retry/s leaves you
//! plenty of headroom) but make brute force impractical.

use std::collections::HashMap;
use std::sync::Mutex;

type Counters = Mutex<HashMap<(AuthBucket, String), Counter>>;

/// Auth endpoint families with distinct rate limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuthBucket {
    /// `/api/auth/password/login`, `/api/auth/password/change`,
    /// `/api/auth/totp/*` and the proof of `/api/auth/email/change/request` —
    /// credential guesses. Strictest cap.
    Login,
    /// `/api/auth/magic-link/send`, `/api/auth/magic/send`,
    /// `/api/auth/password/reset/request`, `/api/auth/phone/send-code`,
    /// `/api/auth/email/change/*` — sends an email/SMS. Caps email-bombing.
    /// The two code routes for sign-in count per IP only:
    /// [`crate::code_policy`] spaces out the codes to one address.
    Send,
    /// `/api/auth/password/register` — creates a user and sends one email.
    /// The account key is the address. Looser than `Send` per IP: people
    /// behind one office or event network sign up at the same time.
    SignUp,
    /// `/api/auth/passkey/login/finish`, `/api/auth/siwe/verify`,
    /// `/api/auth/magic/verify`, `/api/auth/email/verify`,
    /// `/api/auth/phone/verify` — public verify endpoints. Caps signature
    /// fuzzing, and code guesses spread over many addresses.
    Verify,
    /// `/api/auth/siwe/nonce` — public endpoint that allocates a
    /// per-address slot in the in-process `NonceStore`. Without a
    /// cap, an attacker can grow the map unbounded by issuing
    /// nonces for fresh random addresses (each one is ~64 bytes
    /// that survive past TTL by design for nonce-bombing
    /// protection; the background sweeper only evicts after a
    /// grace window).
    NonceIssue,
    /// `/api/auth/guest`, `/api/auth/anonymous` — mint a guest session
    /// with no credential at all. Without a cap one client can create
    /// unlimited sessions (and guest user ids), which also uses up any
    /// per-app guest quota for everyone else. Per-IP only: a guest has
    /// no account to key on.
    GuestIssue,
    /// `/api/auth/passkey/login/begin` — public endpoint that stores a
    /// challenge in the in-process `PasskeyStore` for five minutes.
    /// Per-IP only: login begin has no account yet.
    ChallengeIssue,
    /// `POST /api/auth/orgs/:id/invites` — a signed-in user sends mail to an
    /// address they choose. The account key is the sender. Looser than
    /// `Send`: a team is invited in one sitting.
    Invite,
}

impl AuthBucket {
    /// `(per_ip_limit_per_min, per_account_limit_per_hour)`.
    ///
    /// Defaults are deliberately tight (Better-Auth-equivalent). Each cap
    /// is overridable per deployment via env — automated evals, load
    /// tests, and shared-NAT setups legitimately exceed the single-user
    /// shape. `0`/invalid values are ignored (the default stays), so a
    /// typo can't disable a limiter. Read per auth attempt, not per
    /// request — auth attempts are rare enough that the env syscall is
    /// irrelevant, and it means a `fly machine update -e` takes effect
    /// on restart with no code path invalidated.
    fn caps(&self) -> (u32, u32) {
        let (ip_env, acct_env, ip_default, acct_default) = match self {
            // 5 logins/min/IP, 30/hr/account.
            Self::Login => (
                "PYLON_AUTH_LOGIN_IP_PER_MIN",
                "PYLON_AUTH_LOGIN_ACCOUNT_PER_HOUR",
                5,
                30,
            ),
            // 3 sends/min/IP, 10/hr/email — protects SMS/email spend.
            Self::Send => (
                "PYLON_AUTH_SEND_IP_PER_MIN",
                "PYLON_AUTH_SEND_ACCOUNT_PER_HOUR",
                3,
                10,
            ),
            // 20 sign-ups/min/IP, 10/hr/email.
            Self::SignUp => (
                "PYLON_AUTH_SIGN_UP_IP_PER_MIN",
                "PYLON_AUTH_SIGN_UP_ACCOUNT_PER_HOUR",
                20,
                10,
            ),
            // 30/min/IP — generous because legitimate flows can retry.
            Self::Verify => (
                "PYLON_AUTH_VERIFY_IP_PER_MIN",
                "PYLON_AUTH_VERIFY_ACCOUNT_PER_HOUR",
                30,
                100,
            ),
            // 30 invites/min/IP, 100/hr per sender.
            Self::Invite => (
                "PYLON_AUTH_INVITE_IP_PER_MIN",
                "PYLON_AUTH_INVITE_ACCOUNT_PER_HOUR",
                30,
                100,
            ),
            // Matches Verify; a legit user retries a handful of times.
            // Per-account cap doesn't apply: nonce issuance has no
            // account binding (the address is attacker-chosen).
            Self::NonceIssue => {
                return (env_cap("PYLON_AUTH_NONCE_IP_PER_MIN", 30), 0);
            }
            // 120 guest sessions/min/IP. A browser mints one per new
            // visitor; a shared NAT (office, school, carrier CGNAT) needs
            // headroom. Load tests (`pylon bench --join`) raise it.
            Self::GuestIssue => {
                return (env_cap("PYLON_AUTH_GUEST_IP_PER_MIN", 120), 0);
            }
            // Matches Verify: a passkey sign-in begins once per attempt.
            Self::ChallengeIssue => {
                return (env_cap("PYLON_AUTH_CHALLENGE_IP_PER_MIN", 30), 0);
            }
        };
        (env_cap(ip_env, ip_default), env_cap(acct_env, acct_default))
    }
}

/// Parse an env-override cap. `None` (unset), unparsable, or `0` all
/// yield the default — an override can loosen or tighten, never disable.
fn parse_cap(value: Option<&str>, default: u32) -> u32 {
    value
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

fn env_cap(name: &str, default: u32) -> u32 {
    parse_cap(std::env::var(name).ok().as_deref(), default)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimitDecision {
    Allow,
    /// Caller exceeded the cap. `retry_after_secs` is a hint for the
    /// 429 `Retry-After` header.
    Deny {
        retry_after_secs: u64,
    },
}

/// Token-bucket counter — for each `(bucket, key)` we track the
/// epoch-second window start + count. When the window rolls over,
/// the count resets. Cheap O(1) per check.
#[derive(Debug, Clone, Copy)]
struct Counter {
    window_start: u64,
    count: u32,
}

pub struct AuthRateLimiter {
    per_ip: Counters,
    per_account: Counters,
    /// When expired windows were last dropped (epoch seconds). Without
    /// the sweep the maps grow by one entry per address or account ever
    /// seen.
    last_sweep: std::sync::atomic::AtomicU64,
}

/// Seconds between sweeps of expired windows.
const SWEEP_INTERVAL_SECS: u64 = 60;
const IP_WINDOW_SECS: u64 = 60;
const ACCOUNT_WINDOW_SECS: u64 = 3600;

impl Default for AuthRateLimiter {
    fn default() -> Self {
        Self {
            per_ip: Mutex::new(HashMap::new()),
            per_account: Mutex::new(HashMap::new()),
            last_sweep: std::sync::atomic::AtomicU64::new(0),
        }
    }
}

impl AuthRateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Process-wide singleton. Auth endpoints use this so per-IP
    /// counters survive across requests without plumbing a store
    /// through every call site.
    pub fn shared() -> &'static AuthRateLimiter {
        static CELL: std::sync::OnceLock<AuthRateLimiter> = std::sync::OnceLock::new();
        CELL.get_or_init(AuthRateLimiter::default)
    }

    /// Check + bump. `account_key` is the email/user_id/phone — pass
    /// `None` for endpoints with no pre-auth account binding (e.g.
    /// passkey/login/begin).
    pub fn check(
        &self,
        bucket: AuthBucket,
        ip: &str,
        account_key: Option<&str>,
    ) -> RateLimitDecision {
        self.check_at(bucket, ip, account_key, now_secs())
    }

    fn check_at(
        &self,
        bucket: AuthBucket,
        ip: &str,
        account_key: Option<&str>,
        now: u64,
    ) -> RateLimitDecision {
        self.sweep_expired(now);
        let (ip_cap, acct_cap) = bucket.caps();
        // 1-minute window for IP, 1-hour window for account.
        if let Err(retry) = bump(
            &self.per_ip,
            &(bucket, ip_key(ip)),
            IP_WINDOW_SECS,
            ip_cap,
            now,
        ) {
            return RateLimitDecision::Deny {
                retry_after_secs: retry,
            };
        }
        if let Some(key) = account_key {
            if let Err(retry) = bump(
                &self.per_account,
                &(bucket, account_key_digest(key)),
                ACCOUNT_WINDOW_SECS,
                acct_cap,
                now,
            ) {
                return RateLimitDecision::Deny {
                    retry_after_secs: retry,
                };
            }
        }
        RateLimitDecision::Allow
    }

    /// [`Self::check`] for a request that may still turn out not to count.
    /// The place is given back when the [`Reservation`] is dropped before
    /// [`Reservation::keep`]. `Err` is the seconds to wait; nothing is counted.
    pub fn reserve(
        &self,
        bucket: AuthBucket,
        ip: &str,
        account_key: Option<&str>,
    ) -> Result<Reservation<'_>, u64> {
        self.reserve_at(bucket, ip, account_key, now_secs())
    }

    fn reserve_at(
        &self,
        bucket: AuthBucket,
        ip: &str,
        account_key: Option<&str>,
        now: u64,
    ) -> Result<Reservation<'_>, u64> {
        self.sweep_expired(now);
        let (ip_cap, acct_cap) = bucket.caps();
        let mut reservation = Reservation { places: Vec::new() };
        let ip = (bucket, ip_key(ip));
        reservation.take(&self.per_ip, ip, IP_WINDOW_SECS, ip_cap, now)?;
        if let Some(key) = account_key {
            let account = (bucket, account_key_digest(key));
            reservation.take(
                &self.per_account,
                account,
                ACCOUNT_WINDOW_SECS,
                acct_cap,
                now,
            )?;
        }
        Ok(reservation)
    }

    /// Drop the windows that have ended, at most once a minute (the check
    /// that does it pays one pass over each map).
    fn sweep_expired(&self, now: u64) {
        use std::sync::atomic::Ordering;
        let last = self.last_sweep.load(Ordering::Relaxed);
        if now.saturating_sub(last) < SWEEP_INTERVAL_SECS
            || self
                .last_sweep
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        for (map, window) in [
            (&self.per_ip, IP_WINDOW_SECS),
            (&self.per_account, ACCOUNT_WINDOW_SECS),
        ] {
            map.lock()
                .unwrap_or_else(|p| p.into_inner())
                .retain(|_, c| now < c.window_start + window);
        }
    }

    #[cfg(test)]
    fn tracked(&self) -> (usize, usize) {
        (
            self.per_ip.lock().unwrap().len(),
            self.per_account.lock().unwrap().len(),
        )
    }
}

/// A counted request of [`AuthRateLimiter::reserve`].
#[must_use = "dropping it gives the place back"]
pub struct Reservation<'a> {
    /// The counters it is in, and the start of the window it was counted in.
    places: Vec<(&'a Counters, (AuthBucket, String), u64)>,
}

impl<'a> Reservation<'a> {
    fn take(
        &mut self,
        map: &'a Counters,
        key: (AuthBucket, String),
        window_secs: u64,
        cap: u32,
        now: u64,
    ) -> Result<(), u64> {
        let window_start = bump(map, &key, window_secs, cap, now)?;
        self.places.push((map, key, window_start));
        Ok(())
    }

    /// Count the request for good.
    pub fn keep(mut self) {
        self.places.clear();
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        for (map, key, window_start) in &self.places {
            let mut counters = map.lock().unwrap_or_else(|p| p.into_inner());
            // A window that started since does not have this request.
            if let Some(c) = counters
                .get_mut(key)
                .filter(|c| c.window_start == *window_start)
            {
                c.count = c.count.saturating_sub(1);
            }
        }
    }
}

/// The per-account bucket key: a digest, because the caller chooses the
/// account name and its length.
fn account_key_digest(key: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(key.to_ascii_lowercase()))
}

/// The per-IP bucket key for `ip`. An IPv6 address is keyed by its /64:
/// one subscriber usually holds a whole /64 and can use any address in
/// it, so per-address keys would let one client take 2^64 buckets. An
/// IPv4-mapped IPv6 address is keyed as the IPv4 address. Anything that
/// does not parse is keyed as given.
pub fn ip_key(ip: &str) -> String {
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => {
                let s = v6.segments();
                let prefix = std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0);
                format!("{prefix}/64")
            }
        },
        Ok(std::net::IpAddr::V4(v4)) => v4.to_string(),
        Err(_) => ip.to_string(),
    }
}

/// Whether `ip` is a loopback, private (RFC 1918), link-local, or IPv6
/// unique-local address: the address of a proxy or a shared NAT, not of
/// one client on the internet.
pub fn is_non_public_ip(ip: &str) -> bool {
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        Ok(std::net::IpAddr::V6(v6)) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4.is_loopback() || v4.is_private() || v4.is_link_local();
            }
            let first = v6.segments()[0];
            v6.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
        Err(_) => false,
    }
}

/// Count one request for `key`. `Ok` is the start of its window. `Err` is the
/// seconds until a full window ends.
fn bump(
    map: &Counters,
    key: &(AuthBucket, String),
    window_secs: u64,
    cap: u32,
    now: u64,
) -> Result<u64, u64> {
    let mut g = map.lock().unwrap();
    let entry = g.entry(key.clone()).or_insert(Counter {
        window_start: now,
        count: 0,
    });
    if now >= entry.window_start + window_secs {
        entry.window_start = now;
        entry.count = 0;
    }
    if entry.count >= cap {
        return Err(entry.window_start + window_secs - now);
    }
    entry.count += 1;
    Ok(entry.window_start)
}

fn now_secs() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_reservation_gives_its_place_back() {
        let rl = AuthRateLimiter::new();
        let bucket = AuthBucket::Send;
        let (ip_cap, acct_cap) = bucket.caps();
        let reserve = |ip: &str, now| rl.reserve_at(bucket, ip, Some("a"), now);
        for _ in 0..acct_cap * 2 {
            assert!(reserve("1.1.1.1", 100).is_ok());
        }
        // Held places are counted, and the next request is refused.
        let held: Vec<_> = (0..ip_cap)
            .map(|_| reserve("1.1.1.1", 100).ok().unwrap())
            .collect();
        assert_eq!(reserve("1.1.1.1", 110).err(), Some(50));
        assert!(rl.check_at(bucket, "1.1.1.1", None, 110) != RateLimitDecision::Allow);
        drop(held);
        for _ in 0..ip_cap {
            reserve("1.1.1.1", 110).ok().unwrap().keep();
        }
        assert_eq!(reserve("1.1.1.1", 110).err(), Some(50));

        // A refusal by the account limit takes no place of the address.
        for n in ip_cap..acct_cap {
            reserve(&format!("2.2.2.{n}"), 110).ok().unwrap().keep();
        }
        for _ in 0..ip_cap * 2 {
            assert_eq!(reserve("3.3.3.3", 110).err(), Some(3590));
        }
        assert!(rl.reserve_at(bucket, "3.3.3.3", None, 110).is_ok());

        // A place of an ended window is not taken off the next one.
        let old = rl.reserve_at(bucket, "4.4.4.4", None, 100).ok().unwrap();
        for _ in 0..ip_cap {
            rl.check_at(bucket, "4.4.4.4", None, 200);
        }
        drop(old);
        assert!(rl.reserve_at(bucket, "4.4.4.4", None, 200).is_err());
    }

    #[test]
    fn allows_within_cap() {
        let rl = AuthRateLimiter::new();
        for _ in 0..5 {
            assert_eq!(
                rl.check(AuthBucket::Login, "1.2.3.4", Some("a@b.com")),
                RateLimitDecision::Allow
            );
        }
    }

    #[test]
    fn denies_after_per_ip_cap() {
        let rl = AuthRateLimiter::new();
        let bucket = AuthBucket::Login;
        let (ip_cap, _) = bucket.caps();
        for _ in 0..ip_cap {
            assert_eq!(rl.check(bucket, "1.2.3.4", None), RateLimitDecision::Allow);
        }
        match rl.check(bucket, "1.2.3.4", None) {
            RateLimitDecision::Deny { retry_after_secs } => assert!(retry_after_secs <= 60),
            _ => panic!("expected Deny"),
        }
    }

    #[test]
    fn per_account_cap_independent_of_ip() {
        let rl = AuthRateLimiter::new();
        let bucket = AuthBucket::Send;
        let (_, acct_cap) = bucket.caps();
        // Rotate IPs to exhaust per-account before per-IP.
        for i in 0..acct_cap {
            let ip = format!("10.0.0.{i}");
            assert_eq!(
                rl.check(bucket, &ip, Some("victim@x.com")),
                RateLimitDecision::Allow
            );
        }
        let result = rl.check(bucket, "10.0.0.99", Some("victim@x.com"));
        assert!(matches!(result, RateLimitDecision::Deny { .. }));
    }

    /// `NonceIssue` is the gate in front of `/api/auth/siwe/nonce`.
    /// Confirm it actually denies after the per-IP cap is hit so a
    /// burst from one IP can't grow the in-process `NonceStore`
    /// unbounded.
    #[test]
    fn nonce_issue_denies_per_ip_burst() {
        let rl = AuthRateLimiter::new();
        let bucket = AuthBucket::NonceIssue;
        let (ip_cap, _) = bucket.caps();
        for _ in 0..ip_cap {
            assert_eq!(rl.check(bucket, "9.9.9.9", None), RateLimitDecision::Allow);
        }
        let next = rl.check(bucket, "9.9.9.9", None);
        match next {
            RateLimitDecision::Deny { retry_after_secs } => assert!(retry_after_secs <= 60),
            _ => panic!("expected Deny after burst"),
        }
    }

    /// `GuestIssue` caps guest-session minting per IP, and one IP's
    /// burst does not deny another IP.
    #[test]
    fn guest_issue_is_per_ip() {
        let rl = AuthRateLimiter::new();
        let bucket = AuthBucket::GuestIssue;
        let (ip_cap, _) = bucket.caps();
        for _ in 0..ip_cap {
            assert_eq!(rl.check(bucket, "7.7.7.7", None), RateLimitDecision::Allow);
        }
        assert!(matches!(
            rl.check(bucket, "7.7.7.7", None),
            RateLimitDecision::Deny { .. }
        ));
        assert_eq!(rl.check(bucket, "7.7.7.8", None), RateLimitDecision::Allow);
    }

    /// IPv6 clients are keyed by /64: addresses in one /64 share a
    /// bucket, other /64s do not; IPv4 and IPv4-mapped addresses are per
    /// address.
    #[test]
    fn ipv6_is_keyed_by_its_64() {
        assert_eq!(ip_key("2001:db8:1:2:aaaa::1"), "2001:db8:1:2::/64");
        assert_eq!(ip_key("2001:db8:1:2:ffff::9"), "2001:db8:1:2::/64");
        assert_eq!(ip_key("::ffff:203.0.113.5"), "203.0.113.5");
        assert_eq!(ip_key("203.0.113.5"), "203.0.113.5");
        assert_eq!(ip_key(""), "");

        let rl = AuthRateLimiter::new();
        let bucket = AuthBucket::GuestIssue;
        let (ip_cap, _) = bucket.caps();
        for i in 0..ip_cap {
            let ip = format!("2001:db8:5:6:{i:x}::1");
            assert_eq!(rl.check(bucket, &ip, None), RateLimitDecision::Allow);
        }
        assert!(matches!(
            rl.check(bucket, "2001:db8:5:6:ffff::2", None),
            RateLimitDecision::Deny { .. }
        ));
        assert_eq!(
            rl.check(bucket, "2001:db8:5:7::1", None),
            RateLimitDecision::Allow
        );
    }

    #[test]
    fn non_public_addresses() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.9",
            "192.168.1.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:10.0.0.1",
        ] {
            assert!(is_non_public_ip(ip), "{ip}");
        }
        for ip in ["203.0.113.5", "2001:db8::1", "8.8.8.8", ""] {
            assert!(!is_non_public_ip(ip), "{ip}");
        }
    }

    /// Review P3: windows were never removed, so the maps kept one entry
    /// per address and account ever seen. Ended windows are dropped.
    #[test]
    fn ended_windows_are_dropped() {
        let rl = AuthRateLimiter::new();
        let t0 = 1_000_000;
        for i in 0..500 {
            let _ = rl.check_at(
                AuthBucket::Login,
                &format!("10.9.{}.{}", i / 250, i % 250),
                Some(&format!("u{i}@x.com")),
                t0,
            );
        }
        assert_eq!(rl.tracked(), (500, 500));
        // Past the IP window: the IP entries go, the account ones stay.
        let _ = rl.check_at(AuthBucket::Login, "10.8.0.1", None, t0 + 61);
        assert_eq!(rl.tracked(), (1, 500));
        // Past the account window.
        let _ = rl.check_at(AuthBucket::Login, "10.8.0.2", None, t0 + 3700);
        assert_eq!(rl.tracked(), (1, 0));
    }

    #[test]
    fn account_key_lowercased() {
        let rl = AuthRateLimiter::new();
        let bucket = AuthBucket::Send;
        let (_, acct_cap) = bucket.caps();
        // Rotate IPs so we exhaust the per-account counter before
        // any single IP hits its own per-minute cap.
        for i in 0..acct_cap {
            let ip = format!("10.0.0.{i}");
            let _ = rl.check(bucket, &ip, Some("a@b.com"));
        }
        // Capitalized variant of the same email must hit the same
        // (now-exhausted) per-account bucket from a fresh IP.
        let result = rl.check(bucket, "172.16.0.1", Some("A@B.COM"));
        assert!(matches!(result, RateLimitDecision::Deny { .. }));
    }
}

#[cfg(test)]
mod cap_override_tests {
    use super::parse_cap;

    #[test]
    fn parse_cap_honors_valid_overrides_and_rejects_disabling() {
        assert_eq!(parse_cap(Some("30"), 5), 30); // loosen
        assert_eq!(parse_cap(Some("2"), 5), 2); // tighten
        assert_eq!(parse_cap(Some(" 12 "), 5), 12); // whitespace tolerated
        assert_eq!(parse_cap(Some("0"), 5), 5); // 0 can't disable
        assert_eq!(parse_cap(Some("-3"), 5), 5); // negative → default
        assert_eq!(parse_cap(Some("lots"), 5), 5); // garbage → default
        assert_eq!(parse_cap(None, 5), 5); // unset → default
    }
}
