//! Persistent stores for Sign-In With Ethereum (SIWE) nonces (SQLite + Postgres).
//!
//! Backs [`pylon_auth::siwe::SiweNonceBackend`] so nonces issued on one replica
//! (or before a restart) can be verified and atomically consumed on any replica.
//! Expired rows are NOT deleted on `peek`/`take` to preserve the nonce-bombing
//! grace window; they are evicted only by `prune_expired`.

use std::sync::{Arc, Mutex};

use pylon_auth::siwe::SiweNonceBackend;
use rusqlite::Connection;

// ---------------------------------------------------------------------------
// SQLite backend
// ---------------------------------------------------------------------------

pub struct SqliteSiweNonceBackend {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteSiweNonceBackend {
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
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS _pylon_siwe_nonces (
                address TEXT PRIMARY KEY,
                nonce TEXT NOT NULL,
                expires_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS _pylon_siwe_nonces_exp_idx ON _pylon_siwe_nonces(expires_at);",
        )
        .map_err(|e| format!("init schema: {e}"))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}

impl SiweNonceBackend for SqliteSiweNonceBackend {
    fn put(&self, address_lower: &str, nonce: &str, expires_at: u64) -> Result<(), String> {
        let guard = self.conn.lock().map_err(|e| {
            tracing::error!(error = %e, "[siwe] SQLite mutex poisoned on put");
            format!("sqlite mutex poisoned: {e}")
        })?;
        guard
            .execute(
                "INSERT INTO _pylon_siwe_nonces (address, nonce, expires_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(address) DO UPDATE SET
                   nonce = excluded.nonce,
                   expires_at = excluded.expires_at",
                rusqlite::params![address_lower, nonce, expires_at as i64],
            )
            .map_err(|e| {
                tracing::error!(error = %e, "[siwe] SQLite put failed");
                format!("sqlite put failed: {e}")
            })?;
        Ok(())
    }

    fn peek(&self, address_lower: &str, now_unix_secs: u64) -> Option<String> {
        let guard = self.conn.lock().ok()?;
        guard
            .query_row(
                "SELECT nonce FROM _pylon_siwe_nonces WHERE address = ?1 AND expires_at > ?2",
                rusqlite::params![address_lower, now_unix_secs as i64],
                |row| row.get(0),
            )
            .ok()
    }

    fn take(&self, address_lower: &str, now_unix_secs: u64) -> Option<String> {
        let guard = self.conn.lock().ok()?;
        // Atomic single-statement take: only deletes unexpired rows so expired
        // rows stay in place during the grace window until `prune_expired`.
        guard
            .query_row(
                "DELETE FROM _pylon_siwe_nonces WHERE address = ?1 AND expires_at > ?2 RETURNING nonce",
                rusqlite::params![address_lower, now_unix_secs as i64],
                |row| row.get(0),
            )
            .ok()
    }

    fn take_matching(&self, address_lower: &str, expected_nonce: &str, now_unix_secs: u64) -> bool {
        let Ok(guard) = self.conn.lock() else {
            return false;
        };
        guard
            .execute(
                "DELETE FROM _pylon_siwe_nonces WHERE address = ?1 AND nonce = ?2 AND expires_at > ?3",
                rusqlite::params![address_lower, expected_nonce, now_unix_secs as i64],
            )
            .map(|n| n == 1)
            .unwrap_or(false)
    }

