//! Persistent stores for Sign-In With Ethereum (SIWE) nonces (SQLite + Postgres).
//!
//! Backs [`pylon_auth::siwe::SiweNonceBackend`] so nonces issued on one replica
//! (or before a restart) can be verified and atomically consumed on any replica.
//! The key is the address and the nonce together, so an address can have
//! several live nonces.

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
            "CREATE TABLE IF NOT EXISTS _pylon_siwe_challenges (
                address TEXT NOT NULL,
                nonce TEXT NOT NULL,
                expires_at INTEGER NOT NULL,
                PRIMARY KEY (address, nonce)
            );
            CREATE INDEX IF NOT EXISTS _pylon_siwe_challenges_exp_idx
                ON _pylon_siwe_challenges(expires_at);",
        )
        .map_err(|e| format!("init schema: {e}"))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}

impl SqliteSiweNonceBackend {
    fn execute(&self, sql: &str, params: impl rusqlite::Params) -> Result<usize, String> {
        self.conn
            .lock()
            .map_err(|_| "siwe store lock poisoned".to_string())?
            .execute(sql, params)
            .map_err(|e| format!("siwe store: {e}"))
    }
}

impl SiweNonceBackend for SqliteSiweNonceBackend {
    fn put(&self, address_lower: &str, nonce: &str, expires_at: u64) -> Result<(), String> {
        self.execute(
            "INSERT INTO _pylon_siwe_challenges (address, nonce, expires_at) VALUES (?1, ?2, ?3)",
            rusqlite::params![address_lower, nonce, expires_at as i64],
        )
        .map(drop)
    }

