//! Persistent account-link stores. Schema mirrors better-auth's
//! [`account` table](https://www.better-auth.com/docs/concepts/database)
//! so apps migrating between the two see the same field names + meanings.
//!
//! - [`SqliteAccountBackend`] — single-file durability for self-hosted
//!   single-replica deploys. Lives alongside sessions/oauth-state in
//!   `PYLON_SESSION_DB`.
//! - [`PostgresAccountBackend`] — for `DATABASE_URL=postgres://...`
//!   deploys. Stores account rows in the same Postgres cluster as the
//!   user's data so a join across `_pylon_accounts` and the manifest's
//!   `User` entity works without cross-database queries.
//!
//! Both implement [`pylon_auth::AccountBackend`]. Why a dedicated table
//! instead of folding the link into the manifest's `User` entity:
//!
//! 1. **Multi-provider**: a single user can link Google + GitHub +
//!    custom IdPs + a password (`provider_id="credential"`). The `User`
//!    row needs one identity-of-record (email), not N nullable
//!    provider columns.
//! 2. **Refresh token + password storage**: provider secrets and
//!    password hashes shouldn't be in the user-visible entity surface
//!    — hiding them in a framework table keeps them out of
//!    `/api/entities/User` responses by default.
//! 3. **Schema agility**: the framework owns the account schema, so
//!    adding a new provider column doesn't require a manifest
//!    migration in every consumer app.

use std::sync::{Arc, Mutex};

use pylon_auth::{Account, AccountBackend, Unlink};
use rusqlite::Connection;

const SQLITE_TABLE: &str = "_pylon_accounts";
const PG_TABLE: &str = "_pylon_accounts";

// ---------------------------------------------------------------------------
// SQLite backend
// ---------------------------------------------------------------------------

pub struct SqliteAccountBackend {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteAccountBackend {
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
        // `id` is the row PK; `(provider_id, account_id)` is a UNIQUE
        // composite for the OAuth lookup path. Lookups by user_id hit
        // the secondary index — typically called on /api/auth/me to
        // render "connected providers" UI.
        conn.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS {SQLITE_TABLE} (
                id TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                provider_id TEXT NOT NULL,
                account_id TEXT NOT NULL,
                access_token TEXT,
                refresh_token TEXT,
                id_token TEXT,
                access_token_expires_at INTEGER,
                refresh_token_expires_at INTEGER,
                scope TEXT,
                password TEXT,
                avatar_url TEXT,
                external_orgs TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                UNIQUE (provider_id, account_id)
            );
            CREATE INDEX IF NOT EXISTS {SQLITE_TABLE}_user_idx ON {SQLITE_TABLE}(user_id);"
        ))
        .map_err(|e| format!("init schema: {e}"))?;
        // Migration for databases created before avatar_url existed.
        // Idempotent: the duplicate-column error on re-run is expected
        // and ignored; any other ALTER failure surfaces on first use.
        let _ = conn.execute_batch(&format!(
            "ALTER TABLE {SQLITE_TABLE} ADD COLUMN avatar_url TEXT;"
        ));
        // Same shape for the federated `orgs` claim column (0.6.2).
        let _ = conn.execute_batch(&format!(
            "ALTER TABLE {SQLITE_TABLE} ADD COLUMN external_orgs TEXT;"
        ));
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn row_to_account(
    id: String,
    user_id: String,
    provider_id: String,
    account_id: String,
    access_token: Option<String>,
    refresh_token: Option<String>,
    id_token: Option<String>,
    access_token_expires_at: Option<i64>,
    refresh_token_expires_at: Option<i64>,
    scope: Option<String>,
    password: Option<String>,
    avatar_url: Option<String>,
    external_orgs: Option<String>,
    created_at: i64,
    updated_at: i64,
) -> Account {
    Account {
        id,
        user_id,
        provider_id,
        account_id,
        access_token,
        refresh_token,
        id_token,
        access_token_expires_at: access_token_expires_at.map(|n| n as u64),
        refresh_token_expires_at: refresh_token_expires_at.map(|n| n as u64),
        scope,
        password,
        avatar_url,
        external_orgs,
        created_at: created_at as u64,
        updated_at: updated_at as u64,
    }
}

