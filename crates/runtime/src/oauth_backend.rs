//! Persistent OAuth state stores (SQLite + Postgres).
//!
//! State tokens are short-lived (10 min) and single-use. Persisting
//! them to durable storage lets the OAuth flow survive a server
//! restart that happens between the user clicking "Sign in with
//! Google" and the provider redirecting back. Schema carries the
//! callback / error_callback URLs (validated against PYLON_TRUSTED_ORIGINS
//! at create time) so the callback handler doesn't need any env var
//! to know where to redirect after success or failure.
//!
//! Cleanup happens lazily — when `take()` finds an expired token it
//! returns None and the row sticks around until VACUUM. At the
//! volumes OAuth flows actually generate this is never a problem.

use std::sync::{Arc, Mutex};

use pylon_auth::{OAuthState, OAuthStateBackend};
use rusqlite::Connection;

const TABLE: &str = "_pylon_oauth_state";

// ---------------------------------------------------------------------------
// SQLite backend
// ---------------------------------------------------------------------------

pub struct SqliteOAuthBackend {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteOAuthBackend {
    pub fn open(path: &str) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(|e| format!("open: {e}"))?;
        crate::tune_runtime_connection(&conn, false)
            .map_err(|e| format!("pragma init failed: {e}"))?;
        Self::from_connection(conn)
    }

    pub fn in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| format!("open: {e}"))?;
        crate::tune_runtime_connection(&conn, true)
            .map_err(|e| format!("pragma init failed: {e}"))?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self, String> {
        // Base table for new installs. Existing installs predate the
        // callback_url / error_callback_url columns and get an
        // ALTER TABLE ADD COLUMN below — ADD COLUMN is a no-op when
        // the column already exists, so we swallow its error for
        // idempotency. Same pattern as session_backend's tenant_id
        // migration.
        conn.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS {TABLE} (
                token TEXT PRIMARY KEY,
                provider TEXT NOT NULL,
                callback_url TEXT NOT NULL DEFAULT '',
                error_callback_url TEXT NOT NULL DEFAULT '',
                pkce_verifier TEXT,
                handoff_binding TEXT,
                guest_binding TEXT,
                client_binding TEXT,
                expires_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS {TABLE}_exp_idx ON {TABLE}(expires_at);"
        ))
        .map_err(|e| format!("init schema: {e}"))?;
        let _ = conn.execute(
            &format!("ALTER TABLE {TABLE} ADD COLUMN callback_url TEXT NOT NULL DEFAULT ''"),
            [],
        );
        let _ = conn.execute(
            &format!("ALTER TABLE {TABLE} ADD COLUMN error_callback_url TEXT NOT NULL DEFAULT ''"),
            [],
        );
        // PKCE column was added when Twitter/X support landed. Existing
        // installs need an idempotent ADD COLUMN.
        let _ = conn.execute(
            &format!("ALTER TABLE {TABLE} ADD COLUMN pkce_verifier TEXT"),
            [],
        );
        // Tenant-host session handoff binding (see pylon_auth::session_handoff).
        let _ = conn.execute(
            &format!("ALTER TABLE {TABLE} ADD COLUMN handoff_binding TEXT"),
            [],
        );
        // The guest that started the flow (OAuthState::guest_binding).
        let _ = conn.execute(
            &format!("ALTER TABLE {TABLE} ADD COLUMN guest_binding TEXT"),
            [],
        );
        // The JSON client that started the flow (OAuthState::client_binding).
        let _ = conn.execute(
            &format!("ALTER TABLE {TABLE} ADD COLUMN client_binding TEXT"),
            [],
        );
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}

