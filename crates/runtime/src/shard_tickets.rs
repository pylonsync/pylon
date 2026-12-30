//! Shard ticket signing and verification for this host (see
//! `pylon_realtime::ticket`).
//!
//! The ticket secret is `PYLON_SHARD_TICKET_SECRET` when set, else derived
//! from the host's signing secret (`PYLON_JWT_SECRET`, then
//! `PYLON_ENCRYPTION_KEY`, then a key kept in `.pylon/`). Machines that
//! verify each other's tickets need the same value: set one of the two
//! environment variables on all of them.

use std::sync::{Arc, RwLock};

use hmac::{Hmac, Mac};
use pylon_auth::AuthContext;
use pylon_realtime::{ShardAuth, ShardTicket, TicketError, TicketOrigin};
use sha2::Sha256;

/// The longest lifetime a ticket can be minted with.
pub const MAX_TTL_SECS: u64 = 3600;
/// Lifetime when the caller does not pass one.
pub const DEFAULT_TTL_SECS: u64 = 60;

pub fn ticket_secret() -> &'static [u8] {
    static CELL: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    CELL.get_or_init(|| {
        if let Ok(v) = std::env::var("PYLON_SHARD_TICKET_SECRET") {
            if !v.is_empty() {
                return v.into_bytes();
            }
        }
        // On several machines, the key in the shard directory: a ticket one
        // machine mints verifies on the machine that runs the shard.
        if let Some(key) = crate::shard_cluster::ticket_key() {
            return key;
        }
        // Domain separation: a ticket signature is never valid as a file-URL
        // signature, or the reverse.
        let mut mac = Hmac::<Sha256>::new_from_slice(crate::file_urls::signing_secret())
            .expect("HMAC takes any key length");
        mac.update(b"pylon-shard-ticket-v1");
        mac.finalize().into_bytes().to_vec()
    })
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Time a player can stay on tickets the server renews (at a deploy, or when
/// it moves to another shard) before the app must issue a new one.
const MAX_RENEWAL_SECS: u64 = 24 * 3600;

type SessionCheck = Arc<dyn Fn(&str) -> bool + Send + Sync>;

static SESSION_CHECK: RwLock<Option<SessionCheck>> = RwLock::new(None);

/// Set how to ask whether a user has a live session.
pub fn set_session_check(check: impl Fn(&str) -> bool + Send + Sync + 'static) {
    *SESSION_CHECK.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(check));
}

/// Whether `user_id` has a live session. False with no user, and in a
/// process that has no session store.
fn has_session(user_id: Option<&str>) -> bool {
    let check = SESSION_CHECK
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match (check, user_id) {
        (Some(check), Some(user)) => check(user),
        _ => false,
    }
}

/// Where the tickets of a connected caller began.
pub(crate) fn origin_of(auth: &ShardAuth) -> TicketOrigin {
    match &auth.ticket {
        Some(t) if t.origin.first_iat > 0 => t.origin,
        // A ticket an older server issued.
        Some(t) => TicketOrigin {
            first_iat: if t.iat > 0 { t.iat } else { unix_now() },
            ..Default::default()
        },
        None => TicketOrigin {
            first_iat: unix_now(),
            signed_in: has_session(auth.user_id.as_deref()),
            by_session: true,
        },
    }
}

/// A new ticket in place of one the app issued, or `None` when only the app
/// can issue it: the user signed out of every session since, or the first
/// ticket is older than [`MAX_RENEWAL_SECS`]. Reads the session store.
pub(crate) fn renew(
    shard: &str,
    sid: &str,
    user_id: Option<String>,
    claims: serde_json::Value,
    origin: TicketOrigin,
    ttl_secs: u64,
) -> Option<String> {
    let too_old = unix_now().saturating_sub(origin.first_iat) > MAX_RENEWAL_SECS;
    if too_old || (origin.signed_in && !has_session(user_id.as_deref())) {
        return None;
    }
    Some(sign(shard, sid, user_id, claims, origin, ttl_secs))
}

