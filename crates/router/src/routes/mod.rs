//! Route modules. Each module owns one slice of the `/api/*` surface and
//! exposes a `handle(...) -> Option<(u16, String)>` function. The
//! top-level `route_inner` in `lib.rs` invokes them in order; the first
//! `Some(...)` short-circuits the dispatch.
//!
//! Splitting strategy mirrors the security-review groupings: routes
//! that share an auth model and a threat surface live together so a
//! reviewer can audit one file instead of scrolling through 6000+
//! lines of unrelated handlers.

#[cfg(not(target_arch = "wasm32"))]
mod account_credentials;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod account_status;
pub mod actions;
pub mod admin_data;
pub mod ai;
#[cfg(not(target_arch = "wasm32"))]
mod api_keys;
// Auth + auth_admin pull in pylon_auth modules (saml, captcha,
// oidc_provider, etc.) that are wasm-gated because their deps
// (samael, openssl, ureq, ring) don't cross-compile to wasm32.
// The Workers target (pylon-workers) compiles without these
// routes; OAuth/SAML/SCIM endpoints aren't reachable on Workers
// for that reason — documented in pylon-workers/src/handler.rs.
#[cfg(not(target_arch = "wasm32"))]
pub mod auth;
#[cfg(not(target_arch = "wasm32"))]
pub mod auth_admin;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod billing;
#[cfg(not(target_arch = "wasm32"))]
mod captcha_gate;
pub mod crdt;
pub mod entities;
#[cfg(not(target_arch = "wasm32"))]
mod federated_token;
pub mod files;
pub mod functions;
pub mod infra;
#[cfg(not(target_arch = "wasm32"))]
mod invite_link;
#[cfg(not(target_arch = "wasm32"))]
mod issued_session;
pub mod links;
#[cfg(not(target_arch = "wasm32"))]
mod oidc_second_factor;
pub mod ops_admin;
/// Creating, changing and deleting orgs, their members and invites.
#[cfg(not(target_arch = "wasm32"))]
mod org_changes;
/// Saving org SSO configs, and finding the org of an email domain.
#[cfg(not(target_arch = "wasm32"))]
mod org_sso_config;
#[cfg(not(target_arch = "wasm32"))]
mod passkey_checks;
#[cfg(not(target_arch = "wasm32"))]
mod password_login;
pub mod queries;
/// The lifetime of a sync-relay token.
mod relay_token;
#[cfg(not(target_arch = "wasm32"))]
mod reset_mail;
pub mod rooms;
#[cfg(not(target_arch = "wasm32"))]
mod scim;
pub mod search;
pub mod shards;
#[cfg(not(target_arch = "wasm32"))]
mod sign_in_browser;
pub mod sync;
pub mod vector;
pub mod workflows;
