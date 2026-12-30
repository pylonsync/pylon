//! Email domains in the org SSO and SAML config tables.
//!
//! Each config row lists its domains as a JSON array in
//! `email_domains_json`. A domain belongs to at most one org per table: a
//! save checks every other row and writes in one transaction that keeps out
//! other saves. The rows hold the only copy of a claim, so a server on an
//! older release reads and writes the same claims.

use pylon_auth::org_sso::{settle_domain_claims, DomainConflictError, SsoStoreError};

fn parse(domains_json: &str) -> Vec<String> {
    serde_json::from_str(domains_json).unwrap_or_default()
}

fn to_json(domains: &[String]) -> String {
    serde_json::to_string(domains).expect("a list of strings serializes")
}

/// The text of `domain` inside a stored JSON array, to narrow a search
/// before the array is parsed.
fn needle(domain: &str) -> String {
    serde_json::Value::from(domain.to_ascii_lowercase()).to_string()
}

fn claims(domains_json: &str, domain: &str) -> bool {
    parse(domains_json)
        .iter()
        .any(|d| d.eq_ignore_ascii_case(domain))
}

/// Check a save and take the domains in `release` from the orgs that hold
/// them. `tx` must be a write transaction: SQLite runs one at a time.
pub(crate) fn settle_sqlite(
    tx: &rusqlite::Transaction<'_>,
    table: &str,
    org_id: &str,
    requested: &[String],
    release: &[DomainConflictError],
) -> Result<(), SsoStoreError> {
    let storage = |e: rusqlite::Error| SsoStoreError::Storage(e.to_string());
    let others: Vec<(String, Vec<String>)> = tx
        .prepare(&format!("SELECT org_id, email_domains_json FROM {table}"))
        .map_err(storage)?
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, parse(&r.get::<_, String>(1)?)))
        })
        .map_err(storage)?
        .collect::<Result<_, _>>()
        .map_err(storage)?;
    let changed = settle_domain_claims(org_id, requested, others, release)
        .map_err(SsoStoreError::DomainClaimed)?;
    for (other, kept) in changed {
        tx.execute(
            &format!("UPDATE {table} SET email_domains_json = ?2 WHERE org_id = ?1"),
            rusqlite::params![other, to_json(&kept)],
        )
        .map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn find_sqlite(
    conn: &rusqlite::Connection,
    table: &str,
    domain: &str,
) -> rusqlite::Result<Option<String>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT org_id, email_domains_json FROM {table}
         WHERE instr(lower(email_domains_json), ?1) > 0 ORDER BY org_id"
    ))?;
    let mut rows = stmt.query([needle(domain)])?;
    while let Some(row) = rows.next()? {
        if claims(&row.get::<_, String>(1)?, domain) {
            return row.get(0).map(Some);
        }
    }
    Ok(None)
}

/// [`settle_sqlite`] for Postgres. The table lock keeps out every other
/// write of the table until the transaction ends; reads go on.
pub(crate) fn settle_pg(
    tx: &mut postgres::Transaction<'_>,
    table: &str,
    org_id: &str,
    requested: &[String],
    release: &[DomainConflictError],
) -> Result<Result<(), DomainConflictError>, postgres::Error> {
    tx.batch_execute(&format!("LOCK TABLE {table} IN SHARE ROW EXCLUSIVE MODE"))?;
    let others: Vec<(String, Vec<String>)> = tx
        .query(
            &format!("SELECT org_id, email_domains_json FROM {table}"),
            &[],
        )?
        .iter()
        .map(|r| (r.get(0), parse(r.get(1))))
        .collect();
    let changed = match settle_domain_claims(org_id, requested, others, release) {
        Ok(changed) => changed,
        Err(conflict) => return Ok(Err(conflict)),
    };
    for (other, kept) in changed {
        tx.execute(
            &format!("UPDATE {table} SET email_domains_json = $2 WHERE org_id = $1"),
            &[&other, &to_json(&kept)],
        )?;
    }
    Ok(Ok(()))
}

