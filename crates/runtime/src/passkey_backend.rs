//! Persistent stores for WebAuthn passkeys and challenges (SQLite + Postgres).
//!
//! Credentials live in `_pylon_passkeys` (long-lived per-user credentials plus
//! monotonic `sign_count` for cloned-authenticator detection) and short-lived
//! 5-minute registration/assertion challenges live in
//! `_pylon_passkey_challenges` so multi-replica deploys and restarts never
//! drop registered passkeys or fail in-flight ceremonies.

use std::sync::{Arc, Mutex};

use pylon_auth::webauthn::{
    ChallengeKind, Passkey, PasskeyBackend, PasskeyChallenge, CREDENTIAL_TAKEN,
    MAX_PASSKEYS_PER_USER, MAX_PENDING_CHALLENGES, MAX_PENDING_REGISTRATIONS_PER_USER,
    TOO_MANY_PASSKEYS,
};
use rusqlite::{Connection, OptionalExtension};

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

/// Why the insert of `passkey` stored nothing.
fn refusal(backend: &dyn PasskeyBackend, passkey: &Passkey) -> String {
    match backend.get(&passkey.id) {
        Ok(Some(stored)) if stored.user_id != passkey.user_id => CREDENTIAL_TAKEN.into(),
        Ok(_) => TOO_MANY_PASSKEYS.into(),
        Err(e) => e,
    }
}

// ---------------------------------------------------------------------------
// SQLite backend
// ---------------------------------------------------------------------------

pub struct SqlitePasskeyBackend {
    conn: Arc<Mutex<Connection>>,
    max_pending_challenges: usize,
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

    #[cfg(test)]
    fn with_max_pending_challenges(mut self, max: usize) -> Self {
        self.max_pending_challenges = max.max(1);
        self
    }

    fn from_connection(conn: Connection) -> Result<Self, String> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS _pylon_passkeys (
                id TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                public_key BLOB NOT NULL,
                sign_count INTEGER NOT NULL,
                name TEXT NOT NULL DEFAULT '',
                created_at INTEGER NOT NULL,
                last_used_at INTEGER
            );
            CREATE INDEX IF NOT EXISTS _pylon_passkeys_user_idx ON _pylon_passkeys(user_id);
            CREATE TABLE IF NOT EXISTS _pylon_passkey_challenges (
                challenge TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                expires_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS _pylon_passkey_challenges_exp_idx ON _pylon_passkey_challenges(expires_at);",
        )
        .map_err(|e| format!("init schema: {e}"))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            max_pending_challenges: MAX_PENDING_CHALLENGES,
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
    fn put(&self, passkey: &Passkey) -> Result<(), String> {
        let guard = self.conn.lock().map_err(|e| {
            tracing::error!(error = %e, "[passkey] SQLite mutex poisoned on put");
            format!("sqlite mutex poisoned: {e}")
        })?;
        let stored = guard
            .execute(
                "INSERT INTO _pylon_passkeys
                   (id, user_id, public_key, sign_count, name, created_at, last_used_at)
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7
                 WHERE (SELECT COUNT(*) FROM _pylon_passkeys
                        WHERE user_id = ?2 AND id <> ?1) < ?8
                 ON CONFLICT(id) DO UPDATE SET
                   public_key = excluded.public_key,
                   sign_count = excluded.sign_count,
                   name = excluded.name,
                   created_at = excluded.created_at,
                   last_used_at = excluded.last_used_at
                 WHERE _pylon_passkeys.user_id = excluded.user_id",
                rusqlite::params![
                    passkey.id,
                    passkey.user_id,
                    passkey.public_key,
                    passkey.sign_count as i64,
                    passkey.name,
                    passkey.created_at as i64,
                    passkey.last_used_at.map(|v| v as i64),
                    MAX_PASSKEYS_PER_USER as i64,
                ],
            )
            .map_err(|e| {
                tracing::error!(error = %e, "[passkey] SQLite put failed");
                format!("sqlite put failed: {e}")
            })?;
        drop(guard);
        if stored == 0 {
            return Err(refusal(self, passkey));
        }
        Ok(())
    }

