//! Page cursors a client cannot read.
//!
//! A page that stops in the middle of a table continues after the last row
//! the server read, which can be a row the caller may not see. So the
//! position goes to the client encrypted, under a key every server of the
//! app shares. It opens only for the same user, in the same tenant, on the
//! same read.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use pylon_sync::StoreReadError;
use rand::RngCore;
use serde_json::Value;

use crate::{json_error, RouterContext};

const NONCE_BYTES: usize = 24;

/// Seals and opens the cursors of one read for one caller.
pub(crate) struct CursorSeal {
    cipher: XChaCha20Poly1305,
    /// What the cursor is bound to.
    bound_to: Vec<u8>,
}

impl CursorSeal {
    /// `read` names the read: a cursor of one does not open in another.
    pub(crate) fn new(ctx: &RouterContext, read: &str) -> Result<Self, (u16, String)> {
        let key = ctx
            .change_log
            .cursor_key(|| {
                let mut key = [0u8; 32];
                rand::rngs::OsRng.fill_bytes(&mut key);
                key
            })
            .map_err(|e: StoreReadError| {
                (
                    503,
                    json_error(e.code(), "The page cursor key could not be read. Retry."),
                )
            })?;
        let auth = ctx.auth_ctx;
        Ok(Self {
            cipher: XChaCha20Poly1305::new((&key).into()),
            bound_to: serde_json::json!([read, auth.user_id, auth.tenant_id])
                .to_string()
                .into_bytes(),
        })
    }

    /// `position` as URL-safe text with no `.`, `%` or padding.
    pub(crate) fn seal(&self, position: &Value) -> String {
        let mut nonce = [0u8; NONCE_BYTES];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let plain = position.to_string();
        let sealed = self
            .cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plain.as_bytes(),
                    aad: &self.bound_to,
                },
            )
            .expect("a cursor is far below the cipher's length limit");
        URL_SAFE_NO_PAD.encode([nonce.as_slice(), &sealed].concat())
    }

    /// The position in `cursor`, or `None` when this seal did not make it.
    pub(crate) fn open(&self, cursor: &str) -> Option<Value> {
        let bytes = URL_SAFE_NO_PAD.decode(cursor).ok()?;
        let (nonce, sealed) = bytes.split_at_checked(NONCE_BYTES)?;
        let plain = self
            .cipher
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: sealed,
                    aad: &self.bound_to,
                },
            )
            .ok()?;
        serde_json::from_slice(&plain).ok()
    }
}