/// What to do with the link `id` of a user who has `links`.
fn unlink_outcome(links: &[String], id: &str, has_other_way: bool) -> Unlink {
    if !links.iter().any(|link| link == id) {
        Unlink::NotFound
    } else if links.len() == 1 && !has_other_way {
        Unlink::LastWay
    } else {
        Unlink::Removed
    }
}

const SELECT_COLS: &str = "id, user_id, provider_id, account_id, access_token, \
    refresh_token, id_token, access_token_expires_at, refresh_token_expires_at, \
    scope, password, avatar_url, external_orgs, created_at, updated_at";

impl SqliteAccountBackend {
    /// Insert a link with the given `ON CONFLICT` clause. `false` when the
    /// clause left the table unchanged.
    fn insert(&self, a: &Account, on_conflict: &str) -> Result<bool, String> {
        let guard = self
            .conn
            .lock()
            .map_err(|e| format!("sqlite mutex poisoned: {e}"))?;
        guard
            .execute(
                &format!(
                    "INSERT INTO {SQLITE_TABLE} ({SELECT_COLS})
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                     ON CONFLICT {on_conflict}"
                ),
                rusqlite::params![
                    a.id,
                    a.user_id,
                    a.provider_id,
                    a.account_id,
                    a.access_token,
                    a.refresh_token,
                    a.id_token,
                    a.access_token_expires_at.map(|n| n as i64),
                    a.refresh_token_expires_at.map(|n| n as i64),
                    a.scope,
                    a.password,
                    a.avatar_url,
                    a.external_orgs,
                    a.created_at as i64,
                    a.updated_at as i64,
                ],
            )
            .map(|n| n > 0)
            .map_err(|e| format!("sqlite account insert failed: {e}"))
    }
}

impl SqliteAccountBackend {
    /// The account links that `filter` (a `WHERE` clause) selects.
    fn select(&self, filter: &str, params: impl rusqlite::Params) -> Vec<Account> {
        let Ok(guard) = self.conn.lock() else {
            return Vec::new();
        };
        let mut stmt = match guard.prepare(&format!(
            "SELECT {SELECT_COLS} FROM {SQLITE_TABLE} {filter}"
        )) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let iter = match stmt.query_map(params, |row| {
            Ok(row_to_account(
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<i64>>(7)?,
                row.get::<_, Option<i64>>(8)?,
                row.get::<_, Option<String>>(9)?,
                row.get::<_, Option<String>>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, Option<String>>(12)?,
                row.get(13)?,
                row.get(14)?,
            ))
        }) {
            Ok(i) => i,
            Err(_) => return Vec::new(),
        };
        iter.flatten().collect()
    }
}

impl AccountBackend for SqliteAccountBackend {
    fn upsert(&self, a: &Account) {
        // ON CONFLICT on the composite key — preserves the original
        // row id so external references stay valid across
        // re-authentications.
        let _ = self.insert(
            a,
            "(provider_id, account_id) DO UPDATE SET
               user_id = excluded.user_id,
               access_token = excluded.access_token,
               refresh_token = excluded.refresh_token,
               id_token = excluded.id_token,
               access_token_expires_at = excluded.access_token_expires_at,
               refresh_token_expires_at = excluded.refresh_token_expires_at,
               scope = excluded.scope,
               password = excluded.password,
               avatar_url = excluded.avatar_url,
               external_orgs = excluded.external_orgs,
               updated_at = excluded.updated_at",
        );
    }

    fn insert_new(&self, a: &Account) -> Result<bool, String> {
        self.insert(a, "(provider_id, account_id) DO NOTHING")
    }

    fn update_existing(&self, a: &Account) -> Result<bool, String> {
        let guard = self
            .conn
            .lock()
            .map_err(|e| format!("sqlite mutex poisoned: {e}"))?;
        guard
            .execute(
                &format!(
                    "UPDATE {SQLITE_TABLE} SET
                       access_token = ?4,
                       refresh_token = ?5,
                       id_token = ?6,
                       access_token_expires_at = ?7,
                       refresh_token_expires_at = ?8,
                       scope = ?9,
                       password = ?10,
                       avatar_url = ?11,
                       external_orgs = ?12,
                       updated_at = ?13
                     WHERE provider_id = ?1 AND account_id = ?2 AND user_id = ?3"
                ),
                rusqlite::params![
                    a.provider_id,
                    a.account_id,
                    a.user_id,
                    a.access_token,
                    a.refresh_token,
                    a.id_token,
                    a.access_token_expires_at.map(|n| n as i64),
                    a.refresh_token_expires_at.map(|n| n as i64),
                    a.scope,
                    a.password,
                    a.avatar_url,
                    a.external_orgs,
                    a.updated_at as i64,
                ],
            )
            .map(|n| n > 0)
            .map_err(|e| format!("sqlite account update failed: {e}"))
    }

