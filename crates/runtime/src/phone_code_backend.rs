//! Persistent stores for phone/SMS OTP verification codes (SQLite + Postgres).
//!
//! Backs [`pylon_auth::phone::PhoneCodeBackend`] so pending codes, resend
//! throttle timestamps (`issued_at`), and failed-attempt counters survive
//! server restarts and work across multi-replica deploys.

use std::sync::{Arc, Mutex};

use pylon_auth::phone::{PhoneCode, PhoneCodeBackend};
use rusqlite::Connection;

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
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS _pylon_phone_codes (
                phone TEXT PRIMARY KEY,
                code TEXT NOT NULL,
                issued_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS _pylon_phone_codes_exp_idx ON _pylon_phone_codes(expires_at);",
        )
        .map_err(|e| format!("init schema: {e}"))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}

impl PhoneCodeBackend for SqlitePhoneCodeBackend {
    fn put(&self, phone: &str, code: &PhoneCode) -> Result<(), String> {
        let guard = self.conn.lock().map_err(|e| {
            tracing::error!(error = %e, "[phone-code] SQLite mutex poisoned on put");
            format!("sqlite mutex poisoned: {e}")
        })?;
        guard
            .execute(
                "INSERT INTO _pylon_phone_codes (phone, code, issued_at, expires_at, attempts)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(phone) DO UPDATE SET
                   code = excluded.code,
                   issued_at = excluded.issued_at,
                   expires_at = excluded.expires_at,
                   attempts = excluded.attempts",
                rusqlite::params![
                    phone,
                    code.code,
                    code.issued_at as i64,
                    code.expires_at as i64,
                    code.attempts as i64,
                ],
            )
            .map_err(|e| {
                tracing::error!(error = %e, "[phone-code] SQLite put failed");
                format!("sqlite put failed: {e}")
            })?;
        Ok(())
    }

    fn get(&self, phone: &str) -> Option<PhoneCode> {
        let guard = self.conn.lock().ok()?;
        guard
            .query_row(
                "SELECT phone, code, issued_at, expires_at, attempts
                 FROM _pylon_phone_codes WHERE phone = ?1",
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
                "DELETE FROM _pylon_phone_codes WHERE phone = ?1",
                rusqlite::params![phone],
            ) {
                tracing::error!(error = %e, "[phone-code] SQLite remove failed");
            }
        }
    }

    fn consume(&self, phone: &str, code: &str, now_unix_secs: u64) -> Result<bool, String> {
        let guard = self.conn.lock().map_err(|e| {
            tracing::error!(error = %e, "[phone-code] SQLite mutex poisoned on consume");
            format!("sqlite mutex poisoned: {e}")
        })?;
        let deleted = guard
            .execute(
                "DELETE FROM _pylon_phone_codes
                 WHERE phone = ?1 AND code = ?2 AND expires_at > ?3",
                rusqlite::params![phone, code, now_unix_secs as i64],
            )
            .map_err(|e| {
                tracing::error!(error = %e, "[phone-code] SQLite consume failed");
                format!("sqlite consume failed: {e}")
            })?;
        Ok(deleted == 1)
    }

    fn put_attempts(&self, phone: &str, attempts: u32) {
        if let Ok(guard) = self.conn.lock() {
            if let Err(e) = guard.execute(
                "UPDATE _pylon_phone_codes SET attempts = ?2 WHERE phone = ?1",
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
                c.batch_execute(
                    "CREATE TABLE IF NOT EXISTS _pylon_phone_codes (
                        phone TEXT PRIMARY KEY,
                        code TEXT NOT NULL,
                        issued_at BIGINT NOT NULL,
                        expires_at BIGINT NOT NULL,
                        attempts BIGINT NOT NULL DEFAULT 0
                    );
                    CREATE INDEX IF NOT EXISTS _pylon_phone_codes_exp_idx ON _pylon_phone_codes(expires_at);",
                )
            })
            .map_err(|e| format!("PG init schema: {e}"))?;
            Ok(Self { conn })
        }
    }

    impl PhoneCodeBackend for PostgresPhoneCodeBackend {
        fn put(&self, phone: &str, code: &PhoneCode) -> Result<(), String> {
            self.conn
                .with_client(|c| {
                    c.execute(
                        "INSERT INTO _pylon_phone_codes (phone, code, issued_at, expires_at, attempts)
                         VALUES ($1, $2, $3, $4, $5)
                         ON CONFLICT (phone) DO UPDATE SET
                           code = EXCLUDED.code,
                           issued_at = EXCLUDED.issued_at,
                           expires_at = EXCLUDED.expires_at,
                           attempts = EXCLUDED.attempts",
                        &[
                            &phone,
                            &code.code,
                            &(code.issued_at as i64),
                            &(code.expires_at as i64),
                            &(code.attempts as i64),
                        ],
                    )
                })
                .map_err(|e| {
                    tracing::error!(error = %e, "[phone-code] PG put failed");
                    format!("pg put failed: {e}")
                })?;
            Ok(())
        }

        fn get(&self, phone: &str) -> Option<PhoneCode> {
            let row = match self.conn.with_client(|c| {
                c.query_opt(
                    "SELECT phone, code, issued_at, expires_at, attempts
                     FROM _pylon_phone_codes WHERE phone = $1",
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
                c.execute("DELETE FROM _pylon_phone_codes WHERE phone = $1", &[&phone])
            }) {
                tracing::warn!("[phone-code] PG remove failed: {e}");
            }
        }

        fn consume(&self, phone: &str, code: &str, now_unix_secs: u64) -> Result<bool, String> {
            let deleted = self
                .conn
                .with_client(|c| {
                    c.execute(
                        "DELETE FROM _pylon_phone_codes
                         WHERE phone = $1 AND code = $2 AND expires_at > $3",
                        &[&phone, &code, &(now_unix_secs as i64)],
                    )
                })
                .map_err(|e| {
                    tracing::error!(error = %e, "[phone-code] PG consume failed");
                    format!("pg consume failed: {e}")
                })?;
            Ok(deleted == 1)
        }

        fn put_attempts(&self, phone: &str, attempts: u32) {
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    "UPDATE _pylon_phone_codes SET attempts = $2 WHERE phone = $1",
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
        b.put(&pc.phone, &pc).unwrap();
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
        b.put(&newer.phone, &newer).unwrap();
        assert_eq!(b.get("+15551234567"), Some(newer));

        b.remove("+15551234567");
        assert!(b.get("+15551234567").is_none());
    }

    #[test]
    fn sqlite_consume_is_atomic_single_use_and_checks_code_and_expiry() {
        let b = SqlitePhoneCodeBackend::in_memory().unwrap();
        let pc = PhoneCode {
            phone: "+15551234567".into(),
            code: "482910".into(),
            issued_at: 1_000,
            expires_at: 1_600,
            attempts: 0,
        };
        b.put(&pc.phone, &pc).unwrap();

        // Wrong code must not consume the row.
        assert!(!b.consume("+15551234567", "000000", 1_100).unwrap());
        assert!(b.get("+15551234567").is_some());

        // Expired timestamp must not consume the row.
        assert!(!b.consume("+15551234567", "482910", 1_600).unwrap());
        assert!(b.get("+15551234567").is_some());

        // Matching live code consumes exactly once; replay returns false.
        assert!(b.consume("+15551234567", "482910", 1_599).unwrap());
        assert!(!b.consume("+15551234567", "482910", 1_599).unwrap());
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
