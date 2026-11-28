//! Persistent stores for WebAuthn passkeys and challenges (SQLite + Postgres).
//!
//! Credentials live in `_pylon_passkeys` (long-lived per-user credentials plus
//! monotonic `sign_count` for cloned-authenticator detection) and short-lived
//! 5-minute registration/assertion challenges live in
//! `_pylon_passkey_challenges` so multi-replica deploys and restarts never
//! drop registered passkeys or fail in-flight ceremonies.

use std::sync::{Arc, Mutex};

use pylon_auth::webauthn::{ChallengeKind, Passkey, PasskeyBackend, PasskeyChallenge};
use rusqlite::Connection;

const PASSKEYS_TABLE: &str = "_pylon_passkeys";
const CHALLENGES_TABLE: &str = "_pylon_passkey_challenges";

fn kind_to_str(kind: ChallengeKind) -> &'static str {
    match kind {
        ChallengeKind::Registration => "registration",
        ChallengeKind::Assertion => "assertion",
    }
}

fn str_to_kind(s: &str) -> Option<ChallengeKind> {
    match s {
        "registration" => Some(ChallengeKind::Registration),
        "assertion" => Some(ChallengeKind::Assertion),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// SQLite backend
// ---------------------------------------------------------------------------

pub struct SqlitePasskeyBackend {
    conn: Arc<Mutex<Connection>>,
}

impl SqlitePasskeyBackend {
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
            "CREATE TABLE IF NOT EXISTS {PASSKEYS_TABLE} (
                id TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                public_key BLOB NOT NULL,
                sign_count INTEGER NOT NULL,
                name TEXT NOT NULL DEFAULT '',
                created_at INTEGER NOT NULL,
                last_used_at INTEGER
            );
            CREATE INDEX IF NOT EXISTS {PASSKEYS_TABLE}_user_idx ON {PASSKEYS_TABLE}(user_id);
            CREATE TABLE IF NOT EXISTS {CHALLENGES_TABLE} (
                challenge TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                expires_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS {CHALLENGES_TABLE}_exp_idx ON {CHALLENGES_TABLE}(expires_at);"
        ))
        .map_err(|e| format!("init schema: {e}"))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}

fn sqlite_row_to_passkey(row: &rusqlite::Row<'_>) -> rusqlite::Result<Passkey> {
    Ok(Passkey {
        id: row.get(0)?,
        user_id: row.get(1)?,
        public_key: row.get(2)?,
        sign_count: row.get::<_, i64>(3)? as u32,
        name: row.get(4)?,
        created_at: row.get::<_, i64>(5)? as u64,
        last_used_at: row.get::<_, Option<i64>>(6)?.map(|v| v as u64),
    })
}

