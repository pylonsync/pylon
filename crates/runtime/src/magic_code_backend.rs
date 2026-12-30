//! Persistent magic-code stores. Two backends ship today:
//!
//! - [`SqliteMagicCodeBackend`] — single-file durability. Default for
//!   self-hosted single-replica deploys. Lives in the same SQLite file
//!   as sessions/oauth-state (`PYLON_SESSION_DB`).
//! - [`PostgresMagicCodeBackend`] — multi-replica deploys against
//!   `DATABASE_URL=postgres://...`. Magic codes are short-lived (10 min)
//!   so a row-level pkey is sufficient — no GIN/index gymnastics needed.
//!
//! Both back the [`pylon_auth::MagicCodeBackend`] trait. The stored row is
//! the truth: a code survives a restart, and one server verifies a code that
//! another one sent.

use std::sync::{Arc, Mutex};

use pylon_auth::{MagicCode, MagicCodeBackend};
use rusqlite::Connection;

const SQLITE_TABLE: &str = "_pylon_magic_codes";
const PG_TABLE: &str = "_pylon_magic_codes";

// ---------------------------------------------------------------------------
// SQLite backend
// ---------------------------------------------------------------------------

pub struct SqliteMagicCodeBackend {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteMagicCodeBackend {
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
            "CREATE TABLE IF NOT EXISTS {SQLITE_TABLE} (
                email TEXT PRIMARY KEY,
                code TEXT NOT NULL,
                expires_at INTEGER NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS {SQLITE_TABLE}_exp_idx ON {SQLITE_TABLE}(expires_at);"
        ))
        .map_err(|e| format!("init schema: {e}"))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}

impl MagicCodeBackend for SqliteMagicCodeBackend {
    fn replace(
        &self,
        email: &str,
        seen: Option<&MagicCode>,
        code: &MagicCode,
    ) -> Result<bool, String> {
        let guard = self
            .conn
            .lock()
            .map_err(|e| format!("sqlite magic-code mutex poisoned: {e}"))?;
        let (expires_at, attempts) = (code.expires_at as i64, code.attempts as i64);
        let changed = match seen {
            None => guard.execute(
                &format!(
                    "INSERT INTO {SQLITE_TABLE} (email, code, expires_at, attempts)
                     VALUES (?1, ?2, ?3, ?4) ON CONFLICT(email) DO NOTHING"
                ),
                rusqlite::params![email, code.code, expires_at, attempts],
            ),
            Some(seen) => guard.execute(
                &format!(
                    "UPDATE {SQLITE_TABLE} SET code = ?2, expires_at = ?3, attempts = ?4
                     WHERE email = ?1 AND code = ?5 AND expires_at = ?6"
                ),
                rusqlite::params![
                    email,
                    code.code,
                    expires_at,
                    attempts,
                    seen.code,
                    seen.expires_at as i64
                ],
            ),
        };
        changed
            .map(|n| n > 0)
            .map_err(|e| format!("sqlite magic-code replace failed: {e}"))
    }
    fn get(&self, email: &str) -> Option<MagicCode> {
        let guard = self.conn.lock().ok()?;
        guard
            .query_row(
                &format!(
                    "SELECT email, code, expires_at, attempts FROM {SQLITE_TABLE} WHERE email = ?1"
                ),
                rusqlite::params![email],
                |row| {
                    Ok(MagicCode {
                        email: row.get(0)?,
                        code: row.get(1)?,
                        expires_at: row.get::<_, i64>(2)? as u64,
                        attempts: row.get::<_, i64>(3)? as u32,
                    })
                },
            )
            .ok()
    }
    fn remove(&self, email: &str) {
        if let Ok(guard) = self.conn.lock() {
            let _ = guard.execute(
                &format!("DELETE FROM {SQLITE_TABLE} WHERE email = ?1"),
                rusqlite::params![email],
            );
        }
    }
    fn consume(&self, email: &str, code: &str) -> Result<bool, String> {
        self.conn
            .lock()
            .map_err(|e| format!("sqlite magic-code mutex poisoned: {e}"))?
            .execute(
                &format!("DELETE FROM {SQLITE_TABLE} WHERE email = ?1 AND code = ?2"),
                rusqlite::params![email, code],
            )
            .map(|n| n > 0)
            .map_err(|e| format!("sqlite magic-code consume failed: {e}"))
    }
    fn take_attempt(&self, email: &str, code: &str, max: u32, now: u64) -> Result<bool, String> {
        self.conn
            .lock()
            .map_err(|e| format!("sqlite magic-code mutex poisoned: {e}"))?
            .execute(
                &format!(
                    "UPDATE {SQLITE_TABLE} SET attempts = attempts + 1
                     WHERE email = ?1 AND code = ?2 AND attempts < ?3 AND expires_at > ?4"
                ),
                rusqlite::params![email, code, max, now as i64],
            )
            .map(|n| n > 0)
            .map_err(|e| format!("sqlite magic-code take_attempt failed: {e}"))
    }
    fn purge_expired(&self, now: u64) -> Result<u64, String> {
        self.conn
            .lock()
            .map_err(|e| format!("sqlite magic-code mutex poisoned: {e}"))?
            .execute(
                &format!("DELETE FROM {SQLITE_TABLE} WHERE expires_at <= ?1"),
                rusqlite::params![now as i64],
            )
            .map(|n| n as u64)
            .map_err(|e| format!("sqlite magic-code purge failed: {e}"))
    }
    fn load_all(&self) -> Vec<MagicCode> {
        let Ok(guard) = self.conn.lock() else {
            return Vec::new();
        };
        let mut stmt = match guard.prepare(&format!(
            "SELECT email, code, expires_at, attempts FROM {SQLITE_TABLE}"
        )) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let iter = match stmt.query_map([], |row| {
            Ok(MagicCode {
                email: row.get(0)?,
                code: row.get(1)?,
                expires_at: row.get::<_, i64>(2)? as u64,
                attempts: row.get::<_, i64>(3)? as u32,
            })
        }) {
            Ok(i) => i,
            Err(_) => return Vec::new(),
        };
        iter.flatten().collect()
    }
}

