//! Session persistence in SQLite and Postgres.
//!
//! Sessions live in a dedicated `_pylon_sessions` table. They survive a
//! restart, and servers that share the database share the sessions: the
//! row decides whether a session is live (see [`pylon_auth::SessionStore`]).
//! A new session is an INSERT, a change is an UPDATE that touches nothing
//! when the row is gone, and a revocation is a DELETE.

use std::sync::{Arc, Mutex};

use pylon_auth::{AttachedHosts, HostBinding, HostChange, Session, SessionBackend, SessionChange};
use rusqlite::Connection;

const TABLE: &str = "_pylon_sessions";

/// The columns every read selects, in the order the row mappers use.
const COLUMNS: &str =
    "token, user_id, expires_at, created_at, device, tenant_id, is_guest, session_id, \
     second_factor_at, bound_host, bound_attachment, issuer, merged_guest_id";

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
                session_id TEXT,
                second_factor_at INTEGER,
                bound_host TEXT,
                bound_attachment TEXT,
                issuer TEXT,
                merged_guest_id TEXT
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
        let _ = conn.execute(
            &format!("ALTER TABLE {TABLE} ADD COLUMN second_factor_at INTEGER"),
            [],
        );
        for column in [
            "bound_host",
            "bound_attachment",
            "issuer",
            "merged_guest_id",
        ] {
            let _ = conn.execute(&format!("ALTER TABLE {TABLE} ADD COLUMN {column} TEXT"), []);
        }
        // After the columns: an older table gets them above.
        conn.execute_batch(&format!(
            "CREATE INDEX IF NOT EXISTS {TABLE}_host_idx
                 ON {TABLE}(bound_host, bound_attachment) WHERE bound_host IS NOT NULL;
             CREATE INDEX IF NOT EXISTS {TABLE}_issuer_idx
                 ON {TABLE}(issuer) WHERE issuer IS NOT NULL;"
        ))
        .map_err(|e| format!("init schema: {e}"))?;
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

    /// The hosts that sessions are bound to, each with its attachments.
    fn bound_hosts(&self) -> Result<Vec<HostBinding>, String> {
        let conn = self.conn()?;
        let read = || -> rusqlite::Result<Vec<HostBinding>> {
            conn.prepare_cached(&format!(
                "SELECT DISTINCT bound_host, bound_attachment FROM {TABLE}
                 WHERE bound_host IS NOT NULL"
            ))?
            .query_map([], |row| {
                Ok(HostBinding {
                    host: row.get(0)?,
                    attachment: row.get(1)?,
                })
            })?
            .collect()
        };
        read().map_err(|e| format!("sqlite session read failed: {e}"))
    }

    /// Remove the sessions of a binding that were created before
    /// `created_before`. Returns their tokens and user ids.
    fn remove_bound(
        &self,
        binding: &HostBinding,
        created_before: u64,
    ) -> Result<Vec<(String, String)>, String> {
        let conn = self.conn()?;
        let remove = || -> rusqlite::Result<Vec<(String, String)>> {
            conn.prepare_cached(&format!(
                "DELETE FROM {TABLE}
                 WHERE bound_host = ?1 AND bound_attachment IS ?2 AND created_at < ?3
                 RETURNING token, user_id"
            ))?
            .query_map(
                rusqlite::params![binding.host, binding.attachment, created_before as i64],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?
            .collect()
        };
        remove().map_err(|e| format!("sqlite session write failed: {e}"))
    }
}

/// Writes `change` to the row of token `$2`. `$1` is its value.
fn update_sql(change: &SessionChange) -> String {
    let set = match change {
        SessionChange::Device(_) => "device = $1",
        SessionChange::Tenant(_) => "tenant_id = $1",
        SessionChange::SecondFactor(_) => "second_factor_at = $1",
        SessionChange::User(_) => "user_id = $1, second_factor_at = NULL",
        SessionChange::MergedGuest(_) => "merged_guest_id = $1",
    };
    format!("UPDATE {TABLE} SET {set} WHERE token = $2")
}

