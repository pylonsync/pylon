use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::{Plugin, PluginError, RequestMeta};
use pylon_auth::rate_limit::ip_key;
use pylon_auth::AuthContext;

/// Rate limiting plugin. Limits requests per IP/user within a time window.
///
/// Tiered by caller identity:
///   - Authenticated callers (key prefix `user:`) → `max_authed`
///   - Anonymous callers (key prefix `ip:` or `__anon__`) → `max_anon`
///
/// The two populations have very different traffic shapes: a single
/// authenticated user driving a polling dashboard easily exceeds
/// 100/min legitimately, while an anonymous IP hammering auth endpoints
/// at 100/min looks like brute force. Picking one number for both
/// either lets attackers in or blocks real users — historically we
/// optimized for the attacker case and locked legit dashboards out at
/// `Limit: 100 per 60s` once tab polling + nav fetches stacked up.
pub struct RateLimitPlugin {
    max_authed: u32,
    max_anon: u32,
    window: Duration,
    counters: Mutex<Counters>,
    max_keys: usize,
}

/// Callers counted at once. An entry takes about 100 bytes.
const MAX_KEYS: usize = 100_000;

struct Counters {
    /// The requests of each caller and the start of its window.
    by_key: HashMap<String, (u32, Instant)>,
    /// When the entries with an ended window were last removed.
    swept_at: Instant,
}

impl RateLimitPlugin {
    /// Single-tier constructor — same limit for authed and anonymous
    /// callers. Kept for callers (notably tests) that don't care about
    /// the distinction.
    pub fn new(max_requests: u32, window: Duration) -> Self {
        Self::tiered(max_requests, max_requests, window)
    }

    /// Tiered constructor. `max_authed` applies to per-user buckets
    /// (`user:<id>` keys), `max_anon` applies to per-IP and shared
    /// anonymous buckets. Both share the same window.
    pub fn tiered(max_authed: u32, max_anon: u32, window: Duration) -> Self {
        Self {
            max_authed,
            max_anon,
            window,
            counters: Mutex::new(Counters {
                by_key: HashMap::new(),
                swept_at: Instant::now(),
            }),
            max_keys: MAX_KEYS,
        }
    }

    fn limit_for(&self, key: &str) -> u32 {
        if key.starts_with("user:") {
            self.max_authed
        } else {
            self.max_anon
        }
    }

    fn check(&self, key: &str) -> Result<(), PluginError> {
        let limit = self.limit_for(key);
        let mut counters = self.counters.lock().unwrap();
        let now = Instant::now();

        if now.duration_since(counters.swept_at) > self.window {
            let window = self.window;
            counters
                .by_key
                .retain(|_, (_, start)| now.duration_since(*start) <= window);
            counters.swept_at = now;
        }
        // With no room for a new caller, count it with the other new ones
        // of its tier until the next sweep.
        let counted = if counters.by_key.len() < self.max_keys || counters.by_key.contains_key(key)
        {
            key
        } else if key.starts_with("user:") {
            "user:"
        } else {
            "ip:"
        };

        let entry = counters
            .by_key
            .entry(counted.to_string())
            .or_insert((0, now));

        // Reset if window expired.
        if now.duration_since(entry.1) > self.window {
            *entry = (0, now);
        }

        entry.0 += 1;

        if entry.0 > limit {
            Err(PluginError {
                code: "RATE_LIMITED".into(),
                message: format!("Too many requests. Limit: {} per {:?}", limit, self.window),
                status: 429,
            })
        } else {
            Ok(())
        }
    }

