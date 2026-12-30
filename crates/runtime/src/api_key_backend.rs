//! Persistent API key stores. SQLite + Postgres backends behind the
//! [`pylon_auth::api_key::ApiKeyBackend`] trait.
//!
//! API keys are long-lived (months to never-expire), so unlike magic
//! codes there's no aggressive expiry sweep — `last_used_at` plus
//! the user-facing management UI handle the "remove unused" pattern.
//!
//! Storage shape mirrors the SQLite default — same column types both
//! sides so a SQLite → Postgres migration is `pg_dump`-style copy
//! without coercions. `secret_hash` is an Argon2 PHC string so old
//! keys keep verifying after a hash-param bump.

use std::sync::{Arc, Mutex};

use pylon_auth::api_key::{ApiKey, ApiKeyBackend};
use rusqlite::{Connection, OptionalExtension};

const SQLITE_TABLE: &str = "_pylon_api_keys";
const PG_TABLE: &str = "_pylon_api_keys";

// ---------------------------------------------------------------------------
// SQLite backend
// ---------------------------------------------------------------------------

pub struct SqliteApiKeyBackend {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteApiKeyBackend {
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
                user_id TEXT NOT NULL,
                name TEXT NOT NULL DEFAULT '',
                prefix TEXT NOT NULL DEFAULT '',
                secret_hash TEXT NOT NULL,
                scopes TEXT,
                expires_at INTEGER,
                last_used_at INTEGER,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS {SQLITE_TABLE}_user_idx ON {SQLITE_TABLE}(user_id);"
        ))
        .map_err(|e| format!("init schema: {e}"))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}

