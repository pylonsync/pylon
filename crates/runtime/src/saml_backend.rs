//! SQLite + Postgres backends for `pylon_auth::saml::SamlStore`.
//! Two tables per backend, mirroring the org_sso layout:
//!
//! - `_pylon_org_saml` — one row per org with the IdP config + cached
//!   email-domain index (stored as JSON text).
//! - `_pylon_org_saml_state` — short-lived AuthnRequest state tokens
//!   (10-minute TTL, GC'd opportunistically on every save).

use std::sync::{Arc, Mutex};

use pylon_auth::org_sso::{DomainConflictError, SsoStoreError};
use pylon_auth::saml::{SamlConfig, SamlStateRecord, SamlStore, SAML_STATE_TTL_SECS};
use rusqlite::Connection;

use crate::sso_domain_claims;

const SQLITE_CONFIG: &str = "_pylon_org_saml";
const SQLITE_STATE: &str = "_pylon_org_saml_state";
const PG_CONFIG: &str = "_pylon_org_saml";
const PG_STATE: &str = "_pylon_org_saml_state";

fn storage(e: rusqlite::Error) -> SsoStoreError {
    SsoStoreError::Storage(e.to_string())
}

// ---------------------------------------------------------------------------
// SQLite
// ---------------------------------------------------------------------------

pub struct SqliteSamlBackend {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteSamlBackend {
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
                idp_entity_id TEXT NOT NULL,
                idp_sso_url TEXT NOT NULL,
                idp_x509_cert_pem TEXT NOT NULL,
                default_role TEXT NOT NULL,
                email_domains_json TEXT NOT NULL DEFAULT '[]',
                email_attribute TEXT NOT NULL,
                name_attribute TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS {SQLITE_STATE} (
                relay_state TEXT PRIMARY KEY,
                org_id TEXT NOT NULL,
                request_id TEXT NOT NULL,
                callback_url TEXT NOT NULL,
                error_callback_url TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS {SQLITE_STATE}_created_idx
                ON {SQLITE_STATE}(created_at);"
        ))
        .map_err(|e| format!("init schema: {e}"))?;
        // The guest that started the flow (SamlStateRecord::guest_binding).
        let _ = conn.execute_batch(&format!(
            "ALTER TABLE {SQLITE_STATE} ADD COLUMN guest_binding TEXT"
        ));
        // The browser that started the flow (SamlStateRecord::browser_binding).
        let _ = conn.execute_batch(&format!(
            "ALTER TABLE {SQLITE_STATE} ADD COLUMN browser_binding TEXT"
        ));
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}

impl SamlStore for SqliteSamlBackend {
    fn get(&self, org_id: &str) -> Option<SamlConfig> {
        let c = self.conn.lock().ok()?;
        let mut stmt = c
            .prepare(&format!(
                "SELECT org_id, idp_entity_id, idp_sso_url, idp_x509_cert_pem,
                        default_role, email_domains_json, email_attribute,
                        name_attribute, created_at, updated_at
                 FROM {SQLITE_CONFIG} WHERE org_id = ?1"
            ))
            .ok()?;
        stmt.query_row(rusqlite::params![org_id], row_to_config)
            .ok()
    }

