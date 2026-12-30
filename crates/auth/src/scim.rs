//! SCIM 2.0 (System for Cross-domain Identity Management, RFC 7644): the
//! wire types, the mapping of attributes to User fields, and the parsing of
//! PATCH operations and filters. The routes are in `pylon-router`
//! (`routes/scim.rs`).
//!
//! An identity provider (Okta, Azure AD, OneLogin) creates, updates and
//! deactivates users with it. The requests carry the static bearer token
//! `PYLON_SCIM_TOKEN`.
//!
//! Mapping:
//!   - `userName`, or the primary email → `email`
//!   - `displayName`, `name` → `displayName`
//!   - `active` → `scimActive` (see [`crate::account_status`] for what a
//!     deactivated account can no longer do)
//!   - `externalId` → `scimExternalId`
//!   - `id` → `scimId`
//!
//! Groups, Bulk, array-filter PATCH paths and the full filter grammar are not
//! implemented.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// SCIM User schema (subset). Most IdPs send a much fuller object
/// — pylon ignores anything we don't model. `extra` captures it
/// for round-trip on PATCH.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScimUser {
    /// SCIM "id" — the IdP-assigned identifier. Pylon uses its own
    /// User row id internally and stores SCIM id as `scimId`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Universal SCIM identifier — typically the email.
    #[serde(rename = "userName")]
    pub user_name: String,
    /// Whether the IdP considers this user active. `false` is the
    /// soft-delete signal.
    #[serde(default = "default_active", deserialize_with = "active_flag")]
    pub active: bool,
    /// The identity provider's own identifier of the user.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "externalId"
    )]
    pub external_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<ScimName>,
    /// First email is treated as primary if `primary` flag missing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emails: Vec<ScimEmail>,
    // `displayName` (not `display_name`) on the wire — SCIM spec
    // names every attribute in camelCase. Pre-fix the response
    // sent `display_name`, which Okta + Azure AD silently ignored
    // because the SCIM schema doesn't define that attribute.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "displayName"
    )]
    pub display_name: Option<String>,
    /// SCIM schemas array — must include at least
    /// `urn:ietf:params:scim:schemas:core:2.0:User`.
    #[serde(default = "default_user_schemas")]
    pub schemas: Vec<String>,
}

fn default_active() -> bool {
    true
}

fn active_flag<'de, D: serde::Deserializer<'de>>(value: D) -> Result<bool, D::Error> {
    parse_active(&Value::deserialize(value)?).map_err(serde::de::Error::custom)
}

/// `active` is a boolean. Some identity providers send it as the string
/// `"True"` or `"False"`.
fn parse_active(value: &Value) -> Result<bool, String> {
    match value {
        Value::Bool(active) => Ok(*active),
        Value::String(s) if s.eq_ignore_ascii_case("true") => Ok(true),
        Value::String(s) if s.eq_ignore_ascii_case("false") => Ok(false),
        _ => Err("`active` must be true or false".into()),
    }
}

fn default_user_schemas() -> Vec<String> {
    vec!["urn:ietf:params:scim:schemas:core:2.0:User".into()]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScimName {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formatted: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "givenName")]
    pub given_name: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "familyName"
    )]
    pub family_name: Option<String>,
}

impl ScimName {
    /// `formatted`, else the given and the family name.
    pub fn full(&self) -> Option<String> {
        if let Some(formatted) = &self.formatted {
            return Some(formatted.clone());
        }
        let parts: Vec<&str> = [&self.given_name, &self.family_name]
            .into_iter()
            .filter_map(|part| part.as_deref())
            .collect();
        (!parts.is_empty()).then(|| parts.join(" "))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScimEmail {
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "type")]
    pub kind: Option<String>,
}

impl ScimUser {
    /// Pull the primary email — `primary=true` first, else the first
    /// element, else fall back to `userName`.
    pub fn primary_email(&self) -> String {
        crate::normalize_email(primary(&self.emails).unwrap_or(&self.user_name))
    }

    /// Best-effort display name — `displayName` first, else
    /// `name.formatted`, else `<given> <family>`.
    pub fn pretty_display_name(&self) -> String {
        if let Some(d) = &self.display_name {
            return d.clone();
        }
        self.name
            .as_ref()
            .and_then(ScimName::full)
            .unwrap_or_else(|| self.user_name.clone())
    }
}