    fn find_by_provider(&self, provider_id: &str, account_id: &str) -> Option<Account> {
        let guard = self.conn.lock().ok()?;
        guard
            .query_row(
                &format!(
                    "SELECT {SELECT_COLS}
                     FROM {SQLITE_TABLE}
                     WHERE provider_id = ?1 AND account_id = ?2"
                ),
                rusqlite::params![provider_id, account_id],
                |row| {
                    Ok(row_to_account(
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, Option<i64>>(7)?,
                        row.get::<_, Option<i64>>(8)?,
                        row.get::<_, Option<String>>(9)?,
                        row.get::<_, Option<String>>(10)?,
                        row.get::<_, Option<String>>(11)?,
                        row.get::<_, Option<String>>(12)?,
                        row.get(13)?,
                        row.get(14)?,
                    ))
                },
            )
            .ok()
    }

    fn find_for_user(&self, user_id: &str) -> Vec<Account> {
        let Ok(guard) = self.conn.lock() else {
            return Vec::new();
        };
        let mut stmt = match guard.prepare(&format!(
            "SELECT {SELECT_COLS} FROM {SQLITE_TABLE} WHERE user_id = ?1"
        )) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let iter = match stmt.query_map(rusqlite::params![user_id], |row| {
            Ok(row_to_account(
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<i64>>(7)?,
                row.get::<_, Option<i64>>(8)?,
                row.get::<_, Option<String>>(9)?,
                row.get::<_, Option<String>>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, Option<String>>(12)?,
                row.get(13)?,
                row.get(14)?,
            ))
        }) {
            Ok(i) => i,
            Err(_) => return Vec::new(),
        };
        iter.flatten().collect()
    }

    fn unlink(&self, provider_id: &str, account_id: &str) -> bool {
        let Ok(guard) = self.conn.lock() else {
            return false;
        };
        guard
            .execute(
                &format!("DELETE FROM {SQLITE_TABLE} WHERE provider_id = ?1 AND account_id = ?2"),
                rusqlite::params![provider_id, account_id],
            )
            .map(|n| n > 0)
            .unwrap_or(false)
    }

    fn unlink_unless_last(
        &self,
        user_id: &str,
        id: &str,
        has_other_way: bool,
    ) -> Result<Unlink, String> {
        let mut guard = self
            .conn
            .lock()
            .map_err(|e| format!("sqlite mutex poisoned: {e}"))?;
        let mut unlink = || -> rusqlite::Result<Unlink> {
            let tx = guard.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let links = tx
                .prepare(&format!("SELECT id FROM {SQLITE_TABLE} WHERE user_id = ?1"))?
                .query_map([user_id], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            let outcome = unlink_outcome(&links, id, has_other_way);
            if outcome == Unlink::Removed {
                tx.execute(&format!("DELETE FROM {SQLITE_TABLE} WHERE id = ?1"), [id])?;
            }
            tx.commit()?;
            Ok(outcome)
        };
        unlink().map_err(|e| format!("sqlite account unlink failed: {e}"))
    }

    fn delete_for_user(&self, user_id: &str) -> Result<usize, String> {
        let guard = self
            .conn
            .lock()
            .map_err(|e| format!("sqlite mutex poisoned: {e}"))?;
        guard
            .execute(
                &format!("DELETE FROM {SQLITE_TABLE} WHERE user_id = ?1"),
                rusqlite::params![user_id],
            )
            .map_err(|e| format!("sqlite delete_for_user failed: {e}"))
    }

    fn list_all(&self) -> Vec<Account> {
        self.select("", [])
    }

    fn list_for_provider(&self, provider_id: &str) -> Vec<Account> {
        self.select("WHERE provider_id = ?1", [provider_id])
    }
}

// ---------------------------------------------------------------------------
// Postgres backend
// ---------------------------------------------------------------------------

pub use pg::PostgresAccountBackend;

mod pg {
    use super::*;
    use pylon_storage::pg_datastore::PgPool;

