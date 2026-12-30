//! Requests for a mailed link: `/api/auth/password/reset/request` and
//! `/api/auth/magic-link/send`.

use super::*;
use pylon_auth::rate_limit::AuthBucket;
use serde_json::json;

const RESET: &str = "/api/auth/password/reset/request";
const LINK: &str = "/api/auth/magic-link/send";

fn ask(ctx: &RouterContext, route: &str, email: &str) -> (u16, serde_json::Value) {
    post(ctx, route, json!({ "email": email }), None)
}

/// The answer must not show whether the address has an account.
#[test]
fn a_reset_request_answers_the_same_with_and_without_an_account() {
    with_user_ctx(false, &AuthContext::anonymous(), |ctx, _, mail, _| {
        let known = ask(ctx, RESET, "alice@example.com");
        assert_eq!(known, (200, json!({ "sent": true })));
        assert_eq!(mail.sent.lock().unwrap().len(), 1);
        assert_eq!(ask(ctx, RESET, "nobody@example.com"), known);
        assert_eq!(mail.sent.lock().unwrap().len(), 1);
    });
}

/// A second request in the same minute gets the same answer and no mail.
#[test]
fn links_to_one_address_are_a_minute_apart() {
    for route in [RESET, LINK] {
        with_user_ctx(false, &AuthContext::anonymous(), |ctx, _, mail, _| {
            for _ in 0..3 {
                let reply = ask(ctx, route, "alice@example.com");
                assert_eq!(reply, (200, json!({ "sent": true })), "{route}");
            }
            assert_eq!(mail.sent.lock().unwrap().len(), 1, "{route}");
        });
    }
}

/// A mail that did not go out does not count as one of the last minute.
#[test]
fn a_link_that_was_not_sent_can_be_asked_for_again_at_once() {
    for route in [RESET, LINK] {
        with_user_ctx(false, &AuthContext::anonymous(), |ctx, _, mail, _| {
            let set_down = |down| mail.down.store(down, std::sync::atomic::Ordering::Relaxed);
            set_down(true);
            ask(ctx, route, "alice@example.com");
            set_down(false);
            assert_eq!(ask(ctx, route, "alice@example.com").0, 200, "{route}");
            assert_eq!(mail.sent.lock().unwrap().len(), 1, "{route}");
        });
    }
}

/// A link that could not be stored signs nobody in, so no mail carries it.
#[test]
fn a_sign_in_link_that_was_not_stored_is_not_sent() {
    use pylon_auth::verification::{
        InMemoryVerificationBackend, VerificationBackend, VerificationStore, VerificationToken,
    };
    #[derive(Default)]
    struct Down(InMemoryVerificationBackend);
    impl VerificationBackend for Down {
        fn put(&self, _: &VerificationToken) -> Result<(), String> {
            Err("disk full".into())
        }
        fn put_only(&self, _: &VerificationToken, _: u64) -> Result<(), String> {
            Err("disk full".into())
        }
        fn get(&self, id: &str) -> Option<VerificationToken> {
            self.0.get(id)
        }
        fn by_prefix(&self, prefix: &str) -> Vec<VerificationToken> {
            self.0.by_prefix(prefix)
        }
        fn mark_consumed(&self, id: &str, now: u64) -> bool {
            self.0.mark_consumed(id, now)
        }
        fn consume_all_for_user(&self, user: &str, now: u64) -> Result<usize, String> {
            self.0.consume_all_for_user(user, now)
        }
        fn consume_all_for_email(&self, email: &str, now: u64) -> Result<usize, String> {
            self.0.consume_all_for_email(email, now)
        }
        fn unconsumed_for_user(&self, user: &str) -> Result<Vec<VerificationToken>, String> {
            self.0.unconsumed_for_user(user)
        }
        fn purge_expired(&self, now: u64) {
            self.0.purge_expired(now)
        }
    }
    with_user_ctx(false, &AuthContext::anonymous(), |ctx, _, mail, _| {
        let down = VerificationStore::with_backend(Box::new(Down::default()));
        let failing = RouterContext {
            verification: &down,
            response_headers: RefCell::new(Vec::new()),
            ..*ctx
        };
        let (status, reply) = ask(&failing, LINK, "alice@example.com");
        assert_eq!(
            (status, &reply["error"]["code"]),
            (503, &json!("LINK_NOT_CREATED"))
        );
        assert!(mail.sent.lock().unwrap().is_empty());
        // The next request does not have to wait.
        assert_eq!(ask(ctx, LINK, "alice@example.com").0, 200);
        assert_eq!(mail.sent.lock().unwrap().len(), 1);
    });
}

/// Strangers who ask for links to an address cannot use up a limit that its
/// owner needs.
#[test]
fn requests_from_other_clients_do_not_lock_an_address() {
    with_user_ctx(false, &AuthContext::anonymous(), |ctx, _, _, _| {
        let limiter = pylon_auth::rate_limit::AuthRateLimiter::shared();
        let email = "locked-out@example.com";
        for client in 0..200 {
            limiter.check(AuthBucket::Send, &format!("10.79.0.{client}"), Some(email));
        }
        assert_eq!(ask(ctx, RESET, email).0, 200);
        assert_eq!(ask(ctx, LINK, email).0, 200);
    });
}
