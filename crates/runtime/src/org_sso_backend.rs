//! Persistent backends for `pylon_auth::org_sso::OrgSsoStore`. Two
//! tables per backend:
//!
//! - `_pylon_org_sso` — one row per org with the IdP config + cached
//!   discovery endpoints.
//! - `_pylon_org_sso_state` — short-lived state tokens (10-minute TTL,
//!   GC'd opportunistically).
//!
//! Email domains are stored as a JSON array on the config row. See
//! `crate::sso_domain_claims` for how a domain belongs to one org at a time.

use std::sync::{Arc, Mutex};

use pylon_auth::org_sso::{
    DomainConflictError, OrgSsoConfig, OrgSsoStateRecord, OrgSsoStore, SsoStoreError,
    STATE_TTL_SECS,
};
use rusqlite::Connection;

use crate::sso_domain_claims;

const SQLITE_CONFIG: &str = "_pylon_org_sso";
const SQLITE_STATE: &str = "_pylon_org_sso_state";
const PG_CONFIG: &str = "_pylon_org_sso";
const PG_STATE: &str = "_pylon_org_sso_state";

fn storage(e: rusqlite::Error) -> SsoStoreError {
    SsoStoreError::Storage(e.to_string())
}

// ---------------------------------------------------------------------------
// SQLite
// ---------------------------------------------------------------------------

pub struct SqliteOrgSsoBackend {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteOrgSsoBackend {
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
            "CREATE TABLE IF NOT EXISTS {SQLITE_CONFIG} (
                org_id TEXT PRIMARY KEY,
                issuer_url TEXT NOT NULL,
                client_id TEXT NOT NULL,
                client_secret_sealed TEXT NOT NULL,
                default_role TEXT NOT NULL,
                email_domains_json TEXT NOT NULL DEFAULT '[]',
                authorization_endpoint TEXT NOT NULL,
                token_endpoint TEXT NOT NULL,
                userinfo_endpoint TEXT NOT NULL,
                jwks_uri TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS {SQLITE_STATE} (
                state TEXT PRIMARY KEY,
                org_id TEXT NOT NULL,
                pkce_verifier TEXT NOT NULL,
                nonce TEXT NOT NULL DEFAULT '',
                callback_url TEXT NOT NULL,
                error_callback_url TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS {SQLITE_STATE}_created_idx
                ON {SQLITE_STATE}(created_at);"
        ))
        .map_err(|e| format!("init schema: {e}"))?;
        // Idempotent additive migration for the `nonce` column
        // introduced after the table existed in the wild. SQLite's
        // ALTER TABLE … ADD COLUMN is one-shot only on tables that
        // don't already have it; ignore the error on the second call.
        let _ = conn.execute_batch(&format!(
            "ALTER TABLE {SQLITE_STATE} ADD COLUMN nonce TEXT NOT NULL DEFAULT ''"
        ));
        // The guest that started the flow (OrgSsoStateRecord::guest_binding).
        let _ = conn.execute_batch(&format!(
            "ALTER TABLE {SQLITE_STATE} ADD COLUMN guest_binding TEXT"
        ));
        // The browser that started the flow (OrgSsoStateRecord::browser_binding).
        let _ = conn.execute_batch(&format!(
            "ALTER TABLE {SQLITE_STATE} ADD COLUMN browser_binding TEXT"
        ));
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}

impl OrgSsoStore for SqliteOrgSsoBackend {
    fn get(&self, org_id: &str) -> Option<OrgSsoConfig> {
        let c = self.conn.lock().ok()?;
        let mut stmt = c
            .prepare(&format!(
                "SELECT org_id, issuer_url, client_id, client_secret_sealed,
                        default_role, email_domains_json, authorization_endpoint,
                        token_endpoint, userinfo_endpoint, jwks_uri,
                        created_at, updated_at
                 FROM {SQLITE_CONFIG} WHERE org_id = ?1"
            ))
            .ok()?;
        stmt.query_row(rusqlite::params![org_id], row_to_config)
            .ok()
    }

