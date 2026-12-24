//! Session persistence in SQLite and Postgres.
//!
//! Sessions live in a dedicated `_pylon_sessions` table. They survive a
//! restart, and servers that share the database share the sessions: the
//! row decides whether a session is live (see [`pylon_auth::SessionStore`]).
//! A new session is an INSERT, a change is an UPDATE that touches nothing
//! when the row is gone, and a revocation is a DELETE.

use std::sync::{Arc, Mutex};

use pylon_auth::{Session, SessionBackend};
use rusqlite::Connection;

const TABLE: &str = "_pylon_sessions";

/// The columns every read selects, in the order the row mappers use.
const COLUMNS: &str =
    "token, user_id, expires_at, created_at, device, tenant_id, is_guest, session_id";

/// Persistent session backend backed by a SQLite connection.
///
/// Holds the connection behind a `Mutex` because SQLite's `Connection`
/// isn't `Sync`. The session store reads a live session from here only every
/// few seconds, so the lock is not a hot path.
pub struct SqliteSessionBackend {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteSessionBackend {
    /// Open or create a SQLite file and ensure the session table exists.
    pub fn open(path: &str) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(|e| format!("open: {e}"))?;
        crate::tune_runtime_connection(&conn, false)
            .map_err(|e| format!("pragma init failed: {e}"))?;
        Self::from_connection(conn)
    }

    /// Use an in-memory database (for tests).
    pub fn in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| format!("open: {e}"))?;
        crate::tune_runtime_connection(&conn, true)
            .map_err(|e| format!("pragma init failed: {e}"))?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self, String> {
        // Base table for new installs. Existing installs miss `tenant_id`
        // and get an ALTER below — ADD COLUMN is a no-op on a table that
        // already has the column, so we swallow its error for idempotency.
        conn.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS {TABLE} (
                token TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                expires_at INTEGER NOT NULL,
                created_at INTEGER NOT NULL,
                device TEXT,
                tenant_id TEXT,
                is_guest INTEGER NOT NULL DEFAULT 0,
                session_id TEXT
            );
            CREATE INDEX IF NOT EXISTS {TABLE}_user_idx ON {TABLE}(user_id);
            CREATE INDEX IF NOT EXISTS {TABLE}_exp_idx ON {TABLE}(expires_at);"
        ))
        .map_err(|e| format!("init schema: {e}"))?;
        // Idempotent migrations for pre-existing session DBs (ADD COLUMN
        // errors are swallowed — no-op when the column already exists).
        let _ = conn.execute(
            &format!("ALTER TABLE {TABLE} ADD COLUMN tenant_id TEXT"),
            [],
        );
        let _ = conn.execute(
            &format!("ALTER TABLE {TABLE} ADD COLUMN is_guest INTEGER NOT NULL DEFAULT 0"),
            [],
        );
        let _ = conn.execute(
            &format!("ALTER TABLE {TABLE} ADD COLUMN session_id TEXT"),
            [],
        );
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}

impl SqliteSessionBackend {
    fn conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.conn
            .lock()
            .map_err(|e| format!("sqlite mutex poisoned: {e}"))
    }

    /// Every session the `filter` clause selects.
    fn query(&self, filter: &str, params: impl rusqlite::Params) -> Result<Vec<Session>, String> {
        let conn = self.conn()?;
        let read = || -> rusqlite::Result<Vec<Session>> {
            conn.prepare_cached(&format!("SELECT {COLUMNS} FROM {TABLE} {filter}"))?
                .query_map(params, session_from_row)?
                .collect()
        };
        read().map_err(|e| format!("sqlite session read failed: {e}"))
    }

    fn execute(&self, sql: &str, params: impl rusqlite::Params) -> Result<usize, String> {
        self.conn()?
            .execute(sql, params)
            .map_err(|e| format!("sqlite session write failed: {e}"))
    }
}

