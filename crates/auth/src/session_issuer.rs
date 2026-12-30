//! Sessions that an operator made for a user.
//!
//! `POST /api/auth/session` signs a user in without a credential of theirs.
//! Such a session records who asked for it, and ends when that person loses
//! access. A refreshed token and a second session made from it keep the
//! issuer.

use crate::account_status::AccountStatus;
use crate::{Session, SessionEnd, SessionStore};

/// The issuer of a session made with `PYLON_ADMIN_TOKEN`, which names no
/// person. It ends like any other session of the user.
pub const ADMIN_TOKEN_ISSUER: &str = "admin_token";

impl SessionStore {
    /// [`SessionStore::create_on`] for a session that `issuer` makes for
    /// `user_id`: the user id of an operator or an admin, or
    /// [`ADMIN_TOKEN_ISSUER`].
    pub fn create_issued(&self, host: Option<&str>, user_id: String, issuer: String) -> Session {
        let mut session = Session::with_lifetime(user_id, self.default_lifetime_secs);
        session.bound_host = self.tenant_host(host).map(|t| t.binding);
        session.issuer = Some(issuer);
        self.store_new(session)
    }

    /// End every session that `issuer` made. Returns how many ended. `Err`
    /// when the backend keeps them: they still work. Safe to call again.
    pub fn try_revoke_issued_by(&self, issuer: &str) -> Result<usize, String> {
        let stored = match &self.backend {
            Some(b) => b.remove_issued_by(issuer)?,
            None => Vec::new(),
        };
        let users: std::collections::HashMap<String, String> = {
            let mut cache = self.sessions.lock().unwrap();
            // A read that is under way may have seen a row before it went.
            cache.removals += 1;
            let cached = cache.by_token.values().map(|c| &c.session);
            let ended: std::collections::HashMap<_, _> = cached
                .filter(|s| s.issuer.as_deref() == Some(issuer))
                .map(|s| (s.token.clone(), s.user_id.clone()))
                .chain(stored)
                .collect();
            for token in ended.keys() {
                cache.remove(token);
            }
            ended
        };
        self.sessions_ended(users.values().map(String::as_str), SessionEnd::Revoked);
        Ok(users.len())
    }

    /// Whether the user of `session`, or the person who made it for them, is
    /// deactivated.
    pub(crate) fn is_deactivated(&self, session: &Session) -> bool {
        std::iter::once(&session.user_id)
            .chain(&session.issuer)
            .any(|id| self.account_status(id) == AccountStatus::Deactivated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn issued_sessions_end_with_their_issuer() {
        let store = SessionStore::new();
        let issued = |issuer: &str| store.create_issued(None, "ada".into(), issuer.into());
        let own = store.create("ada".into());
        let other = issued("op_other");
        let mint = issued("op_gone");
        let refreshed = store.refresh(&mint.token).unwrap().unwrap();
        let second = store.create_from(&refreshed.token).unwrap();
        assert_eq!(second.issuer.as_deref(), Some("op_gone"));

        assert_eq!(store.try_revoke_issued_by("op_gone"), Ok(2));
        assert_eq!(store.try_revoke_issued_by("op_gone"), Ok(0));
        assert!(store.get(&refreshed.token).is_none());
        assert!(store.get(&second.token).is_none());
        assert!(store.get(&own.token).is_some());
        assert!(store.get(&other.token).is_some());
    }

    #[test]
    fn an_issued_session_stops_when_its_issuer_is_deactivated() {
        let store = SessionStore::new();
        let session = store.create_issued(None, "ada".into(), "boss".into());
        assert!(store.get(&session.token).is_some());
        store.set_account_check(Arc::new(|user_id| Ok(user_id != "boss")));
        assert!(store.get(&session.token).is_none());
        assert_eq!(store.refresh(&session.token), Ok(None));
    }
}