    fn get(&self, id: &str) -> Result<Option<Passkey>, String> {
        let guard = self.conn.lock().map_err(|e| {
            tracing::error!(error = %e, "[passkey] SQLite mutex poisoned on get");
            format!("sqlite mutex poisoned: {e}")
        })?;
        guard
            .query_row(
                "SELECT id, user_id, public_key, sign_count, name, created_at, last_used_at
                 FROM _pylon_passkeys WHERE id = ?1",
                rusqlite::params![id],
                sqlite_row_to_passkey,
            )
            .optional()
            .map_err(|e| {
                tracing::error!(error = %e, "[passkey] SQLite get failed");
                format!("sqlite get failed: {e}")
            })
    }

    fn list_for_user(&self, user_id: &str) -> Vec<Passkey> {
        let Ok(guard) = self.conn.lock() else {
            return Vec::new();
        };
        let mut stmt = match guard.prepare(
            "SELECT id, user_id, public_key, sign_count, name, created_at, last_used_at
             FROM _pylon_passkeys WHERE user_id = ?1 ORDER BY created_at ASC",
        ) {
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
                "DELETE FROM _pylon_passkeys WHERE id = ?1",
                rusqlite::params![id],
            )
            .map(|n| n > 0)
            .unwrap_or(false)
    }

    fn delete_for_user(&self, user_id: &str) -> Result<usize, String> {
        let guard = self.conn.lock().map_err(|e| {
            tracing::error!(error = %e, "[passkey] SQLite mutex poisoned on delete_for_user");
            format!("sqlite mutex poisoned: {e}")
        })?;
        guard
            .execute(
                "DELETE FROM _pylon_passkeys WHERE user_id = ?1",
                rusqlite::params![user_id],
            )
            .map_err(|e| {
                tracing::error!(error = %e, "[passkey] SQLite delete_for_user failed");
                format!("sqlite delete_for_user failed: {e}")
            })
    }

    fn update_counter(&self, id: &str, sign_count: u32, last_used: u64) -> Result<bool, String> {
        let guard = self.conn.lock().map_err(|e| {
            tracing::error!(error = %e, "[passkey] SQLite mutex poisoned on update_counter");
            format!("sqlite mutex poisoned: {e}")
        })?;
        // Conditional update prevents a concurrent lower-counter assertion from
        // overwriting a higher stored sign_count while keeping counter-zero
        // authenticators (Touch ID, Face ID) working.
        let affected = guard
            .execute(
                "UPDATE _pylon_passkeys
                 SET sign_count = ?2, last_used_at = ?3
                 WHERE id = ?1 AND (sign_count = 0 OR sign_count < ?2)",
                rusqlite::params![id, sign_count as i64, last_used as i64],
            )
            .map_err(|e| {
                tracing::error!(error = %e, "[passkey] SQLite update_counter failed");
                format!("sqlite update_counter failed: {e}")
            })?;
        Ok(affected > 0)
    }

