//! Persistent stores for phone/SMS OTP verification codes (SQLite + Postgres).
//!
//! Backs [`pylon_auth::phone::PhoneCodeBackend`] so pending codes, resend
//! throttle timestamps (`issued_at`), and failed-attempt counters survive
//! server restarts and work across multi-replica deploys.

use std::sync::{Arc, Mutex};

use pylon_auth::phone::{PhoneCode, PhoneCodeBackend};
use rusqlite::Connection;

const TABLE: &str = "_pylon_phone_codes";

// ---------------------------------------------------------------------------
// SQLite backend
// ---------------------------------------------------------------------------

pub struct SqlitePhoneCodeBackend {
    conn: Arc<Mutex<Connection>>,
}

impl SqlitePhoneCodeBackend {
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
                phone TEXT PRIMARY KEY,
                code TEXT NOT NULL,
                issued_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS {TABLE}_exp_idx ON {TABLE}(expires_at);"
        ))
        .map_err(|e| format!("init schema: {e}"))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}

impl PhoneCodeBackend for SqlitePhoneCodeBackend {
    fn put(&self, phone: &str, code: &PhoneCode) {
        let guard = match self.conn.lock() {
            Ok(g) => g,
            Err(e) => {
                tracing::error!(error = %e, "[phone-code] SQLite mutex poisoned on put");
                return;
            }
        };
        if let Err(e) = guard.execute(
            &format!(
                "INSERT INTO {TABLE} (phone, code, issued_at, expires_at, attempts)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(phone) DO UPDATE SET
                   code = excluded.code,
                   issued_at = excluded.issued_at,
                   expires_at = excluded.expires_at,
                   attempts = excluded.attempts"
            ),
            rusqlite::params![
                phone,
                code.code,
                code.issued_at as i64,
                code.expires_at as i64,
                code.attempts as i64,
            ],
        ) {
            tracing::error!(error = %e, "[phone-code] SQLite put failed");
        }
    }

    fn get(&self, phone: &str) -> Option<PhoneCode> {
        let guard = self.conn.lock().ok()?;
        guard
            .query_row(
                &format!(
                    "SELECT phone, code, issued_at, expires_at, attempts FROM {TABLE} WHERE phone = ?1"
                ),
                rusqlite::params![phone],
                |row| {
                    Ok(PhoneCode {
                        phone: row.get(0)?,
                        code: row.get(1)?,
                        issued_at: row.get::<_, i64>(2)? as u64,
                        expires_at: row.get::<_, i64>(3)? as u64,
                        attempts: row.get::<_, i64>(4)? as u32,
                    })
                },
            )
            .ok()
    }

    fn remove(&self, phone: &str) {
        if let Ok(guard) = self.conn.lock() {
            if let Err(e) = guard.execute(
                &format!("DELETE FROM {TABLE} WHERE phone = ?1"),
                rusqlite::params![phone],
            ) {
                tracing::error!(error = %e, "[phone-code] SQLite remove failed");
            }
        }
    }