impl ApiKeyBackend for SqliteApiKeyBackend {
    fn put(&self, key: &ApiKey) -> Result<(), String> {
        let guard = self
            .conn
            .lock()
            .map_err(|_| "api-key store lock poisoned".to_string())?;
        guard
            .execute(
                &format!(
                    "INSERT INTO {SQLITE_TABLE}
                       (id, user_id, name, prefix, secret_hash, scopes, expires_at, last_used_at, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT(id) DO UPDATE SET
                       name=excluded.name,
                       prefix=excluded.prefix,
                       secret_hash=excluded.secret_hash,
                       scopes=excluded.scopes,
                       expires_at=excluded.expires_at,
                       last_used_at=excluded.last_used_at"
                ),
                rusqlite::params![
                    key.id,
                    key.user_id,
                    key.name,
                    key.prefix,
                    key.secret_hash,
                    key.scopes,
                    key.expires_at.map(|v| v as i64),
                    key.last_used_at.map(|v| v as i64),
                    key.created_at as i64,
                ],
            )
            .map_err(|e| format!("api-key persist failed: {e}"))?;
        Ok(())
    }

    fn put_within_limit(&self, key: &ApiKey, max: usize) -> Result<bool, String> {
        let guard = self
            .conn
            .lock()
            .map_err(|_| "api-key store lock poisoned".to_string())?;
        // One statement, so the count and the insert see the same keys.
        guard
            .execute(
                &format!(
                    "INSERT INTO {SQLITE_TABLE}
                       (id, user_id, name, prefix, secret_hash, scopes, expires_at, last_used_at, created_at)
                     SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9
                     WHERE (SELECT COUNT(*) FROM {SQLITE_TABLE} WHERE user_id = ?2) < ?10"
                ),
                rusqlite::params![
                    key.id,
                    key.user_id,
                    key.name,
                    key.prefix,
                    key.secret_hash,
                    key.scopes,
                    key.expires_at.map(|v| v as i64),
                    key.last_used_at.map(|v| v as i64),
                    key.created_at as i64,
                    max as i64,
                ],
            )
            .map(|n| n > 0)
            .map_err(|e| format!("api-key persist failed: {e}"))
    }

    fn get(&self, id: &str) -> Result<Option<ApiKey>, String> {
        let guard = self
            .conn
            .lock()
            .map_err(|_| "api-key store lock poisoned".to_string())?;
        guard
            .query_row(
                &format!(
                    "SELECT id, user_id, name, prefix, secret_hash, scopes, expires_at, last_used_at, created_at
                     FROM {SQLITE_TABLE} WHERE id = ?1"
                ),
                rusqlite::params![id],
                row_to_key,
            )
            .optional()
            .map_err(|e| format!("api-key lookup failed: {e}"))
    }

    fn delete_owned(&self, id: &str, user_id: &str) -> Result<bool, String> {
        let guard = self
            .conn
            .lock()
            .map_err(|_| "api-key store lock poisoned".to_string())?;
        guard
            .execute(
                &format!("DELETE FROM {SQLITE_TABLE} WHERE id = ?1 AND user_id = ?2"),
                rusqlite::params![id, user_id],
            )
            .map(|n| n > 0)
            .map_err(|e| format!("api-key delete failed: {e}"))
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

    fn list_for_user(&self, user_id: &str) -> Result<Vec<ApiKey>, String> {
        let failed = |e: rusqlite::Error| format!("api-key list failed: {e}");
        let guard = self
            .conn
            .lock()
            .map_err(|_| "api-key store lock poisoned".to_string())?;
        let mut stmt = guard
            .prepare(&format!(
                "SELECT id, user_id, name, prefix, secret_hash, scopes, expires_at, last_used_at, created_at
                 FROM {SQLITE_TABLE} WHERE user_id = ?1 ORDER BY created_at DESC"
            ))
            .map_err(failed)?;
        let rows = stmt
            .query_map(rusqlite::params![user_id], row_to_key)
            .map_err(failed)?;
        rows.collect::<Result<_, _>>().map_err(failed)
    }

    fn touch(&self, id: &str, now: u64) {
        if let Ok(guard) = self.conn.lock() {
            let _ = guard.execute(
                &format!("UPDATE {SQLITE_TABLE} SET last_used_at = ?2 WHERE id = ?1"),
                rusqlite::params![id, now as i64],
            );
        }
    }
}

fn row_to_key(row: &rusqlite::Row<'_>) -> rusqlite::Result<ApiKey> {
    Ok(ApiKey {
        id: row.get(0)?,
        user_id: row.get(1)?,
        name: row.get(2)?,
        prefix: row.get(3)?,
        secret_hash: row.get(4)?,
        scopes: row.get(5)?,
        expires_at: row.get::<_, Option<i64>>(6)?.map(|v| v as u64),
        last_used_at: row.get::<_, Option<i64>>(7)?.map(|v| v as u64),
        created_at: row.get::<_, i64>(8)? as u64,
    })
}

// ---------------------------------------------------------------------------
// Postgres backend
// ---------------------------------------------------------------------------

pub use pg::PostgresApiKeyBackend;

mod pg {
    use super::*;
    use pylon_storage::pg_datastore::PgPool;

    pub struct PostgresApiKeyBackend {
        conn: std::sync::Arc<PgPool>,
    }

    impl PostgresApiKeyBackend {
        pub fn with_pool(conn: std::sync::Arc<PgPool>) -> Result<Self, String> {
            conn.create_schema(&format!(
                "CREATE TABLE IF NOT EXISTS {PG_TABLE} (
                        id TEXT PRIMARY KEY,
                        user_id TEXT NOT NULL,
                        name TEXT NOT NULL DEFAULT '',
                        prefix TEXT NOT NULL DEFAULT '',
                        secret_hash TEXT NOT NULL,
                        scopes TEXT,
                        expires_at BIGINT,
                        last_used_at BIGINT,
                        created_at BIGINT NOT NULL
                    );
                    CREATE INDEX IF NOT EXISTS {PG_TABLE}_user_idx ON {PG_TABLE}(user_id);"
            ))?;
            Ok(Self { conn })
        }
    }

    impl ApiKeyBackend for PostgresApiKeyBackend {
        fn put(&self, key: &ApiKey) -> Result<(), String> {
            self.conn
                .with_client(|c| {
                    c.execute(
                        &format!(
                            "INSERT INTO {PG_TABLE}
                               (id, user_id, name, prefix, secret_hash, scopes, expires_at, last_used_at, created_at)
                             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
                             ON CONFLICT (id) DO UPDATE SET
                               name = EXCLUDED.name,
                               prefix = EXCLUDED.prefix,
                               secret_hash = EXCLUDED.secret_hash,
                               scopes = EXCLUDED.scopes,
                               expires_at = EXCLUDED.expires_at,
                               last_used_at = EXCLUDED.last_used_at"
                        ),
                        &[
                            &key.id,
                            &key.user_id,
                            &key.name,
                            &key.prefix,
                            &key.secret_hash,
                            &key.scopes,
                            &key.expires_at.map(|v| v as i64),
                            &key.last_used_at.map(|v| v as i64),
                            &(key.created_at as i64),
                        ],
                    )
                })
                .map_err(|e| format!("api-key persist failed: {e}"))?;
            Ok(())
        }

        fn put_within_limit(&self, key: &ApiKey, max: usize) -> Result<bool, String> {
            self.conn
                .with_client(|c| -> Result<bool, postgres::Error> {
                    // Read committed: the count sees the keys committed while
                    // this request waited for the lock.
                    let mut tx = c
                        .build_transaction()
                        .isolation_level(postgres::IsolationLevel::ReadCommitted)
                        .start()?;
                    // Requests that create a key for the same user wait for
                    // each other here, on every machine.
                    tx.execute(
                        "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
                        &[&format!("{PG_TABLE}:{}", key.user_id)],
                    )?;
                    let stored = tx.execute(
                        &format!(
                            "INSERT INTO {PG_TABLE}
                               (id, user_id, name, prefix, secret_hash, scopes, expires_at, last_used_at, created_at)
                             SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9
                             WHERE (SELECT COUNT(*) FROM {PG_TABLE} WHERE user_id = $2) < $10"
                        ),
                        &[
                            &key.id,
                            &key.user_id,
                            &key.name,
                            &key.prefix,
                            &key.secret_hash,
                            &key.scopes,
                            &key.expires_at.map(|v| v as i64),
                            &key.last_used_at.map(|v| v as i64),
                            &(key.created_at as i64),
                            &(max as i64),
                        ],
                    )?;
                    tx.commit()?;
                    Ok(stored > 0)
                })
                .map_err(|e| format!("api-key persist failed: {e}"))
        }

        fn get(&self, id: &str) -> Result<Option<ApiKey>, String> {
            let row = self.conn.with_client(|c| {
                c.query_opt(
                    &format!(
                        "SELECT id, user_id, name, prefix, secret_hash, scopes, expires_at, last_used_at, created_at
                         FROM {PG_TABLE} WHERE id = $1"
                    ),
                    &[&id],
                )
            })?;
            Ok(row.map(|r| pg_row_to_key(&r)))
        }

        fn delete_owned(&self, id: &str, user_id: &str) -> Result<bool, String> {
            let deleted = self.conn.with_client(|c| {
                c.execute(
                    &format!("DELETE FROM {PG_TABLE} WHERE id = $1 AND user_id = $2"),
                    &[&id, &user_id],
                )
            })?;
            Ok(deleted > 0)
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

        fn list_for_user(&self, user_id: &str) -> Result<Vec<ApiKey>, String> {
            let rows = self.conn.with_client(|c| {
                c.query(
                    &format!(
                        "SELECT id, user_id, name, prefix, secret_hash, scopes, expires_at, last_used_at, created_at
                         FROM {PG_TABLE} WHERE user_id = $1 ORDER BY created_at DESC"
                    ),
                    &[&user_id],
                )
            })?;
            Ok(rows.iter().map(pg_row_to_key).collect())
        }

        fn touch(&self, id: &str, now: u64) {
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    &format!("UPDATE {PG_TABLE} SET last_used_at = $2 WHERE id = $1"),
                    &[&id, &(now as i64)],
                )
            }) {
                tracing::warn!("[pg] api-key touch failed: {e}");
            }
        }
    }

    fn pg_row_to_key(row: &postgres::Row) -> ApiKey {
        ApiKey {
            id: row.get(0),
            user_id: row.get(1),
            name: row.get(2),
            prefix: row.get(3),
            secret_hash: row.get(4),
            scopes: row.get(5),
            expires_at: row.get::<_, Option<i64>>(6).map(|v| v as u64),
            last_used_at: row.get::<_, Option<i64>>(7).map(|v| v as u64),
            created_at: row.get::<_, i64>(8) as u64,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_roundtrip() {
        let backend = SqliteApiKeyBackend::in_memory().unwrap();
        let key = ApiKey {
            id: "key_test".into(),
            user_id: "user_1".into(),
            name: "ci".into(),
            prefix: "pk.key_test.…".into(),
            secret_hash: "$argon2id$...".into(),
            scopes: Some("read".into()),
            expires_at: Some(123),
            last_used_at: None,
            created_at: 100,
        };
        backend.put(&key).expect("put");
        let got = backend.get("key_test").unwrap().unwrap();
        assert_eq!(got.user_id, "user_1");
        assert_eq!(got.name, "ci");
        assert_eq!(got.scopes.as_deref(), Some("read"));
        assert_eq!(got.expires_at, Some(123));
        // touch updates last_used_at
        backend.touch("key_test", 999);
        assert_eq!(
            backend.get("key_test").unwrap().unwrap().last_used_at,
            Some(999)
        );
        assert_eq!(backend.delete_owned("key_test", "user_2"), Ok(false));
        assert_eq!(backend.delete_owned("key_test", "user_1"), Ok(true));
        assert!(backend.get("key_test").unwrap().is_none());
    }

    /// A broken store is not an empty one: a delete that did not happen must
    /// not look like one.
    #[test]
    fn a_failed_statement_is_an_error() {
        let backend = SqliteApiKeyBackend::in_memory().unwrap();
        let conn = backend.conn.lock().unwrap();
        conn.execute_batch(&format!("DROP TABLE {SQLITE_TABLE}"))
            .unwrap();
        drop(conn);
        assert!(backend.get("k").is_err());
        assert!(backend.delete_owned("k", "u").is_err());
        assert!(backend.list_for_user("u").is_err());
        let store = pylon_auth::api_key::ApiKeyStore::with_backend(Box::new(backend));
        assert!(store.revoke("k", "u").is_err());
    }

    #[test]
    fn sqlite_list_for_user_orders_newest_first() {
        let backend = SqliteApiKeyBackend::in_memory().unwrap();
        for (i, name) in ["a", "b", "c"].iter().enumerate() {
            backend
                .put(&ApiKey {
                    id: format!("key_{i}"),
                    user_id: "u".into(),
                    name: name.to_string(),
                    prefix: "p".into(),
                    secret_hash: "h".into(),
                    scopes: None,
                    expires_at: None,
                    last_used_at: None,
                    created_at: 100 + i as u64,
                })
                .expect("put");
        }
        let list = backend.list_for_user("u").unwrap();
        // Newest first → "c", "b", "a"
        let names: Vec<_> = list.iter().map(|k| k.name.clone()).collect();
        assert_eq!(names, vec!["c", "b", "a"]);
    }
}
