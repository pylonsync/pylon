//! The limit on wrong passwords and tokens for the standalone cache servers.

use std::net::IpAddr;

use crate::rate_limit::RateLimiter;

/// Wrong secrets that one client address may send in [`WINDOW_SECS`].
const MAX_FAILURES: u32 = 30;
const WINDOW_SECS: u64 = 60;

/// Shortest secret for a server that other machines can reach.
const MIN_SECRET_LEN: usize = 16;
/// A shorter secret gets a warning.
const GOOD_SECRET_LEN: usize = 32;

pub(crate) struct AuthFailures(RateLimiter);

impl AuthFailures {
    pub(crate) fn new() -> Self {
        Self(RateLimiter::new(MAX_FAILURES, WINDOW_SECS))
    }

    /// Whether `ip` sent too many wrong secrets. An address that many
    /// clients share (a proxy) is never blocked: the length of the secret
    /// protects it there.
    pub(crate) fn blocked(&self, ip: Option<IpAddr>) -> bool {
        client(ip).is_some_and(|key| self.0.current_count(&key) >= MAX_FAILURES)
    }

    pub(crate) fn record(&self, ip: Option<IpAddr>) {
        if let Some(key) = client(ip) {
            let _ = self.0.check(&key);
        }
    }
}

fn client(ip: Option<IpAddr>) -> Option<String> {
    let ip = ip.filter(|ip| !crate::ip_limit::is_shared_address(*ip))?;
    Some(crate::ip_limit::client_key(ip).to_string())
}

/// Refuse a secret that is short enough to guess, for a server that other
/// machines can reach. `name` is the environment variable that holds it.
pub(crate) fn check_secret_length(name: &str, secret: &str) -> Result<(), String> {
    let len = secret.len();
    if len < MIN_SECRET_LEN {
        return Err(format!(
            "{name} has {len} characters. A server that other machines can reach needs at least \
             {MIN_SECRET_LEN}. Set a longer value, for example the output of `openssl rand -hex 32`."
        ));
    }
    if len < GOOD_SECRET_LEN {
        tracing::warn!(
            "{name} has {len} characters. Use {GOOD_SECRET_LEN} or more, for example the output \
             of `openssl rand -hex 32`."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_is_blocked_after_too_many_failures_and_a_proxy_is_not() {
        let failures = AuthFailures::new();
        let client = Some("203.0.113.5".parse().unwrap());
        let proxy = Some("172.16.0.2".parse().unwrap());
        for _ in 0..MAX_FAILURES {
            assert!(!failures.blocked(client));
            failures.record(client);
            failures.record(proxy);
        }
        assert!(failures.blocked(client));
        assert!(!failures.blocked(proxy));
        assert!(!failures.blocked(Some("203.0.113.6".parse().unwrap())));
    }

    #[test]
    fn a_short_secret_is_refused() {
        let err = check_secret_length("PYLON_CACHE_REQUIRE_TOKEN", "short").unwrap_err();
        assert!(err.contains("PYLON_CACHE_REQUIRE_TOKEN"), "{err}");
        assert!(check_secret_length("X", &"a".repeat(16)).is_ok());
    }
}