    fn put_attempts(&self, phone: &str, attempts: u32) {
        if let Ok(guard) = self.conn.lock() {
            if let Err(e) = guard.execute(
                &format!("UPDATE {TABLE} SET attempts = ?2 WHERE phone = ?1"),
                rusqlite::params![phone, attempts as i64],
            ) {
                tracing::error!(error = %e, "[phone-code] SQLite put_attempts failed");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Postgres backend
// ---------------------------------------------------------------------------

pub use pg::PostgresPhoneCodeBackend;

mod pg {
    use super::*;
    use pylon_storage::pg_datastore::PgPool;

    pub struct PostgresPhoneCodeBackend {
        conn: std::sync::Arc<PgPool>,
    }

    impl PostgresPhoneCodeBackend {
        pub fn with_pool(conn: std::sync::Arc<PgPool>) -> Result<Self, String> {
            conn.with_client(|c| {
                c.batch_execute(&format!(
                    "CREATE TABLE IF NOT EXISTS {TABLE} (
                        phone TEXT PRIMARY KEY,
                        code TEXT NOT NULL,
                        issued_at BIGINT NOT NULL,
                        expires_at BIGINT NOT NULL,
                        attempts BIGINT NOT NULL DEFAULT 0
                    );
                    CREATE INDEX IF NOT EXISTS {TABLE}_exp_idx ON {TABLE}(expires_at);"
                ))
            })
            .map_err(|e| format!("PG init schema: {e}"))?;
            Ok(Self { conn })
        }
    }

    impl PhoneCodeBackend for PostgresPhoneCodeBackend {
        fn put(&self, phone: &str, code: &PhoneCode) {
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    &format!(
                        "INSERT INTO {TABLE} (phone, code, issued_at, expires_at, attempts)
                         VALUES ($1, $2, $3, $4, $5)
                         ON CONFLICT (phone) DO UPDATE SET
                           code = EXCLUDED.code,
                           issued_at = EXCLUDED.issued_at,
                           expires_at = EXCLUDED.expires_at,
                           attempts = EXCLUDED.attempts"
                    ),
                    &[
                        &phone,
                        &code.code,
                        &(code.issued_at as i64),
                        &(code.expires_at as i64),
                        &(code.attempts as i64),
                    ],
                )
            }) {
                tracing::error!(error = %e, "[phone-code] PG put failed");
            }
        }

        fn get(&self, phone: &str) -> Option<PhoneCode> {
            let row = match self.conn.with_client(|c| {
                c.query_opt(
                    &format!(
                        "SELECT phone, code, issued_at, expires_at, attempts FROM {TABLE} WHERE phone = $1"
                    ),
                    &[&phone],
                )
            }) {
                Ok(row) => row?,
                Err(e) => {
                    tracing::warn!("[phone-code] PG get failed: {e}");
                    return None;
                }
            };
            Some(PhoneCode {
                phone: row.get(0),
                code: row.get(1),
                issued_at: row.get::<_, i64>(2) as u64,
                expires_at: row.get::<_, i64>(3) as u64,
                attempts: row.get::<_, i64>(4) as u32,
            })
        }

        fn remove(&self, phone: &str) {
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(&format!("DELETE FROM {TABLE} WHERE phone = $1"), &[&phone])
            }) {
                tracing::warn!("[phone-code] PG remove failed: {e}");
            }
        }

        fn put_attempts(&self, phone: &str, attempts: u32) {
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    &format!("UPDATE {TABLE} SET attempts = $2 WHERE phone = $1"),
                    &[&phone, &(attempts as i64)],
                )
            }) {
                tracing::warn!("[phone-code] PG put_attempts failed: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_auth::phone::{PhoneCodeError, PhoneCodeStore};

    #[test]
    fn sqlite_roundtrip_put_get_attempts_remove() {
        let b = SqlitePhoneCodeBackend::in_memory().unwrap();
        let pc = PhoneCode {
            phone: "+15551234567".into(),
            code: "482910".into(),
            issued_at: 1_700_000_000,
            expires_at: 1_700_000_600,
            attempts: 0,
        };
        b.put(&pc.phone, &pc);
        assert_eq!(b.get("+15551234567"), Some(pc.clone()));

        b.put_attempts("+15551234567", 3);
        let updated = b.get("+15551234567").unwrap();
        assert_eq!(updated.attempts, 3);
        assert_eq!(updated.issued_at, 1_700_000_000);

        // Overwrite via ON CONFLICT(phone) DO UPDATE.
        let newer = PhoneCode {
            phone: "+15551234567".into(),
            code: "999111".into(),
            issued_at: 1_700_000_100,
            expires_at: 1_700_000_700,
            attempts: 0,
        };
        b.put(&newer.phone, &newer);
        assert_eq!(b.get("+15551234567"), Some(newer));

        b.remove("+15551234567");
        assert!(b.get("+15551234567").is_none());
    }

    #[test]
    fn sqlite_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.db");
        let path_str = path.to_str().unwrap();

        let code = {
            let store = PhoneCodeStore::with_backend(Box::new(
                SqlitePhoneCodeBackend::open(path_str).unwrap(),
            ));
            let code = store.try_create("+15551234567").unwrap();
            let wrong = if code == "000000" { "111111" } else { "000000" };
            assert_eq!(
                store.try_verify("+15551234567", wrong),
                Err(PhoneCodeError::BadCode)
            );
            code
        };

        // Re-open from the same file: resend throttle, attempt count, and code all survive.
        let reopened =
            PhoneCodeStore::with_backend(Box::new(SqlitePhoneCodeBackend::open(path_str).unwrap()));
        assert!(matches!(
            reopened.try_create("+15551234567"),
            Err(PhoneCodeError::Throttled { .. })
        ));
        assert!(reopened.try_verify("+15551234567", &code).is_ok());
        // Single-use after verify.
        assert_eq!(
            reopened.try_verify("+15551234567", &code),
            Err(PhoneCodeError::NotFound)
        );
    }
}
