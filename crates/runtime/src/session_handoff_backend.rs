//! Persistent stores for OAuth session handoffs (SQLite + Postgres).
//!
//! A handoff is minted on the machine that served the OAuth callback and
//! redeemed on whichever machine the tenant host's next request reaches, so
//! it must live in shared storage, like the OAuth state it follows. Rows are
//! keyed by the SHA-256 of the code (see pylon_auth::session_handoff), last
//! 120 seconds, and are deleted by the read that redeems them. An expired row
//! that nobody redeems stays until a later redemption sweeps it.

use std::sync::{Arc, Mutex};

use pylon_auth::session_handoff::{AccountLink, SessionHandoff, SessionHandoffBackend};
use rusqlite::Connection;

const TABLE: &str = "_pylon_session_handoff";

pub struct SqliteSessionHandoffBackend {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteSessionHandoffBackend {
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
        conn.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS {TABLE} (
                code_hash TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                link_provider TEXT NOT NULL DEFAULT '',
                link_account_id TEXT NOT NULL DEFAULT '',
                target_host TEXT NOT NULL,
                redirect_url TEXT NOT NULL,
                binding TEXT,
                expires_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS {TABLE}_exp_idx ON {TABLE}(expires_at);"
        ))
        .map_err(|e| format!("init schema: {e}"))?;
        // Tables made before the link columns. SQLite has no
        // ADD COLUMN IF NOT EXISTS.
        for column in ["link_provider", "link_account_id"] {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
                    [TABLE, column],
                    |r| r.get(0),
                )
                .map_err(|e| format!("read schema: {e}"))?;
            if !exists {
                conn.execute(
                    &format!("ALTER TABLE {TABLE} ADD COLUMN {column} TEXT NOT NULL DEFAULT ''"),
                    [],
                )
                .map_err(|e| format!("add column {column}: {e}"))?;
            }
        }
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}

impl SessionHandoffBackend for SqliteSessionHandoffBackend {
    fn put(&self, key: &str, h: &SessionHandoff) {
        let guard = match self.conn.lock() {
            Ok(g) => g,
            Err(e) => {
                tracing::error!(error = %e, "[session-handoff] SQLite mutex poisoned on put — the handoff will fail");
                return;
            }
        };
        if let Err(e) = guard.execute(
            &format!(
                "INSERT INTO {TABLE} (code_hash, user_id, link_provider, link_account_id, target_host, redirect_url, binding, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
            ),
            rusqlite::params![key, h.user_id, h.link.provider, h.link.account_id, h.target_host, h.redirect_url, h.binding, h.expires_at as i64],
        ) {
            tracing::error!(error = %e, "[session-handoff] SQLite put failed — the handoff will fail");
        }
    }

    fn take(&self, key: &str, now_unix_secs: u64) -> Option<SessionHandoff> {
        let guard = self.conn.lock().ok()?;
        let tx = guard.unchecked_transaction().ok()?;
        let row = tx
            .query_row(
                &format!(
                    "SELECT user_id, link_provider, link_account_id, target_host, redirect_url, binding, expires_at FROM {TABLE} WHERE code_hash = ?1"
                ),
                rusqlite::params![key],
                |r| {
                    Ok(SessionHandoff {
                        user_id: r.get(0)?,
                        link: AccountLink {
                            provider: r.get(1)?,
                            account_id: r.get(2)?,
                        },
                        target_host: r.get(3)?,
                        redirect_url: r.get(4)?,
                        binding: r.get(5)?,
                        expires_at: r.get::<_, i64>(6)? as u64,
                    })
                },
            )
            .ok();
        // Single use: delete what was read, and sweep anything expired.
        let _ = tx.execute(
            &format!("DELETE FROM {TABLE} WHERE code_hash = ?1 OR expires_at <= ?2"),
            rusqlite::params![key, now_unix_secs as i64],
        );
        let _ = tx.commit();
        row.filter(|handoff| handoff.expires_at > now_unix_secs)
    }