impl PasskeyBackend for SqlitePasskeyBackend {
    fn put(&self, passkey: &Passkey) {
        let guard = match self.conn.lock() {
            Ok(g) => g,
            Err(e) => {
                tracing::error!(error = %e, "[passkey] SQLite mutex poisoned on put");
                return;
            }
        };
        if let Err(e) = guard.execute(
            &format!(
                "INSERT INTO {PASSKEYS_TABLE}
                   (id, user_id, public_key, sign_count, name, created_at, last_used_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET
                   user_id = excluded.user_id,
                   public_key = excluded.public_key,
                   sign_count = excluded.sign_count,
                   name = excluded.name,
                   created_at = excluded.created_at,
                   last_used_at = excluded.last_used_at"
            ),
            rusqlite::params![
                passkey.id,
                passkey.user_id,
                passkey.public_key,
                passkey.sign_count as i64,
                passkey.name,
                passkey.created_at as i64,
                passkey.last_used_at.map(|v| v as i64),
            ],
        ) {
            tracing::error!(error = %e, "[passkey] SQLite put failed");
        }
    }

    fn get(&self, id: &str) -> Option<Passkey> {
        let guard = self.conn.lock().ok()?;
        guard
            .query_row(
                &format!(
                    "SELECT id, user_id, public_key, sign_count, name, created_at, last_used_at
                     FROM {PASSKEYS_TABLE} WHERE id = ?1"
                ),
                rusqlite::params![id],
                sqlite_row_to_passkey,
            )
            .ok()
    }

    fn list_for_user(&self, user_id: &str) -> Vec<Passkey> {
        let Ok(guard) = self.conn.lock() else {
            return Vec::new();
        };
        let mut stmt = match guard.prepare(&format!(
            "SELECT id, user_id, public_key, sign_count, name, created_at, last_used_at
             FROM {PASSKEYS_TABLE} WHERE user_id = ?1 ORDER BY created_at ASC"
        )) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let iter = match stmt.query_map(rusqlite::params![user_id], sqlite_row_to_passkey) {
            Ok(it) => it,
            Err(_) => return Vec::new(),
        };
        iter.filter_map(|r| r.ok()).collect()
    }

    fn delete(&self, id: &str) -> bool {
        let Ok(guard) = self.conn.lock() else {
            return false;
        };
        guard
            .execute(
                &format!("DELETE FROM {PASSKEYS_TABLE} WHERE id = ?1"),
                rusqlite::params![id],
            )
            .map(|n| n > 0)
            .unwrap_or(false)
    }

    fn delete_for_user(&self, user_id: &str) -> usize {
        let Ok(guard) = self.conn.lock() else {
            return 0;
        };
        guard
            .execute(
                &format!("DELETE FROM {PASSKEYS_TABLE} WHERE user_id = ?1"),
                rusqlite::params![user_id],
            )
            .unwrap_or(0)
    }

    fn update_counter(&self, id: &str, sign_count: u32, last_used: u64) {
        if let Ok(guard) = self.conn.lock() {
            if let Err(e) = guard.execute(
                &format!(
                    "UPDATE {PASSKEYS_TABLE} SET sign_count = ?2, last_used_at = ?3 WHERE id = ?1"
                ),
                rusqlite::params![id, sign_count as i64, last_used as i64],
            ) {
                tracing::error!(error = %e, "[passkey] SQLite update_counter failed");
            }
        }
    }

    fn put_challenge(&self, challenge: &PasskeyChallenge) {
        let guard = match self.conn.lock() {
            Ok(g) => g,
            Err(e) => {
                tracing::error!(error = %e, "[passkey] SQLite mutex poisoned on put_challenge");
                return;
            }
        };
        if let Err(e) = guard.execute(
            &format!(
                "INSERT INTO {CHALLENGES_TABLE} (challenge, user_id, kind, expires_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(challenge) DO UPDATE SET
                   user_id = excluded.user_id,
                   kind = excluded.kind,
                   expires_at = excluded.expires_at"
            ),
            rusqlite::params![
                challenge.challenge,
                challenge.user_id,
                kind_to_str(challenge.kind),
                challenge.expires_at as i64,
            ],
        ) {
            tracing::error!(error = %e, "[passkey] SQLite put_challenge failed");
        }
    }

    fn take_challenge(
        &self,
        challenge: &str,
        kind: ChallengeKind,
        now_unix_secs: u64,
    ) -> Option<PasskeyChallenge> {
        let mut guard = self.conn.lock().ok()?;
        let tx = guard
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .ok()?;
        let row: Option<(String, String, String, i64)> = tx
            .query_row(
                &format!(
                    "DELETE FROM {CHALLENGES_TABLE} WHERE challenge = ?1
                     RETURNING challenge, user_id, kind, expires_at"
                ),
                rusqlite::params![challenge],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .ok();
        // Sweep expired challenges so abandoned ceremonies don't accumulate.
        let _ = tx.execute(
            &format!("DELETE FROM {CHALLENGES_TABLE} WHERE expires_at <= ?1"),
            rusqlite::params![now_unix_secs as i64],
        );
        let _ = tx.commit();
        let (challenge, user_id, kind_str, expires_at) = row?;
        let stored_kind = str_to_kind(&kind_str)?;
        if (expires_at as u64) <= now_unix_secs || stored_kind != kind {
            return None;
        }
        Some(PasskeyChallenge {
            challenge,
            user_id,
            kind: stored_kind,
            expires_at: expires_at as u64,
        })
    }
}

// ---------------------------------------------------------------------------
// Postgres backend
// ---------------------------------------------------------------------------

pub use pg::PostgresPasskeyBackend;

mod pg {
    use super::*;
    use pylon_storage::pg_datastore::PgPool;

    pub struct PostgresPasskeyBackend {
        conn: std::sync::Arc<PgPool>,
    }

    impl PostgresPasskeyBackend {
        pub fn with_pool(conn: std::sync::Arc<PgPool>) -> Result<Self, String> {
            conn.with_client(|c| {
                c.batch_execute(&format!(
                    "CREATE TABLE IF NOT EXISTS {PASSKEYS_TABLE} (
                        id TEXT PRIMARY KEY,
                        user_id TEXT NOT NULL,
                        public_key BYTEA NOT NULL,
                        sign_count BIGINT NOT NULL,
                        name TEXT NOT NULL DEFAULT '',
                        created_at BIGINT NOT NULL,
                        last_used_at BIGINT
                    );
                    CREATE INDEX IF NOT EXISTS {PASSKEYS_TABLE}_user_idx ON {PASSKEYS_TABLE}(user_id);
                    CREATE TABLE IF NOT EXISTS {CHALLENGES_TABLE} (
                        challenge TEXT PRIMARY KEY,
                        user_id TEXT NOT NULL,
                        kind TEXT NOT NULL,
                        expires_at BIGINT NOT NULL
                    );
                    CREATE INDEX IF NOT EXISTS {CHALLENGES_TABLE}_exp_idx ON {CHALLENGES_TABLE}(expires_at);"
                ))
            })
            .map_err(|e| format!("PG init schema: {e}"))?;
            Ok(Self { conn })
        }
    }

    fn pg_row_to_passkey(row: &postgres::Row) -> Passkey {
        Passkey {
            id: row.get(0),
            user_id: row.get(1),
            public_key: row.get(2),
            sign_count: row.get::<_, i64>(3) as u32,
            name: row.get(4),
            created_at: row.get::<_, i64>(5) as u64,
            last_used_at: row.get::<_, Option<i64>>(6).map(|v| v as u64),
        }
    }

    impl PasskeyBackend for PostgresPasskeyBackend {
        fn put(&self, passkey: &Passkey) {
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    &format!(
                        "INSERT INTO {PASSKEYS_TABLE}
                           (id, user_id, public_key, sign_count, name, created_at, last_used_at)
                         VALUES ($1, $2, $3, $4, $5, $6, $7)
                         ON CONFLICT (id) DO UPDATE SET
                           user_id = EXCLUDED.user_id,
                           public_key = EXCLUDED.public_key,
                           sign_count = EXCLUDED.sign_count,
                           name = EXCLUDED.name,
                           created_at = EXCLUDED.created_at,
                           last_used_at = EXCLUDED.last_used_at"
                    ),
                    &[
                        &passkey.id,
                        &passkey.user_id,
                        &passkey.public_key,
                        &(passkey.sign_count as i64),
                        &passkey.name,
                        &(passkey.created_at as i64),
                        &passkey.last_used_at.map(|v| v as i64),
                    ],
                )
            }) {
                tracing::error!(error = %e, "[passkey] PG put failed");
            }
        }

        fn get(&self, id: &str) -> Option<Passkey> {
            match self.conn.with_client(|c| {
                c.query_opt(
                    &format!(
                        "SELECT id, user_id, public_key, sign_count, name, created_at, last_used_at
                         FROM {PASSKEYS_TABLE} WHERE id = $1"
                    ),
                    &[&id],
                )
            }) {
                Ok(row) => row.map(|r| pg_row_to_passkey(&r)),
                Err(e) => {
                    tracing::warn!("[passkey] PG get failed: {e}");
                    None
                }
            }
        }

        fn list_for_user(&self, user_id: &str) -> Vec<Passkey> {
            match self.conn.with_client(|c| {
                c.query(
                    &format!(
                        "SELECT id, user_id, public_key, sign_count, name, created_at, last_used_at
                         FROM {PASSKEYS_TABLE} WHERE user_id = $1 ORDER BY created_at ASC"
                    ),
                    &[&user_id],
                )
            }) {
                Ok(rows) => rows.iter().map(pg_row_to_passkey).collect(),
                Err(e) => {
                    tracing::warn!("[passkey] PG list_for_user failed: {e}");
                    Vec::new()
                }
            }
        }

        fn delete(&self, id: &str) -> bool {
            match self.conn.with_client(|c| {
                c.execute(
                    &format!("DELETE FROM {PASSKEYS_TABLE} WHERE id = $1"),
                    &[&id],
                )
            }) {
                Ok(n) => n > 0,
                Err(e) => {
                    tracing::warn!("[passkey] PG delete failed: {e}");
                    false
                }
            }
        }

        fn delete_for_user(&self, user_id: &str) -> usize {
            match self.conn.with_client(|c| {
                c.execute(
                    &format!("DELETE FROM {PASSKEYS_TABLE} WHERE user_id = $1"),
                    &[&user_id],
                )
            }) {
                Ok(n) => n as usize,
                Err(e) => {
                    tracing::warn!("[passkey] PG delete_for_user failed: {e}");
                    0
                }
            }
        }

        fn update_counter(&self, id: &str, sign_count: u32, last_used: u64) {
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    &format!(
                        "UPDATE {PASSKEYS_TABLE} SET sign_count = $2, last_used_at = $3 WHERE id = $1"
                    ),
                    &[&id, &(sign_count as i64), &(last_used as i64)],
                )
            }) {
                tracing::error!(error = %e, "[passkey] PG update_counter failed");
            }
        }

        fn put_challenge(&self, challenge: &PasskeyChallenge) {
            let kind = kind_to_str(challenge.kind);
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    &format!(
                        "INSERT INTO {CHALLENGES_TABLE} (challenge, user_id, kind, expires_at)
                         VALUES ($1, $2, $3, $4)
                         ON CONFLICT (challenge) DO UPDATE SET
                           user_id = EXCLUDED.user_id,
                           kind = EXCLUDED.kind,
                           expires_at = EXCLUDED.expires_at"
                    ),
                    &[
                        &challenge.challenge,
                        &challenge.user_id,
                        &kind,
                        &(challenge.expires_at as i64),
                    ],
                )
            }) {
                tracing::error!(error = %e, "[passkey] PG put_challenge failed");
            }
        }

        fn take_challenge(
            &self,
            challenge: &str,
            kind: ChallengeKind,
            now_unix_secs: u64,
        ) -> Option<PasskeyChallenge> {
            // DELETE … RETURNING guarantees single-use across concurrent replicas.
            let row = self
                .conn
                .with_client(|c| {
                    c.query_opt(
                        &format!(
                            "DELETE FROM {CHALLENGES_TABLE} WHERE challenge = $1
                             RETURNING challenge, user_id, kind, expires_at"
                        ),
                        &[&challenge],
                    )
                })
                .ok()
                .flatten();
            let _ = self.conn.with_client(|c| {
                c.execute(
                    &format!("DELETE FROM {CHALLENGES_TABLE} WHERE expires_at <= $1"),
                    &[&(now_unix_secs as i64)],
                )
            });
            let row = row?;
            let kind_str: String = row.get(2);
            let stored_kind = str_to_kind(&kind_str)?;
            let expires_at: i64 = row.get(3);
            if (expires_at as u64) <= now_unix_secs || stored_kind != kind {
                return None;
            }
            Some(PasskeyChallenge {
                challenge: row.get(0),
                user_id: row.get(1),
                kind: stored_kind,
                expires_at: expires_at as u64,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_auth::webauthn::PasskeyStore;

    fn sample_passkey(id: &str, user_id: &str) -> Passkey {
        Passkey {
            id: id.into(),
            user_id: user_id.into(),
            public_key: vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x00, 0xff],
            sign_count: 7,
            name: "MacBook Touch ID".into(),
            created_at: 1_700_000_000,
            last_used_at: None,
        }
    }

    #[test]
    fn sqlite_passkey_crud_and_counter() {
        let b = SqlitePasskeyBackend::in_memory().unwrap();
        let p1 = sample_passkey("cred-1", "u-1");
        let p2 = sample_passkey("cred-2", "u-1");
        let p3 = sample_passkey("cred-3", "u-2");
        b.put(&p1);
        b.put(&p2);
        b.put(&p3);

        assert_eq!(b.get("cred-1"), Some(p1.clone()));
        assert_eq!(b.list_for_user("u-1").len(), 2);

        b.update_counter("cred-1", 42, 1_700_000_500);
        let updated = b.get("cred-1").unwrap();
        assert_eq!(updated.sign_count, 42);
        assert_eq!(updated.last_used_at, Some(1_700_000_500));

        assert!(b.delete("cred-2"));
        assert!(!b.delete("cred-2"));
        assert_eq!(b.list_for_user("u-1").len(), 1);

        assert_eq!(b.delete_for_user("u-1"), 1);
        assert!(b.list_for_user("u-1").is_empty());
        assert_eq!(b.list_for_user("u-2").len(), 1);
    }

    #[test]
    fn sqlite_challenge_single_use_kind_and_expiry() {
        let b = SqlitePasskeyBackend::in_memory().unwrap();
        let c1 = PasskeyChallenge {
            challenge: "chal-1".into(),
            user_id: "u-1".into(),
            kind: ChallengeKind::Registration,
            expires_at: 2_000,
        };
        b.put_challenge(&c1);
        assert_eq!(
            b.take_challenge("chal-1", ChallengeKind::Registration, 1_500),
            Some(c1.clone())
        );
        // Single-use.
        assert_eq!(
            b.take_challenge("chal-1", ChallengeKind::Registration, 1_500),
            None
        );

        // Kind mismatch consumes and rejects.
        let c2 = PasskeyChallenge {
            challenge: "chal-2".into(),
            user_id: "u-1".into(),
            kind: ChallengeKind::Registration,
            expires_at: 2_000,
        };
        b.put_challenge(&c2);
        assert_eq!(
            b.take_challenge("chal-2", ChallengeKind::Assertion, 1_500),
            None
        );
        assert_eq!(
            b.take_challenge("chal-2", ChallengeKind::Registration, 1_500),
            None
        );

        // Expired challenge is rejected and swept.
        let c3 = PasskeyChallenge {
            challenge: "chal-expired".into(),
            user_id: "u-1".into(),
            kind: ChallengeKind::Assertion,
            expires_at: 1_000,
        };
        b.put_challenge(&c3);
        assert_eq!(
            b.take_challenge("chal-expired", ChallengeKind::Assertion, 1_000),
            None
        );
    }

    #[test]
    fn sqlite_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.db");
        let path_str = path.to_str().unwrap();

        let challenge = {
            let store =
                PasskeyStore::with_backend(Box::new(SqlitePasskeyBackend::open(path_str).unwrap()));
            let p = sample_passkey("cred-persist", "u-persist");
            store.store_passkey(p);
            store.record_use("cred-persist", 9);
            store.mint_challenge("u-persist".into(), ChallengeKind::Assertion)
        };

        // Re-open from the same file as a fresh server process would.
        let reopened =
            PasskeyStore::with_backend(Box::new(SqlitePasskeyBackend::open(path_str).unwrap()));
        let loaded = reopened
            .get_passkey("cred-persist")
            .expect("passkey persisted across restart");
        assert_eq!(loaded.user_id, "u-persist");
        assert_eq!(
            loaded.public_key,
            vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x00, 0xff]
        );
        assert_eq!(loaded.sign_count, 9);
        assert!(loaded.last_used_at.is_some());

        let taken = reopened
            .take_challenge(&challenge, ChallengeKind::Assertion)
            .expect("challenge persisted across restart");
        assert_eq!(taken.user_id, "u-persist");
        assert!(reopened
            .take_challenge(&challenge, ChallengeKind::Assertion)
            .is_none());
    }
}
