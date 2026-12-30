//! Durable ledgers of wrong sign-in code guesses and of sends, for the
//! limits in [`pylon_auth::code_policy`].
//!
//! - [`SqliteCodeFailureLedger`]: same SQLite file as sessions and magic
//!   codes (`PYLON_SESSION_DB`).
//! - [`PostgresCodeFailureLedger`]: shared across replicas when
//!   `DATABASE_URL=postgres://...`.
//!
//! The count must survive a restart or deploy. An in-memory count would
//! reset to zero and give an attacker a new daily budget each time.
//!
//! One row per event. Rows older than the 24-hour window are pruned
//! on every write, so a table holds at most one window of events.

use std::sync::{Arc, Mutex};

use pylon_auth::code_policy::CodeFailureLedger;
use rusqlite::Connection;

const TABLE: &str = "_pylon_code_failures";

// ---------------------------------------------------------------------------
// SQLite backend
// ---------------------------------------------------------------------------

pub struct SqliteCodeFailureLedger {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteCodeFailureLedger {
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
                key TEXT NOT NULL,
                at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS {TABLE}_key_at_idx ON {TABLE}(key, at);
            CREATE INDEX IF NOT EXISTS {TABLE}_at_idx ON {TABLE}(at);"
        ))
        .map_err(|e| format!("init schema: {e}"))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn exec(&self, what: &str, sql: &str, params: impl rusqlite::Params) {
        match self.conn.lock() {
            Ok(guard) => {
                if let Err(e) = guard.execute(sql, params) {
                    tracing::warn!("[sqlite] code-failure {what} failed: {e}");
                }
            }
            Err(_) => tracing::warn!("[sqlite] code-failure {what}: lock poisoned"),
        }
    }
}

impl CodeFailureLedger for SqliteCodeFailureLedger {
    fn record(&self, key: &str, at: u64) {
        self.exec(
            "record",
            &format!("INSERT INTO {TABLE} (key, at) VALUES (?1, ?2)"),
            rusqlite::params![key, at as i64],
        );
    }
    fn record_unless_since(&self, key: &str, at: u64, since: u64) -> bool {
        let Ok(guard) = self.conn.lock() else {
            tracing::warn!("[sqlite] code-failure record: lock poisoned");
            return true;
        };
        guard
            .execute(
                &format!(
                    "INSERT INTO {TABLE} (key, at) SELECT ?1, ?2
                     WHERE NOT EXISTS (SELECT 1 FROM {TABLE} WHERE key = ?1 AND at >= ?3)"
                ),
                rusqlite::params![key, at as i64, since as i64],
            )
            .map(|n| n > 0)
            .unwrap_or_else(|e| {
                tracing::warn!("[sqlite] code-failure record failed: {e}");
                true
            })
    }
    fn record_within(&self, at: u64, since: u64, limits: &[(&str, u32)]) -> Result<bool, String> {
        let failed = |e: rusqlite::Error| format!("sqlite code-failure record failed: {e}");
        let mut guard = self
            .conn
            .lock()
            .map_err(|e| format!("sqlite code-failure mutex poisoned: {e}"))?;
        // Immediate: another process on the same file must not count between
        // the count and the insert here.
        let tx = guard
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(failed)?;
        for (key, max) in limits {
            let n: i64 = tx
                .query_row(
                    &format!("SELECT COUNT(*) FROM {TABLE} WHERE key = ?1 AND at >= ?2"),
                    rusqlite::params![key, since as i64],
                    |row| row.get(0),
                )
                .map_err(failed)?;
            if n >= i64::from(*max) {
                return Ok(false);
            }
        }
        for (key, _) in limits {
            tx.execute(
                &format!("INSERT INTO {TABLE} (key, at) VALUES (?1, ?2)"),
                rusqlite::params![key, at as i64],
            )
            .map_err(failed)?;
        }
        tx.commit().map_err(failed)?;
        Ok(true)
    }
    fn count_since(&self, key: &str, since: u64) -> u32 {
        let Ok(guard) = self.conn.lock() else {
            return 0;
        };
        guard
            .query_row(
                &format!("SELECT COUNT(*) FROM {TABLE} WHERE key = ?1 AND at >= ?2"),
                rusqlite::params![key, since as i64],
                |row| row.get::<_, i64>(0),
            )
            .map(|n| n as u32)
            .unwrap_or_else(|e| {
                tracing::warn!("[sqlite] code-failure count failed: {e}");
                0
            })
    }
    fn newest_since(&self, key: &str, since: u64) -> Option<u64> {
        let guard = self.conn.lock().ok()?;
        guard
            .query_row(
                &format!("SELECT MAX(at) FROM {TABLE} WHERE key = ?1 AND at >= ?2"),
                rusqlite::params![key, since as i64],
                |row| row.get::<_, Option<i64>>(0),
            )
            .ok()
            .flatten()
            .map(|t| t as u64)
    }
    fn forget(&self, key: &str, at: u64) {
        self.exec(
            "forget",
            &format!(
                "DELETE FROM {TABLE} WHERE rowid =
                     (SELECT rowid FROM {TABLE} WHERE key = ?1 AND at = ?2 LIMIT 1)"
            ),
            rusqlite::params![key, at as i64],
        );
    }
    fn clear(&self, key: &str) {
        self.exec(
            "clear",
            &format!("DELETE FROM {TABLE} WHERE key = ?1"),
            rusqlite::params![key],
        );
    }
    fn prune(&self, before: u64) {
        self.exec(
            "prune",
            &format!("DELETE FROM {TABLE} WHERE at < ?1"),
            rusqlite::params![before as i64],
        );
    }
}