pub(crate) fn find_pg(
    client: &mut postgres::Client,
    table: &str,
    domain: &str,
) -> Result<Option<String>, postgres::Error> {
    let rows = client.query(
        &format!(
            "SELECT org_id, email_domains_json FROM {table}
             WHERE position($1 in lower(email_domains_json)) > 0 ORDER BY org_id"
        ),
        &[&needle(domain)],
    )?;
    Ok(rows
        .iter()
        .find(|r| claims(r.get(1), domain))
        .map(|r| r.get(0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_auth::org_sso::{InMemoryOrgSsoStore, OrgSsoConfig, OrgSsoStore};
    use pylon_auth::saml::{InMemorySamlStore, SamlConfig, SamlStore};

    use crate::org_sso_backend::{PostgresOrgSsoBackend, SqliteOrgSsoBackend};
    use crate::saml_backend::{PostgresSamlBackend, SqliteSamlBackend};

    /// Both kinds of config store, reduced to an org and its domains.
    trait Claims: Send + Sync {
        fn save(
            &self,
            org: &str,
            domains: &[&str],
            release: &[(&str, &str)],
        ) -> Result<(), SsoStoreError>;
        fn domains(&self, org: &str) -> Option<Vec<String>>;
        fn find(&self, domain: &str) -> Option<String>;
        fn remove(&self, org: &str) -> Result<bool, String>;
    }

    fn released(release: &[(&str, &str)]) -> Vec<DomainConflictError> {
        release
            .iter()
            .map(|(domain, org)| DomainConflictError {
                domain: domain.to_string(),
                claimed_by: org.to_string(),
            })
            .collect()
    }

    struct Oidc<S>(S);
    impl<S: OrgSsoStore> Claims for Oidc<S> {
        fn save(
            &self,
            org: &str,
            domains: &[&str],
            release: &[(&str, &str)],
        ) -> Result<(), SsoStoreError> {
            let config = OrgSsoConfig {
                org_id: org.into(),
                issuer_url: "https://idp.example".into(),
                client_id: "c".into(),
                client_secret_sealed: "s".into(),
                default_role: "member".into(),
                email_domains: domains.iter().map(|d| d.to_string()).collect(),
                authorization_endpoint: "a".into(),
                token_endpoint: "t".into(),
                userinfo_endpoint: "u".into(),
                jwks_uri: "j".into(),
                created_at: 1,
                updated_at: 1,
            };
            self.0.upsert_releasing(config, &released(release))
        }
        fn domains(&self, org: &str) -> Option<Vec<String>> {
            self.0.get(org).map(|c| c.email_domains)
        }
        fn find(&self, domain: &str) -> Option<String> {
            self.0.find_by_email_domain(domain)
        }
        fn remove(&self, org: &str) -> Result<bool, String> {
            self.0.delete(org)
        }
    }

    struct Saml<S>(S);
    impl<S: SamlStore> Claims for Saml<S> {
        fn save(
            &self,
            org: &str,
            domains: &[&str],
            release: &[(&str, &str)],
        ) -> Result<(), SsoStoreError> {
            let config = SamlConfig {
                org_id: org.into(),
                idp_entity_id: "e".into(),
                idp_sso_url: "https://idp.example".into(),
                idp_x509_cert_pem: "pem".into(),
                default_role: "member".into(),
                email_domains: domains.iter().map(|d| d.to_string()).collect(),
                email_attribute: "email".into(),
                name_attribute: None,
                created_at: 1,
                updated_at: 1,
            };
            self.0.upsert_releasing(config, &released(release))
        }
        fn domains(&self, org: &str) -> Option<Vec<String>> {
            self.0.get(org).map(|c| c.email_domains)
        }
        fn find(&self, domain: &str) -> Option<String> {
            self.0.find_by_email_domain(domain)
        }
        fn remove(&self, org: &str) -> Result<bool, String> {
            self.0.delete(org)
        }
    }

    fn pg_pool() -> Option<std::sync::Arc<pylon_storage::pg_datastore::PgPool>> {
        let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
            eprintln!("skipping Postgres: PYLON_TEST_PG_URL not set");
            return None;
        };
        let wait = std::time::Duration::from_secs(5);
        Some(pylon_storage::pg_datastore::PgPool::connect(&url, 4, wait).expect("test Postgres"))
    }

    fn stores() -> Vec<(&'static str, Box<dyn Claims>)> {
        let mut stores: Vec<(&'static str, Box<dyn Claims>)> = vec![
            ("memory oidc", Box::new(Oidc(InMemoryOrgSsoStore::new()))),
            ("memory saml", Box::new(Saml(InMemorySamlStore::new()))),
            (
                "sqlite oidc",
                Box::new(Oidc(SqliteOrgSsoBackend::in_memory().unwrap())),
            ),
            (
                "sqlite saml",
                Box::new(Saml(SqliteSamlBackend::in_memory().unwrap())),
            ),
        ];
        if let Some(pool) = pg_pool() {
            stores.push((
                "postgres oidc",
                Box::new(Oidc(
                    PostgresOrgSsoBackend::with_pool(pool.clone()).unwrap(),
                )),
            ));
            stores.push((
                "postgres saml",
                Box::new(Saml(PostgresSamlBackend::with_pool(pool).unwrap())),
            ));
        }
        stores
    }

    /// Names that no other run uses.
    fn unique() -> String {
        format!("{:x}", rand::random::<u64>())
    }

    #[test]
    fn a_domain_belongs_to_one_org() {
        for (name, store) in stores() {
            let id = unique();
            let (a, b) = (format!("a{id}"), format!("b{id}"));
            let shared = format!("shared-{id}.com");
            let own = format!("own-{id}.com");
            store.save(&a, &[&shared, &own], &[]).unwrap();
            assert_eq!(
                store.save(&b, &[&shared], &[]),
                Err(SsoStoreError::DomainClaimed(DomainConflictError {
                    domain: shared.clone(),
                    claimed_by: a.clone(),
                })),
                "{name}"
            );
            assert_eq!(store.domains(&b), None, "{name}");
            assert_eq!(
                store.find(&shared.to_uppercase()),
                Some(a.clone()),
                "{name}"
            );
            // Part of a claimed name is not claimed.
            assert_eq!(store.find(&format!("{id}.com")), None, "{name}");

            // A release takes the one domain it names.
            store.save(&b, &[&shared], &[(&shared, &a)]).unwrap();
            assert_eq!(store.domains(&a), Some(vec![own.clone()]), "{name}");
            assert_eq!(store.find(&shared), Some(b.clone()), "{name}");
            // It does not take the domain from an org it does not name.
            assert!(store.save(&a, &[&shared], &[(&shared, &a)]).is_err());

            assert_eq!(store.remove(&a), Ok(true), "{name}");
            assert_eq!(store.remove(&a), Ok(false), "{name}");
            assert_eq!(store.remove(&b), Ok(true), "{name}");
        }
    }

    /// Two servers save the same domain for two orgs at once: one gets it.
    #[test]
    fn postgres_gives_a_domain_to_one_of_two_saves_at_once() {
        let Some(pool) = pg_pool() else { return };
        let oidc = Oidc(PostgresOrgSsoBackend::with_pool(pool.clone()).unwrap());
        let saml = Saml(PostgresSamlBackend::with_pool(pool).unwrap());
        for store in [&oidc as &dyn Claims, &saml] {
            for _ in 0..15 {
                let id = unique();
                let domain = format!("race-{id}.com");
                let start = std::sync::Barrier::new(3);
                let saved = std::thread::scope(|scope| {
                    let tries: Vec<_> = (0..3)
                        .map(|n| {
                            let (domain, start, id) = (&domain, &start, &id);
                            scope.spawn(move || {
                                start.wait();
                                store.save(&format!("race{n}{id}"), &[domain], &[])
                            })
                        })
                        .collect();
                    tries
                        .into_iter()
                        .map(|t| t.join().unwrap())
                        .collect::<Vec<_>>()
                });
                assert_eq!(saved.iter().filter(|r| r.is_ok()).count(), 1, "{saved:?}");
                for n in 0..3 {
                    store.remove(&format!("race{n}{id}")).unwrap();
                }
            }
        }
    }

    #[test]
    fn a_config_that_is_not_stored_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sso.db");
        let path = path.to_str().unwrap();
        let oidc = Oidc(SqliteOrgSsoBackend::open(path).unwrap());
        let saml = Saml(SqliteSamlBackend::open(path).unwrap());
        for store in [&oidc as &dyn Claims, &saml] {
            store.save("kept", &["kept.com"], &[]).unwrap();
        }
        let other = rusqlite::Connection::open(path).unwrap();
        for table in ["_pylon_org_sso", "_pylon_org_saml"] {
            for on in ["INSERT", "UPDATE", "DELETE"] {
                other
                    .execute_batch(&format!(
                        "CREATE TRIGGER fail_{table}_{on} BEFORE {on} ON {table}
                         BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END;"
                    ))
                    .unwrap();
            }
        }
        for store in [&oidc as &dyn Claims, &saml] {
            let refused = store.save("new", &["new.com"], &[]);
            assert!(matches!(refused, Err(SsoStoreError::Storage(_))));
            // A release that fails with the save leaves the other org as is.
            let refused = store.save("new", &["kept.com"], &[("kept.com", "kept")]);
            assert!(matches!(refused, Err(SsoStoreError::Storage(_))));
            assert_eq!(store.domains("kept"), Some(vec!["kept.com".into()]));
            assert!(store.remove("kept").is_err());
        }
        if let Some(pool) = pg_pool() {
            // Postgres stores no text with a NUL byte.
            let oidc = Oidc(PostgresOrgSsoBackend::with_pool(pool.clone()).unwrap());
            let saml = Saml(PostgresSamlBackend::with_pool(pool).unwrap());
            for store in [&oidc as &dyn Claims, &saml] {
                let refused = store.save("nul\0", &[], &[]);
                assert!(matches!(refused, Err(SsoStoreError::Storage(_))));
            }
        }
    }
}
