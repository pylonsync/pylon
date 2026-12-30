//! A sign-in or a proof that runs while the account it names changes.

use super::*;
use pylon_auth::verification::TokenKind;
use serde_json::json;

/// The account with `row`, which moves to `patch` after `reads` reads.
fn changes_after(
    store: &UserStubStore,
    reads: usize,
    row: serde_json::Value,
    patch: serde_json::Value,
) {
    let mut row = row;
    row["id"] = json!("u-1");
    row["changesAfter"] = json!({ "reads": reads, "patch": patch });
    *store.row_override.lock().unwrap() = Some(row);
}

fn verified(email: &str) -> serde_json::Value {
    json!({ "email": email, "emailVerified": "2026-01-01T00:00:00Z" })
}

const OLD: &str = "alice@example.com";

/// The code and the link are in the old mailbox, so they give no session once
/// the account has another address.
#[test]
fn a_mailed_sign_in_ends_with_the_address_of_the_account() {
    let anon = AuthContext::anonymous();
    for moves in [false, true] {
        for by_link in [false, true] {
            with_user_ctx(true, &anon, |ctx, store, _, codes| {
                let to = if moves { "new@example.com" } else { OLD };
                changes_after(store, 1, verified(OLD), json!({ "email": to }));
                let (status, reply) = if by_link {
                    let link = ctx.verification.mint(TokenKind::MagicLink, OLD, None, None);
                    let body = json!({ "token": link.plaintext });
                    post(ctx, "/api/auth/magic-link/verify", body, None)
                } else {
                    let code = codes.try_create(OLD).unwrap();
                    let body = json!({ "email": OLD, "code": code });
                    post(ctx, "/api/auth/magic/verify", body, None)
                };
                assert_eq!(status, if moves { 409 } else { 200 }, "{reply}");
                let sessions = ctx.session_store.list_for_user("u-1").len();
                assert_eq!(sessions, usize::from(!moves));
            });
        }
    }
}

#[test]
fn a_phone_sign_in_ends_with_the_number_of_the_account() {
    let anon = AuthContext::anonymous();
    const PHONE: &str = "+15550100";
    for removed in [false, true] {
        with_user_ctx(true, &anon, |ctx, store, _, _| {
            let phone = if removed { json!(null) } else { json!(PHONE) };
            changes_after(
                store,
                1,
                json!({ "phone": PHONE, "phoneVerified": "2026-01-01T00:00:00Z" }),
                json!({ "phone": phone }),
            );
            let code = ctx.phone_codes.try_create(PHONE).unwrap();
            let body = json!({ "phone": PHONE, "code": code });
            let (status, reply) = post(ctx, "/api/auth/phone/verify", body, None);
            assert_eq!(status, if removed { 409 } else { 200 }, "{reply}");
            let sessions = ctx.session_store.list_for_user("u-1").len();
            assert_eq!(sessions, usize::from(!removed));
        });
    }
}

/// The account is deactivated while the new password is hashed. It keeps the
/// link and everything it signs in with, for a reactivation.
#[test]
fn a_deactivation_during_a_password_reset_keeps_the_link_and_the_password() {
    std::env::set_var("PYLON_DISABLE_HIBP", "1");
    with_user_ctx(true, &AuthContext::anonymous(), |ctx, store, _, _| {
        let mut row = verified(OLD);
        row["scimActive"] = json!(true);
        changes_after(store, 1, row, json!({ "scimActive": false }));
        let link = ctx
            .verification
            .mint(TokenKind::PasswordReset, OLD, None, None);
        let body = json!({ "token": link.plaintext, "newPassword": "an-unusual-phrase-12" });
        let (status, reply) = post(ctx, "/api/auth/password/reset/complete", body, None);
        assert_eq!(status, 409, "{reply}");
        assert!(store.last_update.lock().unwrap().is_none());
        let kept = ctx
            .verification
            .check(&link.plaintext, TokenKind::PasswordReset);
        assert!(kept.is_ok());
        assert!(ctx.session_store.list_for_user("u-1").is_empty());
    });
}

