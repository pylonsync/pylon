//! Settings and brute-force guard shared by every one-time code Pylon
//! issues: email magic codes, email verification codes (which reuse
//! [`crate::MagicCodeStore`]), and phone/SMS codes.
//!
//! **Length.** `PYLON_AUTH_CODE_LENGTH` sets how many digits a code has,
//! from 4 to 8. The default is 6. Any other value is a startup error.
//!
//! **Guard.** A code burns after [`MAX_ATTEMPTS`] wrong guesses, but anyone
//! can request the next one. The stores therefore count the wrong guesses
//! against one email or phone over a rolling 24 hours, in a durable
//! [`CodeFailureLedger`]. Two limits apply to codes of the configured length
//! ([`CodePolicy::daily_guess_limit`], [`CodePolicy::source_guess_limit`]):
//!
//! | length | guesses per identifier in 24 h | from one network | daily chance |
//! |--------|--------------------------------|------------------|--------------|
//! | 4      | 10                             | 5                | 0.1%         |
//! | 5      | 50                             | 10               | 0.05%        |
//! | 6      | 50                             | 10               | 0.005%       |
//! | 7      | 50                             | 10               | 0.0005%      |
//! | 8      | 50                             | 10               | 0.00005%     |
//!
//! A limit never locks the identifier. Past it, a new code has
//! [`LONG_CODE_LENGTH`] digits. A long code is accepted from anyone, does not
//! burn and is not counted: ten million guesses in a day against it succeed
//! with a chance of 0.001%. So the person who reads the mailbox can always
//! sign in, however many strangers guess at the same time.
//!
//! **Sends.** Anyone can also request codes for an identifier. While the live
//! code is recent, another request sends the same code again, so a stranger
//! cannot replace the code that somebody is typing in. After
//! [`FAST_SENDS_PER_HOUR`] sends in an hour, codes go out every
//! [`SLOW_SEND_SECS`] seconds, half the life of a code, so there is always a
//! usable code in the mailbox or a new one can be requested.

use std::collections::HashMap;
use std::sync::Mutex;

/// Env var that sets the code length.
pub const CODE_LENGTH_ENV: &str = "PYLON_AUTH_CODE_LENGTH";
/// Code length when [`CODE_LENGTH_ENV`] is unset.
pub const DEFAULT_CODE_LENGTH: u8 = 6;
/// Shortest allowed code.
pub const MIN_CODE_LENGTH: u8 = 4;
/// Longest allowed code.
pub const MAX_CODE_LENGTH: u8 = 8;
/// Digits of a code for an identifier over its guess limit.
pub const LONG_CODE_LENGTH: u8 = 12;
/// The window wrong guesses are counted over.
pub const FAILURE_WINDOW_SECS: u64 = 24 * 60 * 60;
/// Seconds a code is valid.
pub const CODE_TTL_SECS: u64 = 10 * 60;
/// Wrong guesses before a code of the configured length burns. Leaves room
/// for typing errors.
pub const MAX_ATTEMPTS: u32 = 5;
/// Sends to one identifier in an hour before they slow down.
pub const FAST_SENDS_PER_HOUR: u32 = 5;
/// Seconds between two sends after [`FAST_SENDS_PER_HOUR`].
pub const SLOW_SEND_SECS: u64 = CODE_TTL_SECS / 2;
/// Seconds between two mails with a link to one address.
pub const LINK_SPACING_SECS: u64 = 60;
/// Wrong guesses after which a repeated request gets a new code instead of
/// the same one.
const RESEND_MAX_ATTEMPTS: u32 = 3;

/// How long codes are and how many wrong guesses an identifier gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodePolicy {
    length: u8,
}

impl Default for CodePolicy {
    fn default() -> Self {
        Self {
            length: DEFAULT_CODE_LENGTH,
        }
    }
}

impl CodePolicy {
    /// A policy with `length`-digit codes. Errors outside 4..=8.
    pub fn new(length: u8) -> Result<Self, String> {
        if !(MIN_CODE_LENGTH..=MAX_CODE_LENGTH).contains(&length) {
            return Err(format!(
                "{CODE_LENGTH_ENV} must be a whole number from {MIN_CODE_LENGTH} to {MAX_CODE_LENGTH}; got {length}"
            ));
        }
        Ok(Self { length })
    }

