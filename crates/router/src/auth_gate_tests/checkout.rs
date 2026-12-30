//! `POST /api/billing/checkout` against a stand-in for Stripe.

use super::*;
use pylon_auth::stripe::StripeConfig;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{Arc, Mutex};

/// Every request as `(path, Idempotency-Key, body)`.
type Requests = Arc<Mutex<Vec<(String, String, String)>>>;

fn fake_stripe(prices: &[&str]) -> (StripeConfig, Requests) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let api_base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Requests::default();
    let seen = Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut reader = BufReader::new(stream.unwrap());
            let mut lines = Vec::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                lines.push(line.trim().to_string());
            }
            let header = |name: &str| {
                lines
                    .iter()
                    .filter_map(|l| l.split_once(':'))
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.trim().to_string())
                    .unwrap_or_default()
            };
            let mut body = vec![0; header("content-length").parse().unwrap()];
            reader.read_exact(&mut body).unwrap();
            let path = lines[0].split(' ').nth(1).unwrap().to_string();
            let answer = if path == "/v1/customers" {
                json!({ "id": "cus_new" })
            } else {
                json!({ "id": "cs_1", "url": "https://checkout.stripe.test/cs_1" })
            }
            .to_string();
            let body = String::from_utf8(body).unwrap();
            let key = header("idempotency-key");
            seen.lock().unwrap().push((path, key, body));
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            )
            .unwrap();
        }
    });
    let config = StripeConfig {
        api_key: "sk_test".into(),
        webhook_secret: None,
        checkout_prices: prices.iter().map(|p| p.to_string()).collect(),
        api_base,
    };
    (config, requests)
}

fn checkout(ctx: &RouterContext, stripe: &StripeConfig, body: Value) -> (u16, Value) {
    let answer = routes::billing::checkout_with(ctx, &body.to_string(), stripe);
    let (status, body) = answer.unwrap_or_else(|refused| refused);
    (status, serde_json::from_str(&body).unwrap())
}

fn code(reply: &Value) -> &str {
    reply["error"]["code"].as_str().unwrap()
}

#[test]
fn a_checkout_takes_only_the_listed_prices() {
    let alice = AuthContext::authenticated("u-1".into());
    with_user_ctx(true, &alice, |ctx, _, _, _| {
        let (stripe, requests) = fake_stripe(&["price_pro", "price_team"]);
        for (body, expected) in [
            (json!({ "priceIds": ["price_old"] }), "PRICE_NOT_ALLOWED"),
            (
                json!({ "priceIds": ["price_pro", "price_old"] }),
                "PRICE_NOT_ALLOWED",
            ),
            (json!({ "priceIds": ["price_pro", 7] }), "MISSING_PRICES"),
            (json!({ "priceIds": [] }), "MISSING_PRICES"),
            (
                json!({ "priceIds": ["price_pro"], "mode": "setup" }),
                "INVALID_MODE",
            ),
        ] {
            let (status, reply) = checkout(ctx, &stripe, body);
            assert_eq!((status, code(&reply)), (400, expected));
        }
        let (unset, _) = fake_stripe(&[]);
        let (status, reply) = checkout(ctx, &unset, json!({ "priceIds": ["price_pro"] }));
        assert_eq!(
            (status, code(&reply)),
            (503, "CHECKOUT_PRICES_NOT_CONFIGURED")
        );
        let message = reply["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("PYLON_STRIPE_CHECKOUT_PRICES"),
            "{message}"
        );
        assert!(requests.lock().unwrap().is_empty());
    });
}

#[test]
fn a_checkout_needs_a_user_with_a_row() {
    let guest = AuthContext::guest("guest_1".into());
    let removed = AuthContext::authenticated("removed".into());
    let nobody = AuthContext::anonymous();
    for auth in [&guest, &removed, &nobody] {
        with_user_ctx(true, auth, |ctx, _, _, _| {
            let (stripe, requests) = fake_stripe(&["price_pro"]);
            let (status, reply) = checkout(ctx, &stripe, json!({ "priceIds": ["price_pro"] }));
            assert_eq!((status, code(&reply)), (401, "AUTH_REQUIRED"));
            assert!(requests.lock().unwrap().is_empty());
        });
    }
}

#[test]
fn a_user_gets_one_stripe_customer() {
    let alice = AuthContext::authenticated("u-1".into());
    let row = json!({ "id": "u-1", "email": "alice@example.com" });
    let body = json!({ "priceIds": ["price_pro"] });
    with_user_ctx(true, &alice, |ctx, store, _, _| {
        let (stripe, requests) = fake_stripe(&["price_pro"]);
        let customer = |store: &UserStubStore| {
            store.row_override.lock().unwrap().clone().unwrap()["stripeCustomerId"].clone()
        };
        let set = |extra: Value| {
            let mut row = row.clone();
            row.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            *store.row_override.lock().unwrap() = Some(row);
            requests.lock().unwrap().clear();
        };
        // The first checkout stores the customer, the second one uses it.
        set(json!({}));
        assert_eq!(checkout(ctx, &stripe, body.clone()).0, 200);
        assert_eq!(customer(store), "cus_new");
        assert_eq!(checkout(ctx, &stripe, body.clone()).0, 200);
        let paths = |requests: &Requests| -> Vec<String> {
            let requests = requests.lock().unwrap();
            requests.iter().map(|(path, _, _)| path.clone()).collect()
        };
        let sessions = "/v1/checkout/sessions";
        assert_eq!(paths(&requests), ["/v1/customers", sessions, sessions]);
        let key = requests.lock().unwrap()[0].1.clone();
        assert_eq!(key.len(), 64, "{key}");

        // Another request stored one in the meantime: that one pays.
        set(
            json!({ "changesAfter": { "reads": 1, "patch": { "stripeCustomerId": "cus_first" } } }),
        );
        assert_eq!(checkout(ctx, &stripe, body.clone()).0, 200);
        assert_eq!(customer(store), "cus_first");
        let requests_now = requests.lock().unwrap().clone();
        assert_eq!(requests_now[0].1, key, "a repeated create has the same key");
        assert!(requests_now[1].2.contains("customer=cus_first"));

        // A customer that cannot be stored pays nothing.
        set(json!({ "writesFail": true }));
        assert!(checkout(ctx, &stripe, body.clone()).0 >= 500);
        assert_eq!(paths(&requests), ["/v1/customers"]);
    });
}
