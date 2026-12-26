//! Operator/admin authentication gates, request body guards, and admin entity redaction.

use std::io::Read;

use super::http_security::json_error;
use super::studio::studio_cookie_name;
use crate::Runtime;

/// Verify a request carries one of: PYLON_ADMIN_TOKEN bearer,
/// PYLON_METRICS_TOKEN bearer, or a session cookie resolving to an
/// admin user (per `auth.user.adminField` OR PYLON_ADMIN_EMAILS
/// allowlist + emailVerified).
///
/// Returns `true` if authorized. The three paths are the same set
/// `/metrics` accepts: this helper exists so other read-only admin
/// surfaces (e.g. `/admin/logs/tail`) can opt into the same set
/// without re-implementing the auth shape and drifting from it.
///
/// Dev-mode bypass is the caller's responsibility — this helper
/// always enforces, so test harnesses that want open access in dev
/// must check `is_dev` before calling.
/// Whether dev mode should leave the `/admin/*` + `/metrics` endpoints open
/// (no auth). True ONLY in dev AND when no operator token is configured —
/// an empty-string token counts as unset. In production a token is always
/// set, so an accidental `PYLON_DEV_MODE=true` there still enforces auth
/// instead of silently exposing admin/metrics data.
pub(super) fn dev_admin_endpoints_open(
    is_dev: bool,
    admin_token: Option<&str>,
    metrics_token: Option<&str>,
) -> bool {
    let unset = |t: Option<&str>| t.map(|s| s.trim().is_empty()).unwrap_or(true);
    is_dev && unset(admin_token) && unset(metrics_token)
}

#[cfg(test)]
mod dev_admin_gate_tests {
    use super::dev_admin_endpoints_open;

    #[test]
    fn dev_admin_open_only_when_dev_and_no_token() {
        // Prod: always enforce (never open), token or not.
        assert!(!dev_admin_endpoints_open(false, None, None));
        assert!(!dev_admin_endpoints_open(false, Some("tok"), None));
        // Dev, no token configured → open (local convenience).
        assert!(dev_admin_endpoints_open(true, None, None));
        assert!(dev_admin_endpoints_open(true, Some("  "), Some("")));
        // Dev BUT a token is configured (the accidental-prod case) → enforce.
        assert!(!dev_admin_endpoints_open(true, Some("admintok"), None));
        assert!(!dev_admin_endpoints_open(true, None, Some("metricstok")));
        assert!(!dev_admin_endpoints_open(true, Some("a"), Some("m")));
    }
}

/// Whether to warn at boot that the dedicated SSE port serves UNAUTHENTICATED
/// clients. The port authenticates every connection by default (401 for anon
/// in prod) and per-client policy-filters every event — see
/// `sse::handle_sse_connection`. The ONLY way it serves anonymous clients is
/// when the operator sets `PYLON_SSE_PORT_ACKNOWLEDGE_UNAUTH=1`, which DISABLES
/// that auth gate. So the warning must fire on that opt-in, NOT on the safe
/// default — warning on the safe default would push operators to "silence" it
/// by setting the very flag that opens the leak.
pub(super) fn sse_unauth_warning_warranted(in_prod: bool, acknowledged_unauth: bool) -> bool {
    in_prod && acknowledged_unauth
}

#[cfg(test)]
mod sse_unauth_warning_tests {
    use super::sse_unauth_warning_warranted;

    #[test]
    fn warns_only_when_the_unauth_flag_is_actually_set() {
        // Safe default (prod, flag unset): the port requires auth → NO warning.
        // Pre-fix this case warned falsely AND advised the leak-opening flag.
        assert!(!sse_unauth_warning_warranted(true, false));
        // Operator opted into anonymous SSE (flag set) in prod → WARN loudly.
        assert!(sse_unauth_warning_warranted(true, true));
        // Dev: anonymous SSE is expected locally → no prod-leak warning either way.
        assert!(!sse_unauth_warning_warranted(false, false));
        assert!(!sse_unauth_warning_warranted(false, true));
    }
}

pub(super) const OPERATOR_BODY_MAX_BYTES: u64 = 64 * 1024;