    pub struct PostgresAccountBackend {
        conn: std::sync::Arc<PgPool>,
    }

    impl PostgresAccountBackend {
        pub fn with_pool(conn: std::sync::Arc<PgPool>) -> Result<Self, String> {
            conn.with_client(|c| {
                c.batch_execute(&format!(
                    "CREATE TABLE IF NOT EXISTS {PG_TABLE} (
                        id TEXT PRIMARY KEY,
                        user_id TEXT NOT NULL,
                        provider_id TEXT NOT NULL,
                        account_id TEXT NOT NULL,
                        access_token TEXT,
                        refresh_token TEXT,
                        id_token TEXT,
                        access_token_expires_at BIGINT,
                        refresh_token_expires_at BIGINT,
                        scope TEXT,
                        password TEXT,
                        avatar_url TEXT,
                        external_orgs TEXT,
                        created_at BIGINT NOT NULL,
                        updated_at BIGINT NOT NULL,
                        UNIQUE (provider_id, account_id)
                    );
                    CREATE INDEX IF NOT EXISTS {PG_TABLE}_user_idx ON {PG_TABLE}(user_id);
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS avatar_url TEXT;
                    ALTER TABLE {PG_TABLE} ADD COLUMN IF NOT EXISTS external_orgs TEXT;"
                ))
            })
            .map_err(|e| format!("PG init schema: {e}"))?;
            Ok(Self { conn })
        }
    }

    impl PostgresAccountBackend {
        /// Insert a link with the given `ON CONFLICT` clause. `false` when the
        /// clause left the table unchanged.
        fn insert(&self, a: &Account, on_conflict: &str) -> Result<bool, String> {
            self.conn
                .with_client(|c| {
                    c.execute(
                        &format!(
                            "INSERT INTO {PG_TABLE} ({SELECT_COLS})
                             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
                             ON CONFLICT {on_conflict}"
                        ),
                        &[
                            &a.id,
                            &a.user_id,
                            &a.provider_id,
                            &a.account_id,
                            &a.access_token,
                            &a.refresh_token,
                            &a.id_token,
                            &a.access_token_expires_at.map(|n| n as i64),
                            &a.refresh_token_expires_at.map(|n| n as i64),
                            &a.scope,
                            &a.password,
                            &a.avatar_url,
                            &a.external_orgs,
                            &(a.created_at as i64),
                            &(a.updated_at as i64),
                        ],
                    )
                })
                .map(|n| n > 0)
                .map_err(|e| format!("pg account insert failed: {e}"))
        }
    }

    impl PostgresAccountBackend {
        /// The account links that `filter` (a `WHERE` clause) selects.
        fn select(
            &self,
            filter: &str,
            params: &[&(dyn postgres::types::ToSql + Sync)],
        ) -> Vec<Account> {
            let rows = match self.conn.with_client(|c| {
                c.query(
                    &format!("SELECT {SELECT_COLS} FROM {PG_TABLE} {filter}"),
                    params,
                )
            }) {
                Ok(rows) => rows,
                Err(e) => {
                    tracing::warn!("[pg] account list failed: {e}");
                    return Vec::new();
                }
            };
            rows.iter()
                .map(|row| {
                    row_to_account(
                        row.get(0),
                        row.get(1),
                        row.get(2),
                        row.get(3),
                        row.get::<_, Option<String>>(4),
                        row.get::<_, Option<String>>(5),
                        row.get::<_, Option<String>>(6),
                        row.get::<_, Option<i64>>(7),
                        row.get::<_, Option<i64>>(8),
                        row.get::<_, Option<String>>(9),
                        row.get::<_, Option<String>>(10),
                        row.get::<_, Option<String>>(11),
                        row.get::<_, Option<String>>(12),
                        row.get(13),
                        row.get(14),
                    )
                })
                .collect()
        }
    }