fn session_from_row(row: &rusqlite::Row) -> rusqlite::Result<Session> {
    let token: String = row.get(0)?;
    let id = row.get::<_, Option<String>>(7)?;
    Ok(Session {
        id: id.unwrap_or_else(|| Session::id_for_token(&token)),
        token,
        user_id: row.get(1)?,
        expires_at: row.get::<_, i64>(2)? as u64,
        created_at: row.get::<_, i64>(3)? as u64,
        device: row.get(4)?,
        tenant_id: row.get(5)?,
        is_guest: row.get::<_, i64>(6)? != 0,
    })
}

impl SessionBackend for SqliteSessionBackend {
    fn load_all(&self) -> Result<Vec<Session>, String> {
        self.query("", [])
    }

    fn load(&self, token: &str) -> Result<Option<Session>, String> {
        Ok(self.query("WHERE token = ?1", [token])?.pop())
    }

    fn load_for_user(&self, user_id: &str) -> Result<Vec<Session>, String> {
        self.query("WHERE user_id = ?1", [user_id])
    }

    fn insert(&self, session: &Session) -> Result<(), String> {
        self.execute(
            &format!(
                "INSERT INTO {TABLE} ({COLUMNS})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
            ),
            rusqlite::params![
                session.token,
                session.user_id,
                session.expires_at as i64,
                session.created_at as i64,
                session.device,
                session.tenant_id,
                session.is_guest as i64,
                session.id,
            ],
        )
        .map(|_| ())
    }

    fn update(&self, session: &Session) -> Result<bool, String> {
        self.execute(
            &format!(
                "UPDATE {TABLE} SET user_id = ?2, expires_at = ?3, device = ?4,
                     tenant_id = ?5, is_guest = ?6
                 WHERE token = ?1"
            ),
            rusqlite::params![
                session.token,
                session.user_id,
                session.expires_at as i64,
                session.device,
                session.tenant_id,
                session.is_guest as i64,
            ],
        )
        .map(|n| n > 0)
    }

    fn rotate(&self, old_token: &str, new: &Session) -> Result<bool, String> {
        self.execute(
            &format!(
                "UPDATE {TABLE} SET token = ?2, expires_at = ?3, created_at = ?4,
                     session_id = ?5
                 WHERE token = ?1"
            ),
            rusqlite::params![
                old_token,
                new.token,
                new.expires_at as i64,
                new.created_at as i64,
                new.id,
            ],
        )
        .map(|n| n > 0)
    }

    fn remove(&self, token: &str) -> Result<bool, String> {
        self.execute(&format!("DELETE FROM {TABLE} WHERE token = ?1"), [token])
            .map(|n| n > 0)
    }

    fn remove_for_user(&self, user_id: &str) -> Result<usize, String> {
        self.execute(
            &format!("DELETE FROM {TABLE} WHERE user_id = ?1"),
            [user_id],
        )
    }

    fn remove_many(&self, tokens: &[String]) -> Result<(), String> {
        let mut conn = self.conn()?;
        let mut remove = || -> rusqlite::Result<()> {
            let tx = conn.transaction()?;
            {
                let mut stmt = tx.prepare(&format!("DELETE FROM {TABLE} WHERE token = ?1"))?;
                for token in tokens {
                    stmt.execute([token])?;
                }
            }
            tx.commit()
        };
        remove().map_err(|e| format!("sqlite session remove_many failed: {e}"))
    }
}

// ---------------------------------------------------------------------------
// Postgres backend
// ---------------------------------------------------------------------------

pub use pg::PostgresSessionBackend;

mod pg {
    use super::*;
    use pylon_storage::pg_datastore::PgPool;

    const PG_TABLE: &str = "_pylon_sessions";

    /// Postgres-backed session store. Schema mirrors the SQLite version
    /// — same column set + same indexes — so a deploy that flips
    /// `DATABASE_URL` from a local SQLite file to a managed PG cluster
    /// only changes WHERE the rows live, not what the rows mean.
    pub struct PostgresSessionBackend {
        conn: std::sync::Arc<PgPool>,
    }