impl OAuthStateBackend for SqliteOAuthBackend {
    fn put(&self, token: &str, state: &OAuthState) {
        // Log failures loudly — silent state-write failure is the root
        // of an unsolvable OAUTH_INVALID_STATE on the callback, because
        // the callback's `take` finds nothing and the operator has no
        // breadcrumb of why. Pre-0.3.93 the result was `let _ =`'d
        // away entirely.
        let guard = match self.conn.lock() {
            Ok(g) => g,
            Err(e) => {
                tracing::error!(
                    token_prefix = &token[..token.len().min(8)],
                    error = %e,
                    "[oauth-state] SQLite mutex poisoned on put — state will not be stored, callback will 403"
                );
                return;
            }
        };
        if let Err(e) = guard.execute(
            &format!(
                "INSERT INTO {TABLE} (token, provider, callback_url, error_callback_url, pkce_verifier, handoff_binding, expires_at, guest_binding, client_binding)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(token) DO UPDATE SET
                   provider = excluded.provider,
                   callback_url = excluded.callback_url,
                   error_callback_url = excluded.error_callback_url,
                   pkce_verifier = excluded.pkce_verifier,
                   handoff_binding = excluded.handoff_binding,
                   guest_binding = excluded.guest_binding,
                   client_binding = excluded.client_binding,
                   expires_at = excluded.expires_at"
            ),
            rusqlite::params![
                token,
                state.provider,
                state.callback_url,
                state.error_callback_url,
                state.pkce_verifier,
                state.handoff_binding,
                state.expires_at as i64,
                state.guest_binding,
                state.client_binding,
            ],
        ) {
            tracing::error!(
                token_prefix = &token[..token.len().min(8)],
                error = %e,
                "[oauth-state] SQLite put failed — state will not be stored, callback will 403 with OAUTH_INVALID_STATE"
            );
        }
    }

    fn take(&self, token: &str, now_unix_secs: u64) -> Option<OAuthState> {
        let guard = self.conn.lock().ok()?;
        // Read first, then delete — must be a transaction so concurrent
        // callbacks can't both succeed with the same token.
        let tx = guard.unchecked_transaction().ok()?;
        #[allow(clippy::type_complexity)]
        let row: Option<(
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            i64,
            Option<String>,
            Option<String>,
        )> = tx
            .query_row(
                &format!(
                    "SELECT provider, callback_url, error_callback_url, pkce_verifier, handoff_binding, expires_at, guest_binding, client_binding
                     FROM {TABLE} WHERE token = ?1"
                ),
                rusqlite::params![token],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                },
            )
            .ok();
        // Always delete what we read — single-use even if expired.
        if row.is_some() {
            let _ = tx.execute(
                &format!("DELETE FROM {TABLE} WHERE token = ?1"),
                rusqlite::params![token],
            );
        }
        let _ = tx.commit();

        let (
            provider,
            callback_url,
            error_callback_url,
            pkce_verifier,
            handoff_binding,
            expires_at,
            guest_binding,
            client_binding,
        ) = row?;
        if (expires_at as u64) <= now_unix_secs {
            return None;
        }
        Some(OAuthState {
            provider,
            callback_url,
            error_callback_url,
            pkce_verifier,
            handoff_binding,
            client_binding,
            guest_binding,
            expires_at: expires_at as u64,
        })
    }
}

// ---------------------------------------------------------------------------
// Postgres backend
// ---------------------------------------------------------------------------

pub use pg::PostgresOAuthBackend;

mod pg {
    use super::*;
    use pylon_storage::pg_datastore::PgPool;

    const PG_TABLE: &str = "_pylon_oauth_state";

    pub struct PostgresOAuthBackend {
        conn: std::sync::Arc<PgPool>,
    }

    impl PostgresOAuthBackend {
        pub fn with_pool(conn: std::sync::Arc<PgPool>) -> Result<Self, String> {
            // Same shape as the SQLite version — declare the columns
            // up front for new installs, and idempotent ALTER TABLEs
            // for ones that predate the callback URL fields. Postgres'
            // IF NOT EXISTS on ADD COLUMN is fine here.
            conn.with_client(|c| {
                c.batch_execute(&format!(
                    "CREATE TABLE IF NOT EXISTS {PG_TABLE} (
                        token TEXT PRIMARY KEY,
                        provider TEXT NOT NULL,
                        callback_url TEXT NOT NULL DEFAULT '',
                        error_callback_url TEXT NOT NULL DEFAULT '',
                        pkce_verifier TEXT,
                        handoff_binding TEXT,
                        guest_binding TEXT,
                        client_binding TEXT,
                        expires_at BIGINT NOT NULL
                    );
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS callback_url TEXT NOT NULL DEFAULT '';
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS error_callback_url TEXT NOT NULL DEFAULT '';
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS pkce_verifier TEXT;
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS handoff_binding TEXT;
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS guest_binding TEXT;
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS client_binding TEXT;
                    CREATE INDEX IF NOT EXISTS {PG_TABLE}_exp_idx ON {PG_TABLE}(expires_at);"
                ))
            })
            .map_err(|e| format!("PG init schema: {e}"))?;