    impl AccountBackend for PostgresAccountBackend {
        fn upsert(&self, a: &Account) {
            if let Err(e) = self.insert(
                a,
                "(provider_id, account_id) DO UPDATE SET
                   user_id = EXCLUDED.user_id,
                   access_token = EXCLUDED.access_token,
                   refresh_token = EXCLUDED.refresh_token,
                   id_token = EXCLUDED.id_token,
                   access_token_expires_at = EXCLUDED.access_token_expires_at,
                   refresh_token_expires_at = EXCLUDED.refresh_token_expires_at,
                   scope = EXCLUDED.scope,
                   password = EXCLUDED.password,
                   avatar_url = EXCLUDED.avatar_url,
                   external_orgs = EXCLUDED.external_orgs,
                   updated_at = EXCLUDED.updated_at",
            ) {
                tracing::warn!("[pg] account upsert failed: {e}");
            }
        }

        fn insert_new(&self, a: &Account) -> Result<bool, String> {
            // The pool repeats a statement when the connection closes, so the
            // conflict can be this link, stored by the first attempt.
            Ok(self.insert(a, "(provider_id, account_id) DO NOTHING")?
                || self
                    .find_by_provider(&a.provider_id, &a.account_id)
                    .is_some_and(|stored| stored.id == a.id))
        }

        fn update_existing(&self, a: &Account) -> Result<bool, String> {
            self.conn
                .with_client(|c| {
                    c.execute(
                        &format!(
                            "UPDATE {PG_TABLE} SET
                               access_token = $4,
                               refresh_token = $5,
                               id_token = $6,
                               access_token_expires_at = $7,
                               refresh_token_expires_at = $8,
                               scope = $9,
                               password = $10,
                               avatar_url = $11,
                               external_orgs = $12,
                               updated_at = $13
                             WHERE provider_id = $1 AND account_id = $2 AND user_id = $3"
                        ),
                        &[
                            &a.provider_id,
                            &a.account_id,
                            &a.user_id,
                            &a.access_token,
                            &a.refresh_token,
                            &a.id_token,
                            &a.access_token_expires_at.map(|n| n as i64),
                            &a.refresh_token_expires_at.map(|n| n as i64),
                            &a.scope,
                            &a.password,
                            &a.avatar_url,
                            &a.external_orgs,
                            &(a.updated_at as i64),
                        ],
                    )
                })
                .map(|n| n > 0)
                .map_err(|e| format!("pg account update failed: {e}"))
        }

        fn find_by_provider(&self, provider_id: &str, account_id: &str) -> Option<Account> {
            let row = match self.conn.with_client(|c| {
                c.query_opt(
                    &format!(
                        "SELECT {SELECT_COLS}
                         FROM {PG_TABLE}
                         WHERE provider_id = $1 AND account_id = $2"
                    ),
                    &[&provider_id, &account_id],
                )
            }) {
                Ok(row) => row?,
                Err(e) => {
                    tracing::warn!("[pg] account lookup failed: {e}");
                    return None;
                }
            };
            Some(row_to_account(
                row.get(0),
                row.get(1),
                row.get(2),
                row.get(3),
                row.get::<_, Option<String>>(4),
                row.get::<_, Option<String>>(5),
                row.get::<_, Option<String>>(6),
                row.get::<_, Option<i64>>(7),
                row.get::<_, Option<i64>>(8),
                row.get::<_, Option<String>>(9),
                row.get::<_, Option<String>>(10),
                row.get::<_, Option<String>>(11),
                row.get::<_, Option<String>>(12),
                row.get(13),
                row.get(14),
            ))
        }

        fn find_for_user(&self, user_id: &str) -> Vec<Account> {
            let rows = match self.conn.with_client(|c| {
                c.query(
                    &format!("SELECT {SELECT_COLS} FROM {PG_TABLE} WHERE user_id = $1"),
                    &[&user_id],
                )
            }) {
                Ok(rows) => rows,
                Err(e) => {
                    tracing::warn!("[pg] account find_for_user failed: {e}");
                    return Vec::new();
                }
            };
            rows.iter()
                .map(|row| {
                    row_to_account(
                        row.get(0),
                        row.get(1),
                        row.get(2),
                        row.get(3),
                        row.get::<_, Option<String>>(4),
                        row.get::<_, Option<String>>(5),
                        row.get::<_, Option<String>>(6),
                        row.get::<_, Option<i64>>(7),
                        row.get::<_, Option<i64>>(8),
                        row.get::<_, Option<String>>(9),
                        row.get::<_, Option<String>>(10),
                        row.get::<_, Option<String>>(11),
                        row.get::<_, Option<String>>(12),
                        row.get(13),
                        row.get(14),
                    )
                })
                .collect()
        }