    /// Read [`CODE_LENGTH_ENV`]. Unset or empty means the default. Any
    /// value that is not a whole number from 4 to 8 is an error, so a
    /// typo stops the server instead of silently using another length.
    pub fn from_env() -> Result<Self, String> {
        match std::env::var(CODE_LENGTH_ENV) {
            Ok(raw) if !raw.trim().is_empty() => Self::parse(&raw),
            _ => Ok(Self::default()),
        }
    }

    /// Parse a configured length.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let length: u8 = trimmed.parse().map_err(|_| {
            format!(
                "{CODE_LENGTH_ENV} must be a whole number from {MIN_CODE_LENGTH} to {MAX_CODE_LENGTH}; got {trimmed:?}"
            )
        })?;
        Self::new(length)
    }

    /// Digits per code.
    pub fn length(&self) -> u8 {
        self.length
    }

    /// Wrong guesses against codes of this length that one identifier takes
    /// in [`FAILURE_WINDOW_SECS`], from everybody together.
    pub fn daily_guess_limit(&self) -> u32 {
        (10u32.pow(self.length as u32) / 1000).clamp(10, 50)
    }

    /// The part of [`Self::daily_guess_limit`] one network can use.
    pub fn source_guess_limit(&self) -> u32 {
        (self.daily_guess_limit() / 5).max(MAX_ATTEMPTS)
    }
}

/// A code from a CSPRNG, zero-padded to `length` digits.
fn generate(length: u8) -> String {
    use rand::Rng;
    let n = rand::thread_rng().gen_range(0..10u64.pow(length as u32));
    format!("{n:0width$}", width = length as usize)
}

/// A code as a person types it: a long code may come in groups.
pub fn typed_code(input: &str) -> String {
    input
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect()
}

/// The network a request came from, for [`CodePolicy::source_guess_limit`].
/// `None` for an address that does not name one: a proxy, a private network
/// or an unknown peer.
pub fn source_of(peer_ip: &str) -> Option<String> {
    use crate::rate_limit::{ip_key, is_non_public_ip};
    let known = peer_ip.parse::<std::net::IpAddr>().is_ok() && !is_non_public_ip(peer_ip);
    known.then(|| ip_key(peer_ip))
}

/// Ledger key for an email identifier.
pub fn email_key(email: &str) -> String {
    format!("email:{email}")
}

/// What a signed-in user confirms with a code sent to their own address. A
/// code works for one purpose, and none of them signs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodePurpose {
    EmailChange,
    TotpEnroll,
}

/// Ledger key for the codes that confirm `purpose` for `user_id`, sent to
/// their current address `email`.
pub fn purpose_key(purpose: CodePurpose, user_id: &str, email: &str) -> String {
    let purpose = match purpose {
        CodePurpose::EmailChange => "email-change",
        CodePurpose::TotpEnroll => "totp-enroll",
    };
    format!("{purpose}:{user_id}:{email}")
}

/// Ledger key for a phone identifier (E.164).
pub fn phone_key(phone: &str) -> String {
    format!("phone:{phone}")
}

/// Durable record of events per key: wrong guesses and sends. The runtime
/// ships SQLite and Postgres implementations so the count survives a
/// restart or deploy; an in-memory count would reset and hand an attacker
/// a fresh budget each time.
///
/// Methods are infallible from the caller's side: a backend that cannot
/// write logs the error. Timestamps are Unix seconds.
pub trait CodeFailureLedger: Send + Sync {
    /// Record one event for `key` at `at`.
    fn record(&self, key: &str, at: u64);
    /// Record one event for `key` at `at`, unless it has one at or after
    /// `since`. One step: of several servers that call it together, one gets
    /// `true`. Also `true` when the backend failed.
    fn record_unless_since(&self, key: &str, at: u64, since: u64) -> bool;
    /// Record one event at `at` for every `(key, max)` in `limits`, if each
    /// key has fewer than `max` events at or after `since`. `Ok(false)`: one
    /// of them is full and nothing was recorded. One step: servers that call
    /// it together never pass a limit. Calls that share a key put the same
    /// key first. Unlike the other methods it reports a failed backend.
    fn record_within(&self, at: u64, since: u64, limits: &[(&str, u32)]) -> Result<bool, String>;
    /// Events for `key` at or after `since`.
    fn count_since(&self, key: &str, since: u64) -> u32;
    /// The latest event for `key` at or after `since`, if any.
    fn newest_since(&self, key: &str, since: u64) -> Option<u64>;
    /// Forget one event for `key` at `at`.
    fn forget(&self, key: &str, at: u64);
    /// Forget every event for `key`.
    fn clear(&self, key: &str);
    /// Drop records older than `before`. Called opportunistically.
    fn prune(&self, before: u64);
}

