//! Disposable / throwaway email domain blocklist.
//!
//! Refuses signups (password/register, magic/send, magic-link/send, OAuth
//! callback) when the email's domain is a known throwaway provider. An
//! account that exists already keeps signing in, also when its domain joins
//! the list later.
//!
//! The list is <https://github.com/disposable-email-domains/disposable-email-domains>
//! (CC0, about 12,000 domains), bundled as `disposable_domains.txt`.
//! `tools/update-disposable-domains.mjs` refreshes it, and release.sh runs
//! that for every release. A subdomain of a listed domain is refused too.
//!
//! ## Configuration
//!
//! - `PYLON_EMAIL_BLOCKLIST_DISABLED=1` — turn the check off entirely.
//!   Default off (i.e. blocklist active). Set this if you're running a
//!   service where transient inboxes are a legitimate sign-up pattern
//!   (e.g. a public testing tool).
//! - `PYLON_EMAIL_BLOCKLIST_EXTRA="dom1.com,dom2.com"` — comma-separated
//!   additions to the list. Useful for blocking abuse you've
//!   actually seen without waiting for a release.
//!
//! ## Programmatic use
//!
//! Apps using pylon-auth as a library (or wrapping the routes) can call
//! [`is_disposable_email`] directly to apply the same check at custom
//! check points (e.g. invite acceptance, plan upgrade flows).

use std::collections::HashSet;
use std::sync::OnceLock;

/// The longest domain name DNS allows.
const MAX_DOMAIN_LEN: usize = 253;

/// Returns true if the email's domain is on the disposable blocklist
/// AND the blocklist isn't disabled via env. Safe to call hot — the
/// HashSet construction is memoized via OnceLock.
///
/// Domain comparison is case-insensitive. Returns false for malformed
/// addresses (no `@`, empty domain) — defensive: don't block valid
/// users by mishandling edge cases.
pub fn is_disposable_email(email: &str) -> bool {
    if std::env::var("PYLON_EMAIL_BLOCKLIST_DISABLED").as_deref() == Ok("1") {
        return false;
    }
    let Some(domain) = extract_domain(email) else {
        return false;
    };
    // No mail goes to a longer domain, and the walk below hashes every parent.
    if domain.len() > MAX_DOMAIN_LEN {
        return false;
    }
    // The domain itself, then each parent down to two labels.
    let parents = std::iter::successors(Some(domain.as_str()), |d| Some(d.split_once('.')?.1));
    parents
        .filter(|d| d.contains('.'))
        .any(|d| blocklist().contains(d))
}

/// Lower-cased domain part of an email, or None if malformed.
pub fn extract_domain(email: &str) -> Option<String> {
    let at = email.rfind('@')?;
    if at == 0 || at == email.len() - 1 {
        return None;
    }
    let domain = email[at + 1..].trim().to_ascii_lowercase();
    if domain.is_empty() {
        return None;
    }
    Some(domain)
}

fn blocklist() -> &'static HashSet<String> {
    static SET: OnceLock<HashSet<String>> = OnceLock::new();
    SET.get_or_init(build_blocklist)
}

fn build_blocklist() -> HashSet<String> {
    let mut set: HashSet<String> = PUBLIC_LIST
        .lines()
        .chain(MORE.iter().copied())
        .map(str::to_string)
        .collect();
    if let Ok(extra) = std::env::var("PYLON_EMAIL_BLOCKLIST_EXTRA") {
        for entry in extra.split(',') {
            let d = entry.trim().to_ascii_lowercase();
            if !d.is_empty() {
                set.insert(d);
            }
        }
    }
    set
}

/// Every line is one domain, in lower case.
const PUBLIC_LIST: &str = include_str!("disposable_domains.txt");

/// Throwaway and forwarding services that the public list does not have.
const MORE: &[&str] = &[
    "10minutemail.org",
    "33mail.com",
    "sneakemail.com",
    "speed.1s.fr",
    "temp-mail.io",
    "tempmail.com",
    "tempmail.net",
    "tempmail.org",
    "tempmailaddress.com",
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Wipe env state between tests so PYLON_EMAIL_BLOCKLIST_DISABLED
    /// from one test doesn't bleed into another. The OnceLock is
    /// process-global and we don't reset it here — tests that depend
    /// on `_EXTRA` would see stale state if they ran first. Keep
    /// EXTRA-dependent assertions out of the unit suite.
    fn clear_env() {
        std::env::remove_var("PYLON_EMAIL_BLOCKLIST_DISABLED");
    }

    #[test]
    fn blocks_known_throwaway() {
        clear_env();
        assert!(is_disposable_email("foo@mailinator.com"));
        assert!(is_disposable_email("FOO@MAILINATOR.COM"));
        assert!(is_disposable_email("a@10minutemail.com"));
        assert!(is_disposable_email("user@yopmail.fr"));
    }

    #[test]
    fn a_subdomain_of_a_listed_domain_is_blocked() {
        clear_env();
        assert!(is_disposable_email("a@inbox.mailinator.com"));
        assert!(!is_disposable_email("a@mailinator.com.test"));
    }

    #[test]
    fn the_public_list_is_bundled() {
        assert!(PUBLIC_LIST.lines().count() > 5_000);
        for domain in PUBLIC_LIST.lines() {
            assert!(
                domain.contains('.') && domain == domain.trim().to_ascii_lowercase(),
                "{domain:?}"
            );
        }
        for provider in ["gmail.com", "outlook.com", "icloud.com", "proton.me"] {
            assert!(!is_disposable_email(&format!("a@{provider}")));
        }
    }

    #[test]
    fn allows_real_providers() {
        clear_env();
        assert!(!is_disposable_email("alice@gmail.com"));
        assert!(!is_disposable_email("bob@protonmail.com"));
        assert!(!is_disposable_email("carol@stack0.dev"));
        assert!(!is_disposable_email("dave@pylonsync.com"));
    }

    #[test]
    fn malformed_addresses_pass_through() {
        clear_env();
        // No @, empty parts — neither blocked nor errored.
        assert!(!is_disposable_email("not-an-email"));
        assert!(!is_disposable_email("@nodomain.com"));
        assert!(!is_disposable_email("nolocal@"));
        assert!(!is_disposable_email(""));
    }

    // PYLON_EMAIL_BLOCKLIST_DISABLED behavior is intentionally not unit
    // tested — `cargo test` runs threads in parallel and env vars are
    // process-global, so flipping it from one test races with reads in
    // others. The env check itself is a one-line guard at the top of
    // `is_disposable_email`; covered implicitly by ops integration.

    #[test]
    fn extract_domain_handles_edges() {
        assert_eq!(extract_domain("a@b.com").as_deref(), Some("b.com"));
        assert_eq!(
            extract_domain("Mixed@CASE.ExAmPlE").as_deref(),
            Some("case.example")
        );
        assert_eq!(extract_domain("noatsign").as_deref(), None);
        assert_eq!(extract_domain("@nolocal").as_deref(), None);
        assert_eq!(extract_domain("nodomain@").as_deref(), None);
    }
}