    /// Rate-limit by user id when present, otherwise by peer IP. Prefer
    /// this over the Plugin trait's `on_request` hook: that hook has no
    /// access to peer IP and collapses every unauthenticated caller into
    /// a single `__anon__` bucket, which means one attacker can DoS the
    /// entire anonymous client population.
    ///
    /// Call from the HTTP layer where peer IP is available. Pass `""` for
    /// `peer_ip` if unknown — the fallback is the same shared `__anon__`
    /// bucket as before (not worse than the old behavior).
    pub fn check_request(&self, user_id: Option<&str>, peer_ip: &str) -> Result<(), PluginError> {
        let key = match user_id {
            Some(u) if !u.is_empty() => format!("user:{u}"),
            _ if !peer_ip.is_empty() => format!("ip:{}", ip_key(peer_ip)),
            _ => "__anon__".to_string(),
        };
        self.check(&key)
    }
}

impl Plugin for RateLimitPlugin {
    fn name(&self) -> &str {
        "rate-limit"
    }

    fn on_request(
        &self,
        _method: &str,
        _path: &str,
        auth: &AuthContext,
    ) -> Result<(), PluginError> {
        // Legacy path (no peer_ip available). Keys by user_id or a shared
        // `__anon__` bucket — kept for callers that still invoke
        // `on_request` directly. New callers should prefer
        // `on_request_with_meta` so the IP dimension takes effect.
        let key = auth.user_id.as_deref().unwrap_or("__anon__").to_string();
        self.check(&key)
    }