/// In-memory ledger, for tests and for stores built without a database.
#[derive(Default)]
pub struct InMemoryCodeFailureLedger {
    failures: Mutex<HashMap<String, Vec<u64>>>,
}

impl InMemoryCodeFailureLedger {
    pub fn new() -> Self {
        Self::default()
    }
}

impl CodeFailureLedger for InMemoryCodeFailureLedger {
    fn record(&self, key: &str, at: u64) {
        if let Ok(mut m) = self.failures.lock() {
            m.entry(key.to_string()).or_default().push(at);
        }
    }
    fn record_unless_since(&self, key: &str, at: u64, since: u64) -> bool {
        let Ok(mut m) = self.failures.lock() else {
            return true;
        };
        let events = m.entry(key.to_string()).or_default();
        let free = events.iter().all(|t| *t < since);
        if free {
            events.push(at);
        }
        free
    }
    fn record_within(&self, at: u64, since: u64, limits: &[(&str, u32)]) -> Result<bool, String> {
        let mut m = self
            .failures
            .lock()
            .map_err(|e| format!("mutex poisoned: {e}"))?;
        let full = limits.iter().any(|(key, max)| {
            m.get(*key)
                .is_some_and(|v| v.iter().filter(|t| **t >= since).count() >= *max as usize)
        });
        if !full {
            for (key, _) in limits {
                m.entry(key.to_string()).or_default().push(at);
            }
        }
        Ok(!full)
    }
    fn count_since(&self, key: &str, since: u64) -> u32 {
        self.failures
            .lock()
            .ok()
            .and_then(|m| {
                m.get(key)
                    .map(|v| v.iter().filter(|t| **t >= since).count() as u32)
            })
            .unwrap_or(0)
    }
    fn newest_since(&self, key: &str, since: u64) -> Option<u64> {
        self.failures
            .lock()
            .ok()?
            .get(key)?
            .iter()
            .copied()
            .filter(|t| *t >= since)
            .max()
    }
    fn forget(&self, key: &str, at: u64) {
        if let Ok(mut m) = self.failures.lock() {
            if let Some(events) = m.get_mut(key) {
                if let Some(i) = events.iter().position(|t| *t == at) {
                    events.remove(i);
                }
            }
        }
    }
    fn clear(&self, key: &str) {
        if let Ok(mut m) = self.failures.lock() {
            m.remove(key);
        }
    }
    fn prune(&self, before: u64) {
        if let Ok(mut m) = self.failures.lock() {
            for v in m.values_mut() {
                v.retain(|t| *t >= before);
            }
            m.retain(|_, v| !v.is_empty());
        }
    }
}

/// The guard both code stores apply: a policy plus a ledger.
#[derive(Clone)]
pub struct CodeGuard {
    pub policy: CodePolicy,
    pub ledger: std::sync::Arc<dyn CodeFailureLedger>,
    /// Sends and guesses for one key run one at a time in this process, so
    /// parallel guesses cannot pass a limit together.
    locks: std::sync::Arc<[Mutex<()>; 64]>,
}

impl Default for CodeGuard {
    fn default() -> Self {
        Self::new(
            CodePolicy::default(),
            std::sync::Arc::new(InMemoryCodeFailureLedger::new()),
        )
    }
}

/// A stored code that has not expired.
#[derive(Debug, Clone, Copy)]
pub struct LiveCode<'a> {
    pub code: &'a str,
    pub issued_at: u64,
    pub attempts: u32,
}

impl LiveCode<'_> {
    fn is_long(&self) -> bool {
        self.code.len() >= LONG_CODE_LENGTH as usize
    }
}

/// What a request for a code does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendPlan {
    /// Send nothing for this many seconds.
    Wait(u64),
    /// Send the live code again.
    Resend,
    /// Store and send this new code.
    Issue(String),
}

/// The result of one guess at a live code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guess {
    Correct,
    /// Wrong. `counted` says that it used up one of the code's attempts.
    Wrong {
        counted: bool,
    },
    /// The code burned, or the guess limit is reached. Not compared.
    Refused,
    /// The guess could not be counted, so it was not compared.
    Failed,
}