/// SCIM error response shape — RFC 7644 §3.12.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScimError {
    pub schemas: Vec<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "scimType")]
    pub scim_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ScimError {
    pub fn new(status: u16, detail: &str) -> Self {
        Self {
            schemas: vec!["urn:ietf:params:scim:api:messages:2.0:Error".into()],
            status: status.to_string(),
            scim_type: None,
            detail: Some(detail.to_string()),
        }
    }

    /// The `scimType` keyword of RFC 7644 §3.12, for example `uniqueness`.
    pub fn kind(mut self, scim_type: &str) -> Self {
        self.scim_type = Some(scim_type.to_string());
        self
    }
}

/// SCIM list response (RFC 7644 §3.4.2).
#[derive(Debug, Clone, Serialize)]
pub struct ScimListResponse<T> {
    pub schemas: Vec<String>,
    /// How many users match, on all pages.
    #[serde(rename = "totalResults")]
    pub total_results: u64,
    /// The 1-based position of the first user of this page.
    #[serde(rename = "startIndex")]
    pub start_index: u64,
    #[serde(rename = "itemsPerPage")]
    pub items_per_page: usize,
    #[serde(rename = "Resources")]
    pub resources: Vec<T>,
}

impl<T> ScimListResponse<T> {
    pub fn page(resources: Vec<T>, start_index: u64, total_results: u64) -> Self {
        Self {
            schemas: vec!["urn:ietf:params:scim:api:messages:2.0:ListResponse".into()],
            total_results,
            start_index,
            items_per_page: resources.len(),
            resources,
        }
    }
}

/// SCIM PATCH request body (RFC 7644 §3.5.2). IdPs use this to
/// partially-update a User instead of replacing the whole resource.
#[derive(Debug, Clone, Deserialize)]
pub struct ScimPatchRequest {
    #[serde(default)]
    pub schemas: Vec<String>,
    #[serde(rename = "Operations")]
    pub operations: Vec<ScimPatchOp>,
}

/// One operation inside a SCIM PATCH. `op` is "add", "replace" or "remove"
/// in any letter case. `path` names an attribute; without one, `value` is an
/// object of attributes (RFC 7644 §3.5.2.3).
#[derive(Debug, Clone, Deserialize)]
pub struct ScimPatchOp {
    pub op: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub value: Option<Value>,
}