pub(super) fn read_operator_json(
    request: &mut crate::http_transport::Request,
) -> Result<serde_json::Value, (u16, String)> {
    let content_type = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Content-Type"))
        .map(|h| h.value.as_str().split(';').next().unwrap_or("").trim());
    if !content_type.is_some_and(|ct| ct.eq_ignore_ascii_case("application/json")) {
        return Err((
            415,
            json_error("UNSUPPORTED_MEDIA_TYPE", "requires application/json"),
        ));
    }
    let too_large = || {
        (
            413,
            json_error("BODY_TOO_LARGE", "operator request exceeds 64 KiB"),
        )
    };
    if request
        .body_length()
        .is_some_and(|len| len as u64 > OPERATOR_BODY_MAX_BYTES)
    {
        return Err(too_large());
    }
    let mut body = Vec::new();
    request
        .as_reader()
        .take(OPERATOR_BODY_MAX_BYTES + 1)
        .read_to_end(&mut body)
        .map_err(|_| {
            (
                400,
                json_error("INVALID_BODY", "could not read request body"),
            )
        })?;
    if body.len() as u64 > OPERATOR_BODY_MAX_BYTES {
        return Err(too_large());
    }
    serde_json::from_slice(&body)
        .map_err(|_| (400, json_error("INVALID_JSON", "invalid JSON body")))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AdminCredential {
    Explicit,
    Cookie,
}

pub(super) fn admin_bearer(request: &crate::http_transport::Request) -> Option<&str> {
    let value = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Authorization"))?
        .value
        .as_str();
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("Bearer") && !token.trim().is_empty()).then(|| token.trim())
}

/// Whether the request bears `PYLON_STUDIO_TOKEN`, the hosting platform's key
/// to `POST /admin/studio-ticket`. It opens no other route. A value under 32
/// characters counts as unset.
pub(super) fn bears_studio_token(request: &crate::http_transport::Request) -> bool {
    let Some(expected) = std::env::var("PYLON_STUDIO_TOKEN")
        .ok()
        .filter(|t| t.len() >= 32)
    else {
        return false;
    };
    admin_bearer(request)
        .is_some_and(|t| pylon_auth::constant_time_eq(t.as_bytes(), expected.as_bytes()))
}

pub(super) fn verify_admin_or_metrics_auth(
    request: &crate::http_transport::Request,
    admin_token: Option<&str>,
    cookie_config: &pylon_auth::CookieConfig,
    session_store: &pylon_auth::SessionStore,
    accounts: &pylon_auth::AccountStore,
    runtime: &Runtime,
) -> bool {
    let metrics = std::env::var("PYLON_METRICS_TOKEN").unwrap_or_default();
    if admin_bearer(request).is_some_and(|token| {
        !metrics.is_empty() && pylon_auth::constant_time_eq(token.as_bytes(), metrics.as_bytes())
    }) {
        return true;
    }
    verify_admin_auth(
        request,
        admin_token,
        cookie_config,
        session_store,
        accounts,
        runtime,
    )
    .is_some()
}

pub(super) fn verify_admin_auth(
    request: &crate::http_transport::Request,
    admin_token: Option<&str>,
    cookie_config: &pylon_auth::CookieConfig,
    session_store: &pylon_auth::SessionStore,
    accounts: &pylon_auth::AccountStore,
    runtime: &Runtime,
) -> Option<AdminCredential> {
    verify_admin_credentials(
        admin_bearer(request),
        request
            .headers()
            .iter()
            .find(|h| h.field.equiv("Cookie"))
            .map(|h| h.value.as_str()),
        admin_token,
        cookie_config,
        session_store,
        accounts,
        runtime,
    )
}

pub(super) fn verify_admin_credentials(
    bearer: Option<&str>,
    cookies: Option<&str>,
    admin_token: Option<&str>,
    cookie_config: &pylon_auth::CookieConfig,
    session_store: &pylon_auth::SessionStore,
    accounts: &pylon_auth::AccountStore,
    runtime: &Runtime,
) -> Option<AdminCredential> {
    let is_admin_session = |token: &str| {
        session_store
            .get(token)
            .is_some_and(|session| admin_session_user(&session.user_id, accounts, runtime))
    };
    if let Some(token) = bearer {
        let token_matches = admin_token.is_some_and(|admin| {
            !admin.is_empty() && pylon_auth::constant_time_eq(token.as_bytes(), admin.as_bytes())
        });
        if token_matches || is_admin_session(token) {
            return Some(AdminCredential::Explicit);
        }
    }
    let cookies = cookies?;
    let token = pylon_auth::extract_session_cookie(cookies, &studio_cookie_name(cookie_config))
        .or_else(|| pylon_auth::extract_session_cookie(cookies, &cookie_config.name))?;
    is_admin_session(&token).then_some(AdminCredential::Cookie)
}