            // Roundtrip probe: write a sentinel row, read it back, delete
            // it. Catches the failure mode where connecting succeeds and
            // schema creation succeeds but the connection then closes
            // before the first real put — happened on pylon-cloud where
            // INSERT silently failed and OAuth callbacks all 403'd. If
            // this probe fails, fail boot rather than serve broken auth.
            let probe_token = "_pylon_probe_oauth_backend";
            conn.with_client(|c| {
                c.execute(
                    &format!(
                        "INSERT INTO {PG_TABLE} (token, provider, expires_at) VALUES ($1, '_probe', 0)
                         ON CONFLICT (token) DO UPDATE SET expires_at = 0"
                    ),
                    &[&probe_token],
                )
            })
            .map_err(|e| format!("PG OAuth backend probe insert: {e}"))?;
            conn.with_client(|c| {
                c.execute(
                    &format!("DELETE FROM {PG_TABLE} WHERE token = $1"),
                    &[&probe_token],
                )
            })
            .map_err(|e| format!("PG OAuth backend probe cleanup: {e}"))?;

            Ok(Self { conn })
        }
    }

    impl OAuthStateBackend for PostgresOAuthBackend {
        fn put(&self, token: &str, state: &OAuthState) {
            // Log failures loudly. Pre-0.3.93 this was `let _ = c.execute(...)`
            // which threw away every error: connection dropped, schema drift,
            // network blip, anything. The state silently wasn't written; the
            // callback then 403'd with OAUTH_INVALID_STATE and the operator
            // had no log of the put failing. This is exactly the failure
            // pylon-cloud hit — same machine, 5 seconds apart, callback
            // couldn't find state that was "stored" 5 seconds earlier.
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    &format!(
                        "INSERT INTO {PG_TABLE} (token, provider, callback_url, error_callback_url, pkce_verifier, handoff_binding, expires_at, guest_binding, client_binding)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
                         ON CONFLICT (token) DO UPDATE SET
                           provider = EXCLUDED.provider,
                           callback_url = EXCLUDED.callback_url,
                           error_callback_url = EXCLUDED.error_callback_url,
                           pkce_verifier = EXCLUDED.pkce_verifier,
                           handoff_binding = EXCLUDED.handoff_binding,
                           guest_binding = EXCLUDED.guest_binding,
                           client_binding = EXCLUDED.client_binding,
                           expires_at = EXCLUDED.expires_at"
                    ),
                    &[
                        &token,
                        &state.provider,
                        &state.callback_url,
                        &state.error_callback_url,
                        &state.pkce_verifier,
                        &state.handoff_binding,
                        &(state.expires_at as i64),
                        &state.guest_binding,
                        &state.client_binding,
                    ],
                )
            }) {
                tracing::error!(
                    token_prefix = &token[..token.len().min(8)],
                    error = %e,
                    "[oauth-state] PG put failed — state will not be stored, callback will 403 with OAUTH_INVALID_STATE"
                );
            }
        }

        fn take(&self, token: &str, now_unix_secs: u64) -> Option<OAuthState> {
            // Single round-trip with `RETURNING` is atomic enough — the
            // DELETE removes the row whether it's expired or not (single-use),
            // and we filter the returned state by expires_at after.
            // Concurrent callbacks for the same token can't both succeed
            // because only one DELETE will return a row.
            let row = match self.conn.with_client(|c| {
                c.query_opt(
                    &format!(
                        "DELETE FROM {PG_TABLE} WHERE token = $1
                         RETURNING provider, callback_url, error_callback_url, pkce_verifier, handoff_binding, expires_at, guest_binding, client_binding"
                    ),
                    &[&token],
                )
            }) {
                Ok(Some(r)) => r,
                Ok(None) => {
                    // Row genuinely missing: either the token expired and was
                    // GC'd, was already consumed (replay), was never stored
                    // (put failed earlier — should have logged then), or the
                    // browser is presenting an attacker-crafted token.
                    // Logged at warn level so the operator sees the pattern
                    // when these stack up.
                    tracing::warn!(
                        token_prefix = &token[..token.len().min(8)],
                        "[oauth-state] PG take: no row for token (expired / consumed / never stored)"
                    );
                    return None;
                }
                Err(e) => {
                    tracing::error!(
                        token_prefix = &token[..token.len().min(8)],
                        error = %e,
                        "[oauth-state] PG take query failed — callback will 403"
                    );
                    return None;
                }
            };
            let provider: String = row.get(0);
            let callback_url: String = row.get(1);
            let error_callback_url: String = row.get(2);
            let pkce_verifier: Option<String> = row.get(3);
            let handoff_binding: Option<String> = row.get(4);
            let expires_at: i64 = row.get(5);
            let guest_binding: Option<String> = row.get(6);
            let client_binding: Option<String> = row.get(7);
            if (expires_at as u64) <= now_unix_secs {
                return None;
            }
            Some(OAuthState {
                provider,
                callback_url,
                error_callback_url,
                pkce_verifier,
                handoff_binding,
                client_binding,
                guest_binding,
                expires_at: expires_at as u64,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(provider: &str, callback: &str) -> OAuthState {
        OAuthState {
            provider: provider.to_string(),
            callback_url: callback.to_string(),
            error_callback_url: callback.to_string(),
            pkce_verifier: None,
            handoff_binding: Some("b1".into()),
            client_binding: Some("c1".into()),
            guest_binding: Some("guest_g1".into()),
            expires_at: 9_999_999_999,
        }
    }

    #[test]
    fn put_then_take_returns_full_state() {
        let b = SqliteOAuthBackend::in_memory().unwrap();
        let s = fixture("google", "http://localhost:3000/dashboard");
        b.put("tok1", &s);
        let got = b.take("tok1", 100).expect("present");
        assert_eq!(got.provider, "google");
        assert_eq!(got.callback_url, "http://localhost:3000/dashboard");
        assert_eq!(got.error_callback_url, "http://localhost:3000/dashboard");
        assert_eq!(got.handoff_binding.as_deref(), Some("b1"));
        assert_eq!(got.guest_binding.as_deref(), Some("guest_g1"));
        assert_eq!(got.client_binding.as_deref(), Some("c1"));
    }

    #[test]
    fn a_table_from_before_the_binding_column_is_migrated() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE {TABLE} (
                token TEXT PRIMARY KEY,
                provider TEXT NOT NULL,
                callback_url TEXT NOT NULL DEFAULT '',
                error_callback_url TEXT NOT NULL DEFAULT '',
                pkce_verifier TEXT,
                expires_at INTEGER NOT NULL
            );"
        ))
        .unwrap();
        let b = SqliteOAuthBackend::from_connection(conn).unwrap();
        b.put("tok", &fixture("github", "https://feedback.acme.com/p"));
        let got = b.take("tok", 100).unwrap();
        assert_eq!(got.handoff_binding.as_deref(), Some("b1"));
        assert_eq!(got.guest_binding.as_deref(), Some("guest_g1"));
        assert_eq!(got.client_binding.as_deref(), Some("c1"));
    }

    #[test]
    fn take_is_single_use() {
        let b = SqliteOAuthBackend::in_memory().unwrap();
        b.put("tok2", &fixture("github", "http://localhost:3000/dash"));
        assert!(b.take("tok2", 100).is_some());
        assert!(b.take("tok2", 100).is_none());
    }

    #[test]
    fn expired_token_returns_none() {
        let b = SqliteOAuthBackend::in_memory().unwrap();
        let mut s = fixture("google", "http://localhost:3000/dash");
        s.expires_at = 100;
        b.put("tok3", &s);
        assert!(b.take("tok3", 200).is_none());
    }

    #[test]
    fn missing_token_returns_none() {
        let b = SqliteOAuthBackend::in_memory().unwrap();
        assert!(b.take("never_existed", 0).is_none());
    }
}