/// A value for a field of the User row.
pub type FieldUpdate = (&'static str, Value);

const USER_SCHEMA_PREFIX: &str = "urn:ietf:params:scim:schemas:core:2.0:user:";

/// The User row values that a PATCH operation sets.
///
/// Supported attributes, in any letter case: `userName`, `displayName`,
/// `name`, `name.formatted`, `emails`, `active` and `externalId`. A path that
/// names another attribute is an error. An operation without a path may hold
/// other attributes next to these; they are ignored.
pub fn patch_op_updates(op: &ScimPatchOp) -> Result<Vec<FieldUpdate>, String> {
    let kind = op.op.to_ascii_lowercase();
    if !matches!(kind.as_str(), "add" | "replace" | "remove") {
        return Err(format!("unknown PATCH op: {}", op.op));
    }
    let path = op.path.as_deref().map(str::trim).unwrap_or_default();
    if path.contains('[') {
        return Err(format!("array-filter PATCH paths not supported: {path}"));
    }
    if kind == "remove" {
        if path.is_empty() {
            return Err("PATCH remove requires a path".into());
        }
        return match attribute(path).as_str() {
            "displayname" | "name" | "name.formatted" => Ok(vec![("displayName", Value::Null)]),
            "externalid" => Ok(vec![("scimExternalId", Value::Null)]),
            "username" | "emails" | "active" => {
                Err(format!("`{path}` is required and cannot be removed"))
            }
            _ => Err(format!("unsupported PATCH path: {path}")),
        };
    }
    let value = op
        .value
        .as_ref()
        .ok_or_else(|| format!("PATCH {kind} requires a value"))?;
    if !path.is_empty() {
        return attribute_update(&attribute(path), value)?
            .map(|update| vec![update])
            .ok_or_else(|| format!("unsupported PATCH path: {path}"));
    }
    let attributes = value
        .as_object()
        .ok_or("a PATCH operation without a path needs an object value")?;
    let mut updates = Vec::new();
    for (name, value) in attributes {
        updates.extend(attribute_update(&attribute(name), value)?.map(|u| (attribute(name), u)));
    }
    if updates.is_empty() {
        return Err("the PATCH operation has no supported attribute".into());
    }
    // As in a POST: the primary email wins over `userName`, and `displayName`
    // over `name`.
    updates.sort_by_key(|(name, _)| matches!(name.as_str(), "emails" | "displayname"));
    Ok(updates.into_iter().map(|(_, update)| update).collect())
}

/// An attribute name in lower case, without the User schema in front of it.
fn attribute(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    match name.strip_prefix(USER_SCHEMA_PREFIX) {
        Some(rest) => rest.to_string(),
        None => name,
    }
}

/// `None` for an attribute that Pylon does not keep.
fn attribute_update(name: &str, value: &Value) -> Result<Option<FieldUpdate>, String> {
    Ok(Some(match name {
        "username" => ("email", email(value)?),
        "emails" => {
            let emails: Vec<ScimEmail> = serde_json::from_value(value.clone())
                .map_err(|_| "`emails` must be a list of objects with a `value`".to_string())?;
            let primary = primary(&emails).ok_or("`emails` must not be empty")?;
            ("email", email(&primary.into())?)
        }
        "displayname" | "name.formatted" => ("displayName", optional_text(name, value)?),
        "name" => {
            let parts: ScimName = serde_json::from_value(value.clone())
                .map_err(|_| "`name` must be an object of strings".to_string())?;
            match parts.full() {
                Some(full) => ("displayName", full.into()),
                None => return Ok(None),
            }
        }
        "active" => ("scimActive", parse_active(value)?.into()),
        "externalid" => ("scimExternalId", optional_text(name, value)?),
        _ => return Ok(None),
    }))
}

fn optional_text(name: &str, value: &Value) -> Result<Value, String> {
    match value {
        Value::String(_) | Value::Null => Ok(value.clone()),
        _ => Err(format!("`{name}` must be a string")),
    }
}

/// The address in the form that sign-in looks up.
fn email(value: &Value) -> Result<Value, String> {
    let address = crate::normalize_email(value.as_str().unwrap_or_default());
    if !crate::is_plausible_email(&address) {
        return Err("`userName` and `emails` must hold an email address".into());
    }
    Ok(address.into())
}

/// The primary email, else the first.
fn primary(emails: &[ScimEmail]) -> Option<&str> {
    emails
        .iter()
        .find(|e| e.primary == Some(true))
        .or_else(|| emails.first())
        .map(|e| e.value.as_str())
}

/// The filters of `GET /Users` that Pylon supports: the lookups an identity
/// provider makes before it creates or updates a user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScimFilter {
    UserName(String),
    ExternalId(String),
    Id(String),
}

/// Parse `<attribute> eq "<value>"`. `None` for any other filter.
pub fn parse_filter(filter: &str) -> Option<ScimFilter> {
    // A `+` that stands for a space arrives as it is.
    let space = |c: char| c == ' ' || c == '+';
    let (name, rest) = filter.trim().split_once(space)?;
    let (comparator, value) = rest.trim_start_matches(space).split_once(space)?;
    if !comparator.eq_ignore_ascii_case("eq") {
        return None;
    }
    // The value is a JSON string (RFC 7644 §3.4.2.2).
    let value: String = serde_json::from_str(value.trim_start_matches(space)).ok()?;
    match attribute(name).as_str() {
        "username" => Some(ScimFilter::UserName(value)),
        "externalid" => Some(ScimFilter::ExternalId(value)),
        "id" => Some(ScimFilter::Id(value)),
        _ => None,
    }
}

