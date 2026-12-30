//! Deactivated accounts.
//!
//! A provisioning system (SCIM) or the app's server code deactivates a user
//! on the User row. The user keeps their stored credentials but is no one
//! while the row says so: a session, a JWT, an API key or an OIDC token of
//! theirs is refused, on every server, because each lookup reads the row.
//! After reactivation the credentials that are still stored work again.
//!
//! Where the row lives is the runtime's knowledge; it installs a check with
//! [`SessionStore::set_account_check`]. Without one, every account is active.

use std::sync::Arc;

use crate::{SessionEnd, SessionStore};

/// `user_id -> is active`. `Err` when the row cannot be read. A user with no
/// row is active here: guests and Studio operators have none.
pub type AccountCheck = Arc<dyn Fn(&str) -> Result<bool, String> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountStatus {
    Active,
    Deactivated,
    /// The row could not be read.
    Unknown,
}

impl SessionStore {
    /// Install the check that says whether an account is active.
    pub fn set_account_check(&self, check: AccountCheck) {
        *self.account_check.write().unwrap() = Some(check);
    }

    /// Whether the account of `user_id` may be used now.
    pub fn account_status(&self, user_id: &str) -> AccountStatus {
        let Some(check) = self.account_check.read().unwrap().clone() else {
            return AccountStatus::Active;
        };
        if user_id.starts_with("guest_") {
            return AccountStatus::Active;
        }
        match check(user_id) {
            Ok(true) => AccountStatus::Active,
            Ok(false) => AccountStatus::Deactivated,
            Err(e) => {
                tracing::warn!("[auth] reading the status of an account failed: {e}");
                AccountStatus::Unknown
            }
        }
    }

    /// End every session of `user_id` and have every server check the user's
    /// open connections now, also those that use an API key or a JWT. `Err`
    /// when the stored sessions could not be removed; the connections are
    /// checked anyway. Safe to call again.
    pub fn end_access(&self, user_id: &str) -> Result<usize, String> {
        let ended = self.try_revoke_all_for_user(user_id);
        // Ending a session has already reported the user.
        if !matches!(ended, Ok(n) if n > 0) {
            self.access_changed(user_id);
        }
        ended
    }

    /// A credential or a role of `user_id` was removed: have every server
    /// check the user's open connections now. A connection whose credential
    /// still stands for the same identity stays open.
    pub fn access_changed(&self, user_id: &str) {
        self.sessions_ended([user_id], SessionEnd::Revoked);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::api_key::ApiKeyStore;
    use crate::{resolve_bearer_token, SessionUse};
    use std::sync::Mutex;

    struct Setup {
        sessions: SessionStore,
        keys: ApiKeyStore,
        row: Arc<Mutex<Result<bool, String>>>,
    }

    fn setup() -> Setup {
        let sessions = SessionStore::new();
        let row = Arc::new(Mutex::new(Ok(true)));
        let read = Arc::clone(&row);
        sessions.set_account_check(Arc::new(move |_| read.lock().unwrap().clone()));
        Setup {
            sessions,
            keys: ApiKeyStore::new(),
            row,
        }
    }

    impl Setup {
        fn user_of(&self, token: &str) -> Result<Option<String>, &'static str> {
            resolve_bearer_token(
                Some(token),
                SessionUse::Token { host: None },
                &self.sessions,
                &self.keys,
                None,
                Some("secret"),
                Some("iss"),
            )
            .map(|ctx| ctx.user_id)
        }
    }

    #[test]
    fn a_deactivated_account_is_no_one_until_it_is_active_again() {
        let s = setup();
        let session = s.sessions.create("u".into());
        let (key, _) = s.keys.create("u".into(), "k".into(), None, None).unwrap();
        // A JWT that another service signed names no session.
        let jwt = crate::jwt::mint(
            b"secret",
            &crate::jwt::JwtClaims {
                sub: "u".into(),
                iat: session.created_at,
                exp: session.expires_at,
                iss: "iss".into(),
                tenant_id: None,
                roles: Vec::new(),
                session_id: None,
            },
        );
        let user = Ok(Some("u".to_string()));
        for token in [&session.token, &key, &jwt] {
            assert_eq!(s.user_of(token), user);
        }

        *s.row.lock().unwrap() = Ok(false);
        assert_eq!(s.user_of(&session.token), Ok(None));
        assert_eq!(s.user_of(&key), Err("ACCOUNT_DEACTIVATED"));
        assert_eq!(s.user_of(&jwt), Err("ACCOUNT_DEACTIVATED"));
        assert!(s.sessions.get_current(&session.token).is_none());
        assert!(s.sessions.refresh(&session.token).unwrap().is_none());
        assert!(s.sessions.create_from(&session.token).is_none());

        *s.row.lock().unwrap() = Ok(true);
        for token in [&session.token, &key, &jwt] {
            assert_eq!(s.user_of(token), user);
        }
    }

    /// A deactivation removes the stored sessions, so a session that is still
    /// stored works while the row cannot be read. A key is not removed.
    #[test]
    fn an_unreadable_row_refuses_a_key_and_keeps_a_session() {
        let s = setup();
        let session = s.sessions.create("u".into());
        let (key, _) = s.keys.create("u".into(), "k".into(), None, None).unwrap();
        *s.row.lock().unwrap() = Err("down".into());
        assert_eq!(s.user_of(&session.token), Ok(Some("u".into())));
        assert_eq!(s.user_of(&key), Err(crate::CREDENTIAL_CHECK_FAILED));
    }

    #[test]
    fn end_access_reports_the_user_also_without_a_session() {
        let s = setup();
        let reported = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&reported);
        s.sessions
            .on_session_end(Arc::new(move |users: &[String], how| {
                seen.lock().unwrap().push((users.to_vec(), how));
            }));
        let once = vec![(vec!["u".to_string()], SessionEnd::Revoked)];
        assert_eq!(s.sessions.end_access("u"), Ok(0));
        assert_eq!(std::mem::take(&mut *reported.lock().unwrap()), once);
        s.sessions.create("u".into());
        assert_eq!(s.sessions.end_access("u"), Ok(1));
        assert_eq!(*reported.lock().unwrap(), once);
    }
}