pub(super) fn verify_global_admin_or_metrics_auth(
    request: &crate::http_transport::Request,
    admin_token: Option<&str>,
    cookie_config: &pylon_auth::CookieConfig,
    session_store: &pylon_auth::SessionStore,
    accounts: &pylon_auth::AccountStore,
    runtime: &Runtime,
) -> bool {
    let metrics = std::env::var("PYLON_METRICS_TOKEN").ok();
    verify_global_admin_or_metrics_auth_with_tokens(
        request,
        admin_token,
        metrics.as_deref(),
        cookie_config,
        session_store,
        accounts,
        runtime,
    )
}

pub(super) fn verify_global_admin_or_metrics_auth_with_tokens(
    request: &crate::http_transport::Request,
    admin_token: Option<&str>,
    metrics_token: Option<&str>,
    cookie_config: &pylon_auth::CookieConfig,
    session_store: &pylon_auth::SessionStore,
    accounts: &pylon_auth::AccountStore,
    runtime: &Runtime,
) -> bool {
    // Preserve PYLON_METRICS_TOKEN for Stack0 Cloud's Data browser and `pylon data`
    // until the Cloud control plane provisions a dedicated data-browse/admin credential.
    if admin_bearer(request).is_some_and(|token| {
        metrics_token.is_some_and(|metrics| {
            !metrics.is_empty()
                && pylon_auth::constant_time_eq(token.as_bytes(), metrics.as_bytes())
        })
    }) {
        return true;
    }
    verify_global_admin_auth(
        request,
        admin_token,
        cookie_config,
        session_store,
        accounts,
        runtime,
    )
    .is_some()
}

pub(super) fn verify_global_admin_auth(
    request: &crate::http_transport::Request,
    admin_token: Option<&str>,
    cookie_config: &pylon_auth::CookieConfig,
    session_store: &pylon_auth::SessionStore,
    accounts: &pylon_auth::AccountStore,
    runtime: &Runtime,
) -> Option<AdminCredential> {
    let host = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Host"))
        .map(|h| h.value.as_str());
    let is_global_admin_session = |token: &str, used: pylon_auth::SessionUse| {
        session_store.get_for(token, used).is_some_and(|session| {
            session.tenant_id.is_none() && admin_session_user(&session.user_id, accounts, runtime)
        })
    };
    if let Some(token) = admin_bearer(request) {
        let token_matches = admin_token.is_some_and(|admin| {
            !admin.is_empty() && pylon_auth::constant_time_eq(token.as_bytes(), admin.as_bytes())
        });
        if token_matches || is_global_admin_session(token, pylon_auth::SessionUse::Token { host }) {
            return Some(AdminCredential::Explicit);
        }
    }
    let cookies = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Cookie"))?
        .value
        .as_str();
    let token = pylon_auth::extract_session_cookie(cookies, &studio_cookie_name(cookie_config))
        .or_else(|| pylon_auth::extract_session_cookie(cookies, &cookie_config.name))?;
    is_global_admin_session(&token, pylon_auth::SessionUse::Cookie { host })
        .then_some(AdminCredential::Cookie)
}

pub(super) fn is_browsable_admin_entity(manifest: &pylon_kernel::AppManifest, name: &str) -> bool {
    !name.starts_with('_') && manifest.entities.iter().any(|e| e.name == name)
}

