//! Persistent verification-token stores for password reset / email
//! change / magic links. Schema is identical to the in-memory shape;
//! `token_prefix` is indexed so consume-by-plaintext is fast.

use std::sync::{Arc, Mutex};

use pylon_auth::verification::{TokenKind, VerificationBackend, VerificationToken};
use rusqlite::Connection;

const SQLITE_TABLE: &str = "_pylon_verification_tokens";
const PG_TABLE: &str = "_pylon_verification_tokens";

fn kind_to_str(k: TokenKind) -> &'static str {
    k.as_str()
}

/// Parse a kind value from the DB. Returns `Err` for unknown values
/// rather than silently defaulting — Wave-6 codex P3: a corrupted
/// row shouldn't be silently re-categorized as a magic-link token,
/// because that would let a stale password-reset row bypass its
/// kind check.
fn kind_from_str(s: &str) -> Result<TokenKind, String> {
    match s {
        "password_reset" => Ok(TokenKind::PasswordReset),
        "email_change" => Ok(TokenKind::EmailChange),
        "magic_link" => Ok(TokenKind::MagicLink),
        "totp_enroll" => Ok(TokenKind::TotpEnroll),
        other => Err(format!("verification: unknown kind '{other}'")),
    }
}

// ---------------------------------------------------------------------------
// SQLite
// ---------------------------------------------------------------------------

pub struct SqliteVerificationBackend {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteVerificationBackend {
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
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                email TEXT NOT NULL,
                user_id TEXT,
                payload TEXT,
                token_hash TEXT NOT NULL,
                token_prefix TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL,
                consumed_at INTEGER
            );
            CREATE INDEX IF NOT EXISTS {SQLITE_TABLE}_prefix_idx ON {SQLITE_TABLE}(token_prefix);
            CREATE INDEX IF NOT EXISTS {SQLITE_TABLE}_exp_idx ON {SQLITE_TABLE}(expires_at);"
        ))
        .map_err(|e| format!("init schema: {e}"))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn locked(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.conn
            .lock()
            .map_err(|e| format!("sqlite verification mutex poisoned: {e}"))
    }
}