    fn upsert_releasing(
        &self,
        config: OrgSsoConfig,
        release: &[DomainConflictError],
    ) -> Result<(), SsoStoreError> {
        let mut c = self
            .conn
            .lock()
            .map_err(|_| SsoStoreError::Storage("the store is unusable".into()))?;
        let tx = c
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(storage)?;
        sso_domain_claims::settle_sqlite(
            &tx,
            SQLITE_CONFIG,
            &config.org_id,
            &config.email_domains,
            release,
        )?;
        let domains = serde_json::to_string(&config.email_domains).unwrap_or_else(|_| "[]".into());
        tx.execute(
            &format!(
                "INSERT INTO {SQLITE_CONFIG}
                   (org_id, issuer_url, client_id, client_secret_sealed,
                    default_role, email_domains_json, authorization_endpoint,
                    token_endpoint, userinfo_endpoint, jwks_uri,
                    created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(org_id) DO UPDATE SET
                   issuer_url = excluded.issuer_url,
                   client_id = excluded.client_id,
                   client_secret_sealed = excluded.client_secret_sealed,
                   default_role = excluded.default_role,
                   email_domains_json = excluded.email_domains_json,
                   authorization_endpoint = excluded.authorization_endpoint,
                   token_endpoint = excluded.token_endpoint,
                   userinfo_endpoint = excluded.userinfo_endpoint,
                   jwks_uri = excluded.jwks_uri,
                   updated_at = excluded.updated_at"
            ),
            rusqlite::params![
                config.org_id,
                config.issuer_url,
                config.client_id,
                config.client_secret_sealed,
                config.default_role,
                domains,
                config.authorization_endpoint,
                config.token_endpoint,
                config.userinfo_endpoint,
                config.jwks_uri,
                config.created_at as i64,
                config.updated_at as i64,
            ],
        )
        .map_err(storage)?;
        tx.commit().map_err(storage)
    }

    fn delete(&self, org_id: &str) -> Result<bool, String> {
        let c = self.conn.lock().map_err(|_| "the store is unusable")?;
        c.execute(
            &format!("DELETE FROM {SQLITE_CONFIG} WHERE org_id = ?1"),
            rusqlite::params![org_id],
        )
        .map(|n| n > 0)
        .map_err(|e| e.to_string())
    }

    fn find_by_email_domain(&self, domain: &str) -> Option<String> {
        let c = self.conn.lock().ok()?;
        sso_domain_claims::find_sqlite(&c, SQLITE_CONFIG, domain)
            .map_err(|e| tracing::warn!("[org-sso] domain lookup failed: {e}"))
            .ok()?
    }

    fn save_state(&self, record: OrgSsoStateRecord) {
        if let Ok(c) = self.conn.lock() {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let _ = c.execute(
                &format!("DELETE FROM {SQLITE_STATE} WHERE created_at < ?1"),
                rusqlite::params![now - STATE_TTL_SECS as i64],
            );
            let _ = c.execute(
                &format!(
                    "INSERT INTO {SQLITE_STATE}
                       (state, org_id, pkce_verifier, nonce, callback_url, error_callback_url, created_at, guest_binding, browser_binding)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT(state) DO NOTHING"
                ),
                rusqlite::params![
                    record.state,
                    record.org_id,
                    record.pkce_verifier,
                    record.nonce,
                    record.callback_url,
                    record.error_callback_url,
                    record.created_at as i64,
                    record.guest_binding,
                    record.browser_binding,
                ],
            );
        }
    }

    fn take_state(&self, state: &str, expected_org_id: &str) -> Option<OrgSsoStateRecord> {
        let c = self.conn.lock().ok()?;
        let mut stmt = c
            .prepare(&format!(
                "SELECT state, org_id, pkce_verifier, nonce, callback_url, error_callback_url, created_at, guest_binding, browser_binding
                 FROM {SQLITE_STATE} WHERE state = ?1"
            ))
            .ok()?;
        let record: OrgSsoStateRecord = stmt
            .query_row(rusqlite::params![state], state_row_to_record)
            .ok()?;
        if record.org_id != expected_org_id {
            // Cross-org replay attempt: leave the row in place (so the
            // legitimate flow still works) and return None.
            return None;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if now.saturating_sub(record.created_at) >= STATE_TTL_SECS {
            let _ = c.execute(
                &format!("DELETE FROM {SQLITE_STATE} WHERE state = ?1"),
                rusqlite::params![state],
            );
            return None;
        }
        let _ = c.execute(
            &format!("DELETE FROM {SQLITE_STATE} WHERE state = ?1"),
            rusqlite::params![state],
        );
        Some(record)
    }
}

fn row_to_config(row: &rusqlite::Row<'_>) -> rusqlite::Result<OrgSsoConfig> {
    let domains_json: String = row.get(5)?;
    let email_domains: Vec<String> = serde_json::from_str(&domains_json).unwrap_or_default();
    Ok(OrgSsoConfig {
        org_id: row.get(0)?,
        issuer_url: row.get(1)?,
        client_id: row.get(2)?,
        client_secret_sealed: row.get(3)?,
        default_role: row.get(4)?,
        email_domains,
        authorization_endpoint: row.get(6)?,
        token_endpoint: row.get(7)?,
        userinfo_endpoint: row.get(8)?,
        jwks_uri: row.get(9)?,
        created_at: row.get::<_, i64>(10)? as u64,
        updated_at: row.get::<_, i64>(11)? as u64,
    })
}

fn state_row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<OrgSsoStateRecord> {
    Ok(OrgSsoStateRecord {
        state: row.get(0)?,
        org_id: row.get(1)?,
        pkce_verifier: row.get(2)?,
        nonce: row.get(3)?,
        callback_url: row.get(4)?,
        error_callback_url: row.get(5)?,
        created_at: row.get::<_, i64>(6)? as u64,
        guest_binding: row.get(7)?,
        browser_binding: row.get(8)?,
    })
}

// ---------------------------------------------------------------------------
// Postgres
// ---------------------------------------------------------------------------

pub use pg::PostgresOrgSsoBackend;

mod pg {
    use super::*;
    use pylon_storage::pg_datastore::PgPool;

    pub struct PostgresOrgSsoBackend {
        conn: std::sync::Arc<PgPool>,
    }

    impl PostgresOrgSsoBackend {
        pub fn with_pool(conn: std::sync::Arc<PgPool>) -> Result<Self, String> {
            conn.create_schema(&format!(
                "CREATE TABLE IF NOT EXISTS {PG_CONFIG} (
                        org_id TEXT PRIMARY KEY,
                        issuer_url TEXT NOT NULL,
                        client_id TEXT NOT NULL,
                        client_secret_sealed TEXT NOT NULL,
                        default_role TEXT NOT NULL,
                        email_domains_json TEXT NOT NULL DEFAULT '[]',
                        authorization_endpoint TEXT NOT NULL,
                        token_endpoint TEXT NOT NULL,
                        userinfo_endpoint TEXT NOT NULL,
                        jwks_uri TEXT NOT NULL,
                        created_at BIGINT NOT NULL,
                        updated_at BIGINT NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS {PG_STATE} (
                        state TEXT PRIMARY KEY,
                        org_id TEXT NOT NULL,
                        pkce_verifier TEXT NOT NULL,
                        nonce TEXT NOT NULL DEFAULT '',
                        callback_url TEXT NOT NULL,
                        error_callback_url TEXT NOT NULL,
                        created_at BIGINT NOT NULL
                    );
                    CREATE INDEX IF NOT EXISTS {PG_STATE}_created_idx
                        ON {PG_STATE}(created_at);
                    -- Idempotent additive migration for nonce column.
                    ALTER TABLE {PG_STATE}
                        ADD COLUMN IF NOT EXISTS nonce TEXT NOT NULL DEFAULT '';
                    ALTER TABLE {PG_STATE}
                        ADD COLUMN IF NOT EXISTS guest_binding TEXT;
                    ALTER TABLE {PG_STATE}
                        ADD COLUMN IF NOT EXISTS browser_binding TEXT;"
            ))?;
            Ok(Self { conn })
        }
    }

    impl OrgSsoStore for PostgresOrgSsoBackend {
        fn get(&self, org_id: &str) -> Option<OrgSsoConfig> {
            match self.conn.with_client(|c| {
                c.query_opt(
                    &format!(
                        "SELECT org_id, issuer_url, client_id, client_secret_sealed,
                                default_role, email_domains_json, authorization_endpoint,
                                token_endpoint, userinfo_endpoint, jwks_uri,
                                created_at, updated_at
                         FROM {PG_CONFIG} WHERE org_id = $1"
                    ),
                    &[&org_id],
                )
            }) {
                Ok(row) => row.map(|r| pg_row_to_config(&r)),
                Err(e) => {
                    tracing::warn!("[pg] org-sso get failed: {e}");
                    None
                }
            }
        }

        fn upsert_releasing(
            &self,
            config: OrgSsoConfig,
            release: &[DomainConflictError],
        ) -> Result<(), SsoStoreError> {
            let domains =
                serde_json::to_string(&config.email_domains).unwrap_or_else(|_| "[]".into());
            let outcome = self.conn.with_client(|c| {
                let mut tx = c
                    .build_transaction()
                    .isolation_level(postgres::IsolationLevel::ReadCommitted)
                    .start()?;
                if let Err(conflict) = sso_domain_claims::settle_pg(
                    &mut tx,
                    PG_CONFIG,
                    &config.org_id,
                    &config.email_domains,
                    release,
                )? {
                    return Ok(Err(conflict));
                }
                tx.execute(
                    &format!(
                        "INSERT INTO {PG_CONFIG}
                           (org_id, issuer_url, client_id, client_secret_sealed,
                            default_role, email_domains_json, authorization_endpoint,
                            token_endpoint, userinfo_endpoint, jwks_uri,
                            created_at, updated_at)
                         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
                         ON CONFLICT(org_id) DO UPDATE SET
                           issuer_url = EXCLUDED.issuer_url,
                           client_id = EXCLUDED.client_id,
                           client_secret_sealed = EXCLUDED.client_secret_sealed,
                           default_role = EXCLUDED.default_role,
                           email_domains_json = EXCLUDED.email_domains_json,
                           authorization_endpoint = EXCLUDED.authorization_endpoint,
                           token_endpoint = EXCLUDED.token_endpoint,
                           userinfo_endpoint = EXCLUDED.userinfo_endpoint,
                           jwks_uri = EXCLUDED.jwks_uri,
                           updated_at = EXCLUDED.updated_at"
                    ),
                    &[
                        &config.org_id,
                        &config.issuer_url,
                        &config.client_id,
                        &config.client_secret_sealed,
                        &config.default_role,
                        &domains,
                        &config.authorization_endpoint,
                        &config.token_endpoint,
                        &config.userinfo_endpoint,
                        &config.jwks_uri,
                        &(config.created_at as i64),
                        &(config.updated_at as i64),
                    ],
                )?;
                tx.commit()?;
                Ok(Ok(()))
            });
            match outcome {
                Ok(saved) => saved.map_err(SsoStoreError::DomainClaimed),
                Err(e) => Err(SsoStoreError::Storage(e.to_string())),
            }
        }

        fn delete(&self, org_id: &str) -> Result<bool, String> {
            self.conn
                .with_client(|c| {
                    c.execute(
                        &format!("DELETE FROM {PG_CONFIG} WHERE org_id = $1"),
                        &[&org_id],
                    )
                })
                .map(|n| n > 0)
                .map_err(|e| e.to_string())
        }

        fn find_by_email_domain(&self, domain: &str) -> Option<String> {
            self.conn
                .with_client(|c| sso_domain_claims::find_pg(c, PG_CONFIG, domain))
                .map_err(|e| tracing::warn!("[pg] org-sso domain lookup failed: {e}"))
                .ok()?
        }

        fn save_state(&self, record: OrgSsoStateRecord) {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    &format!("DELETE FROM {PG_STATE} WHERE created_at < $1"),
                    &[&(now - STATE_TTL_SECS as i64)],
                )?;
                c.execute(
                    &format!(
                        "INSERT INTO {PG_STATE}
                           (state, org_id, pkce_verifier, nonce, callback_url, error_callback_url, created_at, guest_binding, browser_binding)
                         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
                         ON CONFLICT(state) DO NOTHING"
                    ),
                    &[
                        &record.state,
                        &record.org_id,
                        &record.pkce_verifier,
                        &record.nonce,
                        &record.callback_url,
                        &record.error_callback_url,
                        &(record.created_at as i64),
                        &record.guest_binding,
                        &record.browser_binding,
                    ],
                )
            }) {
                tracing::warn!("[pg] org-sso save_state failed: {e}");
            }
        }