    fn revoke_for_user(&self, user_id: &str) -> Result<usize, String> {
        self.conn
            .lock()
            .map_err(|_| "the session hand-off store is not usable".to_string())?
            .execute(
                &format!("DELETE FROM {TABLE} WHERE user_id = ?1"),
                rusqlite::params![user_id],
            )
            .map_err(|e| e.to_string())
    }
}

pub use pg::PostgresSessionHandoffBackend;

mod pg {
    use super::*;
    use pylon_storage::pg_datastore::PgPool;

    pub struct PostgresSessionHandoffBackend {
        conn: std::sync::Arc<PgPool>,
    }

    impl PostgresSessionHandoffBackend {
        pub fn with_pool(conn: std::sync::Arc<PgPool>) -> Result<Self, String> {
            conn.create_schema(&format!(
                    "CREATE TABLE IF NOT EXISTS {TABLE} (
                        code_hash TEXT PRIMARY KEY,
                        user_id TEXT NOT NULL,
                        link_provider TEXT NOT NULL DEFAULT '',
                        link_account_id TEXT NOT NULL DEFAULT '',
                        target_host TEXT NOT NULL,
                        redirect_url TEXT NOT NULL,
                        binding TEXT,
                        expires_at BIGINT NOT NULL
                    );
                    CREATE INDEX IF NOT EXISTS {TABLE}_exp_idx ON {TABLE}(expires_at);
                    ALTER TABLE {TABLE} ADD COLUMN IF NOT EXISTS link_provider TEXT NOT NULL DEFAULT '';
                    ALTER TABLE {TABLE} ADD COLUMN IF NOT EXISTS link_account_id TEXT NOT NULL DEFAULT '';"
                ))?;
            // Same boot probe as the OAuth state backend: a write that
            // silently fails would turn every tenant sign-in into a dead end.
            let probe = "_pylon_probe_session_handoff";
            conn.with_client(|c| {
                c.execute(
                    &format!(
                        "INSERT INTO {TABLE} (code_hash, user_id, target_host, redirect_url, expires_at)
                         VALUES ($1, '', '', '', 0) ON CONFLICT (code_hash) DO UPDATE SET expires_at = 0"
                    ),
                    &[&probe],
                )
            })
            .map_err(|e| format!("PG session handoff probe insert: {e}"))?;
            conn.with_client(|c| {
                c.execute(
                    &format!("DELETE FROM {TABLE} WHERE code_hash = $1"),
                    &[&probe],
                )
            })
            .map_err(|e| format!("PG session handoff probe cleanup: {e}"))?;
            Ok(Self { conn })
        }
    }

    impl SessionHandoffBackend for PostgresSessionHandoffBackend {
        fn put(&self, key: &str, h: &SessionHandoff) {
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    &format!(
                        "INSERT INTO {TABLE} (code_hash, user_id, link_provider, link_account_id, target_host, redirect_url, binding, expires_at)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"
                    ),
                    &[&key, &h.user_id, &h.link.provider, &h.link.account_id, &h.target_host, &h.redirect_url, &h.binding, &(h.expires_at as i64)],
                )
            }) {
                tracing::error!(error = %e, "[session-handoff] PG put failed — the handoff will fail");
            }
        }

        fn take(&self, key: &str, now_unix_secs: u64) -> Option<SessionHandoff> {
            // DELETE … RETURNING is the single-use gate: of two concurrent
            // redemptions only one gets the row.
            let row = self
                .conn
                .with_client(|c| {
                    c.query_opt(
                        &format!(
                            "DELETE FROM {TABLE} WHERE code_hash = $1
                             RETURNING user_id, link_provider, link_account_id, target_host, redirect_url, binding, expires_at"
                        ),
                        &[&key],
                    )
                })
                .ok()
                .flatten();
            let _ = self.conn.with_client(|c| {
                c.execute(
                    &format!("DELETE FROM {TABLE} WHERE expires_at <= $1"),
                    &[&(now_unix_secs as i64)],
                )
            });
            let row = row?;
            let expires_at: i64 = row.get(6);
            if (expires_at as u64) <= now_unix_secs {
                return None;
            }
            Some(SessionHandoff {
                user_id: row.get(0),
                link: AccountLink {
                    provider: row.get(1),
                    account_id: row.get(2),
                },
                target_host: row.get(3),
                redirect_url: row.get(4),
                binding: row.get(5),
                expires_at: expires_at as u64,
            })
        }

        fn revoke_for_user(&self, user_id: &str) -> Result<usize, String> {
            self.conn
                .with_client(|c| {
                    c.execute(
                        &format!("DELETE FROM {TABLE} WHERE user_id = $1"),
                        &[&user_id],
                    )
                })
                .map(|n| n as usize)
                .map_err(|e| e.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link() -> AccountLink {
        AccountLink {
            provider: "google".into(),
            account_id: "sub_1".into(),
        }
    }

    fn record(expires_at: u64) -> SessionHandoff {
        SessionHandoff {
            user_id: "u_1".into(),
            link: link(),
            target_host: "feedback.acme.com".into(),
            redirect_url: "https://feedback.acme.com/p".into(),
            binding: Some("h".into()),
            expires_at,
        }
    }

    #[test]
    fn put_then_take_once() {
        let b = SqliteSessionHandoffBackend::in_memory().unwrap();
        b.put("k1", &record(2_000));
        assert_eq!(b.take("k1", 1_000), Some(record(2_000)));
        assert_eq!(b.take("k1", 1_000), None);
    }

    #[test]
    fn a_table_without_the_link_columns_gets_them() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE {TABLE} (code_hash TEXT PRIMARY KEY, user_id TEXT NOT NULL,
               target_host TEXT NOT NULL, redirect_url TEXT NOT NULL, binding TEXT,
               expires_at INTEGER NOT NULL);
             INSERT INTO {TABLE} VALUES ('old', 'u_1', 'a.com', 'https://a.com/', NULL, 2000);"
        ))
        .unwrap();
        let b = SqliteSessionHandoffBackend::from_connection(conn).unwrap();
        assert_eq!(b.take("old", 1_000).unwrap().link, AccountLink::default());
        b.put("k1", &record(2_000));
        assert_eq!(b.take("k1", 1_000), Some(record(2_000)));
    }

    #[test]
    fn expired_is_none_and_swept() {
        let b = SqliteSessionHandoffBackend::in_memory().unwrap();
        b.put("old", &record(500));
        b.put("stale", &record(600));
        assert_eq!(b.take("old", 1_000), None);
        // The sweep in the first take removed the other expired row too.
        let n: i64 = b
            .conn
            .lock()
            .unwrap()
            .query_row(&format!("SELECT COUNT(*) FROM {TABLE}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn a_users_codes_are_removed() {
        let b = SqliteSessionHandoffBackend::in_memory().unwrap();
        b.put("k1", &record(2_000));
        let other = SessionHandoff {
            user_id: "u_2".into(),
            ..record(2_000)
        };
        b.put("k2", &other);
        assert_eq!(b.revoke_for_user("u_1"), Ok(1));
        assert_eq!(b.take("k1", 1_000), None);
        assert_eq!(b.take("k2", 1_000), Some(other));
    }

    #[test]
    fn works_through_the_store() {
        let store = pylon_auth::session_handoff::SessionHandoffStore::with_backend(Box::new(
            SqliteSessionHandoffBackend::in_memory().unwrap(),
        ));
        let (cookie, hash) = pylon_auth::session_handoff::new_binding();
        let code = store.create(
            "u_9",
            link(),
            "feedback.acme.com",
            "https://feedback.acme.com/",
            Some(&hash),
        );
        let got = store
            .redeem(&code, "feedback.acme.com", Some(&cookie))
            .unwrap();
        assert_eq!(got.user_id, "u_9");
        assert_eq!(got.binding.as_deref(), Some(hash.as_str()));
    }
}