        fn unlink(&self, provider_id: &str, account_id: &str) -> bool {
            match self.conn.with_client(|c| {
                c.execute(
                    &format!("DELETE FROM {PG_TABLE} WHERE provider_id = $1 AND account_id = $2"),
                    &[&provider_id, &account_id],
                )
            }) {
                Ok(n) => n > 0,
                Err(e) => {
                    tracing::warn!("[pg] account unlink failed: {e}");
                    false
                }
            }
        }

        fn unlink_unless_last(
            &self,
            user_id: &str,
            id: &str,
            has_other_way: bool,
        ) -> Result<Unlink, String> {
            // The pool runs this again after a lost connection. The link that
            // is then gone may be the one the first run removed.
            let mut committing = false;
            self.conn
                .with_client(|c| {
                    let mut tx = c.transaction()?;
                    // Another call for this user waits here, and then does not
                    // see the links this one removes.
                    let links: Vec<String> = tx
                        .query(
                            &format!(
                                "SELECT id FROM {PG_TABLE} WHERE user_id = $1
                                 ORDER BY id FOR UPDATE"
                            ),
                            &[&user_id],
                        )?
                        .iter()
                        .map(|row| row.get(0))
                        .collect();
                    let outcome = unlink_outcome(&links, id, has_other_way);
                    if outcome == Unlink::NotFound && committing {
                        return Ok(Unlink::Removed);
                    }
                    if outcome == Unlink::Removed {
                        tx.execute(&format!("DELETE FROM {PG_TABLE} WHERE id = $1"), &[&id])?;
                        committing = true;
                    }
                    tx.commit()?;
                    Ok(outcome)
                })
                .map_err(|e| format!("pg account unlink failed: {e}"))
        }

        fn delete_for_user(&self, user_id: &str) -> Result<usize, String> {
            self.conn
                .with_client(|c| {
                    c.execute(
                        &format!("DELETE FROM {PG_TABLE} WHERE user_id = $1"),
                        &[&user_id],
                    )
                })
                .map(|n| n as usize)
                .map_err(|e| format!("pg delete_for_user failed: {e}"))
        }

        fn list_all(&self) -> Vec<Account> {
            self.select("", &[])
        }