impl CodeGuard {
    pub fn new(policy: CodePolicy, ledger: std::sync::Arc<dyn CodeFailureLedger>) -> Self {
        Self {
            policy,
            ledger,
            locks: std::sync::Arc::new([const { Mutex::new(()) }; 64]),
        }
    }

    /// Hold this while a code of `key` is read and changed.
    pub fn lock(&self, key: &str) -> std::sync::MutexGuard<'_, ()> {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        key.hash(&mut hasher);
        let slot = hasher.finish() as usize % self.locks.len();
        self.locks[slot].lock().unwrap_or_else(|e| e.into_inner())
    }

    fn over_daily_limit(&self, key: &str, now: u64) -> bool {
        let since = now.saturating_sub(FAILURE_WINDOW_SECS);
        self.ledger.count_since(key, since) >= self.policy.daily_guess_limit()
    }

    fn over_source_limit(&self, key: &str, source: Option<&str>, now: u64) -> bool {
        let since = now.saturating_sub(FAILURE_WINDOW_SECS);
        source.is_some_and(|source| {
            self.ledger.count_since(&source_key(key, source), since)
                >= self.policy.source_guess_limit()
        })
    }

    /// Decide what a request for a code does, and record the send. The caller
    /// takes the record back with [`Self::not_sent`] when it cannot store the
    /// code. Of several servers that share the ledger, one sends and the others
    /// wait. `live` is the stored code, if it has not expired; `spacing` is the
    /// shortest time between two sends.
    pub fn plan_send(
        &self,
        key: &str,
        source: Option<&str>,
        live: Option<LiveCode>,
        spacing: u64,
        now: u64,
    ) -> SendPlan {
        let sends = send_key(key);
        let hour_ago = now.saturating_sub(60 * 60);
        let spacing = if self.ledger.count_since(&sends, hour_ago) >= FAST_SENDS_PER_HOUR {
            spacing.max(SLOW_SEND_SECS)
        } else {
            spacing
        };
        // An event `spacing` seconds old no longer blocks.
        let blocking_since = (now + 1).saturating_sub(spacing);
        let wait_after = |last: u64| SendPlan::Wait((last + spacing).saturating_sub(now).max(1));
        if let Some(last) = self.ledger.newest_since(&sends, blocking_since) {
            return wait_after(last);
        }

        let over_daily = self.over_daily_limit(key, now);
        let needs_long = over_daily || self.over_source_limit(key, source, now);
        let recent = live.filter(|live| {
            now.saturating_sub(live.issued_at) < SLOW_SEND_SECS
                && live.attempts < RESEND_MAX_ATTEMPTS
        });
        let plan = match recent {
            Some(live) if live.is_long() == needs_long => SendPlan::Resend,
            // Only this network is over its limit. Somebody else may be
            // typing in the short code.
            Some(live) if needs_long && !over_daily => {
                return SendPlan::Wait(
                    (live.issued_at + SLOW_SEND_SECS).saturating_sub(now).max(1),
                );
            }
            _ => SendPlan::Issue(generate(if needs_long {
                LONG_CODE_LENGTH
            } else {
                self.policy.length
            })),
        };
        // Another server may have sent a code since the check above.
        if !self.ledger.record_unless_since(&sends, now, blocking_since) {
            let last = self.ledger.newest_since(&sends, blocking_since);
            return wait_after(last.unwrap_or(now));
        }
        self.ledger.prune(now.saturating_sub(FAILURE_WINDOW_SECS));
        plan
    }

    /// Whether a mail with a link for `key` may go out now, and record it.
    /// Mails go out every [`LINK_SPACING_SECS`], and every
    /// [`SLOW_SEND_SECS`] after [`FAST_SENDS_PER_HOUR`]: strangers who ask for
    /// links to an address cannot stop its owner from getting one.
    pub fn take_link_send(&self, key: &str, now: u64) -> bool {
        let sends = send_key(key);
        let hour_ago = now.saturating_sub(60 * 60);
        let spacing = if self.ledger.count_since(&sends, hour_ago) >= FAST_SENDS_PER_HOUR {
            SLOW_SEND_SECS
        } else {
            LINK_SPACING_SECS
        };
        let taken = self
            .ledger
            .record_unless_since(&sends, now, (now + 1).saturating_sub(spacing));
        self.ledger.prune(now.saturating_sub(FAILURE_WINDOW_SECS));
        taken
    }

    /// Take back the send that [`Self::plan_send`] or [`Self::take_link_send`]
    /// recorded for `key` at `now`.
    pub fn not_sent(&self, key: &str, now: u64) {
        self.ledger.forget(&send_key(key), now);
    }

    /// Check one guess against the live code.
    ///
    /// A guess at a code that can burn is counted before the compare: in the
    /// ledger, and with `take_attempt`, which adds one attempt to the stored
    /// code and answers `false` when the code has none left. Both are one step
    /// each in the backend, so guesses on several servers cannot pass a limit
    /// together. A correct guess is taken back from the ledger.
    pub fn guess(
        &self,
        key: &str,
        source: Option<&str>,
        live: LiveCode,
        guess: &str,
        now: u64,
        take_attempt: impl FnOnce() -> Result<bool, String>,
    ) -> Guess {
        let from_source = source.map(|source| source_key(key, source));
        let counted = !live.is_long();
        let take_back = || {
            if counted {
                self.ledger.forget(key, now);
                if let Some(from_source) = &from_source {
                    self.ledger.forget(from_source, now);
                }
            }
        };
        let mut refused = None;
        if counted {
            let mut limits = vec![(key, self.policy.daily_guess_limit())];
            if let Some(from_source) = &from_source {
                limits.push((from_source, self.policy.source_guess_limit()));
            }
            let since = now.saturating_sub(FAILURE_WINDOW_SECS);
            let failed = |e: String| {
                tracing::error!("[auth] counting a code guess failed: {e}");
                Guess::Failed
            };
            refused = match self.ledger.record_within(now, since, &limits) {
                Err(e) => Some(failed(e)),
                Ok(false) => Some(Guess::Refused),
                Ok(true) => match take_attempt() {
                    Ok(true) => None,
                    Ok(false) => {
                        take_back();
                        Some(Guess::Refused)
                    }
                    Err(e) => {
                        take_back();
                        Some(failed(e))
                    }
                },
            };
        }
        let correct = crate::constant_time_eq(live.code.as_bytes(), guess.as_bytes());
        if let Some(refused) = refused {
            return refused;
        }
        if correct {
            take_back();
            // A person who signs in and out can request codes at full speed.
            // The wrong guesses stay: they may be a stranger's.
            self.ledger.clear(&send_key(key));
            return Guess::Correct;
        }
        self.ledger.prune(now.saturating_sub(FAILURE_WINDOW_SECS));
        Guess::Wrong { counted }
    }

    /// Mark a value that must work once, such as the time step of a TOTP code,
    /// as used. `Ok(false)`: it was used in the last 24 hours. `key` must not
    /// contain the value in a readable form.
    pub fn use_once(&self, key: &str, now: u64) -> Result<bool, String> {
        let since = now.saturating_sub(FAILURE_WINDOW_SECS);
        let first = self.ledger.record_within(now, since, &[(key, 1)])?;
        self.ledger.prune(since);
        Ok(first)
    }
}