pub(super) fn redact_admin_entity_row(
    manifest: &pylon_kernel::AppManifest,
    entity: &str,
    row: serde_json::Value,
) -> serde_json::Value {
    let entity_def = manifest.entities.iter().find(|e| e.name == entity);
    let non_null_encrypted: std::collections::HashSet<&str> = entity_def
        .into_iter()
        .flat_map(|def| def.fields.iter())
        .filter(|f| f.encrypted)
        .filter(|f| row.get(&f.name).is_some_and(|v| !v.is_null()))
        .map(|f| f.name.as_str())
        .collect();

    let mut projected =
        pylon_router::project_row_for_wire(manifest, &manifest.auth.user, entity, row);

    if let Some(obj) = projected.as_object_mut() {
        if entity == manifest.auth.user.entity {
            for key in [
                "passwordHash",
                "password_hash",
                "totpSecret",
                "totp_secret",
                "totpBackupCodes",
                "totp_backup_codes",
            ] {
                obj.remove(key);
            }
        }
        if let Some(def) = entity_def {
            for field in def.fields.iter().filter(|f| f.encrypted) {
                if non_null_encrypted.contains(field.name.as_str()) {
                    obj.insert(
                        field.name.clone(),
                        serde_json::Value::String("[encrypted]".into()),
                    );
                } else {
                    obj.remove(&field.name);
                }
            }
        }
    }
    projected
}

#[cfg(test)]
mod admin_entities_tests {
    use super::*;
    use crate::http_transport::{Header, Method};
    use pylon_kernel::{AppManifest, ManifestEntity, ManifestField};
    use serde_json::json;

    fn field(name: &str, field_type: &str) -> ManifestField {
        ManifestField {
            name: name.into(),
            field_type: field_type.into(),
            optional: true,
            unique: false,
            crdt: None,
            server_only: false,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        }
    }

    fn test_manifest() -> AppManifest {
        let mut manifest = AppManifest {
            manifest_version: 1,
            name: "admin-entities-unit".into(),
            version: "0.1.0".into(),
            ..Default::default()
        };
        manifest.entities = vec![
            ManifestEntity {
                name: "User".into(),
                fields: vec![
                    field("isAdmin", "bool"),
                    field("email", "string"),
                    field("passwordHash", "string"),
                    field("password_hash", "string"),
                    field("totpSecret", "string"),
                    field("totp_secret", "string"),
                    field("totpBackupCodes", "string"),
                    field("totp_backup_codes", "string"),
                ],
                ..Default::default()
            },
            ManifestEntity {
                name: "Note".into(),
                fields: vec![
                    field("name", "string"),
                    ManifestField {
                        server_only: true,
                        ..field("internalFlag", "string")
                    },
                    ManifestField {
                        encrypted: true,
                        server_only: true,
                        ..field("secret", "string")
                    },
                    ManifestField {
                        encrypted: true,
                        server_only: false,
                        ..field("syntheticEncrypted", "string")
                    },
                ],
                ..Default::default()
            },
            ManifestEntity {
                name: "_Connection".into(),
                fields: vec![field("provider", "string")],
                ..Default::default()
            },
        ];
        manifest.auth.user.entity = "User".into();
        manifest.auth.user.admin_field = Some("isAdmin".into());
        manifest
    }

    fn request_with_header(name: &str, value: &str) -> crate::http_transport::Request {
        crate::http_transport::Request::from(
            crate::http_transport::TestRequest::new()
                .with_method(Method::Get)
                .with_path("/admin/entities/Note")
                .with_header(Header::from_bytes(name, value).unwrap()),
        )
    }

    #[test]
    fn browsable_admin_entity_rejects_underscore_and_undeclared() {
        let manifest = test_manifest();
        assert!(is_browsable_admin_entity(&manifest, "User"));
        assert!(is_browsable_admin_entity(&manifest, "Note"));
        assert!(!is_browsable_admin_entity(&manifest, "_Connection"));
        assert!(!is_browsable_admin_entity(&manifest, "_Unknown"));
        assert!(!is_browsable_admin_entity(&manifest, "NonExistent"));
        assert!(!is_browsable_admin_entity(&manifest, ""));
    }