/// The ticket of a transfer frame when [`renew`] gives none. A player that
/// joined with a session gets an empty one and connects with the session. The
/// others get a ticket that has expired: a client asks its ticket function for
/// a new one then, and one up to 0.22.110 asks for no other reason.
pub(crate) fn stand_in(shard: &str, sid: &str, origin: TicketOrigin) -> String {
    if origin.by_session {
        return String::new();
    }
    pylon_realtime::sign_ticket(
        ticket_secret(),
        &ShardTicket {
            shard: shard.to_string(),
            sid: sid.to_string(),
            user_id: None,
            exp: 1,
            iat: 1,
            claims: serde_json::Value::Null,
            origin: TicketOrigin::default(),
        },
    )
}

/// Mint a ticket for `shard` and `sid`, valid for `ttl_secs` (default 60,
/// at most one hour).
pub fn mint(
    shard: &str,
    sid: &str,
    user_id: Option<String>,
    claims: serde_json::Value,
    ttl_secs: Option<u64>,
) -> String {
    let origin = TicketOrigin {
        first_iat: unix_now(),
        signed_in: has_session(user_id.as_deref()),
        by_session: false,
    };
    let ttl = ttl_secs.unwrap_or(DEFAULT_TTL_SECS);
    sign(shard, sid, user_id, claims, origin, ttl)
}

fn sign(
    shard: &str,
    sid: &str,
    user_id: Option<String>,
    claims: serde_json::Value,
    origin: TicketOrigin,
    ttl_secs: u64,
) -> String {
    pylon_realtime::sign_ticket(
        ticket_secret(),
        &ShardTicket {
            shard: shard.to_string(),
            sid: sid.to_string(),
            user_id,
            exp: unix_now() + ttl_secs.clamp(1, MAX_TTL_SECS),
            iat: unix_now(),
            claims,
            origin,
        },
    )
}

pub fn verify(token: &str) -> Result<ShardTicket, TicketError> {
    pylon_realtime::verify_ticket(ticket_secret(), token, unix_now())
}

/// The shard auth for a session, with a verified ticket when one was sent.
/// A ticket that fails verification is an error, not a silent downgrade.
pub fn shard_auth(auth: &AuthContext, ticket: Option<&str>) -> Result<ShardAuth, TicketError> {
    let ticket = match ticket.filter(|t| !t.is_empty()) {
        Some(t) => Some(verify(t)?),
        None => None,
    };
    Ok(ShardAuth {
        user_id: auth.user_id.clone(),
        is_admin: auth.is_admin,
        roles: auth.roles.clone(),
        tenant_id: auth.tenant_id.clone(),
        ticket,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn renewed(origin: TicketOrigin, user: &str) -> Option<ShardTicket> {
        renew(
            "s",
            "p",
            Some(user.into()),
            serde_json::Value::Null,
            origin,
            600,
        )
        .map(|t| verify(&t).unwrap())
    }

    /// One test, because the session check is one for the process.
    #[test]
    fn a_renewal_needs_a_recent_first_ticket_and_a_live_session() {
        let now = unix_now();
        let origin = |age: u64, signed_in| TicketOrigin {
            first_iat: now - age,
            signed_in,
            by_session: false,
        };
        // An app that issues tickets to users with no session.
        let t = renewed(origin(60, false), "renewal-nobody").unwrap();
        assert_eq!(t.origin, origin(60, false));
        assert!(renewed(origin(MAX_RENEWAL_SECS + 5, false), "renewal-nobody").is_none());

        // In place of that one: an expired ticket, or none for a player that
        // joined with a session.
        let expired = stand_in("s", "p", origin(MAX_RENEWAL_SECS + 5, false));
        assert_eq!(verify(&expired).unwrap_err(), TicketError::Expired);
        let joined = origin_of(&ShardAuth {
            user_id: Some("renewal-nobody".into()),
            ..Default::default()
        });
        assert_eq!(stand_in("s", "p", joined), "");

        let signed_in = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let check = Arc::clone(&signed_in);
        set_session_check(move |user| {
            user == "renewal-alice" && check.load(std::sync::atomic::Ordering::SeqCst)
        });
        let first = verify(&mint(
            "s",
            "p",
            Some("renewal-alice".into()),
            serde_json::Value::Null,
            None,
        ))
        .unwrap();
        assert!(first.origin.signed_in);
        let auth = ShardAuth {
            ticket: Some(first),
            ..Default::default()
        };
        assert!(renewed(origin_of(&auth), "renewal-alice").is_some());
        signed_in.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(renewed(origin_of(&auth), "renewal-alice").is_none());
    }
}
