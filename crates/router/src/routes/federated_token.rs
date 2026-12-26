//! Checks the access token a native app posts to
//! `POST /api/auth/federated/<provider>` together with its id_token.
//!
//! The id_token proves who signs in. It can be minutes old, so the `orgs` in
//! it are not used: the user may have left an org since. The memberships come
//! from the identity provider's userinfo endpoint, read now with the access
//! token. Only a token that passed is stored, because the org resync reads
//! userinfo with it later.

use crate::json_error;
use pylon_auth::{OAuthConfig, TokenSet, UserInfo};

/// The longest a posted access token is taken to be valid: the lifetime of a
/// Pylon provider's token. After it, the refresh token of an earlier browser
/// sign-in is used.
const MAX_STORED_SECS: u64 = pylon_auth::oidc_provider::ACCESS_TOKEN_TTL_SECS;

/// Read the user's info with `access_token`, which must belong to the subject
/// of the verified id_token `claims`, and to that id_token when it carries
/// `at_hash` (a Pylon provider's does).
pub(super) fn userinfo_for(
    config: &OAuthConfig,
    claims: &serde_json::Value,
    access_token: &str,
) -> Result<UserInfo, (u16, String)> {
    let refused = |reason: &str| {
        tracing::warn!(
            "[auth] federated {}: access token refused: {reason}",
            config.provider
        );
        (
            401,
            json_error(
                "INVALID_ACCESS_TOKEN",
                "The access token does not belong to this sign-in",
            ),
        )
    };
    let claim = |name: &str| claims.get(name).and_then(|v| v.as_str());
    if claim("at_hash").is_some_and(|h| h != pylon_auth::oidc_provider::at_hash(access_token)) {
        return Err(refused("it was not issued with the id_token"));
    }
    let info = config
        .fetch_userinfo_with_id_token(access_token, None)
        .map_err(|e| {
            if e.starts_with("HTTP 401") || e.starts_with("HTTP 403") {
                return refused(&e);
            }
            tracing::warn!("[auth] federated {}: userinfo failed: {e}", config.provider);
            (
                502,
                json_error(
                    "PROVIDER_UNAVAILABLE",
                    "Could not read the account from the identity provider; try again",
                ),
            )
        })?;
    if claim("sub") != Some(info.provider_account_id.as_str()) {
        return Err(refused("it belongs to another account"));
    }
    Ok(info)
}

/// The tokens to store for the sign-in. With no access token, the account
/// link keeps the one it has. Without `expires_in`, the access token is taken
/// to end with the id_token it came with.
pub(super) fn token_set(
    id_token: &str,
    claims: &serde_json::Value,
    access_token: Option<&str>,
    expires_in: Option<u64>,
) -> TokenSet {
    let now = pylon_kernel::util::now_epoch_secs();
    let lifetime = expires_in
        .or_else(|| Some(claims.get("exp")?.as_u64()?.saturating_sub(now)))
        .unwrap_or(0)
        .min(MAX_STORED_SECS);
    TokenSet {
        access_token: access_token.unwrap_or_default().to_string(),
        refresh_token: None,
        id_token: Some(id_token.to_string()),
        expires_at: Some(now.saturating_add(lifetime)),
        scope: None,
        refresh_token_expires_at: None,
    }
}