        fn list_for_provider(&self, provider_id: &str) -> Vec<Account> {
            self.select("WHERE provider_id = $1", &[&provider_id])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_auth::{Account, AccountBackend};

    fn fixture(provider_id: &str, user: &str, account_id: &str) -> Account {
        Account {
            id: format!("acct_{provider_id}_{account_id}"),
            user_id: user.into(),
            provider_id: provider_id.into(),
            account_id: account_id.into(),
            access_token: Some("at".into()),
            refresh_token: Some("rt".into()),
            id_token: None,
            access_token_expires_at: Some(9999999999),
            refresh_token_expires_at: None,
            scope: Some("email profile".into()),
            password: None,
            avatar_url: Some("https://cdn.example/avatar.png".into()),
            external_orgs: None,
            created_at: 1,
            updated_at: 1,
        }
    }

    #[test]
    fn sqlite_upsert_then_find_by_provider() {
        let b = SqliteAccountBackend::in_memory().unwrap();
        b.upsert(&fixture("google", "u1", "sub_x"));
        let got = b.find_by_provider("google", "sub_x").unwrap();
        assert_eq!(got.user_id, "u1");
        assert_eq!(got.refresh_token.as_deref(), Some("rt"));
    }

    #[test]
    fn sqlite_find_for_user_lists_multiple_providers() {
        let b = SqliteAccountBackend::in_memory().unwrap();
        b.upsert(&fixture("google", "u1", "g_sub"));
        b.upsert(&fixture("github", "u1", "gh_sub"));
        b.upsert(&fixture("google", "u2", "other"));
        let mine = b.find_for_user("u1");
        assert_eq!(mine.len(), 2);
        assert!(mine.iter().any(|a| a.provider_id == "google"));
        assert!(mine.iter().any(|a| a.provider_id == "github"));
    }

    #[test]
    fn sqlite_upsert_is_idempotent_and_refreshes_tokens() {
        let b = SqliteAccountBackend::in_memory().unwrap();
        let mut a = fixture("google", "u1", "sub");
        b.upsert(&a);
        a.access_token = Some("new_at".into());
        a.updated_at = 99;
        b.upsert(&a);
        let got = b.find_by_provider("google", "sub").unwrap();
        assert_eq!(got.access_token.as_deref(), Some("new_at"));
        assert_eq!(got.updated_at, 99);
        assert_eq!(b.find_for_user("u1").len(), 1);
    }

    #[test]
    fn sqlite_unlink_removes_row() {
        let b = SqliteAccountBackend::in_memory().unwrap();
        b.upsert(&fixture("google", "u1", "sub"));
        assert!(b.unlink("google", "sub"));
        assert!(b.find_by_provider("google", "sub").is_none());
        assert!(!b.unlink("google", "sub"), "second unlink is a no-op");
    }

    #[test]
    fn sqlite_avatar_url_round_trips_and_refreshes() {
        let b = SqliteAccountBackend::in_memory().unwrap();
        let mut a = fixture("google", "u1", "sub");
        b.upsert(&a);
        let got = b.find_by_provider("google", "sub").unwrap();
        assert_eq!(
            got.avatar_url.as_deref(),
            Some("https://cdn.example/avatar.png")
        );

        // Re-login with a rotated provider CDN URL replaces the stored one.
        a.avatar_url = Some("https://cdn.example/avatar-v2.png".into());
        b.upsert(&a);
        let got = b.find_by_provider("google", "sub").unwrap();
        assert_eq!(
            got.avatar_url.as_deref(),
            Some("https://cdn.example/avatar-v2.png")
        );

        // find_for_user carries it too (the /me + members read path).
        assert_eq!(
            b.find_for_user("u1")[0].avatar_url.as_deref(),
            Some("https://cdn.example/avatar-v2.png")
        );
    }

    #[test]
    fn sqlite_pre_avatar_schema_migrates_in_place() {
        // A database created BEFORE avatar_url existed must open cleanly:
        // from_connection's idempotent ALTER adds the column and old rows
        // read back with avatar_url = None.
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE {SQLITE_TABLE} (
                id TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                provider_id TEXT NOT NULL,
                account_id TEXT NOT NULL,
                access_token TEXT,
                refresh_token TEXT,
                id_token TEXT,
                access_token_expires_at INTEGER,
                refresh_token_expires_at INTEGER,
                scope TEXT,
                password TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                UNIQUE (provider_id, account_id)
            );
            INSERT INTO {SQLITE_TABLE}
              (id, user_id, provider_id, account_id, created_at, updated_at)
            VALUES ('old_row', 'u_old', 'google', 'old_sub', 1, 1);"
        ))
        .unwrap();

        let b = SqliteAccountBackend::from_connection(conn).unwrap();
        let got = b
            .find_by_provider("google", "old_sub")
            .expect("old row survives");
        assert_eq!(got.user_id, "u_old");
        assert_eq!(got.avatar_url, None);

        // And new writes land in the migrated column.
        b.upsert(&fixture("github", "u_old", "gh_sub"));
        assert!(b
            .find_by_provider("github", "gh_sub")
            .unwrap()
            .avatar_url
            .is_some());
    }

    #[test]
    fn sqlite_password_column_is_present_for_future_credential_provider() {
        // Confirms the column is wired end-to-end so adding email/password
        // auth later doesn't need a schema migration. Forms the basis of
        // the future provider_id="credential" rows.
        let b = SqliteAccountBackend::in_memory().unwrap();
        let mut a = fixture("credential", "u1", "u1");
        a.access_token = None;
        a.refresh_token = None;
        a.password = Some("argon2id$v=19$m=65536,t=3,p=4$...".into());
        b.upsert(&a);
        let got = b.find_by_provider("credential", "u1").unwrap();
        assert_eq!(
            got.password.as_deref(),
            Some("argon2id$v=19$m=65536,t=3,p=4$...")
        );
    }
}