    impl PostgresSessionBackend {
        pub fn with_pool(conn: std::sync::Arc<PgPool>) -> Result<Self, String> {
            conn.with_client(|c| {
                c.batch_execute(&format!(
                    "CREATE TABLE IF NOT EXISTS {PG_TABLE} (
                        token TEXT PRIMARY KEY,
                        user_id TEXT NOT NULL,
                        expires_at BIGINT NOT NULL,
                        created_at BIGINT NOT NULL,
                        device TEXT,
                        tenant_id TEXT,
                        is_guest BOOLEAN NOT NULL DEFAULT FALSE,
                        session_id TEXT
                    );
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS is_guest BOOLEAN NOT NULL DEFAULT FALSE;
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS session_id TEXT;
                    CREATE INDEX IF NOT EXISTS {PG_TABLE}_user_idx ON {PG_TABLE}(user_id);
                    CREATE INDEX IF NOT EXISTS {PG_TABLE}_exp_idx ON {PG_TABLE}(expires_at);"
                ))
            })
            .map_err(|e| format!("PG init schema: {e}"))?;
            Ok(Self { conn })
        }
    }

    impl PostgresSessionBackend {
        /// Every session the `filter` clause selects.
        fn query(
            &self,
            filter: &str,
            params: &[&(dyn postgres::types::ToSql + Sync)],
        ) -> Result<Vec<Session>, String> {
            self.conn
                .with_client(|c| {
                    c.query(
                        &format!("SELECT {COLUMNS} FROM {PG_TABLE} {filter}"),
                        params,
                    )
                })
                .map(|rows| rows.iter().map(session_from_row).collect())
                .map_err(|e| format!("pg session read failed: {e}"))
        }

        fn execute(
            &self,
            sql: &str,
            params: &[&(dyn postgres::types::ToSql + Sync)],
        ) -> Result<u64, String> {
            self.conn
                .with_client(|c| c.execute(sql, params))
                .map_err(|e| format!("pg session write failed: {e}"))
        }
    }

    fn session_from_row(row: &postgres::Row) -> Session {
        let token: String = row.get(0);
        let id: Option<String> = row.get(7);
        Session {
            id: id.unwrap_or_else(|| Session::id_for_token(&token)),
            token,
            user_id: row.get(1),
            expires_at: row.get::<_, i64>(2) as u64,
            created_at: row.get::<_, i64>(3) as u64,
            device: row.get(4),
            tenant_id: row.get(5),
            is_guest: row.get(6),
        }
    }

    impl SessionBackend for PostgresSessionBackend {
        fn load_all(&self) -> Result<Vec<Session>, String> {
            self.query("", &[])
        }

        fn load(&self, token: &str) -> Result<Option<Session>, String> {
            Ok(self.query("WHERE token = $1", &[&token])?.pop())
        }

        fn load_for_user(&self, user_id: &str) -> Result<Vec<Session>, String> {
            self.query("WHERE user_id = $1", &[&user_id])
        }

        fn insert(&self, session: &Session) -> Result<(), String> {
            self.execute(
                // DO NOTHING: the pool can send the statement again after a
                // lost connection.
                &format!(
                    "INSERT INTO {PG_TABLE} ({COLUMNS})
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                     ON CONFLICT (token) DO NOTHING"
                ),
                &[
                    &session.token,
                    &session.user_id,
                    &(session.expires_at as i64),
                    &(session.created_at as i64),
                    &session.device,
                    &session.tenant_id,
                    &session.is_guest,
                    &session.id,
                ],
            )
            .map(|_| ())
        }

        fn update(&self, session: &Session) -> Result<bool, String> {
            self.execute(
                &format!(
                    "UPDATE {PG_TABLE} SET user_id = $2, expires_at = $3, device = $4,
                         tenant_id = $5, is_guest = $6
                     WHERE token = $1"
                ),
                &[
                    &session.token,
                    &session.user_id,
                    &(session.expires_at as i64),
                    &session.device,
                    &session.tenant_id,
                    &session.is_guest,
                ],
            )
            .map(|n| n > 0)
        }

        fn rotate(&self, old_token: &str, new: &Session) -> Result<bool, String> {
            let replaced = self.execute(
                &format!(
                    "UPDATE {PG_TABLE} SET token = $2, expires_at = $3, created_at = $4,
                         session_id = $5
                     WHERE token = $1"
                ),
                &[
                    &old_token,
                    &new.token,
                    &(new.expires_at as i64),
                    &(new.created_at as i64),
                    &new.id,
                ],
            )?;
            // The pool sends the statement again after a lost connection, and
            // the second run finds the old row gone.
            Ok(replaced > 0 || self.load(&new.token)?.is_some())
        }

        fn remove(&self, token: &str) -> Result<bool, String> {
            self.execute(
                &format!("DELETE FROM {PG_TABLE} WHERE token = $1"),
                &[&token],
            )
            .map(|n| n > 0)
        }

        fn remove_for_user(&self, user_id: &str) -> Result<usize, String> {
            self.execute(
                &format!("DELETE FROM {PG_TABLE} WHERE user_id = $1"),
                &[&user_id],
            )
            .map(|n| n as usize)
        }

        fn remove_many(&self, tokens: &[String]) -> Result<(), String> {
            self.execute(
                &format!("DELETE FROM {PG_TABLE} WHERE token = ANY($1)"),
                &[&tokens],
            )
            .map(|_| ())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_auth::Session;

    #[test]
    fn roundtrip_save_load() {
        let backend = SqliteSessionBackend::in_memory().unwrap();
        let session = Session::new("user_1".to_string());
        backend.insert(&session).unwrap();
        let loaded = backend.load_all().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].user_id, "user_1");
        assert_eq!(loaded[0].token, session.token);
        assert!(!loaded[0].is_guest, "a normal session is not a guest");
    }

    // The guest flag MUST survive the SQL round-trip — else a guest session
    // reloaded from disk (e.g. after a restart, or hydrated on boot via
    // load_all) resolves as a non-guest and the auth:"user" gate is defeated.
    #[test]
    fn guest_flag_survives_roundtrip() {
        let backend = SqliteSessionBackend::in_memory().unwrap();
        let mut session = Session::new("guest_abc".to_string());
        session.is_guest = true;
        backend.insert(&session).unwrap();
        let loaded = backend.load_all().unwrap();
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].is_guest, "guest flag must persist through SQLite");
        // And the resolved auth context must be a non-authenticated guest.
        assert!(!loaded[0].to_auth_context().is_authenticated());
    }

    #[test]
    fn remove_takes_effect() {
        let backend = SqliteSessionBackend::in_memory().unwrap();
        let session = Session::new("u".to_string());
        backend.insert(&session).unwrap();
        assert_eq!(backend.remove(&session.token), Ok(true));
        assert_eq!(backend.remove(&session.token), Ok(false));
        assert!(backend.load_all().unwrap().is_empty());
    }

    #[test]
    fn a_rotated_session_replaces_its_row() {
        let backend = SqliteSessionBackend::in_memory().unwrap();
        let old = Session::new("u".to_string());
        backend.insert(&old).unwrap();
        let new = Session {
            id: old.id.clone(),
            ..Session::new("u".to_string())
        };
        assert_eq!(backend.rotate(&old.token, &new), Ok(true));
        assert_eq!(backend.load_all().unwrap(), vec![new.clone()]);
        let late = Session::new("u".to_string());
        assert_eq!(backend.rotate(&old.token, &late), Ok(false));
        assert_eq!(backend.load_all().unwrap(), vec![new]);
    }

    #[test]
    fn a_change_is_stored_and_never_restores_a_removed_row() {
        let backend = SqliteSessionBackend::in_memory().unwrap();
        let mut session = Session::new("u".to_string());
        backend.insert(&session).unwrap();
        session.device = Some("Safari on Mac".into());
        assert_eq!(backend.update(&session), Ok(true));
        let loaded = backend.load_all().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0], session);
        backend.remove(&session.token).unwrap();
        assert_eq!(backend.update(&session), Ok(false));
        assert!(backend.load_all().unwrap().is_empty());
    }
}