/// Selects one session of user `$1` by its id `$2`. `$3` is its token when the
/// row has no stored id; a refresh stores the id with the new token.
const BY_ID: &str =
    "WHERE user_id = $1 AND (session_id = $2 OR (session_id IS NULL AND token = $3))";

/// The token of the session `id`, when the id is the one that is derived from
/// the token.
fn token_without_id(sessions: Vec<Session>, id: &str) -> Option<String> {
    sessions
        .into_iter()
        .find(|s| s.id == id && Session::id_for_token(&s.token) == id)
        .map(|s| s.token)
}

fn host_binding(host: Option<String>, attachment: Option<String>) -> Option<HostBinding> {
    host.map(|host| HostBinding { host, attachment })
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
        second_factor_at: row.get::<_, Option<i64>>(8)?.map(|n| n as u64),
        bound_host: host_binding(row.get(9)?, row.get(10)?),
        issuer: row.get(11)?,
        merged_guest_id: row.get(12)?,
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
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)"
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
                session.second_factor_at.map(|n| n as i64),
                session.bound_host.as_ref().map(|b| &b.host),
                session.bound_host.as_ref().map(|b| &b.attachment),
                session.issuer,
                session.merged_guest_id,
            ],
        )
        .map(|_| ())
    }

    fn update(&self, token: &str, change: &SessionChange) -> Result<bool, String> {
        let sql = update_sql(change);
        match change {
            SessionChange::Device(value)
            | SessionChange::User(value)
            | SessionChange::MergedGuest(value) => {
                self.execute(&sql, rusqlite::params![value, token])
            }
            SessionChange::Tenant(value) => self.execute(&sql, rusqlite::params![value, token]),
            SessionChange::SecondFactor(at) => {
                self.execute(&sql, rusqlite::params![*at as i64, token])
            }
        }
        .map(|n| n > 0)
    }

    fn bind_host(&self, token: &str, binding: &HostBinding) -> Result<bool, String> {
        self.execute(
            &format!(
                "UPDATE {TABLE} SET bound_host = ?2, bound_attachment = ?3
                 WHERE token = ?1 AND bound_host IS NULL"
            ),
            rusqlite::params![token, binding.host, binding.attachment],
        )
        .map(|n| n > 0)
    }

    fn apply_attached(
        &self,
        attached: &AttachedHosts,
        created_before: u64,
    ) -> Result<Vec<(String, String)>, String> {
        let mut removed = Vec::new();
        // Each write takes the connection for itself: requests that wait for
        // it get their turn in between.
        for binding in self.bound_hosts()? {
            match attached.change(&binding) {
                HostChange::Keep => {}
                HostChange::Attach(attachment) => {
                    self.execute(
                        &format!(
                            "UPDATE {TABLE} SET bound_attachment = ?3
                             WHERE bound_host = ?1 AND bound_attachment IS ?2"
                        ),
                        rusqlite::params![binding.host, binding.attachment, attachment],
                    )?;
                }
                HostChange::End => removed.extend(self.remove_bound(&binding, created_before)?),
            }
        }
        Ok(removed)
    }

    fn rotate(
        &self,
        old_token: &str,
        old_host: Option<&str>,
        new: &Session,
    ) -> Result<bool, String> {
        self.execute(
            &format!(
                "UPDATE {TABLE} SET token = ?2, expires_at = ?3, created_at = ?4,
                     session_id = ?5,
                     bound_host = COALESCE(bound_host, ?7),
                     bound_attachment =
                         CASE WHEN bound_host IS NULL THEN ?8 ELSE bound_attachment END
                 WHERE token = ?1 AND bound_host IS ?6"
            ),
            rusqlite::params![
                old_token,
                new.token,
                new.expires_at as i64,
                new.created_at as i64,
                new.id,
                old_host,
                new.bound_host.as_ref().map(|b| &b.host),
                new.bound_host.as_ref().map(|b| &b.attachment),
            ],
        )
        .map(|n| n > 0)
    }

    fn remove(&self, token: &str) -> Result<bool, String> {
        self.execute(&format!("DELETE FROM {TABLE} WHERE token = ?1"), [token])
            .map(|n| n > 0)
    }

    fn remove_by_id(&self, user_id: &str, id: &str) -> Result<Option<String>, String> {
        let legacy = token_without_id(self.load_for_user(user_id)?, id);
        let conn = self.conn()?;
        let remove = || -> rusqlite::Result<Option<String>> {
            conn.prepare_cached(&format!("DELETE FROM {TABLE} {BY_ID} RETURNING token"))?
                .query_map(rusqlite::params![user_id, id, legacy], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()
                .map(|mut tokens| tokens.pop())
        };
        remove().map_err(|e| format!("sqlite session remove_by_id failed: {e}"))
    }

    fn remove_for_user(&self, user_id: &str) -> Result<usize, String> {
        self.execute(
            &format!("DELETE FROM {TABLE} WHERE user_id = ?1"),
            [user_id],
        )
    }

    fn remove_issued_by(&self, issuer: &str) -> Result<Vec<(String, String)>, String> {
        let conn = self.conn()?;
        let remove = || -> rusqlite::Result<Vec<(String, String)>> {
            conn.prepare_cached(&format!(
                "DELETE FROM {TABLE} WHERE issuer = ?1 RETURNING token, user_id"
            ))?
            .query_map([issuer], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect()
        };
        remove().map_err(|e| format!("sqlite session remove_issued_by failed: {e}"))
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
            conn.create_schema(&format!(
                    "CREATE TABLE IF NOT EXISTS {PG_TABLE} (
                        token TEXT PRIMARY KEY,
                        user_id TEXT NOT NULL,
                        expires_at BIGINT NOT NULL,
                        created_at BIGINT NOT NULL,
                        device TEXT,
                        tenant_id TEXT,
                        is_guest BOOLEAN NOT NULL DEFAULT FALSE,
                        session_id TEXT,
                        second_factor_at BIGINT,
                        bound_host TEXT,
                        bound_attachment TEXT,
                        issuer TEXT,
                        merged_guest_id TEXT
                    );
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS is_guest BOOLEAN NOT NULL DEFAULT FALSE;
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS session_id TEXT;
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS second_factor_at BIGINT;
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS bound_host TEXT;
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS bound_attachment TEXT;
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS issuer TEXT;
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS merged_guest_id TEXT;
                    CREATE INDEX IF NOT EXISTS {PG_TABLE}_issuer_idx
                        ON {PG_TABLE}(issuer) WHERE issuer IS NOT NULL;
                    CREATE INDEX IF NOT EXISTS {PG_TABLE}_host_idx
                        ON {PG_TABLE}(bound_host, bound_attachment) WHERE bound_host IS NOT NULL;
                    CREATE INDEX IF NOT EXISTS {PG_TABLE}_user_idx ON {PG_TABLE}(user_id);
                    CREATE INDEX IF NOT EXISTS {PG_TABLE}_exp_idx ON {PG_TABLE}(expires_at);"
                ))?;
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
            second_factor_at: row.get::<_, Option<i64>>(8).map(|n| n as u64),
            bound_host: host_binding(row.get(9), row.get(10)),
            issuer: row.get(11),
            merged_guest_id: row.get(12),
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
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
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
                    &session.second_factor_at.map(|n| n as i64),
                    &session.bound_host.as_ref().map(|b| &b.host),
                    &session
                        .bound_host
                        .as_ref()
                        .and_then(|b| b.attachment.as_ref()),
                    &session.issuer,
                    &session.merged_guest_id,
                ],
            )
            .map(|_| ())
        }

        fn update(&self, token: &str, change: &SessionChange) -> Result<bool, String> {
            let sql = update_sql(change);
            match change {
                SessionChange::Device(value)
                | SessionChange::User(value)
                | SessionChange::MergedGuest(value) => self.execute(&sql, &[value, &token]),
                SessionChange::Tenant(value) => self.execute(&sql, &[value, &token]),
                SessionChange::SecondFactor(at) => self.execute(&sql, &[&(*at as i64), &token]),
            }
            .map(|n| n > 0)
        }

        fn bind_host(&self, token: &str, binding: &HostBinding) -> Result<bool, String> {
            let bound = self.execute(
                &format!(
                    "UPDATE {PG_TABLE} SET bound_host = $2, bound_attachment = $3
                     WHERE token = $1 AND bound_host IS NULL"
                ),
                &[&token, &binding.host, &binding.attachment],
            )?;
            Ok(bound > 0)
        }

        fn apply_attached(
            &self,
            attached: &AttachedHosts,
            created_before: u64,
        ) -> Result<Vec<(String, String)>, String> {
            self.conn
                .with_client(|c| {
                    let bound = c.query(
                        &format!(
                            "SELECT DISTINCT bound_host, bound_attachment FROM {PG_TABLE}
                             WHERE bound_host IS NOT NULL"
                        ),
                        &[],
                    )?;
                    let mut removed = Vec::new();
                    for row in &bound {
                        let binding = HostBinding {
                            host: row.get(0),
                            attachment: row.get(1),
                        };
                        match attached.change(&binding) {
                            HostChange::Keep => continue,
                            HostChange::Attach(attachment) => {
                                c.execute(
                                    &format!(
                                        "UPDATE {PG_TABLE} SET bound_attachment = $3
                                         WHERE bound_host = $1
                                           AND bound_attachment IS NOT DISTINCT FROM $2"
                                    ),
                                    &[&binding.host, &binding.attachment, &attachment],
                                )?;
                                continue;
                            }
                            HostChange::End => {}
                        }
                        let rows = c.query(
                            &format!(
                                "DELETE FROM {PG_TABLE}
                                 WHERE bound_host = $1
                                   AND bound_attachment IS NOT DISTINCT FROM $2
                                   AND created_at < $3
                                 RETURNING token, user_id"
                            ),
                            &[&binding.host, &binding.attachment, &(created_before as i64)],
                        )?;
                        removed.extend(rows.iter().map(|r| (r.get(0), r.get(1))));
                    }
                    Ok(removed)
                })
                .map_err(|e| format!("pg session apply_attached failed: {e}"))
        }

        fn rotate(
            &self,
            old_token: &str,
            old_host: Option<&str>,
            new: &Session,
        ) -> Result<bool, String> {
            let replaced = self.execute(
                &format!(
                    "UPDATE {PG_TABLE} SET token = $2, expires_at = $3, created_at = $4,
                         session_id = $5,
                         bound_host = COALESCE(bound_host, $7),
                         bound_attachment =
                             CASE WHEN bound_host IS NULL THEN $8 ELSE bound_attachment END
                     WHERE token = $1 AND bound_host IS NOT DISTINCT FROM $6"
                ),
                &[
                    &old_token,
                    &new.token,
                    &(new.expires_at as i64),
                    &(new.created_at as i64),
                    &new.id,
                    &old_host,
                    &new.bound_host.as_ref().map(|b| &b.host),
                    &new.bound_host.as_ref().and_then(|b| b.attachment.as_ref()),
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

        fn remove_by_id(&self, user_id: &str, id: &str) -> Result<Option<String>, String> {
            let legacy = token_without_id(self.load_for_user(user_id)?, id);
            self.conn
                .with_client(|c| {
                    c.query(
                        &format!("DELETE FROM {PG_TABLE} {BY_ID} RETURNING token"),
                        &[&user_id, &id, &legacy],
                    )
                })
                .map(|rows| rows.first().map(|row| row.get(0)))
                .map_err(|e| format!("pg session remove_by_id failed: {e}"))
        }

        fn remove_for_user(&self, user_id: &str) -> Result<usize, String> {
            // A session that another one made while a DELETE ran is not in the
            // rows that statement sees. The next one removes it. After a
            // DELETE that finds none, no session is left to make another.
            let mut removed = 0;
            loop {
                let found = self.execute(
                    &format!("DELETE FROM {PG_TABLE} WHERE user_id = $1"),
                    &[&user_id],
                )?;
                if found == 0 {
                    return Ok(removed);
                }
                removed += found as usize;
            }
        }

        fn remove_issued_by(&self, issuer: &str) -> Result<Vec<(String, String)>, String> {
            // Again until none is left, see `remove_for_user`.
            let mut removed = Vec::new();
            loop {
                let rows = self
                    .conn
                    .with_client(|c| {
                        c.query(
                            &format!(
                                "DELETE FROM {PG_TABLE} WHERE issuer = $1 RETURNING token, user_id"
                            ),
                            &[&issuer],
                        )
                    })
                    .map_err(|e| format!("pg session remove_issued_by failed: {e}"))?;
                if rows.is_empty() {
                    return Ok(removed);
                }
                removed.extend(rows.iter().map(|r| (r.get(0), r.get(1))));
            }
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

    /// A session table from before a column existed opens, and its sessions
    /// have no second factor.
    #[test]
    fn an_older_table_gets_the_missing_columns() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE _pylon_sessions (
                token TEXT PRIMARY KEY, user_id TEXT NOT NULL, expires_at INTEGER NOT NULL,
                created_at INTEGER NOT NULL, device TEXT
            );
            INSERT INTO _pylon_sessions VALUES ('old', 'u', 9999999999, 1, NULL);",
        )
        .unwrap();
        let store = pylon_auth::SessionStore::with_backend(Box::new(
            SqliteSessionBackend::from_connection(conn).unwrap(),
        ));
        assert_eq!(store.get("old").unwrap().second_factor_at, None);
        assert_eq!(store.get("old").unwrap().bound_host, None);
        assert_eq!(store.get("old").unwrap().issuer, None);
        assert_eq!(store.mark_second_factor("old"), Ok(true));
        let refreshed = store.refresh("old").unwrap().unwrap();
        let stored = store.get_current(&refreshed.token).unwrap();
        assert!(stored.second_factor_at.is_some());
        assert_eq!(stored, refreshed);
    }

    #[test]
    fn a_session_is_removed_by_its_id_after_a_rotation() {
        let backend = SqliteSessionBackend::in_memory().unwrap();
        let old = Session::new("u".to_string());
        let kept = Session::new("u".to_string());
        backend.insert(&old).unwrap();
        backend.insert(&kept).unwrap();
        let new = Session {
            id: old.id.clone(),
            ..Session::new("u".to_string())
        };
        assert_eq!(backend.rotate(&old.token, None, &new), Ok(true));
        assert_eq!(backend.remove_by_id("other", &old.id), Ok(None));
        assert_eq!(
            backend.remove_by_id("u", &old.id),
            Ok(Some(new.token.clone()))
        );
        assert_eq!(backend.remove_by_id("u", &old.id), Ok(None));
        assert_eq!(backend.rotate(&new.token, None, &old), Ok(false));
        // A row from before sessions had a stored id.
        backend
            .execute("UPDATE _pylon_sessions SET session_id = NULL", [])
            .unwrap();
        let id = Session::id_for_token(&kept.token);
        assert_eq!(backend.remove_by_id("u", &id), Ok(Some(kept.token)));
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
        assert_eq!(backend.rotate(&old.token, None, &new), Ok(true));
        assert_eq!(backend.load_all().unwrap(), vec![new.clone()]);
        let late = Session::new("u".to_string());
        assert_eq!(backend.rotate(&old.token, None, &late), Ok(false));
        assert_eq!(backend.load_all().unwrap(), vec![new]);
    }

    #[test]
    fn a_change_is_stored_and_never_restores_a_removed_row() {
        let backend = SqliteSessionBackend::in_memory().unwrap();
        let mut session = Session::new("u".to_string());
        backend.insert(&session).unwrap();
        for change in [
            SessionChange::Device("Safari on Mac".into()),
            SessionChange::Tenant(Some("org".into())),
            SessionChange::User("v".into()),
            SessionChange::MergedGuest("guest_1".into()),
            SessionChange::SecondFactor(7),
            SessionChange::Tenant(None),
        ] {
            change.apply(&mut session);
            assert_eq!(backend.update(&session.token, &change), Ok(true));
            assert_eq!(backend.load(&session.token), Ok(Some(session.clone())));
        }
        let loaded = backend.load_all().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0], session);
        backend.remove(&session.token).unwrap();
        let change = SessionChange::Tenant(None);
        assert_eq!(backend.update(&session.token, &change), Ok(false));
        assert!(backend.load_all().unwrap().is_empty());
    }

    #[test]
    fn a_host_binding_is_set_once_and_a_detach_removes_its_sessions() {
        let backend = SqliteSessionBackend::in_memory().unwrap();
        let attached = HostBinding::new("a.test", Some("1".into()));
        let again = HostBinding::new("a.test", Some("2".into()));
        let unknown = HostBinding::new("a.test", None);
        let other = HostBinding::new("b.test", None);
        let unlisted = HostBinding::unlisted("c.test");
        let own = Session::new("own".to_string());
        backend.insert(&own).unwrap();
        for binding in [&attached, &again, &unknown, &other, &unlisted] {
            let session = Session::new("u".to_string());
            backend.insert(&session).unwrap();
            assert_eq!(backend.bind_host(&session.token, binding), Ok(true));
            assert_eq!(backend.bind_host(&session.token, &other), Ok(false));
            // No other write changes the host.
            let change = SessionChange::Tenant(None);
            assert_eq!(backend.update(&session.token, &change), Ok(true));
            let new = Session::new("u".to_string());
            assert_eq!(
                backend.rotate(&session.token, Some(&binding.host), &new),
                Ok(true)
            );
            let stored = backend.load(&new.token).unwrap().unwrap();
            assert_eq!(stored.bound_host.as_ref(), Some(binding));
        }
        assert_eq!(backend.bind_host("gone", &other), Ok(false));
        let bound = || {
            let mut left: Vec<_> = backend
                .load_all()
                .unwrap()
                .into_iter()
                .map(|s| s.bound_host)
                .collect();
            left.sort_by_key(|b| b.clone().map(|b| (b.host, b.attachment)));
            left
        };
        let none = AttachedHosts::default();
        // Sessions younger than the list stay.
        assert_eq!(
            backend.apply_attached(&none, own.created_at),
            Ok(Vec::new())
        );
        assert_eq!(bound().len(), 6);
        let later = own.created_at + 60;
        let removed = backend
            .apply_attached(&AttachedHosts::from_iter([again.clone()]), later)
            .unwrap();
        assert_eq!(removed.len(), 2);
        // The binding without a name got the one on the list.
        let kept = vec![None, Some(again.clone()), Some(again), Some(unlisted)];
        assert_eq!(bound(), kept);
        // An unlisted host stays until it was on a list.
        assert_eq!(backend.apply_attached(&none, later).unwrap().len(), 2);
        let now = HostBinding::new("c.test", Some("3".into()));
        let list = AttachedHosts::from_iter([now.clone()]);
        assert_eq!(backend.apply_attached(&list, later), Ok(Vec::new()));
        assert_eq!(bound(), vec![None, Some(now)]);
        assert_eq!(backend.apply_attached(&none, later).unwrap().len(), 1);
        assert_eq!(backend.load_all().unwrap(), vec![own]);
    }
}
