//! Persistent stores for phone/SMS OTP verification codes (SQLite + Postgres).
//!
//! Backs [`pylon_auth::phone::PhoneCodeBackend`] so pending codes, resend
//! throttle timestamps (`issued_at`), and failed-attempt counters survive
//! server restarts and work across multi-replica deploys.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pylon_auth::phone::{PhoneCode, PhoneCodeBackend};
use rusqlite::{Connection, OptionalExtension};

const SWEEP_INTERVAL_SECS: u64 = 300;

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

struct SweeperStop(Arc<(Mutex<bool>, Condvar)>);

impl SweeperStop {
    fn new() -> Self {
        Self(Arc::new((Mutex::new(false), Condvar::new())))
    }
    fn clone_signal(&self) -> Arc<(Mutex<bool>, Condvar)> {
        Arc::clone(&self.0)
    }
}

impl Drop for SweeperStop {
    fn drop(&mut self) {
        let (lock, cv) = &*self.0;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            cv.notify_all();
        }
    }
}

fn spawn_sweeper<F>(signal: Arc<(Mutex<bool>, Condvar)>, sweep: F)
where
    F: Fn(u64) + Send + 'static,
{
    let _ = std::thread::Builder::new()
        .name("phone-code-gc".into())
        .spawn(move || {
            let (lock, cv) = &*signal;
            let mut stopped = match lock.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            while !*stopped {
                let (guard, _) =
                    match cv.wait_timeout(stopped, Duration::from_secs(SWEEP_INTERVAL_SECS)) {
                        Ok(res) => res,
                        Err(_) => return,
                    };
                stopped = guard;
                if *stopped {
                    break;
                }
                drop(stopped);
                sweep(now_unix_secs());
                stopped = match lock.lock() {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
        });
}

// ---------------------------------------------------------------------------
// SQLite backend
// ---------------------------------------------------------------------------

pub struct SqlitePhoneCodeBackend {
    conn: Arc<Mutex<Connection>>,
    _sweeper: SweeperStop,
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
        let conn = Arc::new(Mutex::new(conn));
        let sweeper = SweeperStop::new();
        let conn_weak = Arc::downgrade(&conn);
        spawn_sweeper(sweeper.clone_signal(), move |now| {
            let Some(conn) = conn_weak.upgrade() else {
                return;
            };
            if let Ok(guard) = conn.lock() {
                if let Err(e) = guard.execute(
                    "DELETE FROM _pylon_phone_codes WHERE expires_at <= ?1",
                    rusqlite::params![now as i64],
                ) {
                    tracing::error!(error = %e, "[phone-code] SQLite background prune failed");
                }
            };
        });
        Ok(Self {
            conn,
            _sweeper: sweeper,
        })
    }
}

impl PhoneCodeBackend for SqlitePhoneCodeBackend {
    fn put(
        &self,
        phone: &str,
        code: &PhoneCode,
        throttle_secs: u64,
        now_unix_secs: u64,
    ) -> Result<Result<(), u64>, String> {
        let mut guard = self.conn.lock().map_err(|e| {
            tracing::error!(error = %e, "[phone-code] SQLite mutex poisoned on put");
            format!("sqlite mutex poisoned: {e}")
        })?;
        let tx = guard
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| {
                tracing::error!(error = %e, "[phone-code] SQLite tx begin failed on put");
                format!("sqlite tx begin failed: {e}")
            })?;
        // Sweep expired codes while preserving unexpired codes and their resend timestamps.
        let _ = tx.execute(
            "DELETE FROM _pylon_phone_codes WHERE expires_at <= ?1",
            rusqlite::params![now_unix_secs as i64],
        );
        let affected = if throttle_secs > 0 {
            let cutoff = now_unix_secs.saturating_sub(throttle_secs) as i64;
            tx.execute(
                "INSERT INTO _pylon_phone_codes (phone, code, issued_at, expires_at, attempts)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(phone) DO UPDATE SET
                   code = excluded.code,
                   issued_at = excluded.issued_at,
                   expires_at = excluded.expires_at,
                   attempts = excluded.attempts
                 WHERE _pylon_phone_codes.issued_at <= ?6",
                rusqlite::params![
                    phone,
                    code.code,
                    code.issued_at as i64,
                    code.expires_at as i64,
                    code.attempts as i64,
                    cutoff,
                ],
            )
        } else {
            tx.execute(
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
        }
        .map_err(|e| {
            tracing::error!(error = %e, "[phone-code] SQLite put failed");
            format!("sqlite put failed: {e}")
        })?;
        if affected == 0 && throttle_secs > 0 {
            let issued_at: Option<i64> = tx
                .query_row(
                    "SELECT issued_at FROM _pylon_phone_codes WHERE phone = ?1",
                    rusqlite::params![phone],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| format!("sqlite throttle read failed: {e}"))?;
            tx.commit()
                .map_err(|e| format!("sqlite put commit failed: {e}"))?;
            let retry_after = issued_at
                .map(|ts| throttle_secs.saturating_sub(now_unix_secs.saturating_sub(ts as u64)))
                .unwrap_or(throttle_secs)
                .max(1);
            return Ok(Err(retry_after));
        }
        tx.commit().map_err(|e| {
            tracing::error!(error = %e, "[phone-code] SQLite put commit failed");
            format!("sqlite put commit failed: {e}")
        })?;
        Ok(Ok(()))
    }

    fn get(&self, phone: &str) -> Result<Option<PhoneCode>, String> {
        let guard = self.conn.lock().map_err(|e| {
            tracing::error!(error = %e, "[phone-code] SQLite mutex poisoned on get");
            format!("sqlite mutex poisoned: {e}")
        })?;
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
            .optional()
            .map_err(|e| {
                tracing::error!(error = %e, "[phone-code] SQLite get failed");
                format!("sqlite get failed: {e}")
            })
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

    fn take_attempt(
        &self,
        phone: &str,
        code: &str,
        max: u32,
        now_unix_secs: u64,
    ) -> Result<bool, String> {
        self.conn
            .lock()
            .map_err(|e| format!("sqlite mutex poisoned: {e}"))?
            .execute(
                "UPDATE _pylon_phone_codes SET attempts = attempts + 1
                 WHERE phone = ?1 AND code = ?2 AND attempts < ?3 AND expires_at > ?4",
                rusqlite::params![phone, code, max, now_unix_secs as i64],
            )
            .map(|n| n > 0)
            .map_err(|e| format!("sqlite take_attempt failed: {e}"))
    }

    fn prune_expired(&self, now_unix_secs: u64) {
        if let Ok(guard) = self.conn.lock() {
            if let Err(e) = guard.execute(
                "DELETE FROM _pylon_phone_codes WHERE expires_at <= ?1",
                rusqlite::params![now_unix_secs as i64],
            ) {
                tracing::error!(error = %e, "[phone-code] SQLite prune_expired failed");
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
        _sweeper: SweeperStop,
    }

    impl PostgresPhoneCodeBackend {
        pub fn with_pool(conn: std::sync::Arc<PgPool>) -> Result<Self, String> {
            conn.create_schema(
                    "CREATE TABLE IF NOT EXISTS _pylon_phone_codes (
                        phone TEXT PRIMARY KEY,
                        code TEXT NOT NULL,
                        issued_at BIGINT NOT NULL,
                        expires_at BIGINT NOT NULL,
                        attempts BIGINT NOT NULL DEFAULT 0
                    );
                    CREATE INDEX IF NOT EXISTS _pylon_phone_codes_exp_idx ON _pylon_phone_codes(expires_at);",
                )?;
            let sweeper = SweeperStop::new();
            let pool_weak = Arc::downgrade(&conn);
            spawn_sweeper(sweeper.clone_signal(), move |now| {
                let Some(pool) = pool_weak.upgrade() else {
                    return;
                };
                if let Err(e) = pool.with_client(|c| {
                    c.execute(
                        "DELETE FROM _pylon_phone_codes WHERE expires_at <= $1",
                        &[&(now as i64)],
                    )
                }) {
                    tracing::warn!("[phone-code] PG background prune failed: {e}");
                }
            });
            Ok(Self {
                conn,
                _sweeper: sweeper,
            })
        }
    }

    impl PhoneCodeBackend for PostgresPhoneCodeBackend {
        fn put(
            &self,
            phone: &str,
            code: &PhoneCode,
            throttle_secs: u64,
            now_unix_secs: u64,
        ) -> Result<Result<(), u64>, String> {
            let outcome = self
                .conn
                .with_client(|c| {
                    let mut tx = c.transaction()?;
                    tx.execute(
                        "DELETE FROM _pylon_phone_codes WHERE expires_at <= $1",
                        &[&(now_unix_secs as i64)],
                    )?;
                    let affected = if throttle_secs > 0 {
                        let cutoff = now_unix_secs.saturating_sub(throttle_secs) as i64;
                        tx.execute(
                            "INSERT INTO _pylon_phone_codes (phone, code, issued_at, expires_at, attempts)
                             VALUES ($1, $2, $3, $4, $5)
                             ON CONFLICT (phone) DO UPDATE SET
                               code = EXCLUDED.code,
                               issued_at = EXCLUDED.issued_at,
                               expires_at = EXCLUDED.expires_at,
                               attempts = EXCLUDED.attempts
                             WHERE _pylon_phone_codes.issued_at <= $6",
                            &[
                                &phone,
                                &code.code,
                                &(code.issued_at as i64),
                                &(code.expires_at as i64),
                                &(code.attempts as i64),
                                &cutoff,
                            ],
                        )?
                    } else {
                        tx.execute(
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
                        )?
                    };
                    if affected == 0 && throttle_secs > 0 {
                        let issued_at: Option<i64> = tx
                            .query_opt(
                                "SELECT issued_at FROM _pylon_phone_codes WHERE phone = $1",
                                &[&phone],
                            )?
                            .map(|r| r.get(0));
                        tx.commit()?;
                        let retry_after = issued_at
                            .map(|ts| {
                                throttle_secs
                                    .saturating_sub(now_unix_secs.saturating_sub(ts as u64))
                            })
                            .unwrap_or(throttle_secs)
                            .max(1);
                        return Ok(Err(retry_after));
                    }
                    tx.commit()?;
                    Ok(Ok(()))
                })
                .map_err(|e| {
                    tracing::error!(error = %e, "[phone-code] PG put failed");
                    format!("pg put failed: {e}")
                })?;
            Ok(outcome)
        }

        fn get(&self, phone: &str) -> Result<Option<PhoneCode>, String> {
            let row = self
                .conn
                .with_client(|c| {
                    c.query_opt(
                        "SELECT phone, code, issued_at, expires_at, attempts
                         FROM _pylon_phone_codes WHERE phone = $1",
                        &[&phone],
                    )
                })
                .map_err(|e| {
                    tracing::error!(error = %e, "[phone-code] PG get failed");
                    format!("pg get failed: {e}")
                })?;
            Ok(row.map(|row| PhoneCode {
                phone: row.get(0),
                code: row.get(1),
                issued_at: row.get::<_, i64>(2) as u64,
                expires_at: row.get::<_, i64>(3) as u64,
                attempts: row.get::<_, i64>(4) as u32,
            }))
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

        fn take_attempt(
            &self,
            phone: &str,
            code: &str,
            max: u32,
            now_unix_secs: u64,
        ) -> Result<bool, String> {
            self.conn
                .with_client(|c| {
                    c.execute(
                        "UPDATE _pylon_phone_codes SET attempts = attempts + 1
                         WHERE phone = $1 AND code = $2 AND attempts < $3 AND expires_at > $4",
                        &[&phone, &code, &i64::from(max), &(now_unix_secs as i64)],
                    )
                })
                .map(|n| n > 0)
                .map_err(|e| format!("pg take_attempt failed: {e}"))
        }

        fn prune_expired(&self, now_unix_secs: u64) {
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    "DELETE FROM _pylon_phone_codes WHERE expires_at <= $1",
                    &[&(now_unix_secs as i64)],
                )
            }) {
                tracing::warn!("[phone-code] PG prune_expired failed: {e}");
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
        assert_eq!(b.put(&pc.phone, &pc, 30, 1_700_000_000).unwrap(), Ok(()));
        assert_eq!(b.get("+15551234567").unwrap(), Some(pc.clone()));

        // Within the 30s throttle window, a concurrent write is atomically rejected
        // and leaves the original code intact.
        let racing = PhoneCode {
            phone: "+15551234567".into(),
            code: "777777".into(),
            issued_at: 1_700_000_010,
            expires_at: 1_700_000_610,
            attempts: 0,
        };
        assert_eq!(
            b.put(&racing.phone, &racing, 30, 1_700_000_010).unwrap(),
            Err(20)
        );
        assert_eq!(b.get("+15551234567").unwrap(), Some(pc.clone()));

        let now = 1_700_000_020;
        assert_eq!(b.take_attempt(&pc.phone, "000000", 2, now), Ok(false));
        assert_eq!(
            b.take_attempt(&pc.phone, &pc.code, 2, pc.expires_at),
            Ok(false)
        );
        assert_eq!(b.take_attempt(&pc.phone, &pc.code, 2, now), Ok(true));
        assert_eq!(b.take_attempt(&pc.phone, &pc.code, 2, now), Ok(true));
        assert_eq!(b.take_attempt(&pc.phone, &pc.code, 2, now), Ok(false));
        let updated = b.get("+15551234567").unwrap().unwrap();
        assert_eq!(updated.attempts, 2);
        assert_eq!(updated.issued_at, 1_700_000_000);

        // Once the throttle window elapses, ON CONFLICT(phone) DO UPDATE succeeds.
        let newer = PhoneCode {
            phone: "+15551234567".into(),
            code: "999111".into(),
            issued_at: 1_700_000_100,
            expires_at: 1_700_000_700,
            attempts: 0,
        };
        assert_eq!(
            b.put(&newer.phone, &newer, 30, 1_700_000_100).unwrap(),
            Ok(())
        );
        assert_eq!(b.get("+15551234567").unwrap(), Some(newer));

        b.remove("+15551234567");
        assert!(b.get("+15551234567").unwrap().is_none());
    }

    #[test]
    fn sqlite_prune_expired_removes_only_expired_codes() {
        let b = SqlitePhoneCodeBackend::in_memory().unwrap();
        let expired = PhoneCode {
            phone: "+15550000001".into(),
            code: "111111".into(),
            issued_at: 1_000,
            expires_at: 1_600,
            attempts: 0,
        };
        let live = PhoneCode {
            phone: "+15550000002".into(),
            code: "222222".into(),
            issued_at: 1_590,
            expires_at: 2_190,
            attempts: 0,
        };
        b.put(&expired.phone, &expired, 0, 1_000).unwrap().unwrap();
        b.put(&live.phone, &live, 0, 1_590).unwrap().unwrap();

        b.prune_expired(1_600);
        assert!(b.get("+15550000001").unwrap().is_none());
        assert_eq!(b.get("+15550000002").unwrap(), Some(live));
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
        b.put(&pc.phone, &pc, 0, 1_000).unwrap().unwrap();

        // Wrong code must not consume the row.
        assert!(!b.consume("+15551234567", "000000", 1_100).unwrap());
        assert!(b.get("+15551234567").unwrap().is_some());

        // Expired timestamp must not consume the row.
        assert!(!b.consume("+15551234567", "482910", 1_600).unwrap());
        assert!(b.get("+15551234567").unwrap().is_some());

        // Matching live code consumes exactly once; replay returns false.
        assert!(b.consume("+15551234567", "482910", 1_599).unwrap());
        assert!(!b.consume("+15551234567", "482910", 1_599).unwrap());
        assert!(b.get("+15551234567").unwrap().is_none());
    }

    #[test]
    fn sqlite_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.db");
        let path_str = path.to_str().unwrap();

        let open = || {
            let ledger =
                crate::code_failure_backend::SqliteCodeFailureLedger::open(path_str).unwrap();
            PhoneCodeStore::with_backend(Box::new(SqlitePhoneCodeBackend::open(path_str).unwrap()))
                .with_guard(pylon_auth::code_policy::CodeGuard::new(
                    pylon_auth::code_policy::CodePolicy::default(),
                    std::sync::Arc::new(ledger),
                ))
        };
        let code = {
            let store = open();
            let code = store.try_create("+15551234567").unwrap();
            let wrong = if code == "000000" { "111111" } else { "000000" };
            assert_eq!(
                store.try_verify("+15551234567", wrong),
                Err(PhoneCodeError::BadCode)
            );
            code
        };

        // Re-open from the same file: resend throttle, attempt count, and code all survive.
        let reopened = open();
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