    fn put_challenge(
        &self,
        challenge: &PasskeyChallenge,
        now_unix_secs: u64,
    ) -> Result<(), String> {
        let mut guard = self.conn.lock().map_err(|e| {
            tracing::error!(error = %e, "[passkey] SQLite mutex poisoned on put_challenge");
            format!("sqlite mutex poisoned: {e}")
        })?;
        let tx = guard
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| {
                tracing::error!(error = %e, "[passkey] SQLite begin tx failed on put_challenge");
                format!("sqlite tx begin failed: {e}")
            })?;
        // Always prune expired challenges on mint so abandoned ceremonies don't
        // accumulate even if no finish request arrives.
        tx.execute(
            "DELETE FROM _pylon_passkey_challenges WHERE expires_at <= ?1",
            rusqlite::params![now_unix_secs as i64],
        )
        .map_err(|e| {
            tracing::error!(error = %e, "[passkey] SQLite expired challenge sweep failed");
            format!("sqlite challenge sweep failed: {e}")
        })?;
        let kind = kind_to_str(challenge.kind);
        if challenge.kind == ChallengeKind::Registration {
            tx.execute(
                "DELETE FROM _pylon_passkey_challenges
                 WHERE challenge IN (
                   SELECT challenge FROM _pylon_passkey_challenges
                   WHERE kind = ?1 AND user_id = ?2
                   ORDER BY expires_at DESC, rowid DESC
                   LIMIT -1 OFFSET ?3
                 )",
                rusqlite::params![
                    kind,
                    challenge.user_id,
                    MAX_PENDING_REGISTRATIONS_PER_USER as i64 - 1
                ],
            )
            .map_err(|e| format!("sqlite challenge evict failed: {e}"))?;
        }
        tx.execute(
            "DELETE FROM _pylon_passkey_challenges
             WHERE challenge IN (
               SELECT challenge FROM _pylon_passkey_challenges
               WHERE kind = ?1
               ORDER BY expires_at DESC, rowid DESC
               LIMIT -1 OFFSET ?2
             )",
            rusqlite::params![kind, self.max_pending_challenges as i64 - 1],
        )
        .map_err(|e| format!("sqlite challenge evict failed: {e}"))?;
        tx.execute(
            "INSERT INTO _pylon_passkey_challenges (challenge, user_id, kind, expires_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(challenge) DO UPDATE SET
               user_id = excluded.user_id,
               kind = excluded.kind,
               expires_at = excluded.expires_at",
            rusqlite::params![
                challenge.challenge,
                challenge.user_id,
                kind,
                challenge.expires_at as i64,
            ],
        )
        .map_err(|e| {
            tracing::error!(error = %e, "[passkey] SQLite put_challenge failed");
            format!("sqlite put_challenge failed: {e}")
        })?;
        tx.commit().map_err(|e| {
            tracing::error!(error = %e, "[passkey] SQLite put_challenge commit failed");
            format!("sqlite put_challenge commit failed: {e}")
        })?;
        Ok(())
    }

    fn take_challenge(
        &self,
        challenge: &str,
        kind: ChallengeKind,
        now_unix_secs: u64,
    ) -> Result<Option<PasskeyChallenge>, String> {
        let mut guard = self.conn.lock().map_err(|e| {
            tracing::error!(error = %e, "[passkey] SQLite mutex poisoned on take_challenge");
            format!("sqlite mutex poisoned: {e}")
        })?;
        let tx = guard
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| {
                tracing::error!(error = %e, "[passkey] SQLite tx begin failed on take_challenge");
                format!("sqlite tx begin failed: {e}")
            })?;
        let row: Option<(String, String, String, i64)> = tx
            .query_row(
                "DELETE FROM _pylon_passkey_challenges WHERE challenge = ?1
                 RETURNING challenge, user_id, kind, expires_at",
                rusqlite::params![challenge],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(|e| {
                tracing::error!(error = %e, "[passkey] SQLite take_challenge delete failed");
                format!("sqlite take_challenge failed: {e}")
            })?;
        // Sweep expired challenges so abandoned ceremonies don't accumulate.
        let _ = tx.execute(
            "DELETE FROM _pylon_passkey_challenges WHERE expires_at <= ?1",
            rusqlite::params![now_unix_secs as i64],
        );
        // Only hand back the challenge after the delete commits so a rollback
        // cannot leave the row reusable.
        tx.commit().map_err(|e| {
            tracing::error!(error = %e, "[passkey] SQLite take_challenge commit failed");
            format!("sqlite take_challenge commit failed: {e}")
        })?;
        let Some((challenge, user_id, kind_str, expires_at)) = row else {
            return Ok(None);
        };
        let Some(stored_kind) = str_to_kind(&kind_str) else {
            return Ok(None);
        };
        if (expires_at as u64) <= now_unix_secs || stored_kind != kind {
            return Ok(None);
        }
        Ok(Some(PasskeyChallenge {
            challenge,
            user_id,
            kind: stored_kind,
            expires_at: expires_at as u64,
        }))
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
        max_pending_challenges: usize,
    }

    impl PostgresPasskeyBackend {
        pub fn with_pool(conn: std::sync::Arc<PgPool>) -> Result<Self, String> {
            conn.create_schema(
                    "CREATE TABLE IF NOT EXISTS _pylon_passkeys (
                        id TEXT PRIMARY KEY,
                        user_id TEXT NOT NULL,
                        public_key BYTEA NOT NULL,
                        sign_count BIGINT NOT NULL,
                        name TEXT NOT NULL DEFAULT '',
                        created_at BIGINT NOT NULL,
                        last_used_at BIGINT
                    );
                    CREATE INDEX IF NOT EXISTS _pylon_passkeys_user_idx ON _pylon_passkeys(user_id);
                    CREATE TABLE IF NOT EXISTS _pylon_passkey_challenges (
                        challenge TEXT PRIMARY KEY,
                        user_id TEXT NOT NULL,
                        kind TEXT NOT NULL,
                        expires_at BIGINT NOT NULL
                    );
                    CREATE INDEX IF NOT EXISTS _pylon_passkey_challenges_exp_idx ON _pylon_passkey_challenges(expires_at);",
                )?;
            Ok(Self {
                conn,
                max_pending_challenges: MAX_PENDING_CHALLENGES,
            })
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
        fn put(&self, passkey: &Passkey) -> Result<(), String> {
            let stored = self
                .conn
                .with_client(|c| {
                    let mut tx = c.transaction()?;
                    // One insert at a time for each user, so the count below
                    // includes the passkeys of parallel requests.
                    tx.execute(
                        "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
                        &[&format!("_pylon_passkeys:{}", passkey.user_id)],
                    )?;
                    let stored = tx.execute(
                        "INSERT INTO _pylon_passkeys
                           (id, user_id, public_key, sign_count, name, created_at, last_used_at)
                         SELECT $1, $2, $3, $4, $5, $6, $7
                         WHERE (SELECT COUNT(*) FROM _pylon_passkeys
                                WHERE user_id = $2 AND id <> $1) < $8
                         ON CONFLICT (id) DO UPDATE SET
                           public_key = EXCLUDED.public_key,
                           sign_count = EXCLUDED.sign_count,
                           name = EXCLUDED.name,
                           created_at = EXCLUDED.created_at,
                           last_used_at = EXCLUDED.last_used_at
                         WHERE _pylon_passkeys.user_id = EXCLUDED.user_id",
                        &[
                            &passkey.id,
                            &passkey.user_id,
                            &passkey.public_key,
                            &(passkey.sign_count as i64),
                            &passkey.name,
                            &(passkey.created_at as i64),
                            &passkey.last_used_at.map(|v| v as i64),
                            &(MAX_PASSKEYS_PER_USER as i64),
                        ],
                    )?;
                    tx.commit()?;
                    Ok(stored)
                })
                .map_err(|e| {
                    tracing::error!(error = %e, "[passkey] PG put failed");
                    format!("pg put failed: {e}")
                })?;
            if stored == 0 {
                return Err(refusal(self, passkey));
            }
            Ok(())
        }

        fn get(&self, id: &str) -> Result<Option<Passkey>, String> {
            self.conn
                .with_client(|c| {
                    c.query_opt(
                        "SELECT id, user_id, public_key, sign_count, name, created_at, last_used_at
                         FROM _pylon_passkeys WHERE id = $1",
                        &[&id],
                    )
                })
                .map(|row| row.map(|r| pg_row_to_passkey(&r)))
                .map_err(|e| {
                    tracing::error!(error = %e, "[passkey] PG get failed");
                    format!("pg get failed: {e}")
                })
        }

        fn list_for_user(&self, user_id: &str) -> Vec<Passkey> {
            match self.conn.with_client(|c| {
                c.query(
                    "SELECT id, user_id, public_key, sign_count, name, created_at, last_used_at
                     FROM _pylon_passkeys WHERE user_id = $1 ORDER BY created_at ASC",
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
            match self
                .conn
                .with_client(|c| c.execute("DELETE FROM _pylon_passkeys WHERE id = $1", &[&id]))
            {
                Ok(n) => n > 0,
                Err(e) => {
                    tracing::warn!("[passkey] PG delete failed: {e}");
                    false
                }
            }
        }

        fn delete_for_user(&self, user_id: &str) -> Result<usize, String> {
            self.conn
                .with_client(|c| {
                    c.execute(
                        "DELETE FROM _pylon_passkeys WHERE user_id = $1",
                        &[&user_id],
                    )
                })
                .map(|n| n as usize)
                .map_err(|e| {
                    tracing::error!(error = %e, "[passkey] PG delete_for_user failed");
                    format!("pg delete_for_user failed: {e}")
                })
        }

        fn update_counter(
            &self,
            id: &str,
            sign_count: u32,
            last_used: u64,
        ) -> Result<bool, String> {
            let affected = self
                .conn
                .with_client(|c| {
                    c.execute(
                        "UPDATE _pylon_passkeys
                         SET sign_count = $2, last_used_at = $3
                         WHERE id = $1 AND (sign_count = 0 OR sign_count < $2)",
                        &[&id, &(sign_count as i64), &(last_used as i64)],
                    )
                })
                .map_err(|e| {
                    tracing::error!(error = %e, "[passkey] PG update_counter failed");
                    format!("pg update_counter failed: {e}")
                })?;
            Ok(affected > 0)
        }

        fn put_challenge(
            &self,
            challenge: &PasskeyChallenge,
            now_unix_secs: u64,
        ) -> Result<(), String> {
            let kind = kind_to_str(challenge.kind);
            let keep = self.max_pending_challenges as i64 - 1;
            let keep_for_user = MAX_PENDING_REGISTRATIONS_PER_USER as i64 - 1;
            self.conn
                .with_client(|c| {
                    let mut tx = c.transaction()?;
                    // One insert at a time, so parallel ones stay in the limits.
                    tx.execute(
                        "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
                        &[&"_pylon_passkey_challenges"],
                    )?;
                    tx.execute(
                        "DELETE FROM _pylon_passkey_challenges WHERE expires_at <= $1",
                        &[&(now_unix_secs as i64)],
                    )?;
                    if challenge.kind == ChallengeKind::Registration {
                        tx.execute(
                            "DELETE FROM _pylon_passkey_challenges
                             WHERE challenge IN (
                               SELECT challenge FROM _pylon_passkey_challenges
                               WHERE kind = $1 AND user_id = $2
                               ORDER BY expires_at DESC
                               OFFSET $3
                             )",
                            &[&kind, &challenge.user_id, &keep_for_user],
                        )?;
                    }
                    tx.execute(
                        "DELETE FROM _pylon_passkey_challenges
                         WHERE challenge IN (
                           SELECT challenge FROM _pylon_passkey_challenges
                           WHERE kind = $1
                           ORDER BY expires_at DESC
                           OFFSET $2
                         )",
                        &[&kind, &keep],
                    )?;
                    tx.execute(
                        "INSERT INTO _pylon_passkey_challenges (challenge, user_id, kind, expires_at)
                         VALUES ($1, $2, $3, $4)
                         ON CONFLICT (challenge) DO UPDATE SET
                           user_id = EXCLUDED.user_id,
                           kind = EXCLUDED.kind,
                           expires_at = EXCLUDED.expires_at",
                        &[
                            &challenge.challenge,
                            &challenge.user_id,
                            &kind,
                            &(challenge.expires_at as i64),
                        ],
                    )?;
                    tx.commit()
                })
                .map_err(|e| {
                    tracing::error!(error = %e, "[passkey] PG put_challenge failed");
                    format!("pg put_challenge failed: {e}")
                })?;
            Ok(())
        }

        fn take_challenge(
            &self,
            challenge: &str,
            kind: ChallengeKind,
            now_unix_secs: u64,
        ) -> Result<Option<PasskeyChallenge>, String> {
            // DELETE … RETURNING guarantees single-use across concurrent replicas.
            let row = self
                .conn
                .with_client(|c| {
                    c.query_opt(
                        "DELETE FROM _pylon_passkey_challenges WHERE challenge = $1
                         RETURNING challenge, user_id, kind, expires_at",
                        &[&challenge],
                    )
                })
                .map_err(|e| {
                    tracing::error!(error = %e, "[passkey] PG take_challenge failed");
                    format!("pg take_challenge failed: {e}")
                })?;
            let _ = self.conn.with_client(|c| {
                c.execute(
                    "DELETE FROM _pylon_passkey_challenges WHERE expires_at <= $1",
                    &[&(now_unix_secs as i64)],
                )
            });
            let Some(row) = row else {
                return Ok(None);
            };
            let kind_str: String = row.get(2);
            let Some(stored_kind) = str_to_kind(&kind_str) else {
                return Ok(None);
            };
            let expires_at: i64 = row.get(3);
            if (expires_at as u64) <= now_unix_secs || stored_kind != kind {
                return Ok(None);
            }
            Ok(Some(PasskeyChallenge {
                challenge: row.get(0),
                user_id: row.get(1),
                kind: stored_kind,
                expires_at: expires_at as u64,
            }))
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
        b.put(&p1).unwrap();
        b.put(&p2).unwrap();
        b.put(&p3).unwrap();

        assert_eq!(b.get("cred-1").unwrap(), Some(p1.clone()));
        assert_eq!(b.list_for_user("u-1").len(), 2);

        assert!(b.update_counter("cred-1", 42, 1_700_000_500).unwrap());
        let updated = b.get("cred-1").unwrap().unwrap();
        assert_eq!(updated.sign_count, 42);
        assert_eq!(updated.last_used_at, Some(1_700_000_500));

        // Lower or equal counter must NOT overwrite a higher stored counter.
        assert!(!b.update_counter("cred-1", 42, 1_700_000_600).unwrap());
        assert!(!b.update_counter("cred-1", 10, 1_700_000_700).unwrap());
        let still = b.get("cred-1").unwrap().unwrap();
        assert_eq!(still.sign_count, 42);
        assert_eq!(still.last_used_at, Some(1_700_000_500));

        // Counter-zero authenticators stay updatable with 0.
        let mut zero = sample_passkey("cred-zero", "u-1");
        zero.sign_count = 0;
        b.put(&zero).unwrap();
        assert!(b.update_counter("cred-zero", 0, 1_700_000_800).unwrap());
        assert_eq!(
            b.get("cred-zero").unwrap().unwrap().last_used_at,
            Some(1_700_000_800)
        );
        assert!(b.delete("cred-zero"));

        assert!(b.delete("cred-2"));
        assert!(!b.delete("cred-2"));
        assert_eq!(b.list_for_user("u-1").len(), 1);

        assert_eq!(b.delete_for_user("u-1").unwrap(), 1);
        assert!(b.list_for_user("u-1").is_empty());
        assert_eq!(b.list_for_user("u-2").len(), 1);
    }

    #[test]
    fn a_credential_id_stays_with_the_user_who_registered_it() {
        let passkey = |user: &str, name: &str| Passkey {
            id: "cred-taken".into(),
            user_id: user.into(),
            public_key: vec![1, 2, 3],
            sign_count: 0,
            name: name.into(),
            created_at: 1,
            last_used_at: None,
        };
        let check = |b: &dyn PasskeyBackend| {
            b.put(&passkey("alice", "laptop")).unwrap();
            let refused = b.put(&passkey("mallory", "stolen")).unwrap_err();
            assert_eq!(refused, pylon_auth::webauthn::CREDENTIAL_TAKEN);
            assert_eq!(b.get("cred-taken").unwrap().unwrap().user_id, "alice");
            b.put(&passkey("alice", "phone")).unwrap();
            assert_eq!(b.get("cred-taken").unwrap().unwrap().name, "phone");
            b.delete("cred-taken");
        };
        on_every_backend(check);
    }

    fn on_every_backend(check: impl Fn(&dyn PasskeyBackend)) {
        check(&SqlitePasskeyBackend::in_memory().unwrap());
        check(&pylon_auth::webauthn::InMemoryPasskeyBackend::default());
        if let Ok(url) = std::env::var("PYLON_TEST_PG_URL") {
            let pool = pylon_storage::pg_datastore::PgPool::connect(
                &url,
                4,
                std::time::Duration::from_secs(5),
            )
            .unwrap();
            check(&PostgresPasskeyBackend::with_pool(pool).unwrap());
        }
    }

    #[test]
    fn a_user_has_at_most_the_allowed_passkeys() {
        on_every_backend(|b| {
            let user = format!("many-{}", std::process::id());
            let key = |n: usize| sample_passkey(&format!("{user}-{n}"), &user);
            for n in 0..MAX_PASSKEYS_PER_USER - 1 {
                b.put(&key(n)).unwrap();
            }
            // Of parallel registrations, one gets the last place.
            let stored: usize = std::thread::scope(|scope| {
                let tries: Vec<_> = (0..4)
                    .map(|n| scope.spawn(move || b.put(&key(1000 + n))))
                    .collect();
                let results = tries.into_iter().map(|t| t.join().unwrap());
                results
                    .inspect(|r| assert!(r.is_ok() || *r == Err(TOO_MANY_PASSKEYS.into())))
                    .filter(Result::is_ok)
                    .count()
            });
            assert_eq!(stored, 1);
            // A passkey that is there can still be replaced.
            b.put(&key(0)).unwrap();
            assert_eq!(b.list_for_user(&user).len(), MAX_PASSKEYS_PER_USER);
            b.delete_for_user(&user).unwrap();
        });
    }

    #[test]
    fn registrations_do_not_end_pending_sign_ins() {
        on_every_backend(|b| {
            let now = 1_000;
            let challenge = |user: &str, kind, n: u64| PasskeyChallenge {
                challenge: format!("{user}-{n}"),
                user_id: user.into(),
                kind,
                expires_at: now + 10 + n,
            };
            b.put_challenge(&challenge("signs-in", ChallengeKind::Assertion, 0), now)
                .unwrap();
            b.put_challenge(&challenge("other", ChallengeKind::Registration, 0), now)
                .unwrap();
            let count = MAX_PENDING_REGISTRATIONS_PER_USER as u64 + 3;
            for n in 0..count {
                b.put_challenge(&challenge("adds", ChallengeKind::Registration, n), now)
                    .unwrap();
            }
            let live = |id: &str, kind| b.take_challenge(id, kind, now).unwrap().is_some();
            assert!(live("signs-in-0", ChallengeKind::Assertion));
            assert!(live("other-0", ChallengeKind::Registration));
            for n in 0..count {
                let open = live(&format!("adds-{n}"), ChallengeKind::Registration);
                assert_eq!(open, n >= 3, "{n}");
            }
        });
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
        b.put_challenge(&c1, 1_500).unwrap();
        assert_eq!(
            b.take_challenge("chal-1", ChallengeKind::Registration, 1_500)
                .unwrap(),
            Some(c1.clone())
        );
        // Single-use.
        assert_eq!(
            b.take_challenge("chal-1", ChallengeKind::Registration, 1_500)
                .unwrap(),
            None
        );

        // Kind mismatch consumes and rejects.
        let c2 = PasskeyChallenge {
            challenge: "chal-2".into(),
            user_id: "u-1".into(),
            kind: ChallengeKind::Registration,
            expires_at: 2_000,
        };
        b.put_challenge(&c2, 1_500).unwrap();
        assert_eq!(
            b.take_challenge("chal-2", ChallengeKind::Assertion, 1_500)
                .unwrap(),
            None
        );
        assert_eq!(
            b.take_challenge("chal-2", ChallengeKind::Registration, 1_500)
                .unwrap(),
            None
        );

        // Expired challenge is rejected and swept.
        let c3 = PasskeyChallenge {
            challenge: "chal-expired".into(),
            user_id: "u-1".into(),
            kind: ChallengeKind::Assertion,
            expires_at: 1_000,
        };
        b.put_challenge(&c3, 900).unwrap();
        assert_eq!(
            b.take_challenge("chal-expired", ChallengeKind::Assertion, 1_000)
                .unwrap(),
            None
        );
    }

    #[test]
    fn sqlite_put_challenge_sweeps_expired_and_bounds_live_rows() {
        let b = SqlitePasskeyBackend::in_memory()
            .unwrap()
            .with_max_pending_challenges(3);
        let challenge_count = || -> i64 {
            b.conn
                .lock()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM _pylon_passkey_challenges", [], |r| {
                    r.get(0)
                })
                .unwrap()
        };

        // Insert expired challenges and confirm a subsequent put_challenge
        // purges them without needing take_challenge to run.
        for i in 0..3 {
            b.put_challenge(
                &PasskeyChallenge {
                    challenge: format!("exp-{i}"),
                    user_id: "u".into(),
                    kind: ChallengeKind::Assertion,
                    expires_at: 1_000 + i,
                },
                900,
            )
            .unwrap();
        }
        assert_eq!(challenge_count(), 3);

        // At t=1_500 all three are expired; inserting one live row leaves only 1 row.
        b.put_challenge(
            &PasskeyChallenge {
                challenge: "live-1".into(),
                user_id: "u".into(),
                kind: ChallengeKind::Assertion,
                expires_at: 2_001,
            },
            1_500,
        )
        .unwrap();
        assert_eq!(challenge_count(), 1);

        // Exceeding the live cap evicts the oldest-expiring rows first.
        for i in 2..=5 {
            b.put_challenge(
                &PasskeyChallenge {
                    challenge: format!("live-{i}"),
                    user_id: "u".into(),
                    kind: ChallengeKind::Assertion,
                    expires_at: 2_000 + i,
                },
                1_500,
            )
            .unwrap();
        }
        assert_eq!(challenge_count(), 3);
        assert!(b
            .take_challenge("live-1", ChallengeKind::Assertion, 1_500)
            .unwrap()
            .is_none());
        assert!(b
            .take_challenge("live-2", ChallengeKind::Assertion, 1_500)
            .unwrap()
            .is_none());
        assert!(b
            .take_challenge("live-5", ChallengeKind::Assertion, 1_500)
            .unwrap()
            .is_some());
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
            store.store_passkey(p).unwrap();
            assert!(store.record_use("cred-persist", 9).unwrap());
            store
                .mint_challenge("u-persist".into(), ChallengeKind::Assertion)
                .unwrap()
        };

        // Re-open from the same file as a fresh server process would.
        let reopened =
            PasskeyStore::with_backend(Box::new(SqlitePasskeyBackend::open(path_str).unwrap()));
        let loaded = reopened
            .get_passkey("cred-persist")
            .unwrap()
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
            .unwrap()
            .expect("challenge persisted across restart");
        assert_eq!(taken.user_id, "u-persist");
        assert!(reopened
            .take_challenge(&challenge, ChallengeKind::Assertion)
            .unwrap()
            .is_none());
    }
}