    #[test]
    fn redact_admin_entity_row_strips_secrets_and_masks_encrypted() {
        let manifest = test_manifest();

        let note_row = json!({
            "id": "note-1",
            "name": "public-title",
            "internalFlag": "server-only-secret",
            "secret": "decrypted-api-key",
            "syntheticEncrypted": null,
            "undeclaredCol": "should-drop",
            "_internal": "should-drop"
        });
        let redacted_note = redact_admin_entity_row(&manifest, "Note", note_row);
        assert_eq!(redacted_note.get("id"), Some(&json!("note-1")));
        assert_eq!(redacted_note.get("name"), Some(&json!("public-title")));
        assert_eq!(redacted_note.get("secret"), Some(&json!("[encrypted]")));
        assert!(redacted_note.get("internalFlag").is_none());
        assert!(redacted_note.get("syntheticEncrypted").is_none());
        assert!(redacted_note.get("undeclaredCol").is_none());
        assert!(redacted_note.get("_internal").is_none());

        let note_null_secret = json!({
            "id": "note-2",
            "name": "no-secret",
            "secret": null,
            "syntheticEncrypted": "raw-plaintext"
        });
        let redacted_null = redact_admin_entity_row(&manifest, "Note", note_null_secret);
        assert!(redacted_null.get("secret").is_none());
        assert_eq!(
            redacted_null.get("syntheticEncrypted"),
            Some(&json!("[encrypted]"))
        );

        let user_row = json!({
            "id": "u-1",
            "email": "admin@example.test",
            "isAdmin": true,
            "passwordHash": "$argon2id$hash",
            "password_hash": "$argon2id$hash2",
            "totpSecret": "JBSWY3DPEHPK3PXP",
            "totp_secret": "JBSWY3DPEHPK3PXP",
            "totpBackupCodes": "code1,code2",
            "totp_backup_codes": "code3,code4"
        });
        let redacted_user = redact_admin_entity_row(&manifest, "User", user_row);
        assert_eq!(redacted_user.get("id"), Some(&json!("u-1")));
        assert_eq!(
            redacted_user.get("email"),
            Some(&json!("admin@example.test"))
        );
        for secret_key in [
            "passwordHash",
            "password_hash",
            "totpSecret",
            "totp_secret",
            "totpBackupCodes",
            "totp_backup_codes",
        ] {
            assert!(
                redacted_user.get(secret_key).is_none(),
                "{secret_key} leaked in redacted User row: {redacted_user}"
            );
        }
    }

    #[test]
    fn global_admin_or_metrics_auth_enforces_scope_and_tokens() {
        let mut manifest = AppManifest {
            manifest_version: 1,
            name: "admin-entities-auth-unit".into(),
            version: "0.1.0".into(),
            ..Default::default()
        };
        manifest.entities = vec![ManifestEntity {
            name: "User".into(),
            fields: vec![field("isAdmin", "bool"), field("email", "string")],
            ..Default::default()
        }];
        manifest.auth.user.entity = "User".into();
        manifest.auth.user.admin_field = Some("isAdmin".into());
        let runtime = Runtime::in_memory(manifest).unwrap();
        let admin_id = runtime
            .insert(
                "User",
                &json!({"email": "admin@example.test", "isAdmin": true}),
            )
            .unwrap();
        let regular_id = runtime
            .insert(
                "User",
                &json!({"email": "user@example.test", "isAdmin": false}),
            )
            .unwrap();

        let cookie_config = pylon_auth::CookieConfig {
            name: "test_session".into(),
            domain: None,
            secure: false,
            same_site: pylon_auth::SameSite::Lax,
            max_age_secs: 3600,
            path: "/".into(),
        };
        let sessions = pylon_auth::SessionStore::new();
        let accounts = pylon_auth::AccountStore::new();

        let unscoped_admin = sessions.create(admin_id.clone());
        let tenant_admin = sessions.create(admin_id);
        assert!(sessions.set_tenant(&tenant_admin.token, Some("org-1".into())));
        let regular_session = sessions.create(regular_id);

        let admin_tok = Some("unit-admin-token");
        let metrics_tok = Some("unit-metrics-token");

        // Metrics token accepted by verify_global_admin_or_metrics_auth_with_tokens,
        // rejected by verify_global_admin_auth.
        let metrics_req = request_with_header("Authorization", "Bearer unit-metrics-token");
        assert!(verify_global_admin_or_metrics_auth_with_tokens(
            &metrics_req,
            admin_tok,
            metrics_tok,
            &cookie_config,
            &sessions,
            &accounts,
            &runtime,
        ));
        assert!(verify_global_admin_auth(
            &metrics_req,
            admin_tok,
            &cookie_config,
            &sessions,
            &accounts,
            &runtime,
        )
        .is_none());

        // Admin token accepted.
        let admin_req = request_with_header("Authorization", "Bearer unit-admin-token");
        assert!(verify_global_admin_or_metrics_auth_with_tokens(
            &admin_req,
            admin_tok,
            metrics_tok,
            &cookie_config,
            &sessions,
            &accounts,
            &runtime,
        ));

        // Unscoped admin session accepted via bearer and cookie.
        let unscoped_bearer =
            request_with_header("Authorization", &format!("Bearer {}", unscoped_admin.token));
        assert!(verify_global_admin_or_metrics_auth_with_tokens(
            &unscoped_bearer,
            admin_tok,
            metrics_tok,
            &cookie_config,
            &sessions,
            &accounts,
            &runtime,
        ));
        let unscoped_cookie = request_with_header(
            "Cookie",
            &format!("{}={}", cookie_config.name, unscoped_admin.token),
        );
        assert!(verify_global_admin_or_metrics_auth_with_tokens(
            &unscoped_cookie,
            admin_tok,
            metrics_tok,
            &cookie_config,
            &sessions,
            &accounts,
            &runtime,
        ));

        // Tenant-scoped admin session rejected via bearer and cookie.
        let scoped_bearer =
            request_with_header("Authorization", &format!("Bearer {}", tenant_admin.token));
        assert!(!verify_global_admin_or_metrics_auth_with_tokens(
            &scoped_bearer,
            admin_tok,
            metrics_tok,
            &cookie_config,
            &sessions,
            &accounts,
            &runtime,
        ));
        let scoped_cookie = request_with_header(
            "Cookie",
            &format!("{}={}", cookie_config.name, tenant_admin.token),
        );
        assert!(!verify_global_admin_or_metrics_auth_with_tokens(
            &scoped_cookie,
            admin_tok,
            metrics_tok,
            &cookie_config,
            &sessions,
            &accounts,
            &runtime,
        ));

        // Regular non-admin session rejected.
        let regular_req = request_with_header(
            "Authorization",
            &format!("Bearer {}", regular_session.token),
        );
        assert!(!verify_global_admin_or_metrics_auth_with_tokens(
            &regular_req,
            admin_tok,
            metrics_tok,
            &cookie_config,
            &sessions,
            &accounts,
            &runtime,
        ));
    }
}

