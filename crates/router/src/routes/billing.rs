//! `POST /api/billing/checkout`: a Stripe Checkout Session for the caller.

use super::auth::{rate_limited, store_failure};
use crate::{json_error, json_error_safe, json_error_with_hint, RouterContext};
use pylon_auth::rate_limit::AuthBucket;
use pylon_auth::stripe::{CheckoutMode, StripeConfig, CHECKOUT_PRICES_ENV};
use serde_json::{json, Value};

const CUSTOMER_FIELD: &str = "stripeCustomerId";

/// The body is `{ priceIds: [...], mode: "subscription" | "payment",
/// successUrl, cancelUrl }`.
pub(super) fn checkout(ctx: &RouterContext, body: &str) -> (u16, String) {
    match StripeConfig::from_env() {
        Some(stripe) => checkout_with(ctx, body, &stripe).unwrap_or_else(|refused| refused),
        None => (
            501,
            json_error_with_hint(
                "STRIPE_NOT_CONFIGURED",
                "Stripe billing is disabled",
                "Set PYLON_STRIPE_API_KEY (sk_test_… or sk_live_…) to enable",
            ),
        ),
    }
}

pub(crate) fn checkout_with(
    ctx: &RouterContext,
    body: &str,
    stripe: &StripeConfig,
) -> Result<(u16, String), (u16, String)> {
    let login_required = || (401, json_error("AUTH_REQUIRED", "Login required"));
    let user_id = match ctx.auth_ctx.user_id.as_deref() {
        Some(user_id) if ctx.auth_ctx.is_authenticated() => user_id,
        _ => return Err(login_required()),
    };
    let (prices, mode, success_url, cancel_url) = parse(body, stripe)?;
    let users = &ctx.store.manifest().auth.user.entity;
    let read = || {
        ctx.store
            .get_by_id(users, user_id)
            .map_err(|e| store_failure(&e))
    };
    let row = read()?.ok_or_else(login_required)?;
    if let Some(refused) = rate_limited(
        ctx,
        AuthBucket::Checkout,
        Some(user_id),
        "Too many checkouts. PYLON_BILLING_CHECKOUT_IP_PER_MIN and \
         PYLON_BILLING_CHECKOUT_ACCOUNT_PER_HOUR set the limits",
    ) {
        return Err(refused);
    }
    let customer = match customer_of(&row) {
        Some(id) => id,
        None => {
            let created = create_customer(ctx, stripe, users, user_id, &row)?;
            // Another request may have stored one first.
            let stored = ctx
                .store
                .update_if_matches(
                    users,
                    user_id,
                    &json!({ CUSTOMER_FIELD: row.get(CUSTOMER_FIELD) }),
                    &json!({ CUSTOMER_FIELD: created }),
                )
                .map_err(|e| {
                    tracing::error!("[stripe] storing customer {created} failed: {}", e.message);
                    store_failure(&e)
                })?;
            if stored {
                created
            } else {
                read()?
                    .as_ref()
                    .and_then(customer_of)
                    .ok_or_else(super::account_credentials::account_changed)?
            }
        }
    };
    let prices: Vec<&str> = prices.iter().map(String::as_str).collect();
    stripe
        .create_checkout(Some(&customer), &prices, mode, &success_url, &cancel_url)
        .map(|s| (200, json!({ "url": s.url, "id": s.id }).to_string()))
        .map_err(|e| {
            tracing::warn!("[stripe] checkout create failed: {e}");
            stripe_failed("Could not create checkout session")
        })
}

type Checkout = (Vec<String>, CheckoutMode, String, String);

fn parse(body: &str, stripe: &StripeConfig) -> Result<Checkout, (u16, String)> {
    let data: Value = serde_json::from_str(body).map_err(|e| {
        let error = json_error_safe("INVALID_JSON", "Invalid request body", &format!("{e}"));
        (400, error)
    })?;
    let missing = || (400, json_error("MISSING_PRICES", "priceIds is required"));
    let prices = data["priceIds"].as_array().ok_or_else(missing)?;
    let prices: Vec<String> = prices
        .iter()
        .map(|id| id.as_str().map(String::from))
        .collect::<Option<_>>()
        .filter(|ids: &Vec<String>| !ids.is_empty())
        .ok_or_else(missing)?;
    if stripe.checkout_prices.is_empty() {
        tracing::error!("[stripe] a checkout was refused: {CHECKOUT_PRICES_ENV} is not set");
        return Err((
            503,
            json_error_with_hint(
                "CHECKOUT_PRICES_NOT_CONFIGURED",
                &format!("Checkout is off because {CHECKOUT_PRICES_ENV} is not set"),
                &format!(
                    "Set {CHECKOUT_PRICES_ENV} to the price ids users can buy, separated by commas"
                ),
            ),
        ));
    }
    if let Some(other) = prices
        .iter()
        .find(|id| !stripe.checkout_prices.contains(id))
    {
        tracing::warn!("[stripe] a checkout asked for a price that is not in {CHECKOUT_PRICES_ENV}: {other:.100?}");
        return Err((
            400,
            json_error_with_hint(
                "PRICE_NOT_ALLOWED",
                "This price is not for sale here",
                &format!("Add the price id to {CHECKOUT_PRICES_ENV} to sell it"),
            ),
        ));
    }
    let mode = match &data["mode"] {
        Value::Null => CheckoutMode::Subscription,
        Value::String(mode) if mode == "subscription" => CheckoutMode::Subscription,
        Value::String(mode) if mode == "payment" => CheckoutMode::Payment,
        _ => {
            return Err((
                400,
                json_error("INVALID_MODE", "mode must be subscription or payment"),
            ))
        }
    };
    let url = |name: &str, default: &str| data[name].as_str().unwrap_or(default).to_string();
    Ok((
        prices,
        mode,
        url("successUrl", "/billing/success"),
        url("cancelUrl", "/billing/cancel"),
    ))
}

fn customer_of(row: &Value) -> Option<String> {
    let id = row.get(CUSTOMER_FIELD)?.as_str()?;
    (!id.is_empty()).then(|| id.to_string())
}

fn create_customer(
    ctx: &RouterContext,
    stripe: &StripeConfig,
    users: &str,
    user_id: &str,
    row: &Value,
) -> Result<String, (u16, String)> {
    let entities = &ctx.store.manifest().entities;
    let has_field = entities
        .iter()
        .any(|e| e.name == users && e.fields.iter().any(|f| f.name == CUSTOMER_FIELD));
    if !has_field {
        let message =
            format!("Add an optional string field {CUSTOMER_FIELD} to the {users} entity");
        return Err((500, json_error("STRIPE_CUSTOMER_FIELD_MISSING", &message)));
    }
    let email = row.get("email").and_then(Value::as_str).unwrap_or_default();
    stripe
        .create_customer(user_id, email, None)
        .map(|customer| customer.id)
        .map_err(|e| {
            tracing::warn!("[stripe] customer create failed: {e}");
            stripe_failed("Could not create Stripe customer")
        })
}

fn stripe_failed(message: &str) -> (u16, String) {
    (502, json_error("STRIPE_FAILED", message))
}