    fn on_request_with_meta(
        &self,
        _method: &str,
        _path: &str,
        auth: &AuthContext,
        meta: &RequestMeta<'_>,
    ) -> Result<(), PluginError> {
        // Per-IP bucket for anonymous traffic keeps one attacker from
        // DoSing every anon user via a single shared `__anon__` bucket.
        self.check_request(auth.user_id.as_deref(), meta.peer_ip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_under_limit() {
        let plugin = RateLimitPlugin::new(3, Duration::from_secs(60));
        let auth = AuthContext::anonymous();
        assert!(plugin.on_request("GET", "/api/test", &auth).is_ok());
        assert!(plugin.on_request("GET", "/api/test", &auth).is_ok());
        assert!(plugin.on_request("GET", "/api/test", &auth).is_ok());
    }

    #[test]
    fn different_ips_use_different_buckets() {
        let plugin = RateLimitPlugin::new(2, Duration::from_secs(60));
        // Two anonymous clients from different IPs should each get their
        // own bucket under check_request.
        assert!(plugin.check_request(None, "1.1.1.1").is_ok());
        assert!(plugin.check_request(None, "1.1.1.1").is_ok());
        assert!(plugin.check_request(None, "1.1.1.1").is_err());
        // Second IP is untouched.
        assert!(plugin.check_request(None, "2.2.2.2").is_ok());
        assert!(plugin.check_request(None, "2.2.2.2").is_ok());
    }

    #[test]
    fn user_id_preferred_over_ip() {
        let plugin = RateLimitPlugin::new(2, Duration::from_secs(60));
        // Same user id from different IPs uses one bucket.
        assert!(plugin.check_request(Some("alice"), "1.1.1.1").is_ok());
        assert!(plugin.check_request(Some("alice"), "2.2.2.2").is_ok());
        assert!(plugin.check_request(Some("alice"), "3.3.3.3").is_err());
    }

    #[test]
    fn blocks_over_limit() {
        let plugin = RateLimitPlugin::new(2, Duration::from_secs(60));
        let auth = AuthContext::anonymous();
        assert!(plugin.on_request("GET", "/", &auth).is_ok());
        assert!(plugin.on_request("GET", "/", &auth).is_ok());
        let result = plugin.on_request("GET", "/", &auth);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().code, "RATE_LIMITED");
    }

    #[test]
    fn separate_users_separate_limits() {
        let plugin = RateLimitPlugin::new(1, Duration::from_secs(60));
        let alice = AuthContext::authenticated("alice".into());
        let bob = AuthContext::authenticated("bob".into());
        assert!(plugin.on_request("GET", "/", &alice).is_ok());
        assert!(plugin.on_request("GET", "/", &bob).is_ok());
        // Alice is now rate limited, Bob is not.
        assert!(plugin.on_request("GET", "/", &alice).is_err());
        assert!(plugin.on_request("GET", "/", &bob).is_err());
    }

    #[test]
    fn tiered_authed_higher_than_anon() {
        // Authed: 3 allowed, 4th blocked. Anon: 1 allowed, 2nd blocked.
        // Catches the regression where a single hardcoded 100/min cap
        // locked legit authed dashboards out the moment polling +
        // navigation requests stacked up.
        let plugin = RateLimitPlugin::tiered(3, 1, Duration::from_secs(60));
        assert!(plugin.check_request(Some("alice"), "1.1.1.1").is_ok());
        assert!(plugin.check_request(Some("alice"), "1.1.1.1").is_ok());
        assert!(plugin.check_request(Some("alice"), "1.1.1.1").is_ok());
        assert!(plugin.check_request(Some("alice"), "1.1.1.1").is_err());
        // Anon caller from a fresh IP gets the tighter cap.
        assert!(plugin.check_request(None, "2.2.2.2").is_ok());
        assert!(plugin.check_request(None, "2.2.2.2").is_err());
    }

    #[test]
    fn ended_windows_are_removed() {
        let window = Duration::from_millis(20);
        let plugin = RateLimitPlugin::new(5, window);
        for i in 0..50 {
            plugin
                .check_request(None, &format!("198.51.100.{i}"))
                .unwrap();
        }
        std::thread::sleep(window * 2);
        plugin.check_request(None, "203.0.113.1").unwrap();
        assert_eq!(plugin.counters.lock().unwrap().by_key.len(), 1);
    }

    #[test]
    fn a_full_table_counts_new_callers_together() {
        let mut plugin = RateLimitPlugin::new(2, Duration::from_secs(60));
        plugin.max_keys = 2;
        assert!(plugin.check_request(None, "198.51.100.1").is_ok());
        assert!(plugin.check_request(None, "198.51.100.2").is_ok());
        assert!(plugin.check_request(None, "198.51.100.3").is_ok());
        assert!(plugin.check_request(None, "198.51.100.4").is_ok());
        assert!(plugin.check_request(None, "198.51.100.5").is_err());
        // A caller that has an entry keeps its own count.
        assert!(plugin.check_request(None, "198.51.100.1").is_ok());
        // Signed-in callers do not share the entry of addresses.
        assert!(plugin.check_request(Some("alice"), "").is_ok());
        assert!(plugin.counters.lock().unwrap().by_key.len() <= 4);
    }

    #[test]
    fn one_ipv6_network_is_one_caller() {
        let plugin = RateLimitPlugin::new(1, Duration::from_secs(60));
        assert!(plugin.check_request(None, "2001:db8:1:2::1").is_ok());
        assert!(plugin.check_request(None, "2001:db8:1:2::2").is_err());
        assert!(plugin.check_request(None, "2001:db8:1:3::1").is_ok());
    }

    #[test]
    fn tiered_error_message_reports_active_limit() {
        // The error message must show the bucket-specific limit, not a
        // single hardcoded number — otherwise operators chasing 429s
        // get the wrong impression of which knob to turn.
        let plugin = RateLimitPlugin::tiered(2, 1, Duration::from_secs(60));
        assert!(plugin.check_request(Some("alice"), "1.1.1.1").is_ok());
        assert!(plugin.check_request(Some("alice"), "1.1.1.1").is_ok());
        let err = plugin.check_request(Some("alice"), "1.1.1.1").unwrap_err();
        assert!(err.message.contains("Limit: 2"), "msg: {}", err.message);

        assert!(plugin.check_request(None, "2.2.2.2").is_ok());
        let err = plugin.check_request(None, "2.2.2.2").unwrap_err();
        assert!(err.message.contains("Limit: 1"), "msg: {}", err.message);
    }
}