        fn take_state(&self, state: &str, expected_org_id: &str) -> Option<OrgSsoStateRecord> {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            match self.conn.with_client(|c| {
                let Some(row) = c.query_opt(
                    &format!(
                        "SELECT state, org_id, pkce_verifier, nonce, callback_url, error_callback_url, created_at, guest_binding, browser_binding
                         FROM {PG_STATE} WHERE state = $1"
                    ),
                    &[&state],
                )?
                else {
                    return Ok(None);
                };
                let record = pg_state_row_to_record(&row);
                if record.org_id != expected_org_id {
                    // Cross-org replay attempt: leave the row in place (so
                    // the legitimate flow still works) and return None.
                    return Ok(None);
                }
                if now.saturating_sub(record.created_at) >= STATE_TTL_SECS {
                    c.execute(
                        &format!("DELETE FROM {PG_STATE} WHERE state = $1"),
                        &[&state],
                    )?;
                    return Ok(None);
                }
                c.execute(
                    &format!("DELETE FROM {PG_STATE} WHERE state = $1"),
                    &[&state],
                )?;
                Ok(Some(record))
            }) {
                Ok(record) => record,
                Err(e) => {
                    tracing::warn!("[pg] org-sso take_state failed: {e}");
                    None
                }
            }
        }
    }

    fn pg_row_to_config(row: &postgres::Row) -> OrgSsoConfig {
        let domains_json: String = row.get(5);
        let email_domains: Vec<String> = serde_json::from_str(&domains_json).unwrap_or_default();
        OrgSsoConfig {
            org_id: row.get(0),
            issuer_url: row.get(1),
            client_id: row.get(2),
            client_secret_sealed: row.get(3),
            default_role: row.get(4),
            email_domains,
            authorization_endpoint: row.get(6),
            token_endpoint: row.get(7),
            userinfo_endpoint: row.get(8),
            jwks_uri: row.get(9),
            created_at: row.get::<_, i64>(10) as u64,
            updated_at: row.get::<_, i64>(11) as u64,
        }
    }

    fn pg_state_row_to_record(row: &postgres::Row) -> OrgSsoStateRecord {
        OrgSsoStateRecord {
            state: row.get(0),
            org_id: row.get(1),
            pkce_verifier: row.get(2),
            nonce: row.get(3),
            callback_url: row.get(4),
            error_callback_url: row.get(5),
            created_at: row.get::<_, i64>(6) as u64,
            guest_binding: row.get(7),
            browser_binding: row.get(8),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> SqliteOrgSsoBackend {
        SqliteOrgSsoBackend::in_memory().unwrap()
    }

    fn config(org: &str, domains: Vec<&str>) -> OrgSsoConfig {
        OrgSsoConfig {
            org_id: org.into(),
            issuer_url: "https://acme.okta.com".into(),
            client_id: "client_abc".into(),
            client_secret_sealed: "plain:shh".into(),
            default_role: "Member".into(),
            email_domains: domains.into_iter().map(String::from).collect(),
            authorization_endpoint: "https://acme.okta.com/oauth2/v1/authorize".into(),
            token_endpoint: "https://acme.okta.com/oauth2/v1/token".into(),
            userinfo_endpoint: "https://acme.okta.com/oauth2/v1/userinfo".into(),
            jwks_uri: "https://acme.okta.com/oauth2/v1/keys".into(),
            created_at: 100,
            updated_at: 100,
        }
    }

    #[test]
    fn round_trip_upsert_get() {
        let s = store();
        s.upsert(config("acme", vec!["acme.com"])).unwrap();
        let got = s.get("acme").unwrap();
        assert_eq!(got.client_id, "client_abc");
        assert_eq!(got.email_domains, vec!["acme.com".to_string()]);
    }

    #[test]
    fn upsert_replaces_on_conflict() {
        let s = store();
        s.upsert(config("acme", vec!["old.com"])).unwrap();
        let mut updated = config("acme", vec!["new.com"]);
        updated.client_id = "client_xyz".into();
        updated.updated_at = 200;
        s.upsert(updated).unwrap();
        let got = s.get("acme").unwrap();
        assert_eq!(got.client_id, "client_xyz");
        assert_eq!(got.email_domains, vec!["new.com".to_string()]);
        assert_eq!(got.updated_at, 200);
    }

    #[test]
    fn find_by_email_domain_walks_rows() {
        let s = store();
        s.upsert(config("acme", vec!["acme.com", "acme.io"]))
            .unwrap();
        s.upsert(config("globex", vec!["globex.com"])).unwrap();
        assert_eq!(s.find_by_email_domain("ACME.IO").as_deref(), Some("acme"));
        assert_eq!(
            s.find_by_email_domain("globex.com").as_deref(),
            Some("globex")
        );
        assert_eq!(s.find_by_email_domain("nobody.com"), None);
    }

    #[test]
    fn delete_removes_row() {
        let s = store();
        s.upsert(config("acme", vec![])).unwrap();
        assert_eq!(s.delete("acme"), Ok(true));
        assert!(s.get("acme").is_none());
        assert_eq!(s.delete("acme"), Ok(false));
    }

    #[test]
    fn state_round_trip_and_replay_blocked() {
        let s = store();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let rec = OrgSsoStateRecord {
            state: "tok_1".into(),
            org_id: "acme".into(),
            pkce_verifier: "v".into(),
            nonce: "n_test".into(),
            callback_url: "https://app/cb".into(),
            error_callback_url: "https://app/err".into(),
            created_at: now,
            guest_binding: None,
            browser_binding: Some("b1".into()),
        };
        s.save_state(rec);
        let got = s.take_state("tok_1", "acme").unwrap();
        assert_eq!(got.pkce_verifier, "v");
        assert_eq!(got.browser_binding.as_deref(), Some("b1"));
        // Single-use: second take returns None.
        assert!(s.take_state("tok_1", "acme").is_none());
    }

    #[test]
    fn state_take_rejects_wrong_org() {
        let s = store();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        s.save_state(OrgSsoStateRecord {
            state: "tok_2".into(),
            org_id: "acme".into(),
            pkce_verifier: "v".into(),
            nonce: "n_test".into(),
            callback_url: "u".into(),
            error_callback_url: "u".into(),
            created_at: now,
            guest_binding: None,
            browser_binding: Some("b1".into()),
        });
        assert!(s.take_state("tok_2", "evil").is_none());
        // Legit org can still consume.
        assert!(s.take_state("tok_2", "acme").is_some());
    }
}