    fn is_pending(
        &self,
        address_lower: &str,
        nonce: &str,
        now_unix_secs: u64,
    ) -> Result<bool, String> {
        self.conn
            .lock()
            .map_err(|_| "siwe store lock poisoned".to_string())?
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM _pylon_siwe_challenges
                 WHERE address = ?1 AND nonce = ?2 AND expires_at > ?3)",
                rusqlite::params![address_lower, nonce, now_unix_secs as i64],
                |row| row.get(0),
            )
            .map_err(|e| format!("siwe store: {e}"))
    }

    fn take_matching(
        &self,
        address_lower: &str,
        nonce: &str,
        now_unix_secs: u64,
    ) -> Result<bool, String> {
        self.execute(
            "DELETE FROM _pylon_siwe_challenges
             WHERE address = ?1 AND nonce = ?2 AND expires_at > ?3",
            rusqlite::params![address_lower, nonce, now_unix_secs as i64],
        )
        .map(|n| n == 1)
    }

    fn prune_expired(&self, cutoff_unix_secs: u64) -> Result<(), String> {
        self.execute(
            "DELETE FROM _pylon_siwe_challenges WHERE expires_at <= ?1",
            rusqlite::params![cutoff_unix_secs as i64],
        )
        .map(drop)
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
            conn.create_schema(
                "CREATE TABLE IF NOT EXISTS _pylon_siwe_challenges (
                        address TEXT NOT NULL,
                        nonce TEXT NOT NULL,
                        expires_at BIGINT NOT NULL,
                        PRIMARY KEY (address, nonce)
                    );
                    CREATE INDEX IF NOT EXISTS _pylon_siwe_challenges_exp_idx
                        ON _pylon_siwe_challenges(expires_at);",
            )?;
            Ok(Self { conn })
        }
    }

    impl PostgresSiweNonceBackend {
        fn execute(
            &self,
            sql: &str,
            params: &[&(dyn postgres::types::ToSql + Sync)],
        ) -> Result<u64, String> {
            self.conn
                .with_client(|c| c.execute(sql, params))
                .map_err(|e| format!("siwe store: {e}"))
        }
    }

    impl SiweNonceBackend for PostgresSiweNonceBackend {
        fn put(&self, address_lower: &str, nonce: &str, expires_at: u64) -> Result<(), String> {
            self.execute(
                "INSERT INTO _pylon_siwe_challenges (address, nonce, expires_at)
                 VALUES ($1, $2, $3)",
                &[&address_lower, &nonce, &(expires_at as i64)],
            )
            .map(drop)
        }

        fn is_pending(
            &self,
            address_lower: &str,
            nonce: &str,
            now_unix_secs: u64,
        ) -> Result<bool, String> {
            self.conn
                .with_client(|c| {
                    c.query_one(
                        "SELECT EXISTS (SELECT 1 FROM _pylon_siwe_challenges
                         WHERE address = $1 AND nonce = $2 AND expires_at > $3)",
                        &[&address_lower, &nonce, &(now_unix_secs as i64)],
                    )
                })
                .map(|row| row.get(0))
                .map_err(|e| format!("siwe store: {e}"))
        }

        fn take_matching(
            &self,
            address_lower: &str,
            nonce: &str,
            now_unix_secs: u64,
        ) -> Result<bool, String> {
            self.execute(
                "DELETE FROM _pylon_siwe_challenges
                 WHERE address = $1 AND nonce = $2 AND expires_at > $3",
                &[&address_lower, &nonce, &(now_unix_secs as i64)],
            )
            .map(|n| n == 1)
        }

        fn prune_expired(&self, cutoff_unix_secs: u64) -> Result<(), String> {
            self.execute(
                "DELETE FROM _pylon_siwe_challenges WHERE expires_at <= $1",
                &[&(cutoff_unix_secs as i64)],
            )
            .map(drop)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_auth::siwe::NonceStore;

    /// The rules every backend follows. `address` must be unused.
    fn check_backend(b: &dyn SiweNonceBackend, address: &str) {
        b.put(address, "first", 2_000).unwrap();
        b.put(address, "second", 2_000).unwrap();
        assert!(b.is_pending(address, "first", 1_500).unwrap());
        assert!(!b.is_pending("0xother", "first", 1_500).unwrap());
        assert!(!b.take_matching("0xother", "first", 1_500).unwrap());
        assert!(b.take_matching(address, "first", 1_500).unwrap());
        assert!(!b.take_matching(address, "first", 1_500).unwrap());
        assert!(b.is_pending(address, "second", 1_500).unwrap());

        // Expired.
        assert!(!b.is_pending(address, "second", 2_000).unwrap());
        assert!(!b.take_matching(address, "second", 2_000).unwrap());

        b.prune_expired(1_999).unwrap();
        assert!(b.is_pending(address, "second", 1_500).unwrap());
        b.prune_expired(2_000).unwrap();
        assert!(!b.is_pending(address, "second", 1_500).unwrap());
    }

    #[test]
    fn sqlite_keeps_several_nonces_per_address() {
        check_backend(&SqliteSiweNonceBackend::in_memory().unwrap(), "0xabc");
    }

    #[test]
    fn memory_keeps_several_nonces_per_address() {
        check_backend(
            &pylon_auth::siwe::InMemorySiweNonceBackend::default(),
            "0xabc",
        );
    }

    #[test]
    fn postgres_keeps_several_nonces_per_address() {
        let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
            return;
        };
        let pool = pylon_storage::pg_datastore::PgPool::connect(
            &url,
            2,
            std::time::Duration::from_secs(5),
        )
        .unwrap();
        check_backend(&PostgresSiweNonceBackend::with_pool(pool).unwrap(), "0xabc");
    }

    #[test]
    fn sqlite_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.db");
        let path_str = path.to_str().unwrap();
        let open =
            || NonceStore::with_backend(Box::new(SqliteSiweNonceBackend::open(path_str).unwrap()));

        let nonce = open()
            .issue("0xAbCdEf0123456789012345678901234567890123")
            .unwrap();

        let reopened = open();
        assert!(reopened
            .take_matching("0xABCDEF0123456789012345678901234567890123", &nonce)
            .unwrap());
        assert!(!reopened
            .take_matching("0xabcdef0123456789012345678901234567890123", &nonce)
            .unwrap());
    }
}