// ---------------------------------------------------------------------------
// Postgres backend
// ---------------------------------------------------------------------------

pub use pg::PostgresMagicCodeBackend;

mod pg {
    use super::*;
    use pylon_storage::pg_datastore::PgPool;

    pub struct PostgresMagicCodeBackend {
        conn: std::sync::Arc<PgPool>,
    }

    impl PostgresMagicCodeBackend {
        pub fn with_pool(conn: std::sync::Arc<PgPool>) -> Result<Self, String> {
            conn.create_schema(&format!(
                "CREATE TABLE IF NOT EXISTS {PG_TABLE} (
                        email TEXT PRIMARY KEY,
                        code TEXT NOT NULL,
                        expires_at BIGINT NOT NULL,
                        attempts INTEGER NOT NULL DEFAULT 0
                    );
                    CREATE INDEX IF NOT EXISTS {PG_TABLE}_exp_idx ON {PG_TABLE}(expires_at);"
            ))?;
            Ok(Self { conn })
        }
    }

    impl MagicCodeBackend for PostgresMagicCodeBackend {
        fn replace(
            &self,
            email: &str,
            seen: Option<&MagicCode>,
            code: &MagicCode,
        ) -> Result<bool, String> {
            let (expires_at, attempts) = (code.expires_at as i64, code.attempts as i32);
            let changed = self.conn.with_client(|c| match seen {
                None => c.execute(
                    &format!(
                        "INSERT INTO {PG_TABLE} (email, code, expires_at, attempts)
                         VALUES ($1, $2, $3, $4) ON CONFLICT (email) DO NOTHING"
                    ),
                    &[&email, &code.code, &expires_at, &attempts],
                ),
                Some(seen) => c.execute(
                    &format!(
                        "UPDATE {PG_TABLE} SET code = $2, expires_at = $3, attempts = $4
                         WHERE email = $1 AND code = $5 AND expires_at = $6"
                    ),
                    &[
                        &email,
                        &code.code,
                        &expires_at,
                        &attempts,
                        &seen.code,
                        &(seen.expires_at as i64),
                    ],
                ),
            });
            changed
                .map(|n| n > 0)
                .map_err(|e| format!("pg magic-code replace failed: {e}"))
        }
        fn get(&self, email: &str) -> Option<MagicCode> {
            let row = match self.conn.with_client(|c| {
                c.query_opt(
                    &format!(
                        "SELECT email, code, expires_at, attempts FROM {PG_TABLE} WHERE email = $1"
                    ),
                    &[&email],
                )
            }) {
                Ok(row) => row?,
                Err(e) => {
                    tracing::warn!("[pg] magic-code get failed: {e}");
                    return None;
                }
            };
            Some(MagicCode {
                email: row.get(0),
                code: row.get(1),
                expires_at: row.get::<_, i64>(2) as u64,
                attempts: row.get::<_, i32>(3) as u32,
            })
        }
        fn remove(&self, email: &str) {
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    &format!("DELETE FROM {PG_TABLE} WHERE email = $1"),
                    &[&email],
                )
            }) {
                tracing::warn!("[pg] magic-code remove failed: {e}");
            }
        }
        fn consume(&self, email: &str, code: &str) -> Result<bool, String> {
            self.conn
                .with_client(|c| {
                    c.execute(
                        &format!("DELETE FROM {PG_TABLE} WHERE email = $1 AND code = $2"),
                        &[&email, &code],
                    )
                })
                .map(|n| n > 0)
                .map_err(|e| format!("pg magic-code consume failed: {e}"))
        }
        fn take_attempt(
            &self,
            email: &str,
            code: &str,
            max: u32,
            now: u64,
        ) -> Result<bool, String> {
            self.conn
                .with_client(|c| {
                    c.execute(
                        &format!(
                            "UPDATE {PG_TABLE} SET attempts = attempts + 1
                             WHERE email = $1 AND code = $2 AND attempts < $3 AND expires_at > $4"
                        ),
                        &[&email, &code, &(max as i32), &(now as i64)],
                    )
                })
                .map(|n| n > 0)
                .map_err(|e| format!("pg magic-code take_attempt failed: {e}"))
        }
        fn purge_expired(&self, now: u64) -> Result<u64, String> {
            self.conn
                .with_client(|c| {
                    c.execute(
                        &format!("DELETE FROM {PG_TABLE} WHERE expires_at <= $1"),
                        &[&(now as i64)],
                    )
                })
                .map_err(|e| format!("pg magic-code purge failed: {e}"))
        }
        fn load_all(&self) -> Vec<MagicCode> {
            let rows = match self.conn.with_client(|c| {
                c.query(
                    &format!("SELECT email, code, expires_at, attempts FROM {PG_TABLE}"),
                    &[],
                )
            }) {
                Ok(rows) => rows,
                Err(e) => {
                    tracing::warn!("[pg] magic-code load_all failed: {e}");
                    return Vec::new();
                }
            };
            rows.iter()
                .map(|row| MagicCode {
                    email: row.get(0),
                    code: row.get(1),
                    expires_at: row.get::<_, i64>(2) as u64,
                    attempts: row.get::<_, i32>(3) as u32,
                })
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_roundtrip_replace_get_remove() {
        let b = SqliteMagicCodeBackend::in_memory().unwrap();
        let mc = MagicCode {
            email: "a@b.com".into(),
            code: "123456".into(),
            expires_at: 9999999999,
            attempts: 0,
        };
        assert_eq!(b.replace(&mc.email, None, &mc), Ok(true));
        let got = b.get(&mc.email).unwrap();
        assert_eq!(got.code, "123456");
        assert_eq!(b.take_attempt(&mc.email, "000000", 2, 100), Ok(false));
        assert_eq!(
            b.take_attempt(&mc.email, "123456", 2, 9999999999),
            Ok(false)
        );
        assert_eq!(b.take_attempt(&mc.email, "123456", 2, 100), Ok(true));
        assert_eq!(b.take_attempt(&mc.email, "123456", 2, 100), Ok(true));
        assert_eq!(b.take_attempt(&mc.email, "123456", 2, 100), Ok(false));
        assert_eq!(b.get(&mc.email).unwrap().attempts, 2);
        assert_eq!(b.consume(&mc.email, "000000"), Ok(false));
        assert_eq!(b.consume(&mc.email, "123456"), Ok(true));
        assert_eq!(b.consume(&mc.email, "123456"), Ok(false));
        assert_eq!(b.replace(&mc.email, None, &mc), Ok(true));
        b.remove(&mc.email);
        assert!(b.get(&mc.email).is_none());
    }

    #[test]
    fn sqlite_purge_deletes_only_expired_codes() {
        let b = SqliteMagicCodeBackend::in_memory().unwrap();
        for (email, expires_at) in [("old@b.com", 100), ("live@b.com", 101)] {
            let mc = MagicCode {
                email: email.into(),
                code: "123456".into(),
                expires_at,
                attempts: 0,
            };
            assert_eq!(b.replace(email, None, &mc), Ok(true));
        }
        assert_eq!(b.purge_expired(100), Ok(1));
        assert!(b.get("old@b.com").is_none());
        assert!(b.get("live@b.com").is_some());
    }
}