// ---------------------------------------------------------------------------
// Postgres backend
// ---------------------------------------------------------------------------

pub use pg::PostgresCodeFailureLedger;

mod pg {
    use super::*;
    use pylon_storage::pg_datastore::PgPool;

    pub struct PostgresCodeFailureLedger {
        conn: Arc<PgPool>,
    }

    impl PostgresCodeFailureLedger {
        pub fn with_pool(conn: Arc<PgPool>) -> Result<Self, String> {
            conn.create_schema(&format!(
                "CREATE TABLE IF NOT EXISTS {TABLE} (
                        key TEXT NOT NULL,
                        at BIGINT NOT NULL
                    );
                    CREATE INDEX IF NOT EXISTS {TABLE}_key_at_idx ON {TABLE}(key, at);
                    CREATE INDEX IF NOT EXISTS {TABLE}_at_idx ON {TABLE}(at);"
            ))?;
            Ok(Self { conn })
        }
    }

    impl CodeFailureLedger for PostgresCodeFailureLedger {
        fn record(&self, key: &str, at: u64) {
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    &format!("INSERT INTO {TABLE} (key, at) VALUES ($1, $2)"),
                    &[&key, &(at as i64)],
                )
            }) {
                tracing::warn!("[pg] code-failure record failed: {e}");
            }
        }
        fn record_unless_since(&self, key: &str, at: u64, since: u64) -> bool {
            let recorded = self.conn.with_client(|c| {
                let mut tx = c.transaction()?;
                // A second statement, so it sees what the previous holder of
                // the lock committed.
                tx.execute(
                    "SELECT pg_advisory_xact_lock(hashtextextended('pylon:code:' || $1::text, 0))",
                    &[&key],
                )?;
                let recorded = tx.execute(
                    &format!(
                        "INSERT INTO {TABLE} (key, at) SELECT $1::text, $2::bigint
                         WHERE NOT EXISTS (SELECT 1 FROM {TABLE} WHERE key = $1 AND at >= $3)"
                    ),
                    &[&key, &(at as i64), &(since as i64)],
                )?;
                tx.commit()?;
                Ok(recorded > 0)
            });
            recorded.unwrap_or_else(|e| {
                tracing::warn!("[pg] code-failure record failed: {e}");
                true
            })
        }
        fn record_within(
            &self,
            at: u64,
            since: u64,
            limits: &[(&str, u32)],
        ) -> Result<bool, String> {
            let Some((first, _)) = limits.first() else {
                return Ok(true);
            };
            self.conn
                .with_client(|c| {
                    let mut tx = c.transaction()?;
                    // A statement of its own, so the counts see what the
                    // previous holder of the lock committed.
                    tx.execute(
                        "SELECT pg_advisory_xact_lock(hashtextextended('pylon:code:' || $1::text, 0))",
                        &[first],
                    )?;
                    for (key, max) in limits {
                        let n: i64 = tx
                            .query_one(
                                &format!("SELECT COUNT(*) FROM {TABLE} WHERE key = $1 AND at >= $2"),
                                &[key, &(since as i64)],
                            )?
                            .get(0);
                        if n >= i64::from(*max) {
                            return Ok(false);
                        }
                    }
                    for (key, _) in limits {
                        tx.execute(
                            &format!("INSERT INTO {TABLE} (key, at) VALUES ($1, $2)"),
                            &[key, &(at as i64)],
                        )?;
                    }
                    tx.commit()?;
                    Ok(true)
                })
                .map_err(|e| format!("pg code-failure record failed: {e}"))
        }
        fn count_since(&self, key: &str, since: u64) -> u32 {
            match self.conn.with_client(|c| {
                c.query_one(
                    &format!("SELECT COUNT(*) FROM {TABLE} WHERE key = $1 AND at >= $2"),
                    &[&key, &(since as i64)],
                )
            }) {
                Ok(row) => row.get::<_, i64>(0) as u32,
                Err(e) => {
                    tracing::warn!("[pg] code-failure count failed: {e}");
                    0
                }
            }
        }
        fn newest_since(&self, key: &str, since: u64) -> Option<u64> {
            match self.conn.with_client(|c| {
                c.query_one(
                    &format!("SELECT MAX(at) FROM {TABLE} WHERE key = $1 AND at >= $2"),
                    &[&key, &(since as i64)],
                )
            }) {
                Ok(row) => row.get::<_, Option<i64>>(0).map(|t| t as u64),
                Err(e) => {
                    tracing::warn!("[pg] code-failure newest failed: {e}");
                    None
                }
            }
        }
        fn forget(&self, key: &str, at: u64) {
            // Two servers that forget at the same time each take a row.
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    &format!(
                        "DELETE FROM {TABLE} WHERE ctid =
                             (SELECT ctid FROM {TABLE} WHERE key = $1 AND at = $2 LIMIT 1
                              FOR UPDATE SKIP LOCKED)"
                    ),
                    &[&key, &(at as i64)],
                )
            }) {
                tracing::warn!("[pg] code-failure forget failed: {e}");
            }
        }
        fn clear(&self, key: &str) {
            if let Err(e) = self
                .conn
                .with_client(|c| c.execute(&format!("DELETE FROM {TABLE} WHERE key = $1"), &[&key]))
            {
                tracing::warn!("[pg] code-failure clear failed: {e}");
            }
        }
        fn prune(&self, before: u64) {
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    &format!("DELETE FROM {TABLE} WHERE at < $1"),
                    &[&(before as i64)],
                )
            }) {
                tracing::warn!("[pg] code-failure prune failed: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_auth::code_policy::{CodeGuard, CodePolicy, SendPlan, FAILURE_WINDOW_SECS};

    #[test]
    fn sqlite_records_counts_clears_and_prunes() {
        let l = SqliteCodeFailureLedger::in_memory().unwrap();
        l.record("email:a@b.com", 100);
        l.record("email:a@b.com", 200);
        l.record("phone:+15551234567", 150);
        assert_eq!(l.count_since("email:a@b.com", 0), 2);
        assert_eq!(l.count_since("email:a@b.com", 150), 1);
        assert_eq!(l.newest_since("email:a@b.com", 0), Some(200));
        assert_eq!(l.newest_since("email:none@b.com", 0), None);
        l.prune(160);
        assert_eq!(l.count_since("email:a@b.com", 0), 1);
        assert_eq!(l.count_since("phone:+15551234567", 0), 0);
        l.clear("email:a@b.com");
        assert_eq!(l.count_since("email:a@b.com", 0), 0);
    }

    #[test]
    fn sqlite_record_within_stops_at_each_limit() {
        let l = SqliteCodeFailureLedger::in_memory().unwrap();
        let limits = [("phone:1", 3), ("phone:1|net", 2)];
        assert_eq!(l.record_within(100, 0, &limits), Ok(true));
        assert_eq!(l.record_within(100, 0, &limits), Ok(true));
        assert_eq!(l.record_within(100, 0, &limits), Ok(false));
        assert_eq!(l.count_since("phone:1", 0), 2, "a refusal records nothing");
        assert_eq!(l.record_within(100, 0, &limits[..1]), Ok(true));
        assert_eq!(l.record_within(100, 0, &limits[..1]), Ok(false));
        assert_eq!(l.record_within(200, 101, &limits), Ok(true), "a new window");
    }

    #[test]
    fn sqlite_failures_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.db");
        let path = path.to_str().unwrap();
        {
            let l = SqliteCodeFailureLedger::open(path).unwrap();
            for i in 0..10 {
                l.record("email:a@b.com", 1_000 + i);
            }
        }
        let l = SqliteCodeFailureLedger::open(path).unwrap();
        assert_eq!(l.count_since("email:a@b.com", 0), 10);
        // The next code is long, until the guesses leave the window.
        let guard = CodeGuard::new(CodePolicy::new(4).unwrap(), Arc::new(l));
        let digits = |now| match guard.plan_send("email:a@b.com", None, None, 60, now) {
            SendPlan::Issue(code) => code.len(),
            other => panic!("{other:?}"),
        };
        assert_eq!(digits(2_000), 12);
        assert_eq!(digits(1_001 + FAILURE_WINDOW_SECS), 4);
    }
}