pub(super) fn admin_session_user(
    uid: &str,
    accounts: &pylon_auth::AccountStore,
    runtime: &Runtime,
) -> bool {
    // Studio operators are admins of the deployment by definition, and own no
    // row in the app's User entity for the checks below to find. Without this,
    // an operator loads Studio and every /admin/* panel in it 401s.
    if pylon_auth::operator::find_by_user_id(accounts, uid).is_some() {
        return true;
    }
    let user_entity = runtime.manifest().auth.user.entity.as_str();
    let row = runtime.get_by_id(user_entity, uid).ok().flatten();
    let admin_field = runtime
        .manifest()
        .auth
        .user
        .admin_field
        .as_deref()
        .filter(|f| !f.is_empty());
    let field_ok = match (admin_field, row.as_ref()) {
        (Some(field), Some(row)) => match row.get(field) {
            Some(v) if v.is_boolean() => v.as_bool().unwrap_or(false),
            Some(v) if v.is_string() => {
                let s = v.as_str().unwrap_or("").to_ascii_lowercase();
                s == "true" || s == "1" || s == "admin"
            }
            _ => false,
        },
        _ => false,
    };
    if field_ok {
        return true;
    }
    // PYLON_ADMIN_EMAILS allowlist (case-insensitive, emailVerified
    // required). Matches the dispatcher's promotion rules — same
    // user set "is admin" via either path.
    let allow: Vec<String> = std::env::var("PYLON_ADMIN_EMAILS")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if allow.is_empty() {
        return false;
    }
    let Some(row) = row else {
        return false;
    };
    let email = row
        .get("email")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let verified = row
        .get("emailVerified")
        .or_else(|| row.get("email_verified"))
        .map(|v| match v {
            serde_json::Value::Bool(b) => *b,
            serde_json::Value::String(s) => !s.is_empty() && !s.eq_ignore_ascii_case("false"),
            _ => false,
        })
        .unwrap_or(false);
    verified && email.map(|e| allow.contains(&e)).unwrap_or(false)
}