    fn prune_expired(&self, cutoff_unix_secs: u64) {
        if let Ok(guard) = self.conn.lock() {
            if let Err(e) = guard.execute(
                "DELETE FROM _pylon_siwe_nonces WHERE expires_at <= ?1",
                rusqlite::params![cutoff_unix_secs as i64],
            ) {
                tracing::error!(error = %e, "[siwe] SQLite prune_expired failed");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Postgres backend
// ---------------------------------------------------------------------------

pub use pg::PostgresSiweNonceBackend;

mod pg {
    use super::*;
    use pylon_storage::pg_datastore::PgPool;

    pub struct PostgresSiweNonceBackend {
        conn: std::sync::Arc<PgPool>,
    }

    impl PostgresSiweNonceBackend {
        pub fn with_pool(conn: std::sync::Arc<PgPool>) -> Result<Self, String> {
            conn.with_client(|c| {
                c.batch_execute(
                    "CREATE TABLE IF NOT EXISTS _pylon_siwe_nonces (
                        address TEXT PRIMARY KEY,
                        nonce TEXT NOT NULL,
                        expires_at BIGINT NOT NULL
                    );
                    CREATE INDEX IF NOT EXISTS _pylon_siwe_nonces_exp_idx ON _pylon_siwe_nonces(expires_at);",
                )
            })
            .map_err(|e| format!("PG init schema: {e}"))?;
            Ok(Self { conn })
        }
    }

    impl SiweNonceBackend for PostgresSiweNonceBackend {
        fn put(&self, address_lower: &str, nonce: &str, expires_at: u64) -> Result<(), String> {
            self.conn
                .with_client(|c| {
                    c.execute(
                        "INSERT INTO _pylon_siwe_nonces (address, nonce, expires_at)
                         VALUES ($1, $2, $3)
                         ON CONFLICT (address) DO UPDATE SET
                           nonce = EXCLUDED.nonce,
                           expires_at = EXCLUDED.expires_at",
                        &[&address_lower, &nonce, &(expires_at as i64)],
                    )
                })
                .map_err(|e| {
                    tracing::error!(error = %e, "[siwe] PG put failed");
                    format!("pg put failed: {e}")
                })?;
            Ok(())
        }

        fn peek(&self, address_lower: &str, now_unix_secs: u64) -> Option<String> {
            match self.conn.with_client(|c| {
                c.query_opt(
                    "SELECT nonce FROM _pylon_siwe_nonces WHERE address = $1 AND expires_at > $2",
                    &[&address_lower, &(now_unix_secs as i64)],
                )
            }) {
                Ok(row) => row.map(|r| r.get(0)),
                Err(e) => {
                    tracing::warn!("[siwe] PG peek failed: {e}");
                    None
                }
            }
        }

        fn take(&self, address_lower: &str, now_unix_secs: u64) -> Option<String> {
            // Atomic single-statement take: only deletes unexpired rows so
            // expired rows stay in place during the grace window until
            // `prune_expired`.
            match self.conn.with_client(|c| {
                c.query_opt(
                    "DELETE FROM _pylon_siwe_nonces WHERE address = $1 AND expires_at > $2 RETURNING nonce",
                    &[&address_lower, &(now_unix_secs as i64)],
                )
            }) {
                Ok(row) => row.map(|r| r.get(0)),
                Err(e) => {
                    tracing::warn!("[siwe] PG take failed: {e}");
                    None
                }
            }
        }

        fn take_matching(
            &self,
            address_lower: &str,
            expected_nonce: &str,
            now_unix_secs: u64,
        ) -> bool {
            match self.conn.with_client(|c| {
                c.execute(
                    "DELETE FROM _pylon_siwe_nonces WHERE address = $1 AND nonce = $2 AND expires_at > $3",
                    &[&address_lower, &expected_nonce, &(now_unix_secs as i64)],
                )
            }) {
                Ok(n) => n == 1,
                Err(e) => {
                    tracing::warn!("[siwe] PG take_matching failed: {e}");
                    false
                }
            }
        }

        fn prune_expired(&self, cutoff_unix_secs: u64) {
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    "DELETE FROM _pylon_siwe_nonces WHERE expires_at <= $1",
                    &[&(cutoff_unix_secs as i64)],
                )
            }) {
                tracing::warn!("[siwe] PG prune_expired failed: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_auth::siwe::NonceStore;

    fn row_count(b: &SqliteSiweNonceBackend) -> i64 {
        b.conn
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM _pylon_siwe_nonces", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn sqlite_put_peek_take_and_grace_window() {
        let b = SqliteSiweNonceBackend::in_memory().unwrap();
        b.put("0xabc", "nonce-1", 2_000).unwrap();
        assert_eq!(b.peek("0xabc", 1_500).as_deref(), Some("nonce-1"));
        assert_eq!(b.take("0xabc", 1_500).as_deref(), Some("nonce-1"));
        // Single-use.
        assert_eq!(b.take("0xabc", 1_500), None);

        // take_matching leaves a newer replacement nonce intact.
        b.put("0xrace", "nonce-new", 2_000).unwrap();
        assert!(!b.take_matching("0xrace", "nonce-old", 1_500));
        assert_eq!(b.peek("0xrace", 1_500).as_deref(), Some("nonce-new"));
        assert!(b.take_matching("0xrace", "nonce-new", 1_500));
        assert_eq!(b.peek("0xrace", 1_500), None);

        // Expired row must NOT be deleted on peek or take (grace window preserved).
        b.put("0xexpired", "nonce-old", 1_000).unwrap();
        assert_eq!(b.peek("0xexpired", 1_100), None);
        assert_eq!(b.take("0xexpired", 1_100), None);
        assert_eq!(row_count(&b), 1);

        // Prune with cutoff earlier than expires_at keeps the row.
        b.prune_expired(999);
        assert_eq!(row_count(&b), 1);

        // Prune with cutoff >= expires_at removes it.
        b.prune_expired(1_000);
        assert_eq!(row_count(&b), 0);
    }

    #[test]
    fn sqlite_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.db");
        let path_str = path.to_str().unwrap();

        let nonce = {
            let store =
                NonceStore::with_backend(Box::new(SqliteSiweNonceBackend::open(path_str).unwrap()));
            store
                .issue("0xAbCdEf0123456789012345678901234567890123")
                .unwrap()
        };

        // Re-open from the same file as a fresh server process would.
        let reopened =
            NonceStore::with_backend(Box::new(SqliteSiweNonceBackend::open(path_str).unwrap()));
        assert_eq!(
            reopened
                .peek("0xabcdef0123456789012345678901234567890123")
                .as_deref(),
            Some(nonce.as_str())
        );
        assert_eq!(
            reopened
                .take("0xABCDEF0123456789012345678901234567890123")
                .as_deref(),
            Some(nonce.as_str())
        );
        assert!(reopened
            .take("0xabcdef0123456789012345678901234567890123")
            .is_none());
    }
}