fn source_key(key: &str, source: &str) -> String {
    format!("{key}|{source}")
}

fn send_key(key: &str) -> String {
    format!("sent:{key}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn default_is_six() {
        assert_eq!(CodePolicy::default().length(), 6);
    }

    #[test]
    fn parse_accepts_four_to_eight() {
        for n in 4..=8u8 {
            assert_eq!(CodePolicy::parse(&n.to_string()).unwrap().length(), n);
        }
        assert_eq!(CodePolicy::parse(" 4 ").unwrap().length(), 4);
    }

    #[test]
    fn parse_rejects_out_of_range_and_junk() {
        for bad in ["3", "9", "0", "-4", "six", "4.5", "", "999"] {
            assert!(
                CodePolicy::parse(bad).is_err(),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn generated_codes_have_the_length_and_are_zero_padded() {
        for n in [4, 5, 6, 7, 8, LONG_CODE_LENGTH] {
            for _ in 0..200 {
                let c = generate(n);
                assert_eq!(c.len(), n as usize);
                assert!(c.bytes().all(|b| b.is_ascii_digit()));
            }
        }
        // 10_000 draws from a 4-digit space make a leading zero near-certain.
        assert!((0..10_000).map(|_| generate(4)).any(|c| c.starts_with('0')));
    }

    #[test]
    fn guess_limits() {
        let limits: Vec<_> = (4..=8u8)
            .map(|n| CodePolicy::new(n).unwrap())
            .map(|p| (p.daily_guess_limit(), p.source_guess_limit()))
            .collect();
        assert_eq!(
            limits,
            vec![(10, 5), (50, 10), (50, 10), (50, 10), (50, 10)]
        );
    }

    #[test]
    fn only_public_addresses_name_a_network() {
        assert_eq!(source_of("203.0.113.7").as_deref(), Some("203.0.113.7"));
        assert_eq!(source_of("2001:db8:1:2::5"), source_of("2001:db8:1:2::6"));
        for shared in ["", "unknown", "127.0.0.1", "10.0.0.3", "fd00::1"] {
            assert_eq!(source_of(shared), None);
        }
    }

    const KEY: &str = "email:a@x.com";
    const SPACING: u64 = 60;

    fn live(code: &str, issued_at: u64) -> LiveCode<'_> {
        LiveCode {
            code,
            issued_at,
            attempts: 0,
        }
    }

    fn issued(plan: SendPlan) -> String {
        match plan {
            SendPlan::Issue(code) => code,
            other => panic!("expected a new code, got {other:?}"),
        }
    }

    #[test]
    fn guesses_from_everywhere_share_one_budget_that_does_not_lock() {
        let guard = CodeGuard::default();
        let t0 = 1_000_000;
        let mut compared = 0;
        for i in 0..1_000u64 {
            let network = format!("198.51.{}.{}", i / 250, i % 250);
            let guess = guard.guess(
                KEY,
                Some(&network),
                live("123456", t0),
                "000000",
                t0 + i,
                || Ok(true),
            );
            compared += (guess == Guess::Wrong { counted: true }) as u32;
        }
        assert_eq!(compared, 50);
        let now = t0 + 1_000;
        // The short code no longer works, for anybody.
        assert_eq!(
            guard.guess(KEY, None, live("123456", now), "123456", now, || Ok(true)),
            Guess::Refused
        );
        // The next code is long. Wrong guesses do not burn or refuse it.
        let code = issued(guard.plan_send(KEY, None, Some(live("123456", now)), SPACING, now));
        assert_eq!(code.len(), LONG_CODE_LENGTH as usize);
        for _ in 0..1_000 {
            assert_eq!(
                guard.guess(KEY, None, live(&code, now), "000000", now, || Ok(true)),
                Guess::Wrong { counted: false }
            );
        }
        assert_eq!(
            guard.guess(KEY, None, live(&code, now), &code, now, || Ok(true)),
            Guess::Correct
        );
        // Signing in does not give the strangers a new budget.
        let code = issued(guard.plan_send(KEY, None, None, SPACING, now + 1));
        assert_eq!(code.len(), LONG_CODE_LENGTH as usize);
        // Other identifiers are not affected, and the limit ends.
        for (key, at) in [("email:b@x.com", now), (KEY, now + FAILURE_WINDOW_SECS)] {
            assert_eq!(
                issued(guard.plan_send(key, None, None, SPACING, at)).len(),
                6
            );
        }
    }

    #[test]
    fn links_to_one_address_slow_down_and_never_stop() {
        let guard = CodeGuard::default();
        let t0 = 1_000_000;
        assert!(guard.take_link_send("reset:a@x.com", t0));
        assert!(!guard.take_link_send("reset:a@x.com", t0 + 59));
        assert!(guard.take_link_send("magic-link:a@x.com", t0));
        assert!(guard.take_link_send("reset:b@x.com", t0));
        // Somebody asks every second for two hours.
        let sent: Vec<u64> = (t0 + 60..t0 + 7200)
            .filter(|now| guard.take_link_send("reset:a@x.com", *now))
            .collect();
        assert!(sent.windows(2).all(|w| w[1] - w[0] <= SLOW_SEND_SECS));
        assert!(sent.len() < 40, "{}", sent.len());
        guard.not_sent("reset:a@x.com", *sent.last().unwrap());
    }

    #[test]
    fn one_network_cannot_spend_the_budget_or_the_short_code() {
        let guard = CodeGuard::default();
        let (stranger, owner) = (Some("203.0.113.7"), Some("198.51.100.4"));
        let t0 = 1_000_000;
        let code = issued(guard.plan_send(KEY, owner, None, SPACING, t0));
        for i in 0..10 {
            assert_eq!(
                guard.guess(KEY, stranger, live(&code, t0), "x", t0 + i, || Ok(true)),
                Guess::Wrong { counted: true }
            );
        }
        assert_eq!(
            guard.guess(KEY, stranger, live(&code, t0), &code, t0 + 60, || Ok(true)),
            Guess::Refused
        );
        // The stranger cannot replace the code of the owner either.
        assert_eq!(
            guard.plan_send(KEY, stranger, Some(live(&code, t0)), SPACING, t0 + 60),
            SendPlan::Wait(SLOW_SEND_SECS - 60)
        );
        assert_eq!(
            guard.guess(KEY, owner, live(&code, t0), &code, t0 + 61, || Ok(true)),
            Guess::Correct
        );
        // Somebody behind the same address as the stranger gets a long code,
        // the owner elsewhere a short one.
        let long = issued(guard.plan_send(KEY, stranger, None, SPACING, t0 + 70));
        assert_eq!(long.len(), LONG_CODE_LENGTH as usize);
        assert_eq!(
            guard.guess(KEY, stranger, live(&long, t0 + 70), &long, t0 + 80, || Ok(
                true
            )),
            Guess::Correct
        );
        assert_eq!(
            issued(guard.plan_send(KEY, owner, Some(live(&long, t0 + 90)), SPACING, t0 + 90)).len(),
            6
        );
    }

    #[test]
    fn a_repeated_request_sends_the_same_code_while_it_is_recent() {
        let guard = CodeGuard::default();
        let t0 = 1_000_000;
        let code = issued(guard.plan_send(KEY, None, None, SPACING, t0));
        let again = |at: u64, attempts: u32| {
            let live = LiveCode {
                attempts,
                ..live(&code, t0)
            };
            CodeGuard::default().plan_send(KEY, None, Some(live), SPACING, at)
        };
        assert_eq!(
            guard.plan_send(KEY, None, Some(live(&code, t0)), SPACING, t0 + 59),
            SendPlan::Wait(1)
        );
        assert_eq!(
            guard.plan_send(KEY, None, Some(live(&code, t0)), SPACING, t0 + 60),
            SendPlan::Resend
        );
        // Not when it is old or partly used up.
        issued(again(t0 + SLOW_SEND_SECS, 0));
        issued(again(t0 + 60, RESEND_MAX_ATTEMPTS));
    }

    #[test]
    fn sends_slow_down_but_never_stop() {
        let guard = CodeGuard::default();
        let t0 = 1_000_000;
        let mut sent_at = Vec::new();
        // A stranger asks every second for a day.
        for now in t0..t0 + 24 * 60 * 60 {
            if !matches!(
                guard.plan_send(KEY, None, None, SPACING, now),
                SendPlan::Wait(_)
            ) {
                sent_at.push(now);
            }
        }
        assert!(sent_at
            .windows(2)
            .all(|pair| pair[1] - pair[0] <= SLOW_SEND_SECS));
        assert!(sent_at.len() <= 24 * 13, "{} sends", sent_at.len());
        // A sign-in ends the slow-down.
        let now = t0 + 24 * 60 * 60 + SLOW_SEND_SECS;
        let code = issued(guard.plan_send(KEY, None, None, SPACING, now));
        guard.guess(KEY, None, live(&code, now), &code, now + 1, || Ok(true));
        issued(guard.plan_send(KEY, None, None, SPACING, now + 2));
    }

    #[test]
    fn the_wait_counts_from_the_last_send() {
        let guard = CodeGuard::default();
        let t0 = 1_000_000;
        for n in 0..FAST_SENDS_PER_HOUR as u64 {
            issued(guard.plan_send(KEY, None, None, SPACING, t0 + n * SPACING));
        }
        let last = t0 + (FAST_SENDS_PER_HOUR as u64 - 1) * SPACING;
        let SendPlan::Wait(wait) = guard.plan_send(KEY, None, None, SPACING, last + 10) else {
            panic!("sent too early");
        };
        assert_eq!(wait, SLOW_SEND_SECS - 10);
        issued(guard.plan_send(KEY, None, None, SPACING, last + 10 + wait));
    }

    #[test]
    fn prune_drops_old_records() {
        let ledger = InMemoryCodeFailureLedger::new();
        ledger.record("k", 10);
        ledger.record("k", 20);
        ledger.record("k", 30);
        ledger.prune(15);
        assert_eq!(ledger.count_since("k", 0), 2);
        assert_eq!(ledger.newest_since("k", 0), Some(30));
    }
}