    fn upsert_releasing(
        &self,
        config: SamlConfig,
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
                   (org_id, idp_entity_id, idp_sso_url, idp_x509_cert_pem,
                    default_role, email_domains_json, email_attribute,
                    name_attribute, created_at, updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
                 ON CONFLICT(org_id) DO UPDATE SET
                   idp_entity_id = excluded.idp_entity_id,
                   idp_sso_url = excluded.idp_sso_url,
                   idp_x509_cert_pem = excluded.idp_x509_cert_pem,
                   default_role = excluded.default_role,
                   email_domains_json = excluded.email_domains_json,
                   email_attribute = excluded.email_attribute,
                   name_attribute = excluded.name_attribute,
                   updated_at = excluded.updated_at"
            ),
            rusqlite::params![
                config.org_id,
                config.idp_entity_id,
                config.idp_sso_url,
                config.idp_x509_cert_pem,
                config.default_role,
                domains,
                config.email_attribute,
                config.name_attribute,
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
            .map_err(|e| tracing::warn!("[saml] domain lookup failed: {e}"))
            .ok()?
    }

    fn save_state(&self, record: SamlStateRecord) {
        if let Ok(c) = self.conn.lock() {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let _ = c.execute(
                &format!("DELETE FROM {SQLITE_STATE} WHERE created_at < ?1"),
                rusqlite::params![now - SAML_STATE_TTL_SECS as i64],
            );
            let _ = c.execute(
                &format!(
                    "INSERT INTO {SQLITE_STATE}
                       (relay_state, org_id, request_id, callback_url, error_callback_url, created_at, guest_binding, browser_binding)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
                     ON CONFLICT(relay_state) DO NOTHING"
                ),
                rusqlite::params![
                    record.relay_state,
                    record.org_id,
                    record.request_id,
                    record.callback_url,
                    record.error_callback_url,
                    record.created_at as i64,
                    record.guest_binding,
                    record.browser_binding,
                ],
            );
        }
    }

    fn take_state(&self, relay_state: &str, expected_org_id: &str) -> Option<SamlStateRecord> {
        let c = self.conn.lock().ok()?;
        let mut stmt = c
            .prepare(&format!(
                "SELECT relay_state, org_id, request_id, callback_url, error_callback_url, created_at, guest_binding, browser_binding
                 FROM {SQLITE_STATE} WHERE relay_state = ?1"
            ))
            .ok()?;
        let record: SamlStateRecord = stmt
            .query_row(rusqlite::params![relay_state], state_row_to_record)
            .ok()?;
        if record.org_id != expected_org_id {
            return None;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if now.saturating_sub(record.created_at) >= SAML_STATE_TTL_SECS {
            let _ = c.execute(
                &format!("DELETE FROM {SQLITE_STATE} WHERE relay_state = ?1"),
                rusqlite::params![relay_state],
            );
            return None;
        }
        let _ = c.execute(
            &format!("DELETE FROM {SQLITE_STATE} WHERE relay_state = ?1"),
            rusqlite::params![relay_state],
        );
        Some(record)
    }
}

fn row_to_config(row: &rusqlite::Row<'_>) -> rusqlite::Result<SamlConfig> {
    let domains_json: String = row.get(5)?;
    let email_domains: Vec<String> = serde_json::from_str(&domains_json).unwrap_or_default();
    Ok(SamlConfig {
        org_id: row.get(0)?,
        idp_entity_id: row.get(1)?,
        idp_sso_url: row.get(2)?,
        idp_x509_cert_pem: row.get(3)?,
        default_role: row.get(4)?,
        email_domains,
        email_attribute: row.get(6)?,
        name_attribute: row.get(7)?,
        created_at: row.get::<_, i64>(8)? as u64,
        updated_at: row.get::<_, i64>(9)? as u64,
    })
}

fn state_row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<SamlStateRecord> {
    Ok(SamlStateRecord {
        relay_state: row.get(0)?,
        org_id: row.get(1)?,
        request_id: row.get(2)?,
        callback_url: row.get(3)?,
        error_callback_url: row.get(4)?,
        created_at: row.get::<_, i64>(5)? as u64,
        guest_binding: row.get(6)?,
        browser_binding: row.get(7)?,
    })
}

// ---------------------------------------------------------------------------
// Postgres
// ---------------------------------------------------------------------------

pub use pg::PostgresSamlBackend;

mod pg {
    use super::*;
    use pylon_storage::pg_datastore::PgPool;

    pub struct PostgresSamlBackend {
        conn: std::sync::Arc<PgPool>,
    }

    impl PostgresSamlBackend {
        pub fn with_pool(conn: std::sync::Arc<PgPool>) -> Result<Self, String> {
            conn.create_schema(&format!(
                "CREATE TABLE IF NOT EXISTS {PG_CONFIG} (
                        org_id TEXT PRIMARY KEY,
                        idp_entity_id TEXT NOT NULL,
                        idp_sso_url TEXT NOT NULL,
                        idp_x509_cert_pem TEXT NOT NULL,
                        default_role TEXT NOT NULL,
                        email_domains_json TEXT NOT NULL DEFAULT '[]',
                        email_attribute TEXT NOT NULL,
                        name_attribute TEXT,
                        created_at BIGINT NOT NULL,
                        updated_at BIGINT NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS {PG_STATE} (
                        relay_state TEXT PRIMARY KEY,
                        org_id TEXT NOT NULL,
                        request_id TEXT NOT NULL,
                        callback_url TEXT NOT NULL,
                        error_callback_url TEXT NOT NULL,
                        created_at BIGINT NOT NULL
                    );
                    CREATE INDEX IF NOT EXISTS {PG_STATE}_created_idx
                        ON {PG_STATE}(created_at);
                    ALTER TABLE {PG_STATE} ADD COLUMN IF NOT EXISTS guest_binding TEXT;
                    ALTER TABLE {PG_STATE} ADD COLUMN IF NOT EXISTS browser_binding TEXT;"
            ))?;
            Ok(Self { conn })
        }
    }

    impl SamlStore for PostgresSamlBackend {
        fn get(&self, org_id: &str) -> Option<SamlConfig> {
            match self.conn.with_client(|c| {
                c.query_opt(
                    &format!(
                        "SELECT org_id, idp_entity_id, idp_sso_url, idp_x509_cert_pem,
                                default_role, email_domains_json, email_attribute,
                                name_attribute, created_at, updated_at
                         FROM {PG_CONFIG} WHERE org_id = $1"
                    ),
                    &[&org_id],
                )
            }) {
                Ok(row) => row.map(|r| pg_row_to_config(&r)),
                Err(e) => {
                    tracing::warn!("[pg] saml get failed: {e}");
                    None
                }
            }
        }

        fn upsert_releasing(
            &self,
            config: SamlConfig,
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
                           (org_id, idp_entity_id, idp_sso_url, idp_x509_cert_pem,
                            default_role, email_domains_json, email_attribute,
                            name_attribute, created_at, updated_at)
                         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
                         ON CONFLICT(org_id) DO UPDATE SET
                           idp_entity_id = EXCLUDED.idp_entity_id,
                           idp_sso_url = EXCLUDED.idp_sso_url,
                           idp_x509_cert_pem = EXCLUDED.idp_x509_cert_pem,
                           default_role = EXCLUDED.default_role,
                           email_domains_json = EXCLUDED.email_domains_json,
                           email_attribute = EXCLUDED.email_attribute,
                           name_attribute = EXCLUDED.name_attribute,
                           updated_at = EXCLUDED.updated_at"
                    ),
                    &[
                        &config.org_id,
                        &config.idp_entity_id,
                        &config.idp_sso_url,
                        &config.idp_x509_cert_pem,
                        &config.default_role,
                        &domains,
                        &config.email_attribute,
                        &config.name_attribute,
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
                .map_err(|e| tracing::warn!("[pg] saml domain lookup failed: {e}"))
                .ok()?
        }

        fn save_state(&self, record: SamlStateRecord) {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            if let Err(e) = self.conn.with_client(|c| {
                c.execute(
                    &format!("DELETE FROM {PG_STATE} WHERE created_at < $1"),
                    &[&(now - SAML_STATE_TTL_SECS as i64)],
                )?;
                c.execute(
                    &format!(
                        "INSERT INTO {PG_STATE}
                           (relay_state, org_id, request_id, callback_url, error_callback_url, created_at, guest_binding, browser_binding)
                         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
                         ON CONFLICT(relay_state) DO NOTHING"
                    ),
                    &[
                        &record.relay_state,
                        &record.org_id,
                        &record.request_id,
                        &record.callback_url,
                        &record.error_callback_url,
                        &(record.created_at as i64),
                        &record.guest_binding,
                        &record.browser_binding,
                    ],
                )
            }) {
                tracing::warn!("[pg] saml save_state failed: {e}");
            }
        }

        fn take_state(&self, relay_state: &str, expected_org_id: &str) -> Option<SamlStateRecord> {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            match self.conn.with_client(|c| {
                let Some(row) = c.query_opt(
                    &format!(
                        "SELECT relay_state, org_id, request_id, callback_url, error_callback_url, created_at, guest_binding, browser_binding
                         FROM {PG_STATE} WHERE relay_state = $1"
                    ),
                    &[&relay_state],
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
                if now.saturating_sub(record.created_at) >= SAML_STATE_TTL_SECS {
                    c.execute(
                        &format!("DELETE FROM {PG_STATE} WHERE relay_state = $1"),
                        &[&relay_state],
                    )?;
                    return Ok(None);
                }
                c.execute(
                    &format!("DELETE FROM {PG_STATE} WHERE relay_state = $1"),
                    &[&relay_state],
                )?;
                Ok(Some(record))
            }) {
                Ok(record) => record,
                Err(e) => {
                    tracing::warn!("[pg] saml take_state failed: {e}");
                    None
                }
            }
        }
    }

    fn pg_row_to_config(row: &postgres::Row) -> SamlConfig {
        let domains_json: String = row.get(5);
        let email_domains: Vec<String> = serde_json::from_str(&domains_json).unwrap_or_default();
        SamlConfig {
            org_id: row.get(0),
            idp_entity_id: row.get(1),
            idp_sso_url: row.get(2),
            idp_x509_cert_pem: row.get(3),
            default_role: row.get(4),
            email_domains,
            email_attribute: row.get(6),
            name_attribute: row.get(7),
            created_at: row.get::<_, i64>(8) as u64,
            updated_at: row.get::<_, i64>(9) as u64,
        }
    }

    fn pg_state_row_to_record(row: &postgres::Row) -> SamlStateRecord {
        SamlStateRecord {
            relay_state: row.get(0),
            org_id: row.get(1),
            request_id: row.get(2),
            callback_url: row.get(3),
            error_callback_url: row.get(4),
            created_at: row.get::<_, i64>(5) as u64,
            guest_binding: row.get(6),
            browser_binding: row.get(7),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> SqliteSamlBackend {
        SqliteSamlBackend::in_memory().unwrap()
    }

    fn cfg(org: &str, domains: Vec<&str>) -> SamlConfig {
        SamlConfig {
            org_id: org.into(),
            idp_entity_id: "https://acme.okta.com/saml".into(),
            idp_sso_url: "https://acme.okta.com/sso".into(),
            idp_x509_cert_pem: "-----BEGIN CERTIFICATE-----\nMI...\n-----END CERTIFICATE-----"
                .into(),
            default_role: "Member".into(),
            email_domains: domains.into_iter().map(String::from).collect(),
            email_attribute: "email".into(),
            name_attribute: Some("name".into()),
            created_at: 100,
            updated_at: 100,
        }
    }

    #[test]
    fn round_trip_upsert_get() {
        let s = store();
        s.upsert(cfg("acme", vec!["acme.com"])).unwrap();
        let got = s.get("acme").unwrap();
        assert_eq!(got.idp_sso_url, "https://acme.okta.com/sso");
        assert_eq!(got.email_domains, vec!["acme.com".to_string()]);
    }

    #[test]
    fn upsert_replaces_on_conflict() {
        let s = store();
        s.upsert(cfg("acme", vec!["old.com"])).unwrap();
        let mut updated = cfg("acme", vec!["new.com"]);
        updated.idp_sso_url = "https://acme.okta.com/sso2".into();
        updated.updated_at = 200;
        s.upsert(updated).unwrap();
        let got = s.get("acme").unwrap();
        assert_eq!(got.idp_sso_url, "https://acme.okta.com/sso2");
        assert_eq!(got.email_domains, vec!["new.com".to_string()]);
        assert_eq!(got.updated_at, 200);
    }

    #[test]
    fn find_by_email_domain_walks_rows() {
        let s = store();
        s.upsert(cfg("acme", vec!["acme.com", "acme.io"])).unwrap();
        s.upsert(cfg("globex", vec!["globex.com"])).unwrap();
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
        s.upsert(cfg("acme", vec![])).unwrap();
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
        let rec = SamlStateRecord {
            relay_state: "rs_1".into(),
            org_id: "acme".into(),
            request_id: "_req".into(),
            callback_url: "https://app/cb".into(),
            error_callback_url: "https://app/err".into(),
            created_at: now,
            guest_binding: None,
            browser_binding: Some("b1".into()),
        };
        s.save_state(rec);
        let got = s.take_state("rs_1", "acme").unwrap();
        assert_eq!(got.browser_binding.as_deref(), Some("b1"));
        assert!(s.take_state("rs_1", "acme").is_none());
    }

    #[test]
    fn state_take_rejects_wrong_org() {
        let s = store();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        s.save_state(SamlStateRecord {
            relay_state: "rs_2".into(),
            org_id: "acme".into(),
            request_id: "_r".into(),
            callback_url: "u".into(),
            error_callback_url: "u".into(),
            created_at: now,
            guest_binding: None,
            browser_binding: Some("b1".into()),
        });
        assert!(s.take_state("rs_2", "evil").is_none());
        assert!(s.take_state("rs_2", "acme").is_some());
    }
}