/// Validate a bearer token against `PYLON_SCIM_TOKEN`. Returns
/// `true` only if the env var is set + the bearer matches via
/// constant-time compare.
pub fn check_bearer(authorization_header: Option<&str>) -> bool {
    let Some(header) = authorization_header else {
        return false;
    };
    let Some(presented) = header.strip_prefix("Bearer ") else {
        return false;
    };
    let Ok(expected) = std::env::var("PYLON_SCIM_TOKEN") else {
        return false;
    };
    if expected.is_empty() {
        return false;
    }
    crate::constant_time_eq(presented.trim().as_bytes(), expected.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alice() -> ScimUser {
        ScimUser {
            id: Some("scim-1".into()),
            user_name: "alice@example.com".into(),
            active: true,
            external_id: None,
            name: Some(ScimName {
                formatted: Some("Alice Liddell".into()),
                given_name: Some("Alice".into()),
                family_name: Some("Liddell".into()),
            }),
            emails: vec![ScimEmail {
                value: "alice@example.com".into(),
                primary: Some(true),
                kind: Some("work".into()),
            }],
            display_name: None,
            schemas: default_user_schemas(),
        }
    }

    #[test]
    fn primary_email_falls_back_to_userName() {
        let mut u = alice();
        u.emails.clear();
        assert_eq!(u.primary_email(), "alice@example.com");
    }

    #[test]
    fn addresses_are_normalized() {
        let mut u = alice();
        u.emails.clear();
        u.user_name = " Alice@Example.COM".into();
        assert_eq!(u.primary_email(), "alice@example.com");
        let op = ScimPatchOp {
            op: "replace".into(),
            path: Some("userName".into()),
            value: Some("Bob@Example.COM".into()),
        };
        assert_eq!(
            patch_op_updates(&op),
            Ok(vec![("email", "bob@example.com".into())])
        );
    }

    #[test]
    fn primary_email_picks_primary_flag() {
        let mut u = alice();
        u.emails = vec![
            ScimEmail {
                value: "alt@example.com".into(),
                primary: Some(false),
                kind: None,
            },
            ScimEmail {
                value: "main@example.com".into(),
                primary: Some(true),
                kind: None,
            },
        ];
        assert_eq!(u.primary_email(), "main@example.com");
    }

    #[test]
    fn display_name_pretty_formatted() {
        let u = alice();
        assert_eq!(u.pretty_display_name(), "Alice Liddell");
    }

    #[test]
    fn display_name_falls_back_to_givenName_familyName() {
        let mut u = alice();
        u.name.as_mut().unwrap().formatted = None;
        assert_eq!(u.pretty_display_name(), "Alice Liddell");
    }

    #[test]
    fn deserialize_okta_shape() {
        let raw = r#"{
            "schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"],
            "userName": "user@okta.example",
            "active": true,
            "name": {"givenName": "Bob", "familyName": "Smith"},
            "emails": [{"value": "user@okta.example", "primary": true}]
        }"#;
        let u: ScimUser = serde_json::from_str(raw).expect("parse");
        assert_eq!(u.user_name, "user@okta.example");
        assert!(u.active);
        assert_eq!(u.primary_email(), "user@okta.example");
        assert_eq!(u.pretty_display_name(), "Bob Smith");
    }

    #[test]
    fn list_response_names_the_page_and_the_total() {
        let json = serde_json::to_value(ScimListResponse::page(vec![alice()], 3, 7)).unwrap();
        assert_eq!(json["totalResults"], 7);
        assert_eq!(json["startIndex"], 3);
        assert_eq!(json["itemsPerPage"], 1);
        assert_eq!(json["Resources"][0]["userName"], "alice@example.com");
    }

    fn patch(op: &str, path: Option<&str>, value: Value) -> Result<Vec<FieldUpdate>, String> {
        patch_op_updates(&ScimPatchOp {
            op: op.into(),
            path: path.map(Into::into),
            value: (!value.is_null()).then_some(value),
        })
    }

    #[test]
    fn a_path_names_one_field() {
        let one = |path, value| patch("Replace", Some(path), value).unwrap();
        assert_eq!(
            one("name.formatted", "Alice Liddell".into()),
            [("displayName", "Alice Liddell".into())]
        );
        assert_eq!(
            one("externalId", "00u1".into()),
            [("scimExternalId", "00u1".into())]
        );
        assert_eq!(
            one(
                "urn:ietf:params:scim:schemas:core:2.0:User:active",
                false.into()
            ),
            [("scimActive", false.into())]
        );
        assert_eq!(
            one("emails", serde_json::json!([{"value": "New@Example.com"}])),
            [("email", "new@example.com".into())]
        );
        assert_eq!(
            patch("remove", Some("displayName"), Value::Null).unwrap(),
            [("displayName", Value::Null)]
        );
    }

    #[test]
    fn an_operation_without_a_path_sets_every_known_attribute() {
        // Okta deactivates a user this way.
        assert_eq!(
            patch("replace", None, serde_json::json!({"active": false})).unwrap(),
            [("scimActive", false.into())]
        );
        let all = patch(
            "Add",
            None,
            serde_json::json!({
                "active": "False",
                "userName": "login@example.com",
                "emails": [{"value": "main@example.com", "primary": true}],
                "name": {"givenName": "Al", "familyName": "Li"},
                "title": "Engineer",
            }),
        )
        .unwrap();
        let last = |field| all.iter().rev().find(|(name, _)| *name == field).unwrap();
        assert_eq!(last("scimActive").1, false);
        assert_eq!(last("email").1, "main@example.com");
        assert_eq!(last("displayName").1, "Al Li");
        assert!(patch("replace", None, serde_json::json!({"title": "x"})).is_err());
        assert!(patch("replace", None, "x".into()).is_err());
    }

    #[test]
    fn active_is_true_or_false() {
        let active = |value| patch("replace", Some("active"), value);
        assert_eq!(
            active("False".into()).unwrap(),
            [("scimActive", false.into())]
        );
        assert_eq!(
            active("true".into()).unwrap(),
            [("scimActive", true.into())]
        );
        for wrong in [serde_json::json!("no"), 0.into(), serde_json::json!({})] {
            assert!(active(wrong).is_err());
        }
        assert!(patch("remove", Some("active"), Value::Null).is_err());
        let user = |active: Value| {
            serde_json::from_value::<ScimUser>(
                serde_json::json!({"userName": "a@b.co", "active": active}),
            )
        };
        assert!(!user("False".into()).unwrap().active);
        assert!(user(Value::Null).is_err());
    }

    #[test]
    fn what_cannot_be_applied_is_an_error() {
        let refused = |op, path, value| patch(op, Some(path), value).unwrap_err();
        assert!(refused("replace", "addresses", serde_json::json!([])).contains("unsupported"));
        assert!(refused(
            "replace",
            r#"emails[primary eq true].value"#,
            "new@example.com".into()
        )
        .contains("array-filter"));
        assert!(refused("replace", "userName", "".into()).contains("email address"));
        assert!(refused("replace", "userName", 5.into()).contains("email address"));
        assert!(refused("remove", "userName", Value::Null).contains("required"));
        assert!(refused("move", "active", true.into()).contains("unknown"));
        assert!(refused("replace", "displayName", 5.into()).contains("string"));
    }

    #[test]
    fn filters_are_one_equality() {
        let user_name = |v: &str| Some(ScimFilter::UserName(v.into()));
        // What Okta and Azure AD send.
        assert_eq!(
            parse_filter(r#"userName eq "alice@example.com""#),
            user_name("alice@example.com")
        );
        assert_eq!(
            parse_filter(r#"USERNAME+EQ+"bob+1@example.com""#),
            user_name("bob+1@example.com")
        );
        assert_eq!(
            parse_filter(r#"externalId eq "00u1""#),
            Some(ScimFilter::ExternalId("00u1".into()))
        );
        assert_eq!(
            parse_filter(r#"id eq "u_1""#),
            Some(ScimFilter::Id("u_1".into()))
        );
        for other in [
            "active eq true",
            r#"userName co "alice""#,
            r#"userName eq "a" or userName eq "b""#,
            "userName eq alice",
            "",
        ] {
            assert_eq!(parse_filter(other), None, "{other}");
        }
    }

    #[test]
    fn scim_patch_request_deserializes_okta_shape() {
        let raw = r#"{
            "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
            "Operations": [
                {"op": "Replace", "path": "active", "value": false},
                {"op": "Replace", "path": "name.formatted", "value": "Alice Liddell"}
            ]
        }"#;
        let req: ScimPatchRequest = serde_json::from_str(raw).expect("parse");
        assert_eq!(req.operations.len(), 2);
        assert_eq!(req.operations[0].path.as_deref(), Some("active"));
        assert_eq!(req.operations[1].path.as_deref(), Some("name.formatted"));
    }

    #[test]
    fn check_bearer_constant_time_compare() {
        // Without the env var set, all checks fail.
        std::env::remove_var("PYLON_SCIM_TOKEN");
        assert!(!check_bearer(Some("Bearer something")));
        std::env::set_var("PYLON_SCIM_TOKEN", "secret-test-token-7c4f");
        assert!(!check_bearer(Some("Bearer wrong")));
        assert!(!check_bearer(None));
        assert!(!check_bearer(Some("Basic abc")));
        assert!(check_bearer(Some("Bearer secret-test-token-7c4f")));
        std::env::remove_var("PYLON_SCIM_TOKEN");
    }
}