fn insert_token(conn: &Connection, t: &VerificationToken) -> rusqlite::Result<()> {
    conn.execute(
        &format!(
            "INSERT INTO {SQLITE_TABLE}
               (id, kind, email, user_id, payload, token_hash, token_prefix,
                created_at, expires_at, consumed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(id) DO UPDATE SET
               consumed_at = excluded.consumed_at"
        ),
        rusqlite::params![
            t.id,
            kind_to_str(t.kind),
            t.email,
            t.user_id,
            t.payload,
            t.token_hash,
            t.token_prefix,
            t.created_at as i64,
            t.expires_at as i64,
            t.consumed_at.map(|v| v as i64),
        ],
    )
    .map(|_| ())
}

impl VerificationBackend for SqliteVerificationBackend {
    fn put(&self, t: &VerificationToken) -> Result<(), String> {
        insert_token(&*self.locked()?, t)
            .map_err(|e| format!("sqlite verification put failed: {e}"))
    }

    fn put_only(&self, t: &VerificationToken, now: u64) -> Result<(), String> {
        let mut conn = self.locked()?;
        let mut replace = || -> rusqlite::Result<()> {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            tx.execute(
                &format!(
                    "UPDATE {SQLITE_TABLE} SET consumed_at = ?3
                     WHERE user_id = ?1 AND kind = ?2 AND consumed_at IS NULL"
                ),
                rusqlite::params![t.user_id, kind_to_str(t.kind), now as i64],
            )?;
            insert_token(&tx, t)?;
            tx.commit()
        };
        replace().map_err(|e| format!("sqlite verification put_only failed: {e}"))
    }

    fn get(&self, id: &str) -> Option<VerificationToken> {
        let c = self.conn.lock().ok()?;
        c.query_row(
            &format!(
                "SELECT id, kind, email, user_id, payload, token_hash, token_prefix,
                        created_at, expires_at, consumed_at
                 FROM {SQLITE_TABLE} WHERE id = ?1"
            ),
            rusqlite::params![id],
            row_to_token,
        )
        .ok()
    }

    fn by_prefix(&self, prefix: &str) -> Vec<VerificationToken> {
        let Ok(c) = self.conn.lock() else {
            return vec![];
        };
        let mut stmt = match c.prepare(&format!(
            "SELECT id, kind, email, user_id, payload, token_hash, token_prefix,
                    created_at, expires_at, consumed_at
             FROM {SQLITE_TABLE} WHERE token_prefix = ?1"
        )) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        let iter = match stmt.query_map(rusqlite::params![prefix], row_to_token) {
            Ok(it) => it,
            Err(_) => return vec![],
        };
        iter.filter_map(|r| r.ok()).collect()
    }

    fn mark_consumed(&self, id: &str, now: u64) -> bool {
        let Ok(c) = self.conn.lock() else {
            return false;
        };
        // CAS via SQL: only update when consumed_at IS NULL. The
        // affected-row count tells us whether we won the race.
        c.execute(
            &format!(
                "UPDATE {SQLITE_TABLE} SET consumed_at = ?2
                 WHERE id = ?1 AND consumed_at IS NULL"
            ),
            rusqlite::params![id, now as i64],
        )
        .map(|n| n > 0)
        .unwrap_or(false)
    }

    fn consume_all_for_user(&self, user_id: &str, now: u64) -> Result<usize, String> {
        self.locked()?
            .execute(
                &format!(
                    "UPDATE {SQLITE_TABLE} SET consumed_at = ?2
                     WHERE user_id = ?1 AND consumed_at IS NULL"
                ),
                rusqlite::params![user_id, now as i64],
            )
            .map_err(|e| format!("sqlite verification consume_all_for_user failed: {e}"))
    }

    fn consume_all_for_email(&self, email: &str, now: u64) -> Result<usize, String> {
        self.locked()?
            .execute(
                &format!(
                    "UPDATE {SQLITE_TABLE} SET consumed_at = ?2
                     WHERE email = ?1 AND user_id IS NULL AND consumed_at IS NULL"
                ),
                rusqlite::params![email, now as i64],
            )
            .map_err(|e| format!("sqlite verification consume_all_for_email failed: {e}"))
    }

    fn unconsumed_for_user(&self, user_id: &str) -> Result<Vec<VerificationToken>, String> {
        let c = self.locked()?;
        let read = || -> rusqlite::Result<Vec<VerificationToken>> {
            c.prepare(&format!(
                "SELECT id, kind, email, user_id, payload, token_hash, token_prefix,
                        created_at, expires_at, consumed_at
                 FROM {SQLITE_TABLE} WHERE user_id = ?1 AND consumed_at IS NULL"
            ))?
            .query_map([user_id], row_to_token)?
            .collect()
        };
        read().map_err(|e| format!("sqlite verification unconsumed_for_user failed: {e}"))
    }

    fn purge_expired(&self, now: u64) {
        if let Ok(c) = self.conn.lock() {
            let _ = c.execute(
                &format!(
                    "DELETE FROM {SQLITE_TABLE}
                     WHERE expires_at <= ?1"
                ),
                rusqlite::params![now as i64],
            );
        }
    }
}

fn row_to_token(row: &rusqlite::Row<'_>) -> rusqlite::Result<VerificationToken> {
    let kind_raw: String = row.get(1)?;
    let kind = kind_from_str(&kind_raw)
        .map_err(|e| rusqlite::Error::InvalidColumnType(1, e, rusqlite::types::Type::Text))?;
    Ok(VerificationToken {
        id: row.get(0)?,
        kind,
        email: row.get(2)?,
        user_id: row.get(3)?,
        payload: row.get(4)?,
        token_hash: row.get(5)?,
        token_prefix: row.get(6)?,
        created_at: row.get::<_, i64>(7)? as u64,
        expires_at: row.get::<_, i64>(8)? as u64,
        consumed_at: row.get::<_, Option<i64>>(9)?.map(|v| v as u64),
    })
}

// ---------------------------------------------------------------------------
// Postgres
// ---------------------------------------------------------------------------

pub use pg::PostgresVerificationBackend;

mod pg {
    use super::*;
    use pylon_storage::pg_datastore::PgPool;

    pub struct PostgresVerificationBackend {
        conn: std::sync::Arc<PgPool>,
    }

    impl PostgresVerificationBackend {
        pub fn with_pool(conn: std::sync::Arc<PgPool>) -> Result<Self, String> {
            conn.with_client(|c| {
                c.batch_execute(&format!(
                    "CREATE TABLE IF NOT EXISTS {PG_TABLE} (
                        id TEXT PRIMARY KEY,
                        kind TEXT NOT NULL,
                        email TEXT NOT NULL,
                        user_id TEXT,
                        payload TEXT,
                        token_hash TEXT NOT NULL,
                        token_prefix TEXT NOT NULL,
                        created_at BIGINT NOT NULL,
                        expires_at BIGINT NOT NULL,
                        consumed_at BIGINT
                    );
                    CREATE INDEX IF NOT EXISTS {PG_TABLE}_prefix_idx ON {PG_TABLE}(token_prefix);
                    CREATE INDEX IF NOT EXISTS {PG_TABLE}_exp_idx ON {PG_TABLE}(expires_at);"
                ))
            })
            .map_err(|e| format!("PG init schema: {e}"))?;
            Ok(Self { conn })
        }
    }

    fn insert_token(
        c: &mut impl postgres::GenericClient,
        t: &VerificationToken,
    ) -> Result<(), postgres::Error> {
        c.execute(
            &format!(
                "INSERT INTO {PG_TABLE}
                   (id, kind, email, user_id, payload, token_hash, token_prefix,
                    created_at, expires_at, consumed_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                 ON CONFLICT (id) DO UPDATE SET consumed_at = EXCLUDED.consumed_at"
            ),
            &[
                &t.id,
                &kind_to_str(t.kind),
                &t.email,
                &t.user_id,
                &t.payload,
                &t.token_hash,
                &t.token_prefix,
                &(t.created_at as i64),
                &(t.expires_at as i64),
                &t.consumed_at.map(|v| v as i64),
            ],
        )
        .map(|_| ())
    }

    impl VerificationBackend for PostgresVerificationBackend {
        fn put(&self, t: &VerificationToken) -> Result<(), String> {
            self.conn
                .with_client(|c| insert_token(c, t))
                .map_err(|e| format!("pg verification put failed: {e}"))
        }

        fn put_only(&self, t: &VerificationToken, now: u64) -> Result<(), String> {
            let kind = kind_to_str(t.kind);
            self.conn
                .with_client(|c| {
                    let mut tx = c.transaction()?;
                    // Two calls for one user take turns. Without the lock the
                    // second does not see the token the first one stores.
                    tx.execute(
                        "SELECT pg_advisory_xact_lock(hashtextextended(
                             'pylon:verification:' || $1::text || ':' || $2::text, 0))",
                        &[&kind, &t.user_id],
                    )?;
                    tx.execute(
                        &format!(
                            "UPDATE {PG_TABLE} SET consumed_at = $3
                             WHERE user_id = $1 AND kind = $2 AND consumed_at IS NULL"
                        ),
                        &[&t.user_id, &kind, &(now as i64)],
                    )?;
                    insert_token(&mut tx, t)?;
                    tx.commit()
                })
                .map_err(|e| format!("pg verification put_only failed: {e}"))
        }

        fn get(&self, id: &str) -> Option<VerificationToken> {
            match self.conn.with_client(|c| {
                c.query_opt(
                    &format!(
                        "SELECT id, kind, email, user_id, payload, token_hash, token_prefix,
                                created_at, expires_at, consumed_at
                         FROM {PG_TABLE} WHERE id = $1"
                    ),
                    &[&id],
                )
            }) {
                Ok(row) => pg_row_to_token(&row?),
                Err(e) => {
                    tracing::warn!("[pg] verification get failed: {e}");
                    None
                }
            }
        }

        fn by_prefix(&self, prefix: &str) -> Vec<VerificationToken> {
            let rows = match self.conn.with_client(|c| {
                c.query(
                    &format!(
                        "SELECT id, kind, email, user_id, payload, token_hash, token_prefix,
                                created_at, expires_at, consumed_at
                         FROM {PG_TABLE} WHERE token_prefix = $1"
                    ),
                    &[&prefix],
                )
            }) {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!("[pg] verification by_prefix failed: {e}");
                    return vec![];
                }
            };
            rows.iter().filter_map(pg_row_to_token).collect()
        }

        fn mark_consumed(&self, id: &str, now: u64) -> bool {
            match self.conn.with_client(|c| {
                c.execute(
                    &format!(
                        "UPDATE {PG_TABLE} SET consumed_at = $2
                         WHERE id = $1 AND consumed_at IS NULL"
                    ),
                    &[&id, &(now as i64)],
                )
            }) {
                Ok(n) => n > 0,
                Err(e) => {
                    tracing::warn!("[pg] verification mark_consumed failed: {e}");
                    false
                }
            }
        }

        fn consume_all_for_user(&self, user_id: &str, now: u64) -> Result<usize, String> {
            self.conn
                .with_client(|c| {
                    c.execute(
                        &format!(
                            "UPDATE {PG_TABLE} SET consumed_at = $2
                             WHERE user_id = $1 AND consumed_at IS NULL"
                        ),
                        &[&user_id, &(now as i64)],
                    )
                })
                .map(|n| n as usize)
                .map_err(|e| format!("pg verification consume_all_for_user failed: {e}"))
        }

        fn consume_all_for_email(&self, email: &str, now: u64) -> Result<usize, String> {
            self.conn
                .with_client(|c| {
                    c.execute(
                        &format!(
                            "UPDATE {PG_TABLE} SET consumed_at = $2
                             WHERE email = $1 AND user_id IS NULL AND consumed_at IS NULL"
                        ),
                        &[&email, &(now as i64)],
                    )
                })
                .map(|n| n as usize)
                .map_err(|e| format!("pg verification consume_all_for_email failed: {e}"))
        }

        fn unconsumed_for_user(&self, user_id: &str) -> Result<Vec<VerificationToken>, String> {
            self.conn
                .with_client(|c| {
                    c.query(
                        &format!(
                            "SELECT id, kind, email, user_id, payload, token_hash, token_prefix,
                                    created_at, expires_at, consumed_at
                             FROM {PG_TABLE} WHERE user_id = $1 AND consumed_at IS NULL"
                        ),
                        &[&user_id],
                    )
                })
                .map(|rows| rows.iter().filter_map(pg_row_to_token).collect())
                .map_err(|e| format!("pg verification unconsumed_for_user failed: {e}"))
        }

        fn purge_expired(&self, now: u64) {
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    &format!(
                        "DELETE FROM {PG_TABLE}
                         WHERE expires_at <= $1"
                    ),
                    &[&(now as i64)],
                )
            }) {
                tracing::warn!("[pg] verification purge_expired failed: {e}");
            }
        }
    }

    fn pg_row_to_token(row: &postgres::Row) -> Option<VerificationToken> {
        let kind_raw: String = row.get(1);
        let kind = kind_from_str(&kind_raw).ok()?;
        Some(VerificationToken {
            id: row.get(0),
            kind,
            email: row.get(2),
            user_id: row.get(3),
            payload: row.get(4),
            token_hash: row.get(5),
            token_prefix: row.get(6),
            created_at: row.get::<_, i64>(7) as u64,
            expires_at: row.get::<_, i64>(8) as u64,
            consumed_at: row.get::<_, Option<i64>>(9).map(|v| v as u64),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_auth::verification::{TokenKind, VerificationToken};

    #[test]
    fn sqlite_round_trip() {
        let b = SqliteVerificationBackend::in_memory().unwrap();
        let t = VerificationToken {
            id: "vt_x".into(),
            kind: TokenKind::PasswordReset,
            email: "a@b.com".into(),
            user_id: None,
            payload: None,
            token_hash: "h".into(),
            token_prefix: "abcd1234".into(),
            created_at: 100,
            expires_at: 9_999_999_999,
            consumed_at: None,
        };
        b.put(&t).unwrap();
        assert_eq!(b.get("vt_x").unwrap().email, "a@b.com");
        assert_eq!(b.by_prefix("abcd1234").len(), 1);
        assert_eq!(b.by_prefix("nope0000").len(), 0);
        // mark_consumed CAS
        assert!(b.mark_consumed("vt_x", 200));
        assert!(!b.mark_consumed("vt_x", 300)); // second attempt loses
        assert_eq!(b.get("vt_x").unwrap().consumed_at, Some(200));
    }

    #[test]
    fn consume_all_for_user_leaves_other_tokens() {
        let b = SqliteVerificationBackend::in_memory().unwrap();
        let token = |id: &str, user_id: Option<&str>| VerificationToken {
            id: id.into(),
            kind: TokenKind::EmailChange,
            email: "a@b.com".into(),
            user_id: user_id.map(String::from),
            payload: None,
            token_hash: "h".into(),
            token_prefix: "abcd1234".into(),
            created_at: 100,
            expires_at: 9_999_999_999,
            consumed_at: None,
        };
        b.put(&token("vt_mine", Some("u-1"))).unwrap();
        b.put(&token("vt_other", Some("u-2"))).unwrap();
        b.put(&token("vt_inbox", None)).unwrap();
        assert_eq!(b.consume_all_for_user("u-1", 200), Ok(1));
        assert_eq!(b.consume_all_for_user("u-1", 300), Ok(0));
        assert_eq!(b.get("vt_mine").unwrap().consumed_at, Some(200));
        assert_eq!(b.get("vt_other").unwrap().consumed_at, None);
        assert_eq!(b.get("vt_inbox").unwrap().consumed_at, None);
    }

    #[test]
    fn a_pending_totp_secret_survives_reopen() {
        use pylon_auth::verification::VerificationStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.db");
        let open = || {
            let backend = SqliteVerificationBackend::open(path.to_str().unwrap()).unwrap();
            VerificationStore::with_backend(Box::new(backend))
        };
        open().store_pending_totp("u-1", "enc:v2:x", "old").unwrap();
        let link = open().mint(TokenKind::MagicLink, "a@b.com", None, None);
        let store = open();
        let pending = store.pending_totp("u-1").unwrap().unwrap();
        assert!(pending.replaces("old") && !pending.replaces("other"));
        let (id, secret) = (pending.id.clone(), pending.sealed_secret());
        assert_eq!(secret, "enc:v2:x");
        assert_eq!(store.pending_totp("u-2"), Ok(None));
        assert_eq!(store.revoke_for_email("a@b.com"), Ok(1));
        assert!(store
            .consume(&link.plaintext, TokenKind::MagicLink)
            .is_err());
        assert!(store.consume_pending_totp(&id));
        assert_eq!(open().pending_totp("u-1"), Ok(None));
    }

    #[test]
    fn purge_drops_every_expired_token() {
        let b = SqliteVerificationBackend::in_memory().unwrap();
        for (id, expires_at, consumed_at) in [
            ("vt_done", 2, Some(2)),
            ("vt_unused", 2, None),
            ("vt_live", 200, None),
        ] {
            b.put(&VerificationToken {
                id: id.into(),
                kind: TokenKind::MagicLink,
                email: "a@b.com".into(),
                user_id: None,
                payload: None,
                token_hash: format!("h-{id}"),
                token_prefix: "p".into(),
                created_at: 1,
                expires_at,
                consumed_at,
            })
            .unwrap();
        }
        b.purge_expired(100);
        assert!(b.get("vt_done").is_none());
        assert!(b.get("vt_unused").is_none());
        assert!(b.get("vt_live").is_some());
    }
}