/// The first proof of an address clears what somebody else may have set. An
/// account that is deactivated right before that keeps it all.
#[test]
fn a_deactivation_during_the_first_proof_keeps_the_credentials() {
    for deactivated in [false, true] {
        with_user_ctx(true, &AuthContext::anonymous(), |ctx, store, _, _| {
            let row = json!({ "email": OLD, "emailVerified": null, "passwordHash": "a-hash", "scimActive": true });
            changes_after(store, 1, row, json!({ "scimActive": !deactivated }));
            ctx.session_store.create("u-1".into());
            let found = json!({ "id": "u-1", "email": OLD });
            let claim = routes::auth::claim_account_by_email_proof(ctx, &found);
            assert_eq!(claim.is_err(), deactivated);
            let row = store.row_override.lock().unwrap().clone().unwrap();
            if deactivated {
                assert_eq!(row["passwordHash"], "a-hash");
            }
            assert_eq!(row["emailVerified"].is_null(), deactivated, "{row}");
            let sessions = ctx.session_store.list_for_user("u-1").len();
            assert_eq!(sessions, usize::from(deactivated));
        });
    }
}

/// Nobody proved the new address, so it does not become a verified one.
#[test]
fn a_proof_verifies_only_the_address_it_was_made_for() {
    let alice = AuthContext::authenticated("u-1".into());
    let row = json!({ "email": OLD });
    let moved = json!({ "email": "new@example.com" });
    let verified = |store: &UserStubStore| {
        let row = store.row_override.lock().unwrap().clone().unwrap();
        !row["emailVerified"].is_null()
    };
    with_user_ctx(true, &alice, |ctx, store, _, codes| {
        let code = codes.try_create(OLD).unwrap();
        changes_after(store, 1, row.clone(), moved.clone());
        let body = json!({ "code": code });
        let (status, reply) = post(ctx, "/api/auth/email/verify", body, None);
        assert_eq!(status, 409, "{reply}");
        assert!(!verified(store));
    });
    let anon = AuthContext::anonymous();
    for reads in [0, 1] {
        with_user_ctx(true, &anon, |ctx, store, _, _| {
            changes_after(store, reads, row.clone(), moved.clone());
            let found = json!({ "id": "u-1", "email": OLD });
            let claim = routes::auth::claim_account_by_email_proof(ctx, &found);
            assert_eq!(claim.err().unwrap().code, "ACCOUNT_CHANGED", "{reads}");
            assert!(!verified(store));
        });
    }
}

/// What is in the mailbox from before a password change opens nothing.
#[test]
fn a_password_change_voids_mailed_links_and_codes() {
    std::env::set_var("PYLON_DISABLE_HIBP", "1");
    let alice = AuthContext::authenticated("u-1".into());
    with_user_ctx(true, &alice, |ctx, store, _, codes| {
        let mut row = verified(OLD);
        row["id"] = json!("u-1");
        row["passwordHash"] = json!(pylon_auth::password::hash_password("the-current-one-4"));
        *store.row_override.lock().unwrap() = Some(row);
        let session = ctx.session_store.create("u-1".into());
        let links = [TokenKind::PasswordReset, TokenKind::MagicLink]
            .map(|kind| (kind, ctx.verification.mint(kind, OLD, None, None)));
        let code = codes.try_create(OLD).unwrap();
        let (status, reply) = post(
            ctx,
            "/api/auth/password/change",
            json!({ "currentPassword": "the-current-one-4", "newPassword": "an-unusual-phrase-12" }),
            Some(&session.token),
        );
        assert_eq!(status, 200, "{reply}");
        assert_eq!(reply["revoked_pending_tokens"], 2);
        for (kind, link) in links {
            assert!(ctx.verification.check(&link.plaintext, kind).is_err());
        }
        assert!(codes.try_verify(OLD, &code).is_err());
    });
}
