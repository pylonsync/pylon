//! A cookie that shows a browser signed in to an account with its password
//! before.
//!
//! The limit on wrong passwords counts such a browser on its own, so wrong
//! passwords from other places cannot keep the owner of the account out. The
//! cookie signs nobody in and does not replace the password or a second
//! factor.
//!
//! The server stores nothing for it. The value is signed with the stored
//! password hash of the user, so every server can check it, only a completed
//! sign-in gives one, and a new password ends all of them.

use base64::Engine;
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::Sha256;

pub const COOKIE_NAME: &str = "pylon_known_browser";
pub const LIFETIME_SECS: u64 = 180 * 24 * 60 * 60;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

fn mac(password_hash: &str, user_id: &str, id: &str, expires_at: &str) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(password_hash.as_bytes())
        .expect("HMAC accepts any key length");
    for part in ["pylon known browser", user_id, id, expires_at] {
        mac.update(&(part.len() as u64).to_be_bytes());
        mac.update(part.as_bytes());
    }
    mac
}

/// A cookie value for a browser that just signed in as `user_id`.
pub fn mint(password_hash: &str, user_id: &str, now: u64) -> String {
    let mut id = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut id);
    let id = B64.encode(id);
    let expires_at = (now + LIFETIME_SECS).to_string();
    let tag = mac(password_hash, user_id, &id, &expires_at)
        .finalize()
        .into_bytes();
    format!("{id}.{expires_at}.{}", B64.encode(tag))
}

/// The id of the browser, when `value` is a valid cookie of `user_id`.
pub fn verify(value: &str, password_hash: &str, user_id: &str, now: u64) -> Option<String> {
    if password_hash.is_empty() {
        return None;
    }
    let mut parts = value.split('.');
    let (id, expires_at, tag) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || expires_at.parse::<u64>().ok()? <= now {
        return None;
    }
    let tag = B64.decode(tag).ok()?;
    mac(password_hash, user_id, id, expires_at)
        .verify_slice(&tag)
        .ok()?;
    Some(id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cookie_is_valid_for_its_user_and_password_until_it_expires() {
        let value = mint("$argon2id$one", "ada", 1_000);
        let id = verify(&value, "$argon2id$one", "ada", 1_001).expect("valid");
        assert!(value.starts_with(&id));
        assert_ne!(value, mint("$argon2id$one", "ada", 1_000));

        assert_eq!(verify(&value, "$argon2id$two", "ada", 1_001), None);
        assert_eq!(verify(&value, "$argon2id$one", "bea", 1_001), None);
        assert_eq!(
            verify(&value, "$argon2id$one", "ada", 1_000 + LIFETIME_SECS),
            None
        );
        let later = value.replace(
            &(1_000 + LIFETIME_SECS).to_string(),
            &(2_000 + LIFETIME_SECS).to_string(),
        );
        assert_eq!(verify(&later, "$argon2id$one", "ada", 1_001), None);
        for bad in ["", "a.b", "a.1.b.c", "...", "x.99999999999.!"] {
            assert_eq!(verify(bad, "$argon2id$one", "ada", 1_001), None, "{bad}");
        }
        assert_eq!(verify(&mint("", "ada", 1_000), "", "ada", 1_001), None);
    }
}
